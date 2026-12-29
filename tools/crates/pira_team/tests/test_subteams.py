"""Real isolated subprocesses; fake protocol peer, no model calls or live stores."""
from native_fixture import run_directories

import concurrent.futures
import json
import os
import re
from pathlib import Path
import socket
import shlex
import sys
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, MagicMock, patch
import subteam_fixture
from team_fixture import TeamFixture, write_settled_manifest
from native_fixture import Boundary, process_exit_waiter, wait_owner


class SubteamTests(unittest.TestCase):
    def setUp(self):
        fixture = TeamFixture(self.addCleanup)
        self.root, self.bin, self.env = fixture.root, fixture.bin, fixture.env
        self.parent, self.permission_context = fixture.parent, fixture.permission_context
        self.fail_startup, self.wait_stderr_notice = fixture.fail_startup, fixture.wait_stderr_notice
        self.launch = fixture.launch
        for name in list(self.env):
            backend_setting = name.upper().startswith(("OPENAI_", "AZURE_OPENAI_", "CODEX_")) or name.upper() in {
                "HTTP_PROXY","HTTPS_PROXY","ALL_PROXY","NO_PROXY","SSL_CERT_FILE","SSL_CERT_DIR","CURL_CA_BUNDLE",
                "LD_PRELOAD","LD_LIBRARY_PATH","LD_AUDIT","DYLD_INSERT_LIBRARIES","DYLD_LIBRARY_PATH","DYLD_FRAMEWORK_PATH",
                "DYLD_FORCE_FLAT_NAMESPACE","PYTHONHOME","PYTHONPATH","PYTHONSTARTUP"}
            if backend_setting and name not in ("CODEX_HOME", "CODEX_THREAD_ID"):
                self.env.pop(name)
        sockets = tempfile.TemporaryDirectory(prefix="team-sock-", dir="/tmp" if os.name == "posix" else None)
        self.addCleanup(sockets.cleanup)
        self.sockets = Path(sockets.name)
        self.env.update(TEAM_SOCKET_DIR=str(self.sockets), TEAM_SUBTEAM_BIN=str(self.bin),
                        TEAM_SUBTEAM_FIXTURE=str(Path(__file__).with_name("subteam_fixture.py").resolve()))
        self.processes = []
        self.addCleanup(self.stop_processes)

    def stop_processes(self):
        for process, run in reversed(self.processes):
            self.root_command("interrupt", "-r", run)
            try:
                process.communicate(timeout=10)
            except subprocess.TimeoutExpired:
                process.terminate()
                process.communicate(timeout=10)

    def root_command(self, *args):
        return subprocess.run([str(self.bin), *map(str, args), "--store", str(self.root / "logs")],
                              env=self.env, capture_output=True, text=True, encoding="utf-8", timeout=30)

    def start(self, *, allow=True, resume=None, extra=(), pass_fds=()):
        args = (["resume", resume] if resume else ["run", "--model", "test-model", "--effort", "high", "--cwd", str(self.root)])
        args += ["--task", "subteam-service", "--completion-gate", "Integrate required child work", *extra]
        if allow:
            args += ["--allow-subteam"]
        process = subprocess.Popen([str(self.bin), *args, "--store", str(self.root / "logs")], env=self.env,
                                   pass_fds=pass_fds, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8")
        try:
            # Initial readiness includes schema preflight and every startup RPC.
            # Match launch()'s outer hang guard, not the live-notice deadline.
            self.wait_stderr_notice(process, "pira_team active:", timeout=20)
        except AssertionError as error:
            logs = "\n".join(p.read_text(encoding="utf-8") for p in (self.root / "logs").glob("*/stderr.log"))
            raise AssertionError(f"{error}\nbackend diagnostics:\n{logs}") from error
        runs = [p.parent for p in (self.root / "logs").glob("*/control.json")]
        run = next(p for p in runs if json.loads((p / "manifest.json").read_text(encoding="utf-8"))["parent_run_id"] is None
                   and p.name not in [r for _, r in self.processes]) if not resume else self.root / "logs" / resume
        self.processes.append((process, run.name))
        return process, run.name

    def request(self, run, *, response_timeout=30, **request):
        address_file = self.sockets / (run + ".sock")
        address = None

        def published(path):
            nonlocal address
            try:
                address = tuple(json.loads(path.read_text(encoding="utf-8")))
            except (FileNotFoundError, json.JSONDecodeError):
                if sys.platform != "linux":
                    raise
                return False
            return True

        # Team's active notice can precede the fake Claude peer's address write.
        if not published(address_file):
            from test_remote_fixture import wait_for_file
            wait_for_file(address_file, published, timeout=5)
        with socket.socket() as client:
            client.settimeout(response_timeout)
            client.connect(address)
            with client.makefile("rwb") as stream:
                stream.write(json.dumps(request).encode() + b"\n")
                stream.flush()
                response = stream.readline()
                if not response:
                    raise ConnectionError("fixture backend exited before replying")
                result = json.loads(response)
                self.assertNotIn("fixture_error", result, result)
                if request.get("operation") in ("finish", "capacity_failure"):
                    self.assertEqual(result, {"ok": True})
                    stream.write(b"ack\n")
                    stream.flush()
        return result

    def command(self, run, *args, **extra):
        return self.request(run, args=list(args), **extra)

    def child(self, parent, task="subteam-service", **extra):
        return self.command(parent, "run", "--task", task, "--completion-gate", "Finish assigned child work", operation="start", **extra)

    def manifest(self, run):
        return json.loads((self.root / "logs" / run / "manifest.json").read_text(encoding="utf-8"))

    def finish(self, run):
        self.request(run, operation="finish")

    def wait(self, process):
        stdout, stderr = process.communicate(timeout=15)
        return process.returncode, stdout, stderr

    def wrap_backend(self, depth=1):
        # Retain non-exec wrappers above the marked Python protocol peer.
        backend = self.root / "codex"
        peer = self.root / "protocol-peer.py"
        backend.rename(peer)
        command = f"{shlex.quote(sys.executable)} {shlex.quote(str(peer))}"
        for level in range(depth):
            wrapper = backend if level == depth - 1 else self.root / f"wrapper-{level}"
            wrapper.write_text(f'#!/bin/sh\nexec 3<&0\n{command} "$@" <&3 3<&- &\nwait "$!"\n')
            wrapper.chmod(0o700)
            command = shlex.quote(str(wrapper))

    @unittest.skipUnless(os.name == "posix", "POSIX non-exec wrapper fixture")
    def test_wrapped_backend_preserves_context_and_delegation_limits(self):
        self.wrap_backend(depth=2)
        process, coordinator = self.start()
        child = self.child(coordinator)
        self.assertIn("run_id", child, child)
        rejected = self.command(child["run_id"], "run", "--task", "x",
                                "--completion-gate", "x")
        self.assertNotEqual(rejected["returncode"], 0, rejected)
        self.assertIn("not an authorized coordinator", rejected["stderr"])
        grant = self.command(coordinator, "run", "--allow-subteam", "--task", "x",
                             "--completion-gate", "x")
        self.assertNotEqual(grant["returncode"], 0, grant)
        self.assertIn("cannot grant --allow-subteam", grant["stderr"])
        self.assertEqual(len(list(run_directories(self.root / "logs"))), 2)
        self.finish(child["run_id"])
        self.assertEqual(self.command(coordinator, operation="wait", handle=child["handle"])["returncode"], 0)
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)

    @unittest.skipUnless(os.name == "posix", "POSIX non-exec wrapper fixture")
    def test_wrapped_backend_rejects_malformed_runtime_and_stale_revision(self):
        self.wrap_backend()
        process, coordinator = self.start()
        path = self.root / "logs" / coordinator / "runtime.json"
        original = path.read_bytes()
        runtime = json.loads(original)
        for field, value in (("backend_pid", 0), ("backend_birth", None), ("revision", runtime["revision"] + 1)):
            with self.subTest(field=field):
                try:
                    path.write_text(json.dumps({**runtime, field: value}))
                    rejected = self.command(coordinator, "run", "--task", "x", "--completion-gate", "x")
                    self.assertNotEqual(rejected["returncode"], 0, rejected)
                    self.assertEqual(len(list(run_directories(self.root / "logs"))), 1)
                finally:
                    path.write_bytes(original)
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)

    def test_backend_rejects_malformed_birth_and_revision(self):
        # Malformed launch state must fail before any child is published.
        process, coordinator = self.start()
        run = self.root / "logs" / coordinator
        runtime, manifest = run / "runtime.json", run / "manifest.json"
        originals = {path: path.read_bytes() for path in (runtime, manifest)}
        missing = object()
        for paths, field in (((runtime,), "backend_birth"), ((runtime,), "revision"),
                             ((manifest,), "revision"), ((runtime, manifest), "revision")):
            for value in (missing, None, "invalid", -1, 1.5, True, {}, []):
                with self.subTest(files=[p.name for p in paths], field=field, value=repr(value)):
                    try:
                        for path in paths:
                            state = json.loads(originals[path])
                            if value is missing:
                                state.pop(field)
                            else:
                                state[field] = value
                            path.write_text(json.dumps(state))
                        rejected = self.command(coordinator, "run", "--task", "x", "--completion-gate", "x")
                        self.assertNotEqual(rejected["returncode"], 0, rejected)
                        self.assertEqual(len(list(run_directories(self.root / "logs"))), 1)
                    finally:
                        for path, original in originals.items():
                            path.write_bytes(original)
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)

    def test_writing_guidance_child_preserves_store_boundary(self):
        process, coordinator = self.start(extra=("--inject-write",))
        child = self.command(coordinator, "run", "--task", "subteam-service",
                             "--completion-gate", "Finish assigned child work", "--inject-write", operation="start")
        child_id = child["run_id"]
        writing = (Path(__file__).resolve().parents[4] / "modules/SCIENTIFIC_WRITING.md").read_text(encoding="utf-8")
        for run in (coordinator, child_id):
            self.assertTrue(self.manifest(run)["inject_write"])
            self.assertEqual((self.root / "logs" / run / "policy.md").read_text(encoding="utf-8").count(writing), 1)
        escape = self.root / "escape"
        escape.mkdir()
        escaped = self.command(coordinator, "run", "--inject-write", "--store", str(escape),
                               "--task", "unused", "--completion-gate", "unused")
        self.assertNotEqual(escaped["returncode"], 0)
        self.assertIn("retained Team store", escaped["stderr"])
        self.assertFalse(list(escape.iterdir()))
        self.finish(child_id)
        self.assertEqual(self.command(coordinator, operation="wait", handle=child["handle"])["returncode"], 0)
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)

    def test_allowed_children_noninheritance_and_scoped_ownership(self):
        process, coordinator = self.start()
        other_process, sibling = self.start()
        child = self.child(coordinator)
        child_id = child["run_id"]
        parent = self.manifest(coordinator)
        native = self.manifest(child_id)
        self.assertTrue(parent["allow_subteam"])
        self.assertFalse(native["allow_subteam"])
        self.assertEqual(native["parent_run_id"], coordinator)
        self.assertEqual(native["execution_permissions"]["sandbox_policy"], parent["execution_permissions"]["sandbox_policy"])
        self.assertEqual(native["creator_main_session_id"], parent["thread_id"])
        self.assertNotIn("# Coordinator Team usage", (self.root / "logs" / child_id / "policy.md").read_text(encoding="utf-8"))
        self.assertIn("# Coordinator Team usage", (self.root / "logs" / coordinator / "policy.md").read_text(encoding="utf-8"))
        for run in (coordinator, sibling):
            for op in ("read", "path", "interrupt", "bookmark"):
                args = ("--label", "forbidden") if op == "bookmark" else ()
                result = self.command(coordinator, op, run, *args)
                self.assertNotEqual(result["returncode"], 0, result)
        for op in ("read", "path", "interrupt", "bookmark"):
            extra = ("--label", "forbidden") if op == "bookmark" else ()
            self.assertNotEqual(self.root_command(op, child_id, *extra).returncode, 0)
        self.assertEqual(self.command(coordinator, "bookmark", child_id, "--label", "child")["returncode"], 0)
        self.assertEqual(json.loads(self.command(coordinator, "bookmarks")["stdout"])["matches"][0]["label"], "child")
        self.assertEqual(json.loads(self.command(sibling, "bookmarks")["stdout"])["matches"], [])
        self.assertEqual(json.loads(self.root_command("bookmarks").stdout)["matches"], [])
        for args in (("run", "--allow-subteam", "--task", "x"), ("resume", child_id, "--allow-subteam"),
                     ("config", "show")):
            self.assertNotEqual(self.command(coordinator, *args)["returncode"], 0)
        self.assertNotEqual(self.command(child_id, "run", "--task", "x", "--completion-gate", "x")["returncode"], 0)
        self.finish(child_id)
        result = self.request(coordinator, operation="wait", handle=child["handle"])
        self.assertEqual(result["returncode"], 0, result)
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)

    def test_context_rejects_wrong_session_partial_metadata_and_cross_store(self):
        process, coordinator = self.start()
        outside = self.root / "outside"
        outside.mkdir()
        for args, overrides in (
            (("run", "--store", str(outside), "--task", "x", "--completion-gate", "x"), {}),
            (("read", coordinator, "manifest.json"), {"CODEX_THREAD_ID":"parent-session", "CODEX_HOME":self.env["CODEX_HOME"]}),
            (("run", "--task", "x", "--completion-gate", "x", "--allow-subteam"), {"PIRA_TEAM_ATTEMPT":None}),
        ):
            result = self.command(coordinator, *args, env=overrides)
            self.assertNotEqual(result["returncode"], 0, result)
        # Supplied context retains the correct store despite ambient default changes.
        result = self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x", env={
            "PIRA_TEAM_DIR":str(outside), "CODEX_HOME":self.env["CODEX_HOME"]})
        self.assertEqual(result["returncode"], 0, result)
        self.assertEqual(len(list(outside.iterdir())), 0)
        self.assertEqual(len(json.loads(self.root_command("read", coordinator, "manifest.json").stdout)["descendants"]["runs"]), 1)
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)
        partial_env = dict(self.env, PIRA_TEAM_CHILD="1", PIRA_TEAM_CONTEXT=str(self.root / "logs" / coordinator))
        result = subprocess.run([str(self.bin), "read", coordinator, "manifest.json", "--store", str(self.root / "logs")],
                                env=partial_env, capture_output=True, text=True, encoding="utf-8")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("launch context", result.stderr)

    def test_completion_rejected_with_active_child_and_accounting_resume(self):
        process, coordinator = self.start()
        child = self.child(coordinator)
        self.finish(coordinator)
        code, _, stderr = self.wait(process)
        self.assertNotEqual(code, 0)
        self.assertIn("cannot complete while children are active", stderr)
        self.assertEqual(self.manifest(coordinator)["status"], "incomplete")
        active = json.loads(self.root_command("read", coordinator, "manifest.json").stdout)
        self.assertTrue(active["descendants"]["runs"][0]["active"])
        self.assertFalse(active["descendants"]["usage_complete"])
        self.finish(child["run_id"])
        process2, _ = self.start(resume=coordinator, allow=False)
        self.assertEqual(self.manifest(coordinator)["coordinator_policy_version"], 23)
        self.assertNotIn("# Coordinator Team usage", self.manifest(coordinator)["phase_instructions"])
        # Permission is retained; child resume stays owned by coordinator and nondelegating.
        result = self.command(coordinator, "resume", child["run_id"], "--task", "ordinary", "--completion-gate", "x")
        self.assertEqual(result["returncode"], 0, result)
        self.assertFalse(self.manifest(child["run_id"])["allow_subteam"])
        self.finish(coordinator)
        self.assertEqual(self.wait(process2)[0], 0)
        current = json.loads(self.root_command("read", coordinator, "manifest.json").stdout)
        self.assertEqual(current["usage"]["input_tokens"], 34)
        self.assertEqual(current["descendants"]["usage"]["input_tokens"], 34)
        self.assertTrue(current["descendants"]["usage_complete"])
        self.assertEqual(len(current["descendants"]["runs"]), 1)

    def test_target_only_then_recursive_stopped_parent_and_recovery(self):
        process, coordinator = self.start()
        child = self.child(coordinator)
        result = self.root_command("interrupt", coordinator)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["active_children_left_running"], [child["run_id"]])
        self.wait(process)
        self.assertEqual(self.manifest(child["run_id"])["status"], "running")
        result = self.root_command("interrupt", "--recursive", coordinator)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(all(r["stopped"] for r in json.loads(result.stdout)["results"]))
        self.assertEqual(self.manifest(child["run_id"])["status"], "interrupted")
        process2, _ = self.start(resume=coordinator, allow=False)
        # Deliberate root resume opens a new epoch and retains permission.
        result = self.command(coordinator, "resume", child["run_id"], "--task", "ordinary", "--completion-gate", "x")
        self.assertEqual(result["returncode"], 0, result)
        self.finish(coordinator)
        self.assertEqual(self.wait(process2)[0], 0)

    def test_watcher_reports_metadata_read_failure_on_cancellation(self):
        process, coordinator = self.start()
        path = self.root / "logs" / coordinator / "tree.json"
        before = path.read_bytes()
        try:
            path.write_bytes(b"{")
            self.wait_stderr_notice(process, "cannot verify subtree interruption gate")
        finally:
            path.write_bytes(before)
        code, stdout, stderr = self.wait(process)
        self.assertNotEqual(code, 0, stderr)
        self.assertEqual(stdout, "")

    def test_recursive_active_subtree_and_stale_endpoint(self):
        process, coordinator = self.start()
        child = self.child(coordinator)
        (self.root / "logs" / child["run_id"] / "control.json").write_text('{"address":"127.0.0.1:1","token":"stale"}', encoding="utf-8")
        result = self.root_command("interrupt", "-r", coordinator)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["status"], "stopped")
        self.assertNotEqual(self.wait(process)[0], 0)
        self.assertEqual(self.manifest(child["run_id"])["status"], "interrupted")
        self.assertTrue(json.loads((self.root / "logs" / coordinator / "tree.json").read_text(encoding="utf-8"))["blocked"])

    def test_legacy_default_and_explicit_root_resume_grant(self):
        first = self.launch("ordinary")
        self.assertEqual(first.returncode, 0, first.stderr)
        coordinator = json.loads(first.stdout)["run_id"]
        path = self.root / "logs" / coordinator / "manifest.json"
        manifest = json.loads(path.read_text(encoding="utf-8"))
        manifest.pop("allow_subteam")
        manifest["worker_policy_version"] = 17
        write_settled_manifest(path, manifest)
        original = (path.parent / "policy.md").read_bytes()
        process, _ = self.start(allow=False, resume=coordinator)
        self.assertFalse(self.manifest(coordinator)["allow_subteam"])
        self.assertNotEqual(self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x")["returncode"], 0)
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)
        process2, _ = self.start(allow=True, resume=coordinator)
        result = self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x")
        self.assertEqual(result["returncode"], 0, result)
        self.assertEqual((path.parent / "policy.md").read_bytes(), original)
        self.assertIn("# Coordinator Team usage", self.manifest(coordinator)["phase_instructions"])
        self.finish(coordinator)
        self.assertEqual(self.wait(process2)[0], 0)
        process3, _ = self.start(allow=False, resume=coordinator)
        self.assertNotIn("# Coordinator Team usage", self.manifest(coordinator)["phase_instructions"])
        self.assertTrue(self.manifest(coordinator)["allow_subteam"])
        self.finish(coordinator)
        self.assertEqual(self.wait(process3)[0], 0)

    def test_recursive_child_startup_and_resume_gate(self):
        boundary = Boundary()
        self.addCleanup(boundary.close)
        try:
            process, coordinator = self.start()
            child = self.child(coordinator, until="run_id", env={
                "TEAM_PAUSE_AT":"schema", **boundary.environment})
            boundary.reached()
            result = self.root_command("interrupt", "-r", coordinator)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.manifest(child["run_id"])["status"], "interrupted")
            self.wait(process)
            tree = json.loads((self.root / "logs" / coordinator / "tree.json").read_text(encoding="utf-8"))
            self.assertTrue(tree["blocked"])
            self.assertTrue(all(not member["active"] for member in tree["members"].values()))
        finally:
            boundary.close()

    def test_recursive_crashed_parent_reconciles_and_remains_resumable(self):
        import select
        process, coordinator = self.start()
        child = self.child(coordinator)
        runtime = json.loads((self.root / "logs" / coordinator / "runtime.json").read_text(encoding="utf-8"))
        pid = runtime["backend_pid"]
        wait_exit = process_exit_waiter(pid)
        process.kill()  # This fixture owns the live Popen handle, not a persisted PID.
        self.wait(process)
        wait_exit()
        result = self.root_command("interrupt", "-r", coordinator)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.manifest(child["run_id"])["status"], "interrupted")
        self.assertEqual(self.manifest(coordinator)["status"], "interrupted")
        self.assertFalse(self.manifest(coordinator)["usage_complete"])
        recovered = self.manifest(coordinator)
        self.assertTrue(recovered["revisions"][0]["recovered"])
        self.assertEqual(json.loads((self.root / "logs" / coordinator / "revisions/000001/manifest.json").read_text(encoding="utf-8"))["status"], "interrupted")
        process2, _ = self.start(resume=coordinator, allow=False)
        self.finish(coordinator)
        self.assertEqual(self.wait(process2)[0], 0)

    def test_completion_serializes_with_racing_child_start(self):
        import threading
        process, coordinator = self.start()
        barrier = threading.Barrier(2)
        def launch_child():
            barrier.wait(timeout=5)
            try:
                return self.child(coordinator)
            except (ConnectionError, FileNotFoundError):
                return None  # Parent's backend exited before command admission.
        def finish_parent():
            barrier.wait(timeout=5)
            self.finish(coordinator)
        with concurrent.futures.ThreadPoolExecutor(2) as pool:
            child_future = pool.submit(launch_child)
            finished = pool.submit(finish_parent)
            child = child_future.result(timeout=20)
            finished.result(timeout=20)
        self.wait(process)
        summary = json.loads(self.root_command("read", coordinator, "manifest.json").stdout)
        if child and "run_id" in child:
            self.assertEqual(summary["status"], "incomplete")
            self.assertTrue(summary["descendants"]["runs"][0]["active"])
        if summary["status"] == "completed":
            self.assertFalse(any(r["active"] for r in summary["descendants"]["runs"]))
        else:
            self.assertEqual(summary["status"], "incomplete")
        stopped = self.root_command("interrupt", "-r", coordinator)
        self.assertEqual(stopped.returncode, 0, stopped.stderr)

    def test_recursive_racing_resume_and_child_target_gate(self):
        process, coordinator = self.start()
        first = self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x")
        self.assertEqual(first["returncode"], 0, first)
        child = json.loads(first["stdout"])["run_id"]
        active = self.command(coordinator, "resume", child, "--task", "subteam-service", "--completion-gate", "x", operation="start")
        self.assertIn("handle", active)
        result = self.command(coordinator, "interrupt", "-r", child)
        self.assertEqual(result["returncode"], 0, result)
        self.assertEqual(self.request(coordinator, operation="wait", handle=active["handle"])["returncode"], 1)
        # A coordinator cannot undo its child's interruption gate by a racing resume.
        result = self.command(coordinator, "resume", child, "--task", "ordinary", "--completion-gate", "x")
        self.assertNotEqual(result["returncode"], 0, result)
        self.assertIn("deliberate root resume", result["stderr"])
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)
        process2, _ = self.start(resume=coordinator, allow=False)
        self.assertEqual(self.command(coordinator, "resume", child, "--task", "ordinary", "--completion-gate", "x")["returncode"], 0)
        self.finish(coordinator)
        self.assertEqual(self.wait(process2)[0], 0)

    def test_recursive_interrupt_during_coordinator_format_repair(self):
        self.env.update(TEAM_REPAIR_WAIT="1", TEAM_CANDIDATE=json.dumps({"format":"json", "content":"{broken"}))
        process, coordinator = self.start(extra=("--format", "json"))
        child = self.child(coordinator, env={"TEAM_CANDIDATE":None, "TEAM_REPAIR_WAIT":None})
        self.finish(coordinator)
        self.wait_stderr_notice(process, "repair=true")
        self.assertEqual(self.manifest(coordinator)["repairs"], 1)
        result = self.root_command("interrupt", "-r", coordinator)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.wait(process)[0], 1)
        self.assertEqual(self.manifest(coordinator)["status"], "interrupted")
        self.assertEqual(self.manifest(child["run_id"])["status"], "interrupted")

    def test_recursive_interrupt_blocks_inflight_child_resume(self):
        boundary = Boundary()
        self.addCleanup(boundary.close)
        try:
            process, coordinator = self.start()
            first = self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x")
            self.assertEqual(first["returncode"], 0, first)
            child = json.loads(first["stdout"])["run_id"]
            result = self.command(coordinator, "resume", child, "--task", "subteam-service", "--completion-gate", "x",
                operation="start", until="run_id", env={"TEAM_PAUSE_AT":"schema", **boundary.environment})
            self.assertIn("handle", result)
            boundary.reached()
            result = self.root_command("interrupt", "-r", coordinator)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.wait(process)
            self.assertEqual(self.manifest(child)["revision"], 2)
            self.assertEqual(self.manifest(child)["status"], "interrupted")
            self.assertEqual(self.manifest(child)["usage"]["input_tokens"], 17)
            self.assertFalse(self.manifest(child)["usage_complete"])
        finally:
            boundary.close()

    def test_closed_parent_diagnostic_pipe_does_not_orphan_child(self):
        process, coordinator = self.start()
        result = self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x", operation="broken_output")
        self.assertEqual(result["returncode"], 0, result)
        state = json.loads(self.root_command("read", coordinator, "manifest.json").stdout)
        self.assertEqual(len(state["descendants"]["runs"]), 1)
        self.assertEqual(state["descendants"]["runs"][0]["status"], "completed")
        self.assertFalse(state["descendants"]["runs"][0]["active"])
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)

    def test_nested_file_auth_uses_verified_parent_home(self):
        source = self.root / "original-home/auth.json"
        source.write_text("fixture authentication, not real credentials", encoding="utf-8")
        self.env["TEAM_TEST_AUTH_SOURCE"] = str(source)
        self.env["TEAM_FORBID_API_KEY"] = "1"
        process, coordinator = self.start()
        result = self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x", env={"CODEX_API_KEY":"synthetic-injected-key"})
        self.assertEqual(result["returncode"], 0, result)
        child = json.loads(result["stdout"])["run_id"]
        self.assertFalse((self.root / "logs" / child / "codex-home/auth.json").exists())
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)

    def test_binding_write_failure_finalizes_owned_backend(self):
        boundary = Boundary()
        self.addCleanup(boundary.close)
        env = dict(self.env, TEAM_PAUSE_AT="schema", **boundary.environment)
        try:
            process = subprocess.Popen([str(self.bin), "run", "--task", "ordinary", "--completion-gate", "x",
                "--model", "test-model", "--effort", "high", "--cwd", str(self.root),
                "--store", str(self.root / "logs")], env=env,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8")
            self.wait_stderr_notice(process, "pira_team run_id:")
            run, = run_directories(self.root / "logs")
            self.processes.append((process, run.name))
            boundary.reached()
            collision = run / f"runtime.{process.pid}.tmp"
            collision.write_text("preexisting fixture, not owned by binding save", encoding="utf-8")
            boundary.release()
            code, _, stderr = self.wait(process)
            self.assertNotEqual(code, 0)
            self.assertIn(collision.name, stderr)
            self.assertEqual(collision.read_text(encoding="utf-8"), "preexisting fixture, not owned by binding save")
            self.assertEqual(self.manifest(run.name)["status"], "failed")
            self.assertFalse(json.loads((run / "tree.json").read_text(encoding="utf-8"))["members"][run.name]["active"])
            self.assertFalse((run / "control.json").exists())
        finally:
            boundary.close()

    def test_worker_home_without_launch_context_is_not_a_main_session(self):
        process, coordinator = self.start()
        child = self.child(coordinator)
        wrong_home = dict(self.env, CODEX_THREAD_ID=self.manifest(coordinator)["thread_id"],
                      CODEX_HOME=str(self.root / "logs" / coordinator / "codex-home"))
        for args in (("read", child["run_id"], "manifest.json"), ("bookmark", child["run_id"], "--label", "wrong-home"),
                     ("interrupt", child["run_id"]), ("resume", child["run_id"]),
                     ("run", "--allow-subteam", "--task", "x", "--completion-gate", "x")):
            with self.subTest(args=args):
                result = subprocess.run([str(self.bin), *args, "--store", str(self.root / "logs")],
                                        env=wrong_home, text=True, encoding="utf-8", capture_output=True, timeout=5)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("identity", result.stderr)

    def api_key(self):
        import hashlib
        import secrets
        key = "synthetic-" + secrets.token_hex(24)
        self.env.update(CODEX_API_KEY=key, TEAM_EXPECT_AUTH_SHA256=hashlib.sha256(key.encode()).hexdigest())
        return key

    def no_credential_artifacts(self, *keys):
        store = self.root / "logs"
        for path in store.rglob("*"):
            if path.is_file() and not path.is_symlink():
                try:
                    content = path.read_bytes()
                except FileNotFoundError:
                    # Atomic telemetry publication may rename this temporary after enumeration.
                    if path.parent == store and re.fullmatch(r"\.cleanup-report\.[0-9]+\.tmp", path.name):
                        continue
                    raise
                self.assertFalse(any(key.encode() in content for key in keys), f"credential in retained file: {path.name}")

    def test_api_key_handoff_is_launcher_only_and_resumes_use_current_selection(self):
        first_key = self.api_key()
        process, coordinator = self.start()
        child = self.child(coordinator)
        self.assertTrue("run_id" in child, child.get("stderr", "child startup failed").replace(first_key, "<redacted>"))
        child_id = child["run_id"]
        # A worker knowing every ordinary management field still has the wrong
        # kernel peer PID/executable and cannot redeem the child's credential.
        runtime = json.loads((self.root / "logs" / coordinator / "runtime.json").read_text(encoding="utf-8"))
        claim = {"child":child_id, "revision":1, "epoch":self.manifest(child_id)["subtree_epoch"], "runtime":runtime}
        probe = self.request(coordinator, operation="auth_probe", claim=claim)
        self.assertFalse(probe["accepted"])
        self.finish(child_id)
        self.assertEqual(self.request(coordinator, operation="wait", handle=child["handle"])["returncode"], 0)
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)
        second_key = self.api_key()
        process2, _ = self.start(resume=coordinator, allow=False)
        result = self.command(coordinator, "resume", child_id, "--task", "ordinary", "--completion-gate", "x")
        self.assertEqual(result["returncode"], 0, result["stderr"])
        self.finish(coordinator)
        self.assertEqual(self.wait(process2)[0], 0)
        self.no_credential_artifacts(first_key, second_key)

    def test_selected_auth_cached_for_child_repair_after_target_only_parent_stop(self):
        for mode in ("api-key", "file"):
            with self.subTest(mode=mode):
                key = None
                if mode == "api-key":
                    key = self.api_key()
                else:
                    self.env.pop("CODEX_API_KEY", None)
                    self.env.pop("TEAM_EXPECT_AUTH_SHA256", None)
                    source = self.root / "original-home/auth.json"
                    source.write_text("synthetic file authentication", encoding="utf-8")
                    self.env.update(TEAM_TEST_AUTH_SOURCE=str(source), TEAM_FORBID_API_KEY="1")
                process, coordinator = self.start()
                candidate = json.dumps({"format":"json", "content":"{broken"})
                repaired = json.dumps({"format":"json", "content":"{}"})
                child = self.command(coordinator, "run", "--task", "subteam-service", "--completion-gate", "x", "--format", "json",
                    operation="start", env={"TEAM_CANDIDATE":candidate, "TEAM_REPAIRED":repaired})
                self.assertTrue("run_id" in child, child.get("stderr", "child startup failed").replace(key or "no-api-key", "<redacted>"))
                child_id = child["run_id"]
                self.assertEqual(self.root_command("interrupt", coordinator).returncode, 0)
                self.wait(process)
                self.finish(child_id)
                # Wait on the real owner lock, not an acknowledgement or polling loop.

                with concurrent.futures.ThreadPoolExecutor(1) as pool:
                    stopped = pool.submit(wait_owner, self.root / "logs" / child_id / "run.lock")
                    try:
                        stopped.result(timeout=12)
                    except concurrent.futures.TimeoutError:
                        self.root_command("interrupt", "-r", coordinator)
                        stopped.result(timeout=5)
                        self.fail("child repair did not settle after parent stop")
                state = self.manifest(child_id)
                self.assertEqual(state["status"], "completed", state.get("error"))
                self.assertEqual(state["repairs"], 1)
                process2, _ = self.start(resume=coordinator, allow=False)
                self.finish(coordinator)
                self.assertEqual(self.wait(process2)[0], 0)
                if key:
                    self.no_credential_artifacts(key)

    def test_delegated_auth_cannot_be_redirected_by_worker_backend_environment(self):
        key = self.api_key()
        self.env.update(OPENAI_BASE_URL="https://selected.invalid/fake", TEAM_EXPECT_BACKEND_URL="https://selected.invalid/fake")
        process, coordinator = self.start()
        hijack = self.root / "other-backend"
        hijack.mkdir()
        program = hijack / "codex"
        program.write_text("#!/bin/sh\nexit 77\n", encoding="utf-8")
        program.chmod(0o700)
        result = self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x", env={
            "PATH":str(hijack) + os.pathsep + self.env["PATH"], "OPENAI_BASE_URL":"https://different.invalid/not-selected"})
        self.assertEqual(result["returncode"],0,result["stderr"].replace(key,"<redacted>"))
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0],0)
        self.no_credential_artifacts(key)

    def test_authentication_endpoint_errors_fail_closed_before_backend_start(self):
        key = self.api_key()
        process, coordinator = self.start()
        path = self.root / "logs" / coordinator / "control.json"
        original = path.read_text(encoding="utf-8")
        for fault in ("closed", "stale"):
            with self.subTest(fault=fault):
                control = json.loads(original)
                if fault == "stale":
                    control["authentication"]["revision"] += 1
                else:
                    missing = self.root / "missing-endpoint"
                    missing.mkdir(exist_ok=True)
                    control["authentication"]["endpoint"] = {"kind":"relative", "root":str(missing), "name":"credential.sock"}
                path.write_text(json.dumps(control), encoding="utf-8")
                result = self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x")
                self.assertNotEqual(result["returncode"], 0)
                self.assertIn("authentication", result["stderr"])
                state = json.loads(self.root_command("read", coordinator, "manifest.json").stdout)
                self.assertFalse(any(run["active"] for run in state["descendants"]["runs"]))
        path.write_text(original, encoding="utf-8")
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)
        self.no_credential_artifacts(key)

    def test_authentication_server_peer_cannot_be_substituted(self):
        key = self.api_key()
        process, coordinator = self.start()
        path = self.root / "logs" / coordinator / "control.json"
        original = path.read_text(encoding="utf-8")
        if os.name == "nt":
            from multiprocessing.connection import Listener
            address = r"\\.\pipe\team-foreign-auth-" + coordinator
            with Listener(address, family="AF_PIPE") as listener:
                control = json.loads(original)
                control["authentication"]["endpoint"] = {"kind":"pipe", "name":address}
                path.write_text(json.dumps(control), encoding="utf-8")
                def accept_foreign():
                    with listener.accept() as connection:
                        try:
                            connection.recv_bytes()
                        except EOFError:
                            return
                        self.fail("authentication metadata leaked to substituted server")
                with concurrent.futures.ThreadPoolExecutor(1) as pool:
                    accepted = pool.submit(accept_foreign)
                    result = self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x")
                    accepted.result(timeout=8)
                self.assertNotEqual(result["returncode"], 0)
                self.assertIn("retained coordinator launcher", result["stderr"])
        else:
            fake = self.sockets / "credential.sock"
            with socket.socket(socket.AF_UNIX) as listener:
                listener.settimeout(5)
                listener.bind(str(fake))
                listener.listen()
                control = json.loads(original)
                endpoint = {"kind":"relative", "root":str(self.sockets), "name":"credential.sock"}
                if __import__("sys").platform == "linux":
                    # Linux production transport uses abstract sockets.
                    listener.close()
                    listener = socket.socket(socket.AF_UNIX)
                    listener.settimeout(5)
                    address = "team-foreign-auth-" + coordinator
                    listener.bind("\0" + address)
                    listener.listen()
                    endpoint = {"kind":"abstract", "name":address}
                control["authentication"]["endpoint"] = endpoint
                path.write_text(json.dumps(control), encoding="utf-8")
                try:
                    result = self.command(coordinator, "run", "--task", "ordinary", "--completion-gate", "x")
                    self.assertNotEqual(result["returncode"], 0)
                    self.assertIn("retained coordinator launcher", result["stderr"])
                    connection, _ = listener.accept()
                    with connection:
                        self.assertEqual(connection.recv(1), b"")
                finally:
                    listener.close()
        path.write_text(original, encoding="utf-8")
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)
        self.no_credential_artifacts(key)


    def test_stalled_authentication_clients_do_not_block_admitted_launcher(self):
        from contextlib import ExitStack
        from native_fixture import raw_authentication
        process, coordinator = self.start()
        endpoint = json.loads((self.root / "logs" / coordinator / "control.json").read_text(encoding="utf-8"))["authentication"]["endpoint"]
        # Two incomplete requests occupy two full server budgets in a serial
        # listener. The valid launcher must not wait behind either request.
        with ExitStack() as stalled:
            for _ in range(2):
                stalled.enter_context(raw_authentication(endpoint))
            child = self.child(coordinator)
            self.assertIn("run_id", child, child)
        self.finish(child["run_id"])
        self.assertEqual(self.request(coordinator, operation="wait", handle=child["handle"])["returncode"], 0)
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)

    def test_100_simultaneous_launches_preserve_independent_lifecycle(self):
        self.check_burst(["test-model"] * 100)

    def test_100_interleaved_harnesses_preserve_sessions_and_resume(self):
        from test_claude import install_claude
        install_claude(self.root, self.env)
        self.parent([{'sandbox_policy':{'type':'danger-full-access'}}])
        self.check_burst(["test-model", "claude-future-family-100"] * 50)

    def check_burst(self, models):
        import threading
        process, coordinator = self.start()
        barrier = threading.Barrier(101)
        def launch(index):
            barrier.wait(timeout=20)
            return self.command(coordinator, "run", "--model", models[index], "--effort", "low",
                "--task", "mixed-service" if models[index].startswith("claude-") else "subteam-service",
                "--completion-gate", f"Finish independent child {index}", operation="start", response_timeout=120,
                env={"TEAM_CANDIDATE":json.dumps({"filename":"review.md", "format":"markdown", "content":f"child {index}"})})
        with concurrent.futures.ThreadPoolExecutor(100) as pool:
            pending = [pool.submit(launch, index) for index in range(100)]
            barrier.wait(timeout=20)
            children = [future.result() for future in pending]
        failures = [child for child in children if "run_id" not in child]
        self.assertEqual(failures, [], failures)
        self.assertEqual(len({child["run_id"] for child in children}), 100)
        runtimes = {child["run_id"]:json.loads((self.root / "logs" / child["run_id"] / "runtime.json").read_text(encoding="utf-8")) for child in children}
        self.assertEqual(len({(runtime["backend_pid"], runtime["backend_birth"]) for runtime in runtimes.values()}), 100)
        threads = set()
        identities = set()
        for index, child in enumerate(children):
            run = child["run_id"]
            state = self.manifest(run)
            self.assertEqual(state["parent_run_id"], coordinator)
            self.assertEqual(state["completion_gate"], f"Finish independent child {index}")
            self.assertFalse(state["allow_subteam"])
            self.assertEqual(state["model"], models[index])
            self.assertEqual(state["transport"], "claude-stream-json" if models[index].startswith("claude-") else "app-server")
            self.assertEqual(state["status"], "running", state)
            threads.add(state["thread_id"])
            runtime = runtimes[run]
            identities.add((runtime["backend_pid"], runtime["backend_birth"]))
            identity = self.request(run, operation="identity")
            self.assertEqual(identity["ppid" if os.name == "nt" else "pid"], runtime["backend_pid"], identity)
            try:
                backend_exited = process_exit_waiter(runtime["backend_pid"])
            except OSError as error:
                self.fail(f"child {index} waiter: {error}; runtime={runtime}; live fixture={identity}; state={self.manifest(run)}")
            self.finish(run)
            self.assertEqual(self.request(coordinator, operation="wait", handle=child["handle"])["returncode"], 0)
            backend_exited()
            self.assertEqual(self.manifest(run)["status"], "completed")
            handoff = self.command(coordinator, "read", run)
            self.assertEqual(handoff["returncode"], 0, handoff["stderr"])
            self.assertEqual(handoff["stdout"], f"child {index}")
            self.assertFalse((self.root / "logs" / run / "control.json").exists())
            wait_owner(self.root / "logs" / run / "run.lock")
        self.assertEqual(len(identities), 100)
        self.assertEqual(len(threads), 100)
        if any(model.startswith("claude-") for model in models):
            for index in (0, 1):
                run = children[index]["run_id"]
                before = self.manifest(run)
                resumed = self.command(coordinator, "resume", run, "--task", "recall", "--completion-gate", before["completion_gate"], response_timeout=120)
                self.assertEqual(resumed["returncode"], 0, resumed)
                after = self.manifest(run)
                self.assertEqual(after["thread_id"], before["thread_id"])
                self.assertEqual(after["transport"], before["transport"])
                self.assertEqual(after["model"], before["model"])
                self.assertEqual(after["revision"], 2)
                self.assertGreater(after["usage"]["input_tokens"], before["usage"]["input_tokens"])
                answer = self.command(coordinator, "read", run)
                expected = json.dumps(["mixed-service" if index == 1 else "subteam-service", "recall"])
                self.assertEqual(answer["stdout"], expected)
        tree = json.loads((self.root / "logs" / coordinator / "tree.json").read_text(encoding="utf-8"))
        self.assertEqual(len(tree["members"]), 101)
        self.assertTrue(all(not member["active"] and member["credential_claimed"]
                            for run, member in tree["members"].items() if run != coordinator))
        self.finish(coordinator)
        self.assertEqual(self.wait(process)[0], 0)


class CredentialAuditTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.fixture = SubteamTests()
        self.fixture.root = Path(temporary.name)
        self.store = self.fixture.root / "logs"
        self.store.mkdir()

    def test_vanished_report_temporary_is_not_retained(self):
        (self.store / ".cleanup-report.123.tmp").write_bytes(b"fixture")
        with patch.object(Path, "read_bytes", side_effect=FileNotFoundError("atomic rename")):
            self.fixture.no_credential_artifacts("synthetic-key")

    def test_other_disappearing_files_are_not_ignored(self):
        for name in (".cleanup-report.json", "manifest.json", ".cleanup-report.bad.tmp",
                     "run/.cleanup-report.123.tmp"):
            with self.subTest(name=name):
                path = self.store / name
                path.parent.mkdir(exist_ok=True)
                path.write_bytes(b"fixture")
                try:
                    with patch.object(Path, "read_bytes", side_effect=FileNotFoundError("missing")):
                        with self.assertRaises(FileNotFoundError):
                            self.fixture.no_credential_artifacts("synthetic-key")
                finally:
                    path.unlink()

    def test_present_report_temporary_is_checked_for_credentials(self):
        (self.store / ".cleanup-report.123.tmp").write_bytes(b"synthetic-key")
        with self.assertRaisesRegex(AssertionError, "credential in retained file"):
            self.fixture.no_credential_artifacts("synthetic-key")


class FixtureCompletionTests(unittest.TestCase):
    def test_completion_requires_reply_then_ack(self):
        for operation, arguments in (("finish", ()), ("capacity_failure", ("capacity",))):
            with self.subTest(operation=operation):
                connection, stream, complete = Mock(), Mock(), Mock()
                def acknowledge(limit):
                    stream.flush.assert_called_once_with()
                    self.assertEqual(json.loads(stream.write.call_args.args[0]), {"ok": True})
                    complete.assert_not_called()
                    return b"ack\n"
                stream.readline.side_effect = acknowledge
                subteam_fixture.complete_after_ack(connection, stream, operation, complete)
                connection.settimeout.assert_called_once_with(5)
                stream.readline.assert_called_once_with(5)
                complete.assert_called_once_with(*arguments)

    def test_bad_or_disconnected_ack_does_not_complete(self):
        for operation in ("finish", "capacity_failure"):
            for acknowledgement in (b"", b"no\n", b"ackx\n"):
                with self.subTest(operation=operation, acknowledgement=acknowledgement):
                    complete = Mock()
                    stream = Mock()
                    stream.readline.return_value = acknowledgement
                    with self.assertRaisesRegex(ValueError, "completion acknowledgement"):
                        subteam_fixture.complete_after_ack(Mock(), stream, operation, complete)
                    complete.assert_not_called()

    def test_ack_timeout_remains_visible_and_does_not_complete(self):
        complete, stream = Mock(), Mock()
        stream.readline.side_effect = TimeoutError("ack deadline")
        with self.assertRaisesRegex(TimeoutError, "ack deadline"):
            subteam_fixture.complete_after_ack(Mock(), stream, "finish", complete)
        complete.assert_not_called()

    def test_request_acknowledges_only_successful_terminal_reply(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.sockets = Path(temporary)
            (self.sockets / "fixture.sock").write_text('["127.0.0.1", 1]', encoding="utf-8")
            for operation, result in (("finish", {"ok": True}), ("capacity_failure", {"ok": True}),
                                      ("identity", {"pid": 1}), ("finish", {"fixture_error": "failed"})):
                with self.subTest(operation=operation, result=result):
                    client, stream = MagicMock(), MagicMock()
                    client.__enter__.return_value = client
                    client.makefile.return_value.__enter__.return_value = stream
                    def reply():
                        self.assertEqual(stream.write.call_count, 1, "ACK sent before reply was read")
                        return json.dumps(result).encode("utf-8") + b"\n"
                    stream.readline.side_effect = reply
                    with patch.object(socket, "socket", return_value=client):
                        if "fixture_error" in result:
                            with self.assertRaisesRegex(AssertionError, "fixture_error"):
                                SubteamTests.request(self, "fixture", operation=operation)
                        else:
                            self.assertEqual(SubteamTests.request(self, "fixture", operation=operation), result)
                    terminal = operation in ("finish", "capacity_failure") and "fixture_error" not in result
                    self.assertEqual(stream.write.call_count, 2 if terminal else 1)
                    if terminal:
                        self.assertEqual(stream.write.call_args.args, (b"ack\n",))


if __name__ == "__main__":
    unittest.main()
