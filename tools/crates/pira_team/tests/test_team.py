"""CLI contract checks using a fake Codex process; no model calls or credentials."""
from __future__ import annotations

from native_fixture import run_directories, wait_owner
from resume_peer_fixture import ResumePeer
from test_resume_handshake import assert_bad_resume_reply, assert_no_implicit_replay
from team_fixture import TeamFixture, write_settled_manifest

import concurrent.futures
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class TeamTests(unittest.TestCase):
    def setUp(self) -> None:
        fixture = TeamFixture(self.addCleanup)
        self.temp, self.root, self.bin, self.env = fixture.temp, fixture.root, fixture.bin, fixture.env
        self.launch, self.access, self.parent = fixture.launch, fixture.access, fixture.parent
        self.permission_context = fixture.permission_context
        self.fail_startup, self.assert_worker_ready = fixture.fail_startup, fixture.assert_worker_ready
        self.wait_stderr_notice = fixture.wait_stderr_notice
        self.candidate, self.start_control_fixture = fixture.candidate, fixture.start_control_fixture

    def metadata(self, receipt: dict) -> dict:
        self.assertEqual(set(receipt), {"run_id", "status", "run_root", "handoff_path"})
        result = self.access("read", receipt["run_id"], "manifest.json")
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_explicit_task_literals_equals_and_resume_defaults(self) -> None:
        task = "--model is literal; $value 'quoted'\nλ and spaces"
        first = self.launch(task)
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        self.assertEqual(self.access("read", receipt["run_id"]).stdout, "ANSWER " + task)
        resumed = self.access("resume", receipt["run_id"], "--task=recall")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(json.loads(self.access("read", receipt["run_id"]).stdout), [task, "recall"])
        continued = self.access("resume", receipt["run_id"])
        self.assertEqual(continued.returncode, 0, continued.stderr)
        self.assertEqual(self.access("read", receipt["run_id"]).stdout, "ANSWER Continue the existing assignment.")
        file = self.root / "followup task.txt"; file.write_text("recall")
        self.assertEqual(self.access("resume", receipt["run_id"], "--task-file", str(file)).returncode, 0)
        equal = subprocess.run([str(self.bin), "run", "--completion-gate", "Report findings and actual checks", "--model", "test-model", "--effort", "high",
            "--store", str(self.root / "logs"), "--cwd", str(self.root), "--task=--literal=value"], env=self.env,
            capture_output=True, text=True, timeout=5)
        self.assertEqual(equal.returncode, 0, equal.stderr)
        self.assertEqual(Path(json.loads(equal.stdout)["handoff_path"]).read_text(), "ANSWER --literal=value")

    def test_conflicting_task_sources_fail_without_mutating_runs(self) -> None:
        receipt = json.loads(self.launch("initial").stdout)
        manifest = Path(receipt["run_root"]) / "manifest.json"
        original = manifest.read_bytes()
        bad = [
            (["--task", "one", "--task", "two"], "only once"),
            (["--task=one", "--task=two"], "only once"),
            (["--task", "one", "--task-file", "not-read"], "mutually exclusive"),
            (["--task-file", "not-read", "--task-file", "also-not-read"], "only once"),
            (["--task", "one", "positional"], "only once"),
            (["--task-file", "not-read", "positional"], "mutually exclusive"),
            (["--task", ""], "task must be nonempty"),
            (["--task="], "task must be nonempty"),
            (["--task"], "missing value for --task"),
        ]
        for operation in ("run", "resume", "steer"):
            base = ["--model", "test-model", "--effort", "high"] if operation == "run" else [receipt["run_id"]]
            for flags, error in bad:
                with self.subTest(operation=operation, flags=flags):
                    # Other required inputs stay valid so missing gates cannot mask task errors.
                    result = subprocess.run([str(self.bin), operation, *base,
                        "--completion-gate", "Report actual checks", "--store", str(self.root / "logs"), *flags],
                        env=self.env, capture_output=True, text=True, timeout=5)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(error, result.stderr)
                    self.assertEqual(result.stdout, "")
                    self.assertEqual(manifest.read_bytes(), original)
                    self.assertEqual(len(list(run_directories(self.root / "logs"))), 1)
        self.assertNotEqual(self.access("interrupt", receipt["run_id"], "--task", "invalid").returncode, 0)

    @unittest.skipUnless(os.name == "posix", "POSIX fixture readiness")
    def test_startup_diagnostics_expose_scope_rejection(self) -> None:
        outside = self.root.parent
        for synchronization in ("ready", "notice"):
            with self.subTest(synchronization=synchronization):
                read_fd, write_fd = os.pipe()
                proc = subprocess.Popen([str(self.bin), "run", "--completion-gate", "Fixture diagnostics",
                    "--model", "test-model", "--effort", "high", "--cwd", str(outside),
                    "--store", str(self.root / "logs"), "--task", "must not launch"],
                    env=self.env, pass_fds=(write_fd,), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                os.close(write_fd)
                try:
                    with self.assertRaisesRegex(AssertionError, "caller permissions do not allow required Team write path"):
                        if synchronization == "ready":
                            self.assert_worker_ready(proc, read_fd)
                        else:
                            self.wait_stderr_notice(proc, "pira_team run_id:")
                    self.assertEqual(proc.returncode, 1)
                    self.assertFalse((self.root / "logs").exists())
                finally:
                    os.close(read_fd)
                    if proc.poll() is None:
                        proc.terminate(); proc.communicate(timeout=8)

    def test_full_access_network_and_request_configuration(self) -> None:
        self.parent([{"sandbox_policy":{"type":"danger-full-access"},
                      "permission_profile":{"type":"disabled"}}])
        result = self.launch("full access")
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        run = Path(receipt["run_root"])
        manifest = self.metadata(receipt)
        self.assertEqual(manifest["execution_permissions"]["sandbox_policy"], {"type":"dangerFullAccess"})
        self.assertEqual(manifest["execution_permissions"]["source"], "verified-caller-turn-context")
        requests = [json.loads(line) for line in (run / "requests.jsonl").read_text().splitlines()]
        thread = next(r["params"] for r in requests if r["method"] == "thread/start")
        turn = next(r["params"] for r in requests if r["method"] == "turn/start")
        self.assertEqual((thread["sandbox"], thread["config"], turn["sandboxPolicy"]),
                         ("danger-full-access", {}, {"type":"dangerFullAccess"}))
        self.assertIn('Safety:', (run / "policy.md").read_text().split('## Safety')[1].split('## Handoff')[0])
        self.assertNotIn('Safety:', (run / "phase.md").read_text().split('Latest assignment contract')[0])

    def test_resume_replaces_full_access_with_current_restricted_policy(self) -> None:
        self.parent([{"sandbox_policy":{"type":"danger-full-access"}}])
        first = self.launch("first")
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        self.parent([{}])
        resumed = self.access("resume", receipt["run_id"])
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        manifest = self.metadata(json.loads(resumed.stdout))
        self.assertEqual(manifest["sandbox"], "workspace-write")
        latest = Path(receipt["run_root"]) / "revisions/000002"
        requests = [json.loads(line) for line in (latest / "requests.jsonl").read_text().splitlines()]
        thread = next(r["params"] for r in requests if r["method"] == "thread/resume")
        turn = next(r["params"] for r in requests if r["method"] == "turn/start")
        expected = {"type":"workspaceWrite", "writableRoots":[str(self.root)],
                    "networkAccess":False, "excludeTmpdirEnvVar":True, "excludeSlashTmp":True}
        self.assertEqual(thread["sandbox"], "workspace-write")
        self.assertEqual(thread["config"]["sandbox_workspace_write"]["network_access"], False)
        self.assertEqual(turn["sandboxPolicy"], expected)
        self.assertEqual(manifest["execution_permissions"]["sandbox_policy"], expected)
        previous = json.loads((Path(receipt["run_root"]) / "revisions/000001/manifest.json").read_text())
        self.assertEqual(previous["sandbox"], "danger-full-access")

    def test_workspace_network_flags_and_roots_are_inherited_exactly(self) -> None:
        extra = self.root / "extra"; extra.mkdir()
        context = self.permission_context()
        context["sandbox_policy"].update(writable_roots=[str(extra)], network_access=True,
                                         exclude_tmpdir_env_var=False, exclude_slash_tmp=False)
        self.parent([context])
        result = self.launch("network enabled")
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = self.metadata(json.loads(result.stdout))
        expected = {"type":"workspaceWrite", "writableRoots":[str(self.root),str(extra)],
                    "networkAccess":True, "excludeTmpdirEnvVar":False, "excludeSlashTmp":False}
        self.assertEqual(manifest["execution_permissions"]["sandbox_policy"], expected)

    def test_missing_unknown_unrepresentable_and_approval_context_fail_closed(self) -> None:
        cases = [
            ({"sandbox_policy":None}, "sandbox_policy"),
            ({"sandbox_policy":{"type":"future"}}, "unsupported"),
            ({"sandbox_policy":{"type":"external-sandbox", "network_access":"enabled"}}, "unsupported"),
            ({"sandbox_policy":{"type":"read-only"}}, "read-only"),
            ({"approval_policy":None}, "approval"),
            ({"approval_policy":"on-request"}, "interactive"),
            ({"approval_policy":{"granular":{}}}, "interactive"),
            ({"permission_profile":{"type":"managed", "file_system":{"type":"restricted", "entries":[]}, "network":"restricted"}}, "permission_profile"),
            ({"file_system_sandbox_policy":{"type":"restricted"}}, "file_system_sandbox_policy"),
        ]
        malformed = self.permission_context()["sandbox_policy"]
        for key, value in [("network_access", "false"), ("exclude_slash_tmp", None), ("writable_roots", "all")]:
            cases.append(({"sandbox_policy":{**malformed,key:value}}, "malformed"))
        for context, error in cases:
            with self.subTest(context=context):
                self.parent([context])
                result = self.launch("must not start")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(error, result.stderr)
                self.assertFalse((self.root / "logs").exists())
        self.env.pop("CODEX_THREAD_ID")
        self.assertNotEqual(self.launch("explicit settings still require caller").returncode, 0)
        self.assertFalse((self.root / "logs").exists())

    def test_missing_latest_permissions_do_not_backfill_or_mutate_resume(self) -> None:
        receipt = json.loads(self.launch("first").stdout)
        manifest = Path(receipt["run_root"]) / "manifest.json"
        original = manifest.read_bytes()
        self.parent([{}, {"sandbox_policy":None}])
        result = self.access("resume", receipt["run_id"])
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(manifest.read_bytes(), original)
        self.assertFalse((Path(receipt["run_root"]) / "revisions/000002").exists())

    def test_managed_and_build_write_roots_do_not_expand_caller_scope(self) -> None:
        permitted = self.root / "permitted"; permitted.mkdir()
        self.parent([{"cwd":str(permitted)}])
        result = self.launch("out of caller scope")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no extra write root", result.stderr)
        self.assertFalse((self.root / "logs").exists())
        self.parent([{}])
        outside = tempfile.TemporaryDirectory(prefix="team-outside-")
        self.addCleanup(outside.cleanup)
        self.env["PIRA_TEAM_BUILD_ROOTS"] = json.dumps([str(Path(outside.name).resolve())])
        result = self.launch("outside build root")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no extra write root", result.stderr)
        self.assertFalse(list((self.root / "logs").glob("*/requests.jsonl")))

    def test_version_twelve_safety_migration_is_injected_once(self) -> None:
        receipt = json.loads(self.launch("first").stdout)
        run = Path(receipt["run_root"])
        manifest = run / "manifest.json"
        state = json.loads(manifest.read_text()); state["worker_policy_version"] = 12
        write_settled_manifest(manifest, state)
        prefix = (run / "policy.md").read_bytes()
        for revision in (2,3):
            result = self.access("resume", receipt["run_id"])
            self.assertEqual(result.returncode, 0, result.stderr)
            phase = (run / f"revisions/{revision:06}/phase.md").read_text()
            self.assertEqual('exact prefix `Safety:`' in phase, revision == 2)
            self.assertEqual((run / "policy.md").read_bytes(), prefix)

    def launch_inherited(self, *extra: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([str(self.bin), "run", "--completion-gate", "Report findings and actual checks", "--store", str(self.root / "logs"),
            "--cwd", str(self.root), *extra, "review"], env=self.env, capture_output=True, text=True, timeout=10)

    def test_inherits_latest_parent_settings_and_not_transcript(self) -> None:
        self.parent([{"model":"gpt-6-luna", "effort":"low"}, {"model":"gpt-6-sol", "effort":"high"}])
        self.env.update(TEAM_EXPECT_MODEL="gpt-6-sol", TEAM_EXPECT_EFFORT="high")
        result = self.launch_inherited()
        self.assertEqual(result.returncode, 0, result.stderr)
        run = Path(json.loads(result.stdout)["handoff_path"]).parent.parent
        manifest = json.loads((run / "manifest.json").read_text())
        self.assertEqual((manifest["model"],manifest["effort"]), ("gpt-6-sol","high"))
        self.assertEqual(manifest["profile_sources"], {"model":"parent","effort":"parent"})
        for name in ["policy.md", "task.txt", "manifest.json", "events.jsonl"]:
            self.assertNotIn("PARENT_TRANSCRIPT_MUST_NOT_BE_FORWARDED", (run / name).read_text())

    def test_astra_mapping_and_partial_overrides_reach_backend(self) -> None:
        self.parent([{"model":"gpt-6-astra", "effort":"ultra"}])
        for flags, model, effort, sources in [
            ([], "gpt-6.2-sol", "high", {"model":"mapping", "effort":"mapping"}),
            (["--model","custom"], "custom", "high", {"model":"explicit", "effort":"mapping"}),
            (["--effort","low"], "gpt-6.2-sol", "low", {"model":"mapping", "effort":"explicit"}),
            (["--model","custom","--effort","low"], "custom", "low", {"model":"explicit", "effort":"explicit"}),
        ]:
            with self.subTest(flags=flags):
                self.env.update(TEAM_EXPECT_MODEL=model, TEAM_EXPECT_EFFORT=effort)
                result = self.launch_inherited(*flags)
                self.assertEqual(result.returncode, 0, result.stderr)
                manifest = self.metadata(json.loads(result.stdout))
                self.assertEqual((manifest["model"], manifest["effort"]), (model, effort))
                self.assertEqual(manifest["profile_sources"], sources)

    def test_unknown_caller_fallback_and_partial_overrides_reach_backend(self) -> None:
        self.parent([{"model":"claude", "effort":"ultra"}])
        for flags, model, effort, sources in [
            ([], "gpt-6.1-sol", "high", {"model":"fallback", "effort":"fallback"}),
            (["--model","custom"], "custom", "high", {"model":"explicit", "effort":"fallback"}),
            (["--effort","low"], "gpt-6.1-sol", "low", {"model":"fallback", "effort":"explicit"}),
            (["--model","custom","--effort","low"], "custom", "low", {"model":"explicit", "effort":"explicit"}),
        ]:
            with self.subTest(flags=flags):
                self.env.update(TEAM_EXPECT_MODEL=model, TEAM_EXPECT_EFFORT=effort)
                result = self.launch_inherited(*flags)
                self.assertEqual(result.returncode, 0, result.stderr)
                manifest = self.metadata(json.loads(result.stdout))
                self.assertEqual((manifest["model"], manifest["effort"]), (model, effort))
                self.assertEqual(manifest["profile_sources"], sources)

    def test_resume_retains_profile_despite_caller_defaults_and_partial_overrides(self) -> None:
        for initial_model, initial_effort, caller_model in [
            ("stored-model", "medium", "gpt-6-astra"),
            ("gpt-6-astra", "ultra", "claude"),
            ("stored-model", "medium", None),
        ]:
            with self.subTest(initial_model=initial_model):
                first = self.launch("retain", "--model", initial_model, "--effort", initial_effort)
                self.assertEqual(first.returncode, 0, first.stderr)
                receipt = json.loads(first.stdout)
                self.parent([{"model":caller_model, "effort":"low"}])
                for flags, model, effort, sources in [
                    ([], initial_model, initial_effort, {"model":"run", "effort":"run"}),
                    (["--effort","high"], initial_model, "high", {"model":"run", "effort":"explicit"}),
                    (["--model","replacement"], "replacement", "high", {"model":"explicit", "effort":"run"}),
                ]:
                    with self.subTest(flags=flags):
                        self.env.update(TEAM_EXPECT_MODEL=model, TEAM_EXPECT_EFFORT=effort)
                        result = self.access("resume", receipt["run_id"], *flags)
                        self.assertEqual(result.returncode, 0, result.stderr)
                        manifest = self.metadata(json.loads(result.stdout))
                        self.assertEqual((manifest["model"], manifest["effort"]), (model, effort))
                        self.assertEqual(manifest["profile_sources"], sources)
                self.env.pop("TEAM_EXPECT_MODEL")
                self.env.pop("TEAM_EXPECT_EFFORT")

    def test_each_override_is_independent(self) -> None:
        self.parent([{"model":"gpt-6-luna", "effort":"medium"}])
        for flags,model,effort,sources in [
            (["--model","other-model"],"other-model","medium",{"model":"explicit","effort":"parent"}),
            (["--effort","low"],"gpt-6-luna","low",{"model":"parent","effort":"explicit"}),
            (["--model","other-model","--effort","high"],"other-model","high",{"model":"explicit","effort":"explicit"})]:
            self.env.update(TEAM_EXPECT_MODEL=model, TEAM_EXPECT_EFFORT=effort)
            result = self.launch_inherited(*flags)
            self.assertEqual(result.returncode, 0, result.stderr)
            manifest = json.loads((Path(json.loads(result.stdout)["handoff_path"]).parent.parent / "manifest.json").read_text())
            self.assertEqual(manifest["profile_sources"],sources)

    def test_missing_model_falls_back_but_recognized_missing_effort_requires_override(self) -> None:
        self.env.update(TEAM_EXPECT_MODEL="gpt-6.1-sol", TEAM_EXPECT_EFFORT="high")
        result = self.launch_inherited()
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = self.metadata(json.loads(result.stdout))
        self.assertEqual(manifest["profile_sources"], {"model":"fallback", "effort":"fallback"})
        self.env.pop("TEAM_EXPECT_MODEL")
        self.env.pop("TEAM_EXPECT_EFFORT")
        self.parent([{"model":"gpt-6-luna", "effort":"high"}, {"model":"gpt-6-sol", "effort":None}])
        result = self.launch_inherited()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--effort", result.stderr)
        self.assertEqual(len(list(run_directories(self.root / "logs"))), 1)
        result = self.launch_inherited("--effort","low")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_fallback_cannot_bypass_missing_permissions_or_caller_discovery(self) -> None:
        for context in [
            {"model":"claude", "sandbox_policy":None},
            {"model":None, "approval_policy":None},
        ]:
            with self.subTest(context=context):
                self.parent([context])
                result = self.launch_inherited()
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((self.root / "logs").exists())
        self.env.pop("CODEX_THREAD_ID")
        result = self.launch_inherited()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("CODEX_THREAD_ID", result.stderr)
        self.assertFalse((self.root / "logs").exists())

    def test_parent_identity_partial_record_and_ambiguous_files_fail_closed(self) -> None:
        path = self.parent([{"model":"parent", "effort":"high"}], identity="different-session")
        self.assertNotEqual(self.launch_inherited().returncode, 0)
        path = self.parent([{"model":"parent", "effort":"high"}])
        with path.open("a") as stream: stream.write('{"type":"turn_context"')
        self.assertNotEqual(self.launch_inherited().returncode, 0)
        self.assertFalse((self.root / "logs").exists())
        path = self.parent([{"model":"parent", "effort":"high"}])
        other = path.with_name("rollout-duplicate-parent-session.jsonl")
        other.write_text(path.read_text())
        self.assertNotEqual(self.launch_inherited().returncode, 0)
        # Explicit model/effort never bypass execution permission verification.
        self.assertNotEqual(self.launch_inherited("--model","explicit","--effort","low").returncode, 0)

    @unittest.skipUnless(os.name == "posix", "symlink support")
    def test_parent_lookup_does_not_follow_symlinks(self) -> None:
        path = self.parent([{"model":"parent", "effort":"high"}])
        target = self.root / "outside-log.jsonl"
        path.rename(target)
        path.symlink_to(target)
        self.assertNotEqual(self.launch_inherited().returncode, 0)
        self.assertFalse((self.root / "logs").exists())

    def test_run_id_reads_exact_artifact_and_resolves_paths_with_verified_parent(self) -> None:
        self.env["TEAM_CANDIDATE"] = self.candidate('line\r\nλ\n', "notes.txt", "text")
        launched = self.launch("review")
        self.assertEqual(launched.returncode, 0, launched.stderr)
        receipt = json.loads(launched.stdout)
        run = receipt["run_id"]
        self.assertEqual(Path(receipt["run_root"]).name, run)
        self.assertEqual(str(Path(receipt["handoff_path"]).relative_to(receipt["run_root"])), "artifacts/handoff")
        read = subprocess.run([str(self.bin), "read", run, "--store", str(self.root / "logs")],
            env=self.env, capture_output=True, timeout=5)
        self.assertEqual(read.returncode, 0, read.stderr)
        self.assertEqual(read.stdout, Path(receipt["handoff_path"]).read_bytes())
        self.assertEqual(self.access("path", run).stdout.strip(), receipt["handoff_path"])
        self.assertEqual(self.access("path", run, ".").stdout.strip(), str(Path(receipt["run_root"])))
        self.assertEqual(json.loads(self.access("read", run, "manifest.json").stdout)["run_id"], run)
        self.assertIn("turn/completed", self.access("read", run, "events.jsonl").stdout)
        # Immutable creator evidence allows older layouts without artifact/run_id fields.
        path = Path(receipt["run_root"]) / "manifest.json"
        manifest = json.loads(path.read_text()); manifest.pop("artifact"); manifest.pop("run_id")
        path.write_text(json.dumps(manifest))
        self.assertEqual(self.access("path", run).stdout.strip(), receipt["handoff_path"])
        # New relative artifact metadata survives moving a complete run to another root.
        manifest["artifact"] = str(Path(receipt["handoff_path"]).relative_to(receipt["run_root"]))
        path.write_text(json.dumps(manifest))
        moved = self.root / "moved store"; moved.mkdir()
        Path(receipt["run_root"]).rename(moved / run)
        result = subprocess.run([str(self.bin), "path", run, "--store", str(moved)], env=self.env,
            capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), str(moved / run / str(Path(receipt["handoff_path"]).relative_to(receipt["run_root"]))))

    def test_failed_run_diagnostics_and_repair_candidates_are_accessible(self) -> None:
        self.env["TEAM_CANDIDATE"] = self.candidate("[")
        result = self.launch("review")
        self.assertNotEqual(result.returncode, 0)
        run = next(run_directories(self.root / "logs")).name
        self.assertIn(run, result.stderr)
        default = self.access("read", run)
        self.assertNotEqual(default.returncode, 0)
        self.assertEqual(default.stdout, "")
        self.assertEqual(json.loads(self.access("read", run, "manifest.json").stdout)["status"], "failed")
        self.assertIn("JSON", json.loads(self.access("read", run, "repair/validation.json").stdout)["error"])
        self.assertEqual(self.access("read", run, "repair/rejected-handoff.txt").stdout, "[")

    def test_environment_store_and_explicit_store_precedence(self) -> None:
        store = self.root / "environment store"
        self.env["PIRA_TEAM_DIR"] = str(store)
        result = subprocess.run([str(self.bin), "run", "--completion-gate", "Report findings and actual checks", "--model", "test-model", "--effort", "high", "--cwd", str(self.root), "review"],
            env=self.env, capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        self.assertEqual(Path(receipt["run_root"]).parent, store)
        read = subprocess.run([str(self.bin), "read", receipt["run_id"]], env=self.env,
            capture_output=True, text=True, timeout=5)
        self.assertEqual(read.stdout, "ANSWER review")
        explicit = json.loads(self.launch("explicit").stdout)
        self.assertEqual(Path(explicit["run_root"]).parent, self.root / "logs")
        self.assertEqual(self.access("read", explicit["run_id"]).stdout, "ANSWER explicit")
        missing = self.root / "not-created"
        self.env["PIRA_TEAM_DIR"] = str(missing)
        result = subprocess.run([str(self.bin), "read", "unknown"], env=self.env, capture_output=True, timeout=5)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(missing.exists())

    def test_persistent_default_lookup_and_explicit_store_precedence_without_backend(self):
        import sys
        home = self.root / "layout-home"
        local = self.root / "local-app-data"
        data = self.root / "xdg-data"
        self.env.update(HOME=str(home), LOCALAPPDATA=str(local), XDG_DATA_HOME=str(data))
        if sys.platform == "darwin":
            parent = home / "Library" / "Application Support" / "PIRA"
        elif os.name == "nt":
            parent = local / "PIRA"
        else:
            parent = data / "pira"
        default = parent / "team"
        explicit = self.root / "explicit-store"
        override = self.root / "environment-store"
        for root in (default, explicit, override):
            (root / "fixture-run").mkdir(parents=True)
            (root / "fixture-run/manifest.json").write_text(json.dumps({"run_id":"fixture-run",
                "creator_main_session_id":"parent-session"}))
        def lookup(*extra):
            return subprocess.run([str(self.bin), "path", "fixture-run", ".", *extra],
                                  env=self.env, capture_output=True, text=True, timeout=5)
        result = lookup()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(result.stdout.strip()), (default / "fixture-run").resolve())
        self.env["PIRA_TEAM_DIR"] = str(override)
        result = lookup()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(result.stdout.strip()), (override / "fixture-run").resolve())
        # CLI override works even when no platform-default parent can be resolved.
        for key in ("HOME", "LOCALAPPDATA", "XDG_DATA_HOME"):
            self.env.pop(key, None)
        result = lookup("--store", str(explicit))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(result.stdout.strip()), (explicit / "fixture-run").resolve())
        self.env.pop("PIRA_TEAM_DIR")
        self.assertEqual(lookup("--store", str(explicit)).returncode, 0)
        failed = lookup()
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("cannot resolve persistent PIRA store", failed.stderr)

    def test_missing_run_is_generic_without_migration_or_disclosure(self):
        store = self.root / "empty-persistent-store"
        self.env["PIRA_TEAM_DIR"] = str(store)
        for create in (False, True):
            if create:
                store.mkdir()
            result = subprocess.run([str(self.bin), "path", "old-run"], env=self.env,
                                    capture_output=True, text=True, timeout=5)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stderr, "pira_team: run unavailable to this main session\n")
            self.assertEqual(result.stdout, "")
            self.assertEqual(store.exists(), create)
            if create:
                self.assertEqual(list(store.iterdir()), [])

    def test_lookup_rejects_escape_credentials_and_tampered_manifest(self) -> None:
        receipt = json.loads(self.launch("review").stdout)
        run = receipt["run_id"]
        outside = self.root / "outside.txt"; outside.write_text("must-not-be-read")
        for command in ["read", "path"]:
            for relative in ["../outside.txt", str(outside), "codex-home/auth.json", "repair/codex-home/auth.json"]:
                result = self.access(command, run, relative)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
            self.assertNotEqual(self.access(command, "../outside").returncode, 0)
        manifest_path = Path(receipt["run_root"]) / "manifest.json"
        manifest = json.loads(manifest_path.read_text()); manifest["artifact"] = "artifacts/../../outside.txt"
        manifest_path.write_text(json.dumps(manifest))
        self.assertNotEqual(self.access("read", run).returncode, 0)

    @unittest.skipUnless(os.name == "posix", "symlink support")
    def test_lookup_does_not_follow_symlinks(self) -> None:
        receipt = json.loads(self.launch("review").stdout)
        target = self.root / "outside.txt"; target.write_text("must-not-be-read")
        link = Path(receipt["run_root"]) / "artifacts/linked.txt"; link.symlink_to(target)
        self.assertNotEqual(self.access("read", receipt["run_id"], "artifacts/linked.txt").returncode, 0)
        run_link = self.root / "logs/linked-run"; run_link.symlink_to(Path(receipt["run_root"]), target_is_directory=True)
        self.assertNotEqual(self.access("read", run_link.name).returncode, 0)

    def test_final_answer_and_full_logs(self) -> None:
        result = self.launch("review", "--output", "answer")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "ANSWER review")
        run = next(run_directories(self.root / "logs"))
        manifest = json.loads((run / "manifest.json").read_text())
        self.assertEqual(manifest["status"], "completed")
        self.assertEqual(manifest["usage"]["input_tokens"], 17)
        self.assertIn("not final", (run / "events.jsonl").read_text())
        self.assertEqual((run / "artifacts/handoff").read_text(), "ANSWER review")
        self.assertIn(str(run), result.stderr)
        self.assertTrue((run / "codex-home").is_dir())
        self.assertFalse((run / "codex-home/auth.json").exists())
        if os.name == "posix": self.assertEqual(run.stat().st_mode & 0o777, 0o700)

    def test_artifact_receipt_hides_answer_and_preserves_report(self) -> None:
        result = self.launch("review '$value'", "--output", "artifact")
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        self.assertEqual(receipt["status"], "completed")
        self.assertNotIn("ANSWER", result.stdout)
        self.assertEqual(Path(receipt["handoff_path"]).read_text(), "ANSWER review '$value'")
        manifest = self.metadata(receipt)
        self.assertEqual(manifest["output"], "artifact")
        path = self.access("path", receipt["run_id"], "manifest.json")
        self.assertEqual(path.returncode, 0, path.stderr)
        self.assertEqual(json.loads(Path(path.stdout.strip()).read_text()), manifest)
        self.assertEqual(manifest["logs"], receipt["run_root"])
        self.assertEqual(manifest["format"], "markdown")
        self.assertIn("not factual accuracy", manifest["validation"])
        self.assertNotIn("warning:", result.stderr)
        self.assertIn("pira_team run_id: " + receipt["run_id"], result.stderr)

    def test_answer_bytes_and_missing_usage_warning(self) -> None:
        content = "λ\r\nexact bytes, no final newline"
        self.env["TEAM_CANDIDATE"] = self.candidate(content, format="text")
        self.env["TEAM_NO_USAGE"] = "1"
        result = subprocess.run(
            [str(self.bin), "run", "--task", "review", "--completion-gate", "Report checks",
             "--model", "test-model", "--effort", "high", "--cwd", str(self.root),
             "--store", str(self.root / "logs"), "--output", "answer"],
            env=self.env, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, content.encode())
        self.assertIn(b"usage accounting incomplete", result.stderr)
        run = next(run_directories(self.root / "logs"))
        manifest = json.loads(self.access("read", run.name, "manifest.json").stdout)
        self.assertFalse(manifest["usage_complete"])

    def launch_with_closed_output(
        self, output: str, closed_streams: tuple[str, ...], *extra: str,
    ) -> tuple[subprocess.CompletedProcess[bytes], Path]:
        store = self.root / "logs"
        before = set(run_directories(store)) if store.exists() else set()
        read_fd, write_fd = os.pipe()
        # A valid write handle with no readers produces a broken pipe on POSIX
        # and Windows. Merely closing fd 1/2 can instead make Rust discard output.
        os.close(read_fd)
        try:
            result = subprocess.run(
                [str(self.bin), "run", "--task", "review", "--completion-gate", "Report checks",
                 "--model", "test-model", "--effort", "high", "--cwd", str(self.root),
                 "--store", str(store), "--output", output, *extra],
                env=self.env, stdin=subprocess.DEVNULL,
                stdout=write_fd if "stdout" in closed_streams else subprocess.PIPE,
                stderr=write_fd if "stderr" in closed_streams else subprocess.PIPE,
                timeout=10,
            )
        finally:
            os.close(write_fd)
        created = (set(run_directories(store)) if store.exists() else set()) - before
        self.assertEqual(len(created), 1, f"runs={created}; result={result}")
        return result, created.pop()

    def assert_published_output(self, run: Path, content: bytes) -> dict:
        manifest = json.loads((run / "manifest.json").read_text())
        self.assertEqual(manifest["status"], "completed")
        self.assertIsNone(manifest["active_turn"])
        self.assertNotIn("error", manifest)
        self.assertEqual(manifest["revisions"][-1]["status"], "completed")
        self.assertEqual(Path(manifest["result"]).read_bytes(), content)
        self.assertEqual((run / manifest["artifact"]).read_bytes(), content)
        snapshot = run / "revisions" / f'{manifest["revision"]:06}' / "manifest.json"
        self.assertEqual(json.loads(snapshot.read_text()), manifest)
        tree = json.loads((run / "tree.json").read_text())
        self.assertFalse(tree["members"][run.name]["active"])
        self.assertTrue(all(not member["active"] for member in tree["members"].values()))
        retained = self.access("read", run.name)
        self.assertEqual(retained.returncode, 0, retained.stderr)
        self.assertEqual(retained.stdout.encode(), content)
        return manifest

    def test_owner_but_not_tree_locked_through_launch_and_resume_delivery(self) -> None:
        import queue
        import threading

        store = self.root / "logs"
        task = self.root / "task.txt"
        args = ["run", "--model", "test-model",
                "--effort", "high", "--cwd", str(self.root)]
        for revision in (1, 2):
            with self.subTest(revision=revision):
                # Larger than the native stdout pipe: its first byte witnesses
                # delivery, and the writer cannot finish until we drain or close.
                task.write_text(str(revision) * (2 * 1024 * 1024))
                expected = b"ANSWER " + task.read_bytes()
                with subprocess.Popen(
                    [str(self.bin), *args, "--task-file", str(task), "--output", "answer",
                     "--completion-gate", "Report checks", "--store", str(store)], env=self.env,
                    stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                ) as proc:
                    first = queue.Queue()
                    threading.Thread(target=lambda: first.put(proc.stdout.read(1)),
                                     daemon=True).start()
                    try:
                        prefix = first.get(timeout=30)
                        if not prefix:
                            self.fail(f"delivery exited before stdout: {proc.stderr.read()!r}")
                        self.assertEqual(prefix, expected[:1])
                        run, = run_directories(store)
                        with self.assertRaises(TimeoutError):
                            wait_owner(run / "run.lock", timeout=0)
                        wait_owner(run / "tree.lock", timeout=0)
                        latest = (run / "manifest.json").read_bytes()
                    except queue.Empty:
                        proc.kill()
                        self.fail("timed out waiting for delivery to begin")
                    finally:
                        proc.stdout.close()
                    self.assertEqual(proc.wait(timeout=15), 1)
                    self.assertIn(b"write final output:", proc.stderr.read())
                wait_owner(run / "run.lock", timeout=0)
                self.assertEqual((run / "manifest.json").read_bytes(), latest)
                manifest = self.assert_published_output(run, expected)
                self.assertEqual(manifest["revision"], revision)
                args = ["resume", run.name]

    def test_final_output_closed_stdout(self) -> None:
        for output in ("artifact", "answer"):
            for closed_streams in (("stdout",), ("stdout", "stderr")):
                with self.subTest(output=output, closed_streams=closed_streams):
                    result, run = self.launch_with_closed_output(output, closed_streams)
                    # Exact exit 1 excludes panic exits, signals and native crash codes.
                    self.assertEqual(result.returncode, 1, result.stderr)
                    if result.stderr is not None:
                        self.assertIn(b"pira_team:", result.stderr)
                        self.assertNotIn(b"panicked", result.stderr)
                    manifest = self.assert_published_output(run, b"ANSWER review")
                    snapshot = run / "revisions/000001/manifest.json"
                    original = snapshot.read_bytes()
                    # A fresh CLI must acquire the owner lock after failed output.
                    resumed = self.access("resume", run.name, "--task", "after output failure", "--output", "artifact")
                    self.assertEqual(resumed.returncode, 0, resumed.stderr)
                    self.assertEqual(json.loads(resumed.stdout)["status"], "completed")
                    current = self.assert_published_output(run, b"ANSWER after output failure")
                    self.assertEqual(current["revision"], 2)
                    self.assertEqual(snapshot.read_bytes(), original)
                    self.assertEqual(Path(manifest["result"]).read_bytes(), b"ANSWER review")

    def test_postpublication_usage_warning_closed_stderr(self) -> None:
        self.env["TEAM_NO_USAGE"] = "1"
        result, run = self.launch_with_closed_output("artifact", ("stderr",))
        self.assertEqual(result.returncode, 0, result.stdout)
        receipt = json.loads(result.stdout)
        self.assertEqual(receipt["status"], "completed")
        self.assertTrue(Path(receipt["run_root"]).samefile(run))
        manifest = self.assert_published_output(run, b"ANSWER review")
        self.assertFalse(manifest["usage_complete"])

    def test_postpublication_repair_warning_closed_stderr(self) -> None:
        content = b'{"fixed":true}'
        self.env["TEAM_CANDIDATE"] = self.candidate('{"fixed":')
        self.env["TEAM_REPAIRED"] = self.candidate(content.decode())
        result, run = self.launch_with_closed_output("answer", ("stderr",), "--format", "json")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(result.stdout, content)
        manifest = self.assert_published_output(run, content)
        self.assertEqual(manifest["repairs"], 1)
        self.assertTrue(manifest["usage_complete"])
        self.assertEqual([attempt["status"] for attempt in manifest["attempts"]], ["invalid", "validated"])

    def test_shared_rules_mirror_main_policy(self):
        root = Path(__file__).resolve().parents[4]
        main = (root / "AGENTS.md").read_text()
        worker = (root / "tools/src/pira_team/docs/main.md").read_text()
        for start, end in (("### Concurrency", "## Safety"),
                           ("### `pira_nav`:", "### `pira_team`:")):
            self.assertIn(main[main.index(start):main.index(end, main.index(start))].rstrip(), worker)
        for prefix in ("- Minimize the content", "- Preserve requested coverage",
                       "- Judge each passage", "- Do not narrate routine"):
            rule = next(line for line in main.splitlines() if line.startswith(prefix))
            self.assertIn(rule, worker)
        for prefix in ("- When writing or revising instructions", "- Check whether each condition",
                       "- Make instructions usable",
                       "- Before changing instructions after a failure"):
            rule = next(line[2:] for line in main.splitlines() if line.startswith(prefix))
            self.assertIn(rule, worker.splitlines())

    def test_injects_exact_technical_and_tool_guidance(self):
        result = self.launch("review", "--inject-review", "--inject-implement")
        self.assertEqual(result.returncode, 0, result.stderr)
        policy = (Path(json.loads(result.stdout)["handoff_path"]).parent.parent / "policy.md").read_text()
        root = Path(__file__).resolve().parents[4]
        global_policy = (root / "AGENTS.md").read_text().split("## PIRA Internal Tools", 1)[1]
        for name in ("pira_ctx", "pira_dec", "pira_nav"):
            section = global_policy.split(f"### `{name}`:", 1)[1].split("\n### ", 1)[0]
            self.assertIn(section.rstrip(), policy)
        source = root / "tools/src/pira_team/docs"
        for name in ("main.md", "review.md"):
            self.assertIn((source / name).read_text().rstrip(), policy)
        self.assertNotIn("# Implementation\n", policy)
        phase = (Path(json.loads(result.stdout)["handoff_path"]).parent.parent / "phase.md").read_text()
        self.assertIn((source / "implementation.md").read_text().rstrip(), phase)
        policy += "\n" + phase
        coding = (root / "modules/CODING_STYLE.md").read_text()
        for heading in ("Change Discipline", "Names, Types, and Dependencies", "Contracts, Failures, and Security", "Operability", "Verification"):
            section = coding.split("## " + heading + "\n", 1)[1].split("\n## ", 1)[0]
            section = "\n".join(line for line in section.splitlines() if not line.startswith("- Once relevant checks pass"))
            self.assertIn(section.rstrip(), policy)
        self.assertNotIn("- Once relevant checks pass", policy)
        self.assertNotIn("### `pira_team`:", policy)
        self.assertNotIn("No recursive delegation", policy)
        self.assertIn("A significant decision", policy)
        self.assertIn("Finish independent authorized work", policy)
        self.assertIn("must not be labeled completed as limitations", policy)
        self.assertIn("no mandatory duplicate main review", policy)
        self.assertIn("supporting files beside the handoff", policy)
        self.assertIn("do not use arbitrary hard truncation", policy)
        self.assertTrue(policy.startswith("# Technical artifact worker"))
        self.assertIn("does not grant project-edit authority", policy)
        self.assertIn("formalizations", policy)

    def test_staged_artifact_routes_without_worker(self):
        run = self.root / "logs" / "staged-fixture"
        run.mkdir(parents=True)
        for prefix in ("implementation", "revisions/000002/implementation"):
            directory = run / prefix
            (directory / "artifacts").mkdir(parents=True)
            (directory / "repair").mkdir()
            handoff = directory / "artifacts/handoff.md"
            handoff.write_text("Final public handoff")
            (directory / "phase.md").write_text("stage instructions")
            (directory / "repair/validation.json").write_text('{"error":"fixture"}')
            (run / "manifest.json").write_text(json.dumps({"status": "completed", "artifact": str(handoff.relative_to(run)),
                "run_id":run.name, "creator_main_session_id":"parent-session"}))
            self.assertEqual(self.access("read", run.name).stdout, "Final public handoff")
            self.assertEqual(self.access("path", run.name).stdout.strip(), str(handoff))
            self.assertEqual(self.access("read", run.name, prefix + "/phase.md").stdout, "stage instructions")
            self.assertEqual(self.access("read", run.name, prefix + "/repair/validation.json").returncode, 0)
            for path in (prefix + "/codex-home/auth.json", prefix + "/../manifest.json", prefix + "/implementation/phase.md"):
                self.assertNotEqual(self.access("read", run.name, path).returncode, 0)

    def test_combined_stages_preserve_thread_prefix_and_usage(self):
        self.env["TEAM_ASSERT_PREFIX"] = "1"
        result = self.launch("Review broadly and fix authorized findings", "--inject-review", "--inject-implement")
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)  # exactly one public receipt
        run = Path(receipt["run_root"])
        manifest = self.metadata(receipt)
        state = json.loads((run / "codex-home/fixture-state.json").read_text())
        self.assertEqual(state["turns"], 2)
        self.assertEqual(manifest["thread_id"], state["thread"])
        self.assertEqual(manifest["stage"], "implementation")
        self.assertEqual([a["stage"] for a in manifest["attempts"]], ["review", "implementation"])
        self.assertEqual(manifest["attempts"][0]["status"], "checkpoint_validated")
        self.assertEqual(len(manifest["revisions"]), 1)
        self.assertEqual(manifest["usage"]["input_tokens"], 34)
        self.assertEqual(manifest["usage"], manifest["revision_usage"])
        self.assertTrue(manifest["usage_complete"])
        self.assertNotEqual(manifest["review_checkpoint"], receipt["handoff_path"])
        self.assertTrue(Path(manifest["review_checkpoint"]).is_file())
        first, second = state["turn_details"]
        self.assertEqual(first["policy"], second["policy"])
        self.assertIn("# Review\n", first["policy"])
        self.assertNotIn("# Implementation\n", first["policy"] + first["phase"])
        self.assertIn("Do not edit project source, tests, configuration", first["phase"])
        self.assertIn("NOT that the final completion gate is met", first["phase"])
        self.assertIn("Defer reading implementation/coding guidance, including CODING_STYLE.md", first["phase"])
        self.assertIn("even if the broader combined assignment asks to load it upfront", first["phase"])
        self.assertIn("# Implementation\n", second["phase"])
        self.assertIn("final diff and impact", state["history"][1])
        checkpoint = Path(manifest["review_checkpoint"]).read_bytes()
        original = Path(receipt["handoff_path"]).read_bytes()
        resumed = self.access("resume", receipt["run_id"], "--inject-review", "--inject-implement")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        latest = self.metadata(json.loads(resumed.stdout))
        self.assertEqual(latest["usage"]["input_tokens"], 51)
        self.assertEqual(latest["revision_usage"]["input_tokens"], 17)
        self.assertEqual(len(latest["attempts"]), 1)
        phase = (Path(json.loads(resumed.stdout)["handoff_path"]).parent.parent / "phase.md").read_text()
        self.assertNotIn("# Implementation\n", phase)
        self.assertNotIn("REVIEW STAGE ONLY", phase)
        self.assertEqual(Path(manifest["review_checkpoint"]).read_bytes(), checkpoint)
        self.assertEqual(Path(receipt["handoff_path"]).read_bytes(), original)

    def test_combined_review_blockers_resume_review_without_implementation(self):
        for status in ("needs_decision", "incomplete"):
            with self.subTest(status=status):
                self.env["TEAM_REVIEW_CANDIDATE"] = json.dumps({"status": status, "format": "markdown", "content": "Blocked: decision or missing prerequisite"})
                first = self.launch("Review and fix", "--inject-review", "--inject-implement")
                self.assertEqual(first.returncode, 0, first.stderr)
                receipt = json.loads(first.stdout)
                manifest = self.metadata(receipt)
                self.assertEqual(receipt["status"], status)
                self.assertEqual(manifest["stage"], "review")
                self.assertFalse(manifest["inject_implement"])
                self.assertEqual(len(manifest["attempts"]), 1)
                self.assertNotIn("checkpoint", receipt["handoff_path"])
                self.env.pop("TEAM_REVIEW_CANDIDATE")
                resumed = self.access("resume", receipt["run_id"], "--task", "Decision resolved; continue authorized work", "--inject-implement")
                self.assertEqual(resumed.returncode, 0, resumed.stderr)
                latest = self.metadata(json.loads(resumed.stdout))
                self.assertEqual([a["stage"] for a in latest["attempts"]], ["review", "implementation"])
                self.assertEqual(latest["usage"]["input_tokens"], 51)
                self.assertEqual(latest["revision_usage"]["input_tokens"], 34)
                review_phase = (Path(latest["logs"]) / "phase.md").read_text()
                self.assertNotIn("# Implementation\n", review_phase)

    def test_combined_review_failure_and_invalid_checkpoint_fail_closed(self):
        for task in ("failed", "crash", "missing"):
            with self.subTest(task=task):
                result = self.launch(task, "--inject-review", "--inject-implement")
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                run = max(run_directories(self.root / "logs"), key=lambda p: p.name)
                state = json.loads((run / "manifest.json").read_text())
                self.assertEqual(state["status"], "failed")
                self.assertEqual(state["stage"], "review")
                self.assertFalse(state["inject_implement"])
                self.assertEqual(len(state["attempts"]), 1)
                self.assertEqual(state["repairs"], 0)
                self.assertFalse((run / "implementation").exists())
                self.assertNotIn("Operation not permitted", result.stderr)
                if task == "failed":
                    self.assertIn("worker failed", result.stderr)
                if task == "missing":
                    self.assertIn("control JSON", result.stderr)

    def test_combined_checkpoint_ignores_final_schema_and_final_gets_one_repair(self):
        schema = self.root / "schema.json"
        schema.write_text(json.dumps({"type": "object", "required": ["ok"], "properties": {"ok": {"const": True}}}))
        self.env["TEAM_REVIEW_CANDIDATE"] = json.dumps({"format": "markdown", "content": "Compact findings, no final JSON schema"})
        self.env["TEAM_CANDIDATE"] = json.dumps({"format": "json", "content": "{}"})
        self.env["TEAM_REPAIRED"] = json.dumps({"format": "json", "content": '{"ok":true}'})
        result = self.launch("Review and fix", "--inject-review", "--inject-implement", "--format", "json", "--schema", str(schema))
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        manifest = self.metadata(receipt)
        self.assertEqual(Path(receipt["handoff_path"]).read_text(), '{"ok":true}')
        self.assertEqual(manifest["repairs"], 1)
        self.assertEqual(manifest["usage"]["input_tokens"], 51)
        self.assertEqual([a["status"] for a in manifest["attempts"]], ["checkpoint_validated", "invalid", "validated"])
        repair = Path(manifest["attempts"][-1]["logs"])
        self.assertNotIn("# Implementation\n", (repair / "phase.md").read_text())
        self.assertIn("Format repair only", (repair / "phase.md").read_text())
        self.assertEqual(Path(manifest["review_checkpoint"]).read_text(), "Compact findings, no final JSON schema")

    @unittest.skipUnless(os.name == "posix", "POSIX lifecycle fixture")
    def test_combined_review_control_preserves_stage_and_steered_gate(self):
        proc, run, _ = self.start_control_fixture(extra=("--inject-review", "--inject-implement"))
        active = json.loads((run / "manifest.json").read_text())
        self.assertEqual(active["stage"], "review")
        self.assertEqual(active["status"], "running")
        self.assertNotIn("result", active)
        steered = self.access("steer", run.name, "--task", "Fix revised authorized scope", "--completion-gate", "Revised final gate")
        self.assertEqual(steered.returncode, 0, steered.stderr)
        stdout, stderr = proc.communicate(timeout=5)
        self.assertEqual(proc.returncode, 0, stderr)
        receipt = json.loads(stdout)
        final = self.metadata(receipt)
        self.assertEqual(final["completion_gate"], "Revised final gate")
        self.assertEqual(final["task"], "Fix revised authorized scope")
        implementation = Path(receipt["handoff_path"]).parent.parent
        self.assertIn("Fix revised authorized scope", (implementation / "task.txt").read_text())
        self.assertIn("Revised final gate", (implementation / "phase.md").read_text())
        self.assertEqual(final["usage"]["input_tokens"], 34)
        self.assertEqual(self.access("read", run.name).stdout, Path(receipt["handoff_path"]).read_text())
        relative = str(implementation.relative_to(run) / "phase.md")
        self.assertEqual(self.access("read", run.name, relative).returncode, 0)
        for forbidden in ("implementation/codex-home/fixture-state.json", "implementation/../manifest.json"):
            self.assertNotEqual(self.access("read", run.name, forbidden).returncode, 0)

    @unittest.skipUnless(os.name == "posix", "POSIX lifecycle fixture")
    def test_combined_review_interrupt_resumes_review_without_duplicate_guidance(self):
        proc, run, _ = self.start_control_fixture(extra=("--inject-review", "--inject-implement"))
        interrupted = self.access("interrupt", run.name)
        self.assertEqual(interrupted.returncode, 0, interrupted.stderr)
        stdout, stderr = proc.communicate(timeout=5)
        self.assertNotEqual(proc.returncode, 0, stderr)
        self.assertEqual(stdout, "")
        state = json.loads((run / "manifest.json").read_text())
        self.assertEqual(state["status"], "interrupted")
        self.assertEqual(state["stage"], "review")
        self.assertFalse(state["inject_implement"])
        self.assertFalse((run / "implementation").exists())
        resumed = self.access("resume", run.name, "--task", "Continue after interruption", "--inject-review", "--inject-implement")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        latest = self.metadata(json.loads(resumed.stdout))
        self.assertEqual([a["stage"] for a in latest["attempts"]], ["review", "implementation"])
        self.assertEqual(latest["usage"]["input_tokens"], 34)
        self.assertFalse(latest["usage_complete"])  # existing latch survives an interrupted turn
        phases = json.loads((run / "codex-home/fixture-state.json").read_text())["phases"]
        self.assertEqual(sum("# Implementation\n" in p for p in phases), 1)
        self.assertNotIn("# Review\n", phases[1])

    @unittest.skipUnless(os.name == "posix", "POSIX lifecycle fixture")
    def test_combined_implementation_interrupt_resumes_without_repeat_review(self):
        import time
        self.env["TEAM_IMPLEMENT_WAIT"] = "1"
        proc, run, _ = self.start_control_fixture(extra=("--inject-review", "--inject-implement"))
        steered = self.access("steer", run.name, "--task", "Proceed within authorization", "--completion-gate", "Final verified changes")
        self.assertEqual(steered.returncode, 0, steered.stderr)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            path = run / "control.json"
            if path.exists():
                endpoint = json.loads(path.read_text())
                if endpoint["turn_id"] == "2":
                    break
            if proc.poll() is not None:
                self.fail(proc.communicate(timeout=1)[1])
            time.sleep(.01)
        else:
            self.fail("implementation control endpoint not created")
        active = json.loads((run / "manifest.json").read_text())
        self.assertEqual(active["status"], "running")
        self.assertEqual(active["stage"], "implementation")
        self.assertNotIn("result", active)
        self.assertTrue(Path(active["review_checkpoint"]).exists())
        stopped = self.access("interrupt", run.name)
        self.assertEqual(stopped.returncode, 0, stopped.stderr)
        stdout, stderr = proc.communicate(timeout=5)
        self.assertNotEqual(proc.returncode, 0, stderr)
        self.assertEqual(stdout, "")
        state = json.loads((run / "manifest.json").read_text())
        self.assertEqual(state["status"], "interrupted")
        self.assertEqual(state["stage"], "implementation")
        self.assertTrue(state["inject_implement"])
        self.env.pop("TEAM_IMPLEMENT_WAIT")
        resumed = self.access("resume", run.name)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        latest = self.metadata(json.loads(resumed.stdout))
        self.assertEqual([a["stage"] for a in latest["attempts"]], ["implementation"])
        self.assertEqual(latest["review_checkpoint"], active["review_checkpoint"])
        self.assertEqual(latest["usage"]["input_tokens"], 34)
        self.assertEqual(latest["revision_usage"]["input_tokens"], 17)
        phases = json.loads((run / "codex-home/fixture-state.json").read_text())["phases"]
        self.assertEqual(sum("# Implementation\n" in p for p in phases), 1)
        self.assertEqual(sum("REVIEW STAGE ONLY" in p for p in phases), 1)

    def test_combined_cold_resume_requires_retained_review_checkpoint(self):
        self.env["TEAM_REVIEW_CANDIDATE"] = json.dumps({
            "status": "needs_decision", "format": "markdown", "content": "Need review scope",
        })
        first = self.launch("Review and implement", "--inject-review", "--inject-implement")
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        self.assertEqual(receipt["status"], "needs_decision")
        run = Path(receipt["run_root"])
        del self.env["TEAM_REVIEW_CANDIDATE"]
        second = self.access("resume", run.name)
        self.assertEqual(second.returncode, 0, second.stderr)
        manifest_path = run / "manifest.json"
        saved = manifest_path.read_bytes()
        manifest = json.loads(saved)
        self.assertEqual(manifest["stage"], "implementation")
        checkpoint = Path(manifest["review_checkpoint"])
        self.assertEqual(checkpoint.parent.parent, run / "revisions/000002")
        content = checkpoint.read_bytes()

        for recorded, data, reason in (
            (str(checkpoint), None, "inspect managed file"),
            (str(checkpoint), b"\xff", "checkpoint UTF-8"),
            (None, content, "missing recorded checkpoint path"),
            (manifest["result"], content, "not in a managed review artifact directory"),
        ):
            with self.subTest(reason=reason):
                manifest["review_checkpoint"] = recorded
                write_settled_manifest(manifest_path, manifest)
                if data is None:
                    checkpoint.unlink()
                else:
                    checkpoint.write_bytes(data)
                before = manifest_path.read_bytes()
                refused = self.access("resume", run.name)
                self.assertNotEqual(refused.returncode, 0, refused.stdout)
                self.assertEqual(refused.stdout, "")
                self.assertIn("retained review checkpoint", refused.stderr)
                self.assertIn(reason, refused.stderr)
                self.assertEqual(manifest_path.read_bytes(), before)
                self.assertFalse((run / "revisions/000003").exists())

        # The existing checkpoint layout and legacy review control remain valid.
        recorded = str(checkpoint)
        if os.name == "nt":
            # Migration can retain the Win32 spelling, while Team uses a verbatim run root.
            unc = recorded.removeprefix("\\\\?\\UNC\\")
            recorded = "\\\\" + unc if unc != recorded else recorded.removeprefix("\\\\?\\")
        manifest["review_checkpoint"] = recorded
        write_settled_manifest(manifest_path, manifest)
        (checkpoint.parent.parent / "candidate.txt").write_text('{"status":"completed","format":"markdown"}')
        resumed = self.access("resume", run.name)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        latest = self.metadata(json.loads(resumed.stdout))
        self.assertEqual([a["stage"] for a in latest["attempts"]], ["implementation"])
        self.assertEqual(latest["review_checkpoint"], recorded)
        self.assertEqual(checkpoint.read_bytes(), content)

    def test_combined_missing_usage_does_not_invent_stage_totals(self):
        self.env["TEAM_NO_USAGE"] = "1"
        result = self.launch("Review and fix", "--inject-review", "--inject-implement", "--output", "answer")
        self.assertEqual(result.returncode, 0, result.stderr)
        run, = run_directories(self.root / "logs")
        state = json.loads((run / "manifest.json").read_text())
        self.assertEqual(result.stdout, Path(state["result"]).read_text())
        self.assertNotEqual(result.stdout, Path(state["review_checkpoint"]).read_text())
        self.assertEqual(state["usage"], {})
        self.assertFalse(state["usage_complete"])
        self.assertIn("usage accounting incomplete", result.stderr)

    def test_combined_blocker_format_repair_never_starts_implementation(self):
        self.env["TEAM_REVIEW_CANDIDATE"] = json.dumps({"status": "needs_decision", "format": "markdown", "content": "Choose the contract"})
        self.env["TEAM_REPAIRED"] = json.dumps({"status": "needs_decision", "format": "json", "content": '{"question":"Choose the contract"}'})
        first = self.launch("Review and fix", "--inject-review", "--inject-implement", "--format", "json")
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        state = self.metadata(receipt)
        self.assertEqual(receipt["status"], "needs_decision")
        self.assertEqual(state["stage"], "review")
        self.assertFalse(state["inject_implement"])
        self.assertEqual(state["repairs"], 1)
        self.assertEqual(state["usage"]["input_tokens"], 34)
        self.assertEqual([a["stage"] for a in state["attempts"]], ["review", "review"])
        self.assertEqual(json.loads(self.access("read", receipt["run_id"]).stdout), {"question": "Choose the contract"})
        self.env["TEAM_REPAIRED"] = json.dumps({"format": "json", "content": '{"ok":true}'})
        bad = self.launch("Review and fix", "--inject-review", "--inject-implement", "--format", "json")
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("must preserve the non-completed outcome", bad.stderr)

    def test_malformed_review_blockers_get_format_repair_without_advancement(self):
        for status, format, invalid, repaired in (
            ("needs_decision", "json", "{broken", '{"question":"Choose"}'),
            ("incomplete", "csv", "a,b\n1\n", "reason\nBlocked\n"),
        ):
            with self.subTest(status=status, format=format):
                self.env["TEAM_REVIEW_CANDIDATE"] = json.dumps({"status": status, "format": format, "content": invalid})
                self.env["TEAM_REPAIRED"] = json.dumps({"status": status, "format": format, "content": repaired})
                result = self.launch("Review and fix", "--inject-review", "--inject-implement", "--format", format)
                self.assertEqual(result.returncode, 0, result.stderr)
                receipt = json.loads(result.stdout)
                state = self.metadata(receipt)
                self.assertEqual(receipt["status"], status)
                self.assertEqual(state["stage"], "review")
                self.assertEqual(state["repairs"], 1)
                self.assertFalse(state["inject_implement"])
                self.assertEqual([a["status"] for a in state["attempts"]], ["invalid", "validated"])
                self.assertEqual(Path(receipt["handoff_path"]).read_text(), repaired)
                self.assertEqual((Path(receipt["run_root"]) / "rejected-handoff.txt").read_text(), invalid)

    def test_successful_review_requires_markdown_checkpoint(self):
        for format, content in (("json", "{}"), ("text", "Findings"), ("csv", "finding\nnone\n")):
            with self.subTest(format=format):
                self.env["TEAM_REVIEW_CANDIDATE"] = json.dumps({"format": format, "content": content})
                result = self.launch("Review and fix", "--inject-review", "--inject-implement")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("expected format markdown", result.stderr)
                run = max(run_directories(self.root / "logs"), key=lambda p: p.name)
                state = json.loads((run / "manifest.json").read_text())
                self.assertEqual(state["status"], "failed")
                self.assertEqual(state["stage"], "review")
                self.assertEqual(state["repairs"], 0)
                self.assertFalse((run / "implementation").exists())

    def test_guidance_selection_and_additive_resume(self):
        for flags in ((), ("--inject-review",), ("--inject-implement",), ("--inject-review", "--inject-implement"),
                      ("--inject-design",), ("--inject-review", "--inject-design"),
                      ("--inject-implement", "--inject-design"),
                      ("--inject-review", "--inject-implement", "--inject-design")):
            with self.subTest(flags=flags):
                result = self.launch("Assess assigned artifact", *flags)
                self.assertEqual(result.returncode, 0, result.stderr)
                receipt = json.loads(result.stdout)
                run = Path(receipt["run_root"])
                prefix = (run / "policy.md").read_text(encoding="utf-8")
                self.assertEqual("# Review\n" in prefix, "--inject-review" in flags)
                self.assertEqual("# Implementation\n" in prefix, "--inject-implement" in flags and "--inject-review" not in flags)
                design = (Path(__file__).resolve().parents[4] / "modules/DESIGN.md").read_text(encoding="utf-8")
                self.assertEqual(design in prefix, "--inject-design" in flags)
                initial = self.metadata(receipt)
                self.assertEqual(initial["inject_design"], "--inject-design" in flags)
                staged = "--inject-review" in flags and "--inject-implement" in flags
                self.assertEqual(initial.get("stage"), "implementation" if staged else None)
                state = json.loads((run / "codex-home/fixture-state.json").read_text(encoding="utf-8"))
                self.assertEqual(len(state["turn_details"]), 2 if staged else 1)
                for index, turn in enumerate(state["turn_details"]):
                    self.assertEqual(design in turn["policy"] + turn["phase"], "--inject-design" in flags)
                    self.assertIn("The assignment defines authority", turn["policy"])
                    if staged and index == 0:
                        self.assertIn("Do not edit project source, tests, configuration", turn["phase"])
                    else:
                        self.assertIn("Edit authority comes from the assigned task", turn["phase"])
                resumed = self.access("resume", receipt["run_id"], "--inject-review", "--inject-implement", "--inject-design")
                self.assertEqual(resumed.returncode, 0, resumed.stderr)
                latest = Path(json.loads(resumed.stdout)["handoff_path"]).parent.parent
                self.assertEqual((latest / "policy.md").read_text(encoding="utf-8"), prefix)
                phase = (latest / "phase.md").read_text(encoding="utf-8")
                self.assertEqual("# Review\n" in phase, "--inject-review" not in flags)
                self.assertEqual("# Implementation\n" in phase, "--inject-implement" not in flags)
                self.assertEqual(design in phase, "--inject-design" not in flags)
                updated = self.metadata(json.loads(resumed.stdout))
                self.assertTrue(updated["inject_design"])
                self.assertEqual(updated.get("stage"), initial.get("stage"))
                again = self.access("resume", receipt["run_id"])
                self.assertEqual(again.returncode, 0, again.stderr)
                phase = (Path(json.loads(again.stdout)["handoff_path"]).parent.parent / "phase.md").read_text(encoding="utf-8")
                self.assertNotIn("# Review\n", phase)
                self.assertNotIn("# Implementation\n", phase)
                self.assertNotIn("# DESIGN\n", phase)
        for flag in ("--inject-review", "--inject-implement", "--inject-design"):
            self.assertNotEqual(self.launch("review", flag, flag).returncode, 0)
            before = (run / "manifest.json").read_bytes()
            self.assertNotEqual(self.access("resume", receipt["run_id"], flag, flag).returncode, 0)
            self.assertEqual((run / "manifest.json").read_bytes(), before)

    def test_design_guidance_missing_in_old_manifests_is_not_implied(self):
        for version in (5, 16, 22):
            with self.subTest(version=version):
                result = self.launch("Assess artifact")
                self.assertEqual(result.returncode, 0, result.stderr)
                receipt = json.loads(result.stdout)
                run = Path(receipt["run_root"])
                path = run / "manifest.json"
                manifest = json.loads(path.read_text())
                manifest.pop("inject_design")
                manifest["worker_policy_version"] = version
                write_settled_manifest(path, manifest)
                prefix = (run / "policy.md").read_bytes()
                for flags, retained in (((), False), (("--inject-design",), True), ((), True)):
                    resumed = self.access("resume", receipt["run_id"], *flags)
                    self.assertEqual(resumed.returncode, 0, resumed.stderr)
                    latest = Path(json.loads(resumed.stdout)["handoff_path"]).parent.parent
                    self.assertEqual((latest / "policy.md").read_bytes(), prefix)
                    self.assertEqual("# DESIGN\n" in (latest / "phase.md").read_text(), bool(flags))
                    self.assertEqual(json.loads(path.read_text())["inject_design"], retained)

    def test_design_guidance_not_acknowledged_is_not_marked_received(self):
        wire = ResumePeer(self)
        first = self.launch("Assess artifact")
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        run = Path(receipt["run_root"])
        self.env["TEAM_BAD_PERMISSION"] = "1"
        failed = self.access("resume", receipt["run_id"], "--inject-design")
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("Codex did not confirm", failed.stderr)
        self.assertFalse(json.loads((run / "manifest.json").read_text())["inject_design"])
        assert_bad_resume_reply(self, wire, run)
        self.env.pop("TEAM_BAD_PERMISSION")
        assert_no_implicit_replay(self, wire, self.access, run)
        resumed = self.access("resume", run.name, "--task", "explicit recovery", "--completion-gate", "Report checks")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        latest = Path(json.loads(resumed.stdout)["handoff_path"]).parent.parent
        self.assertNotIn("# DESIGN\n", (latest / "phase.md").read_text())
        turn = json.loads((run / "codex-home/fixture-state.json").read_text())["turn_details"][-1]
        self.assertNotIn("# DESIGN\n", turn["phase"])
        self.assertFalse(self.metadata(receipt)["inject_design"])
        retried = self.access("resume", run.name, "--inject-design")
        self.assertEqual(retried.returncode, 0, retried.stderr)
        latest = Path(json.loads(retried.stdout)["handoff_path"]).parent.parent
        self.assertIn("# DESIGN\n", (latest / "phase.md").read_text())
        turn = json.loads((run / "codex-home/fixture-state.json").read_text())["turn_details"][-1]
        self.assertIn("# DESIGN\n", turn["phase"])
        self.assertTrue(self.metadata(receipt)["inject_design"])

    def test_design_guidance_acknowledged_before_failed_turn_is_retained(self):
        first = self.launch("Assess artifact")
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        run = Path(receipt["run_root"])
        self.env["TEAM_PARTIAL_FAILURE"] = "before-rpc-error"
        failed = self.access("resume", receipt["run_id"], "--inject-design")
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("fixture turn/start error", failed.stderr)
        manifest = json.loads((run / "manifest.json").read_text())
        self.assertTrue(manifest["inject_design"])
        self.assertIn("# DESIGN\n", manifest["phase_instructions"])
        self.env.pop("TEAM_PARTIAL_FAILURE")
        resumed = self.access("resume", receipt["run_id"])
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        latest = Path(json.loads(resumed.stdout)["handoff_path"]).parent.parent
        self.assertNotIn("# DESIGN\n", (latest / "phase.md").read_text())

    def test_fix_needs_no_prior_review_marker(self):
        first = self.launch("Review assigned module only")
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        resumed = self.access("resume", receipt["run_id"], "--task", "Implement the verified narrow fixes")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        state = json.loads(self.access("read", receipt["run_id"], "manifest.json").stdout)
        self.assertEqual(state["sandbox"], "workspace-write")
        self.assertEqual(state["thread_id"], "fixture-thread")
        deprecated = self.launch("Implement narrow fixes", "--allow-fix")
        self.assertEqual(deprecated.returncode, 0, deprecated.stderr)
        self.assertIn("deprecated", deprecated.stderr)

    def test_resume_preserves_prefix_and_prior_handoff(self):
        first = json.loads(self.launch("Review assigned module").stdout)
        original = Path(first["handoff_path"]).read_bytes()
        prefix = (Path(first["run_root"]) / "policy.md").read_bytes()
        second = self.access("resume", first["run_id"], "--task", "Implement fixes")
        self.assertEqual(second.returncode, 0, second.stderr)
        receipt = json.loads(second.stdout)
        published = Path(receipt["handoff_path"])
        self.assertEqual(Path(first["handoff_path"]).read_bytes(), original)
        self.assertEqual((published.parent.parent / "policy.md").read_bytes(), prefix)
        self.assertNotEqual(first["handoff_path"], receipt["handoff_path"])
        phase = (published.parent.parent / "phase.md").read_text()
        contract = json.loads(phase.partition("Latest assignment contract")[2].splitlines()[1])
        draft = Path(contract["handoff_path"])
        self.assertNotEqual(draft, published)
        self.assertEqual(draft.parent, published.parent)
        self.assertEqual(draft.read_bytes(), b"ANSWER Implement fixes")
        self.assertEqual(published.read_bytes(), b"ANSWER Implement fixes")
        self.assertEqual(contract["completion_gate"], self.metadata(receipt)["completion_gate"])
        self.assertNotIn("# Coding technical rules", phase)

    def test_missing_gate_rejected_before_launch_or_revision_mutation(self):
        result = subprocess.run([str(self.bin), "run", "--task", "Review code"], env=self.env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("completion-gate", result.stderr)
        self.assertFalse((self.root / "logs").exists())
        first = json.loads(self.launch("review").stdout)
        path = Path(first["run_root"]) / "manifest.json"
        before = path.read_bytes()
        result = subprocess.run([str(self.bin), "resume", first["run_id"], "--store", str(self.root / "logs"), "--task", "Implement fixes"], env=self.env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(path.read_bytes(), before)

    def test_incomplete_is_readable_resumable_but_not_completed(self):
        self.env["TEAM_CANDIDATE"] = json.dumps({"status":"incomplete", "format":"text", "content":"Compiler unavailable; no edits."})
        result = self.launch("review")
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        self.assertEqual(receipt["status"], "incomplete")
        self.assertEqual(self.metadata(receipt)["validation"], "format only; completion not claimed")
        self.assertIn("Compiler unavailable", self.access("read", receipt["run_id"]).stdout)
        self.env.pop("TEAM_CANDIDATE")
        self.assertEqual(self.access("resume", receipt["run_id"]).returncode, 0)

    def test_launcher_trusts_completion_without_semantic_gate_validation(self):
        result = self.launch("review", "--completion-gate", "Never duplicate a supplied gate")
        self.assertNotEqual(result.returncode, 0)  # duplicate gate fails parsing
        self.env["TEAM_CANDIDATE"] = self.candidate("Worker reports checks passed", "x.txt", "text")
        result = self.launch("Review and report")
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        self.assertEqual(receipt["status"], "completed")
        self.assertEqual(receipt["handoff_path"], self.metadata(receipt)["result"])
        self.assertEqual(receipt["run_root"], self.metadata(receipt)["logs"])

    def test_resume_preserves_existing_base_even_after_policy_upgrade(self) -> None:
        first = json.loads(self.launch("review", "--code-review").stdout)
        run = Path(first["run_root"])
        original = (run / "policy.md").read_text() + "\nLegacy instruction prefix.\n"
        (run / "policy.md").write_text(original)
        manifest = json.loads((run / "manifest.json").read_text())
        manifest.pop("phase_instructions", None)
        write_settled_manifest(run / "manifest.json", manifest)
        result = self.access("resume", first["run_id"], "--allow-fix")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((Path(json.loads(result.stdout)["handoff_path"]).parent.parent / "policy.md").read_text(), original)

    def test_legacy_retained_run_requires_gate_and_injects_new_contract(self):
        first = json.loads(self.launch("review").stdout)
        path = Path(first["run_root"]) / "manifest.json"
        state = json.loads(path.read_text())
        state.pop("completion_gate"); state.pop("worker_policy_version")
        state["schema_version"] = 3; state["sandbox"] = "read-only"
        write_settled_manifest(path, state)
        prefix = (Path(first["run_root"]) / "policy.md").read_bytes()
        before = path.read_bytes()
        self.assertNotEqual(self.access("resume", first["run_id"]).returncode, 0)
        self.assertEqual(path.read_bytes(), before)
        resumed = self.access("resume", first["run_id"], "--completion-gate", "Report actual checks")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        latest = Path(json.loads(resumed.stdout)["handoff_path"]).parent.parent
        self.assertEqual((latest / "policy.md").read_bytes(), prefix)
        self.assertIn("# Implementation", (latest / "phase.md").read_text())

    def test_previous_policy_migrates_once_without_replacing_prefix(self):
        first = json.loads(self.launch("review").stdout)
        run = Path(first["run_root"])
        manifest = run / "manifest.json"
        state = json.loads(manifest.read_text())
        state["worker_policy_version"] = 21
        write_settled_manifest(manifest, state)
        prefix = (run / "policy.md").read_bytes()
        for migrated in (True, False):
            result = self.access("resume", first["run_id"])
            self.assertEqual(result.returncode, 0, result.stderr)
            latest = Path(json.loads(result.stdout)["handoff_path"]).parent.parent
            self.assertEqual((latest / "policy.md").read_bytes(), prefix)
            self.assertEqual("# Technical artifact worker" in (latest / "phase.md").read_text(), migrated)
            self.assertEqual((latest / "phase.md").read_text().count("Structural inventories are native by default"), 1 if migrated else 0)
            self.assertEqual((latest / "phase.md").read_text().count("first identify the full range of cases"), 1 if migrated else 0)
            self.assertEqual(json.loads(manifest.read_text())["worker_policy_version"], 23)

    def test_version_six_policy_gets_new_rules_once_without_adding_phases(self):
        first = json.loads(self.launch("review").stdout)
        run = Path(first["run_root"])
        manifest = run / "manifest.json"
        state = json.loads(manifest.read_text())
        state["worker_policy_version"] = 6
        write_settled_manifest(manifest, state)
        prefix = (run / "policy.md").read_bytes()
        for migrated in (True, False):
            result = self.access("resume", first["run_id"])
            self.assertEqual(result.returncode, 0, result.stderr)
            phase = (Path(json.loads(result.stdout)["handoff_path"]).parent.parent / "phase.md").read_text()
            self.assertEqual("Finish independent authorized work" in phase, migrated)
            self.assertNotIn("# Review", phase)
            self.assertNotIn("# Implementation", phase)
            self.assertEqual((run / "policy.md").read_bytes(), prefix)

    def test_version_fifteen_dec_guidance_migrates_once_without_replacing_prefix(self):
        result = self.launch("review")
        self.assertEqual(result.returncode, 0, result.stderr)
        first = json.loads(result.stdout)
        run = Path(first["run_root"])
        manifest = run / "manifest.json"
        state = json.loads(manifest.read_text())
        state["worker_policy_version"] = 15
        state.pop("dec_workspace")  # Legacy runs must not acquire a new Dec anchor.
        write_settled_manifest(manifest, state)
        policy = run / "policy.md"
        rules = [line for line in policy.read_text().splitlines()
                 if line.startswith("- Main and Team workers using the same store")]
        self.assertEqual(len(rules), 1)
        rule = rules[0]
        self.assertIn("PIRA_DEC_WORKSPACE_DIR", rule)
        prefix = policy.read_bytes().replace((rule + "\n").encode(), b"")
        policy.write_bytes(prefix)  # Model a version-15 cached prefix without the new rule.
        for migrated in (True, False):
            result = self.access("resume", first["run_id"])
            self.assertEqual(result.returncode, 0, result.stderr)
            latest = Path(json.loads(result.stdout)["handoff_path"]).parent.parent
            phase = (latest / "phase.md").read_text()
            self.assertEqual(phase.count(rule), 1 if migrated else 0)
            self.assertNotIn("# Review", phase)
            self.assertNotIn("# Implementation", phase)
            self.assertEqual((latest / "policy.md").read_bytes(), prefix)
            self.assertEqual(policy.read_bytes(), prefix)
            updated = json.loads(manifest.read_text())
            self.assertEqual(updated["worker_policy_version"], 23)
            self.assertIsNone(updated.get("dec_workspace"))

    def test_task_guidance_updates_migrate_once_without_replacing_prefix(self):
        guides = (
            ("--inject-implement", "Before fixing, trace the affected behavior", "# Review"),
            ("--inject-review", "Review the full assigned scope across consequential contracts", "# Implementation"),
        )
        for version in (7, 8, 9, 10, 11, 12, 13, 14, 15):
            for flag, rule, absent in guides:
                with self.subTest(version=version, flag=flag):
                    first = json.loads(self.launch("assigned task", flag).stdout)
                    run = Path(first["run_root"])
                    manifest = run / "manifest.json"
                    state = json.loads(manifest.read_text())
                    state["worker_policy_version"] = version
                    write_settled_manifest(manifest, state)
                    prefix = (run / "policy.md").read_bytes()
                    original_handoff = Path(first["handoff_path"]).read_bytes()
                    for migrated in (True, False):
                        result = self.access("resume", first["run_id"])
                        self.assertEqual(result.returncode, 0, result.stderr)
                        latest = Path(json.loads(result.stdout)["handoff_path"]).parent.parent
                        phase = (latest / "phase.md").read_text()
                        self.assertEqual(rule in phase, migrated)
                        self.assertEqual("Configured build/cache roots granted by Team" in phase, migrated)
                        self.assertEqual("Structural inventories are native by default" in phase, migrated)
                        if flag == "--inject-implement":
                            self.assertEqual("Preserve compatibility when it is straightforward and low-cost" in phase, migrated)
                        self.assertNotIn(absent, phase)
                        self.assertEqual((latest / "policy.md").read_bytes(), prefix)
                        self.assertEqual((run / "policy.md").read_bytes(), prefix)
                        self.assertEqual(Path(first["handoff_path"]).read_bytes(), original_handoff)
                        self.assertEqual(json.loads(manifest.read_text())["worker_policy_version"], 23)

    def test_deprecated_navigation_does_not_remove_tools(self):
        result = self.launch("review", "--navigation", "shell")
        self.assertEqual(result.returncode, 0, result.stderr)
        policy = (Path(json.loads(result.stdout)["handoff_path"]).parent.parent / "policy.md").read_text()
        self.assertIn("### `pira_nav`:", policy)
        for flag in ["--output", "--navigation"]:
            self.assertNotEqual(self.launch("review", flag, "invalid").returncode, 0)

    def test_failures_never_masquerade_as_answers(self) -> None:
        for task in ["crash", "malformed", "failed"]:
            with self.subTest(task=task):
                result = self.launch(task)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertIn("logs:", result.stderr)
        for path in (self.root / "logs").glob("*/manifest.json"):
            self.assertIn(json.loads(path.read_text())["status"], ["failed"])

    def test_native_completed_error_never_publishes_success(self):
        combined = ("--inject-review", "--inject-implement")
        for stage, flags, attempts in (
            ("all", (), 1), ("all", combined, 1),
            ("implementation", combined, 2), ("repair", ("--format", "json"), 2),
        ):
            with self.subTest(stage=stage, flags=flags):
                self.env["TEAM_COMPLETED_ERROR"] = stage
                if stage == "repair":
                    self.env["TEAM_CANDIDATE"] = self.candidate("{broken")
                    self.env["TEAM_REPAIRED"] = self.candidate("{}")
                result = self.launch("Review scoped artifact", *flags)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertIn("fixture native completion error", result.stderr)
                run = max(run_directories(self.root / "logs"), key=lambda p: p.name)
                state = json.loads((run / "manifest.json").read_text())
                self.assertEqual(state["status"], "failed")
                self.assertNotIn("result", state)
                self.assertEqual(len(state["attempts"]), attempts)
                self.assertEqual(state["attempts"][-1]["status"], "failed")
                self.assertIn("fixture native completion error", state["attempts"][-1]["error"])
                self.assertEqual(state["usage"]["input_tokens"], attempts * 17)

    def test_parallel_runs_have_independent_logs(self) -> None:
        with concurrent.futures.ThreadPoolExecutor(2) as pool:
            results = list(pool.map(self.launch, ["one", "two"]))
        self.assertEqual([Path(json.loads(r.stdout)["handoff_path"]).read_text() for r in results], ["ANSWER one", "ANSWER two"])
        self.assertEqual(len(list(run_directories(self.root / "logs"))), 2)
        for result, expected in zip(results, ["ANSWER one", "ANSWER two"]):
            self.assertEqual(self.access("read", json.loads(result.stdout)["run_id"]).stdout, expected)

    def test_json_repair_retains_candidates_and_totals_usage(self) -> None:
        self.env["TEAM_CANDIDATE"] = self.candidate('{"findings": [1')
        self.env["TEAM_REPAIRED"] = self.candidate('{"findings": [1]}\n')
        result = self.launch("review", "--format", "json")
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        self.assertEqual(self.metadata(receipt)["repairs"], 1)
        self.assertEqual(self.metadata(receipt)["usage"], {"input_tokens":34,"cached_input_tokens":6,"output_tokens":10,"reasoning_output_tokens":4,"cache_write_input_tokens":2})
        self.assertTrue(self.metadata(receipt)["usage_complete"])
        self.assertIn("format repair attempted", result.stderr)
        self.assertNotIn("usage accounting incomplete", result.stderr)
        self.assertEqual(Path(receipt["handoff_path"]).read_text(), '{"findings": [1]}\n')
        run = Path(receipt["run_root"])
        self.assertTrue((run / "validation.json").is_file())
        self.assertEqual((run / "rejected-handoff.txt").read_text(), '{"findings": [1')
        self.assertTrue((run / "repair/candidate.txt").is_file())
        self.assertFalse((run / "repair/codex-home").exists())
        manifest = json.loads((run / "manifest.json").read_text())
        self.assertEqual([a["status"] for a in manifest["attempts"]], ["invalid", "validated"])
        repair = run / "repair"
        requests = [json.loads(line) for line in (repair / "requests.jsonl").read_text().splitlines()]
        thread = next(r for r in requests if r.get("method") == "thread/resume")
        self.assertEqual(thread["params"]["sandbox"], "workspace-write")
        self.assertIn("Format repair only: edit the handoff, not project files", (repair / "phase.md").read_text())
        self.assertEqual((run / "policy.md").read_bytes(), (repair / "policy.md").read_bytes())

    def test_invalid_control_missing_handoff_and_links_fail_closed(self):
        for candidate in [json.dumps("not JSON {"), json.dumps({"status":"completed"}), json.dumps({"status":"unknown","format":"json","content":"{}"})]:
            self.env["TEAM_CANDIDATE"] = candidate
            result = self.launch("review")
            self.assertNotEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, "")
        self.env["TEAM_CANDIDATE"] = self.candidate("{}")
        target = self.root / "outside-handoff.json"; target.write_text("{}")
        for key, value in [("TEAM_SKIP_HANDOFF", "1"), ("TEAM_HANDOFF_SYMLINK", str(target)), ("TEAM_HANDOFF_HARDLINK", str(target))]:
            self.env[key] = value
            result = self.launch("review")
            self.assertNotEqual(result.returncode, 0, result.stderr)
            self.assertEqual(target.read_text(), "{}")
            del self.env[key]

    def test_schema_and_csv_constraints(self) -> None:
        schema = self.root / "schema.json"
        schema.write_text(json.dumps({"type":"object", "required":["n"], "$defs":{"number":{"type":"integer"}}, "properties":{"n":{"$ref":"#/$defs/number"}}}))
        self.env["TEAM_CANDIDATE"] = self.candidate('{"n":"1"}')
        self.env["TEAM_REPAIRED"] = self.candidate('{"n":1}')
        result = self.launch("extract", "--format", "json", "--schema", str(schema))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.metadata(json.loads(result.stdout))["repairs"], 1)
        self.env["TEAM_CANDIDATE"] = self.candidate('a,b\n1\n', "table.csv", "csv")
        self.env["TEAM_REPAIRED"] = self.candidate('a,b\n1,2\n', "table.csv", "csv")
        result = self.launch("extract", "--format", "csv", "--columns", '["a","b"]')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(json.loads(result.stdout)["handoff_path"]).read_text(), 'a,b\n1,2\n')

    def test_csv_preserves_quoted_multiline_and_varying_size_rows(self) -> None:
        content = 'a,b\n"long, quoted field","line one\nline two"\nx,λ\n"","escaped ""quote"""\n'
        self.env["TEAM_CANDIDATE"] = self.candidate(content, "table.csv", "csv")
        result = self.launch("extract", "--format", "csv", "--columns", '["a","b"]')
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        self.assertEqual(self.metadata(receipt)["repairs"], 0)
        self.assertEqual(Path(receipt["handoff_path"]).read_bytes(), content.encode())

    def test_csv_rejects_late_row_width_mismatch(self) -> None:
        for row in ["3", "3,4,5"]:
            with self.subTest(row=row):
                content = f"a,b\n1,2\n{row}\n"
                self.env["TEAM_CANDIDATE"] = self.candidate(content, "table.csv", "csv")
                self.env["TEAM_REPAIRED"] = self.env["TEAM_CANDIDATE"]
                result = self.launch("extract", "--format", "csv", "--columns", '["a","b"]')
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                run_id = next(line.split(": ", 1)[1] for line in result.stderr.splitlines()
                              if line.startswith("pira_team run_id:"))
                diagnostics = self.access("read", run_id, "repair/validation.json")
                self.assertEqual(diagnostics.returncode, 0, diagnostics.stderr)
                self.assertIn("CSV row:", json.loads(diagnostics.stdout)["error"])

    def test_invalid_contract_rejected_before_model(self) -> None:
        external = self.root / "external-schema.json"
        external.write_text('{"type":"object"}')
        for schema in [{"type":"nonsense"}, {"$ref":external.as_uri()},
                       {"$ref":"https://example.invalid/schema"}]:
            path = self.root / "schema.json"
            path.write_text(json.dumps(schema))
            result = self.launch("extract", "--format", "json", "--schema", str(path))
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((self.root / "logs").exists())
        for flags in [("--format","yaml"), ("--columns", '["a"]'),
                      ("--format","csv","--columns","[]")]:
            self.assertNotEqual(self.launch("extract", *flags).returncode, 0)

    def test_repair_crash_preserves_known_usage_without_claiming_total(self) -> None:
        self.env["TEAM_CANDIDATE"] = self.candidate("[")
        self.env["TEAM_REPAIR_CRASH"] = "1"
        result = self.launch("review")
        self.assertNotEqual(result.returncode, 0)
        run = next(run_directories(self.root / "logs"))
        manifest = json.loads((run / "manifest.json").read_text())
        self.assertEqual(manifest["usage"]["input_tokens"], 17)
        self.assertFalse(manifest["usage_complete"])
        self.assertIn("usage accounting incomplete", result.stderr)
        self.assertIn("format repair attempted", result.stderr)
        self.assertEqual(manifest["attempts"][1]["status"], "failed")

    def test_no_execution_deadline_and_legacy_resume_limit_ignored(self) -> None:
        result = self.launch("review")
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        path = Path(receipt["run_root"]) / "manifest.json"
        state = json.loads(path.read_text())
        self.assertIsNone(state["timeout_seconds"])
        state["timeout_seconds"] = 1
        write_settled_manifest(path, state)
        self.env["TEAM_DELAY"] = "1.2"
        resumed = self.access("resume", receipt["run_id"], "--task", "recall")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertIsNone(json.loads(path.read_text())["timeout_seconds"])
        self.assertNotEqual(self.launch("review", "--timeout", "1").returncode, 0)

    def test_combined_decision_pauses_and_resume_retains_write_permission(self) -> None:
        decision = {"status": "needs_decision", "question": "Which behavior is intended?",
                    "options": ["Preserve behavior: compatibility", "Change behavior: simpler contract"],
                    "partial_work": "No edits; implementation awaits this choice."}
        self.env["TEAM_CANDIDATE"] = json.dumps({"status":"needs_decision","format":"json","content":json.dumps(decision)})
        result = self.launch("review", "--code-review", "--allow-fix", "--format", "json")
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        self.assertEqual(receipt["status"], "needs_decision")
        self.assertEqual(self.metadata(receipt)["revision"], 1)
        self.assertEqual(json.loads(self.access("read", receipt["run_id"]).stdout), decision)
        self.env["TEAM_CANDIDATE"] = self.candidate("{}")
        resumed = self.access("resume", receipt["run_id"], "--task", "Preserve behavior; complete fixes.")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(json.loads(resumed.stdout)["status"], "completed")
        self.assertEqual(self.metadata(json.loads(resumed.stdout))["revision"], 2)
        state = json.loads(self.access("read", receipt["run_id"], "manifest.json").stdout)
        self.assertEqual(state["sandbox"], "workspace-write")

    def test_crash_retains_partial_answer_and_observed_usage(self) -> None:
        result = self.launch("partial-crash")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        run = next(run_directories(self.root / "logs"))
        state = json.loads((run / "manifest.json").read_text())
        self.assertEqual(state["status"], "failed")
        self.assertEqual(state["usage"]["input_tokens"], 11)
        self.assertFalse(state["usage_complete"])
        self.assertEqual((run / "candidate.txt").read_text(), "partial diagnostic")
        self.assertEqual(self.access("resume", run.name, "--task", "recall").returncode, 0)

    def test_fix_decision_preserves_permission_and_prior_artifact(self) -> None:
        reviewed = self.launch("review", "--code-review")
        receipt = json.loads(reviewed.stdout)
        original = Path(receipt["handoff_path"]).read_bytes()
        decision = {"status": "needs_decision", "question": "Change the public API?",
                    "options": ["Keep it compatible"], "partial_work": "No edits."}
        self.env["TEAM_CANDIDATE"] = json.dumps({"status":"needs_decision","format":"json","content":json.dumps(decision)})
        fix = self.access("resume", receipt["run_id"], "--allow-fix")
        self.assertEqual(fix.returncode, 0, fix.stderr)
        self.assertEqual(json.loads(fix.stdout)["status"], "needs_decision")
        self.assertEqual(Path(receipt["handoff_path"]).read_bytes(), original)
        self.env.pop("TEAM_CANDIDATE")
        resumed = self.access("resume", receipt["run_id"], "--task", "Keep compatibility.")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        state = json.loads(self.access("read", receipt["run_id"], "manifest.json").stdout)
        self.assertEqual(state["sandbox"], "workspace-write")
        self.assertEqual(state["status"], "completed")

    def test_blocker_bypasses_schema_but_not_format(self):
        schema = self.root / "schema.json"; schema.write_text('{"type":"integer"}')
        self.env["TEAM_CANDIDATE"] = json.dumps({"status":"needs_decision", "format":"json", "content":"{"})
        self.env["TEAM_REPAIRED"] = json.dumps({"status":"needs_decision", "format":"json", "content":'{"question":"Change contract?","options":["Keep compatibility"],"partial_work":"No edits"}'})
        result = self.launch("review", "--format", "json", "--schema", str(schema))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["status"], "needs_decision")
        self.assertEqual(self.metadata(json.loads(result.stdout))["repairs"], 1)

    def test_temp_defaults_outside_records_on_launch_resume_and_repair(self) -> None:
        self.env["TEAM_ASSERT_TEMP"] = "1"
        result = self.launch("review")
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads(result.stdout)
        run = Path(receipt["run_root"])
        phase = (run / "phase.md").read_text()
        scratch = Path(json.loads(phase.splitlines()[2])["scratch"])
        self.assertTrue(scratch.parent.samefile(self.root / "platform-temp"))
        self.assertNotIn(run.parent, scratch.parents)
        self.assertFalse((run / "scratch").exists())
        # An old retained scratch stays untouched; obsolete temp env redirects safely.
        old = run / "scratch"
        old.mkdir()
        (old / "keep").write_text("retained")
        for key in ("TMPDIR", "TMP", "TEMP"):
            self.env[key] = str(old)
        self.parent([{"sandbox_policy":{"type":"danger-full-access"}}])
        self.env["TEAM_CANDIDATE"] = self.candidate("[")
        self.env["TEAM_REPAIRED"] = self.candidate("{}")
        resumed = self.access("resume", receipt["run_id"])
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(self.metadata(json.loads(resumed.stdout))["repairs"], 1)
        self.assertEqual({p.name: p.read_text() for p in old.iterdir()}, {"keep":"retained"})
        phase = (run / "revisions/000002/phase.md").read_text()
        resumed_temp = Path(json.loads(phase.splitlines()[2])["scratch"])
        self.addCleanup(resumed_temp.rmdir)
        self.assertNotIn(run.parent, resumed_temp.parents)
        self.assertNotEqual(resumed_temp, old)

    def test_temp_workspace_recreated_and_denied_without_permission_expansion(self) -> None:
        self.env["TEAM_ASSERT_TEMP"] = "1"
        first = self.launch("review")
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        run = Path(receipt["run_root"])
        scratch = Path(json.loads((run / "phase.md").read_text().splitlines()[2])["scratch"])
        scratch.rmdir()
        resumed = self.access("resume", receipt["run_id"])
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        phase = (run / "revisions/000002/phase.md").read_text()
        self.assertEqual(json.loads(phase.splitlines()[2])["scratch"], str(scratch))
        self.assertTrue(scratch.is_dir())
        outside = tempfile.TemporaryDirectory(prefix="team-denied-temp-")
        self.addCleanup(outside.cleanup)
        for key in ("TMPDIR", "TMP", "TEMP"):
            self.env[key] = outside.name
        denied = self.access("resume", receipt["run_id"])
        self.assertNotEqual(denied.returncode, 0)
        self.assertIn("no extra write root", denied.stderr)
        self.assertEqual(list(Path(outside.name).iterdir()), [])

    def test_temp_implicit_tmpdir_grant_keeps_exact_caller_sandbox(self) -> None:
        outside = tempfile.TemporaryDirectory(prefix="team-implicit-temp-")
        self.addCleanup(outside.cleanup)
        for key in ("TMPDIR", "TMP", "TEMP"):
            self.env[key] = outside.name
        policy = {**self.permission_context()["sandbox_policy"], "exclude_tmpdir_env_var":False}
        self.parent([{"sandbox_policy":policy}])
        self.env["TEAM_ASSERT_TEMP"] = "1"
        result = self.launch("review")
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = self.metadata(json.loads(result.stdout))
        sandbox = manifest["execution_permissions"]["sandbox_policy"]
        roots = sandbox.pop("writableRoots")
        self.assertEqual(len(roots), 1)
        self.assertTrue(Path(roots[0]).samefile(self.root))
        self.assertEqual(sandbox, {
            "type":"workspaceWrite",
            "networkAccess":False, "excludeTmpdirEnvVar":False, "excludeSlashTmp":True})
        self.assertEqual(len(list(Path(outside.name).iterdir())), 1)

    @unittest.skipUnless(os.name == "posix", "Unix implicit /tmp grant")
    def test_temp_inside_records_falls_back_with_only_implicit_slash_tmp_grant(self) -> None:
        old = self.root / "logs/old-run/scratch"
        old.mkdir(parents=True)
        (old / "keep").write_text("retained")
        for key in ("TMPDIR", "TMP", "TEMP"):
            self.env[key] = str(old)
        policy = {**self.permission_context()["sandbox_policy"], "exclude_slash_tmp":False}
        self.parent([{"sandbox_policy":policy}])
        self.env["TEAM_ASSERT_TEMP"] = "1"
        result = self.launch("review")
        self.assertEqual(result.returncode, 0, result.stderr)
        run = Path(json.loads(result.stdout)["run_root"])
        scratch = Path(json.loads((run / "phase.md").read_text().splitlines()[2])["scratch"])
        self.assertEqual(scratch.parent, Path("/tmp").resolve())
        self.addCleanup(scratch.rmdir)
        self.assertEqual((old / "keep").read_text(), "retained")
        self.assertEqual(list(old.iterdir()), [old / "keep"])

    def test_control_errors_report_persisted_state_without_launching(self) -> None:
        # Control needs only persisted state; no backend or listening owner is required.
        run = self.root / "logs" / "stopped-run"
        run.mkdir(parents=True, mode=0o700)
        manifest = run / "manifest.json"
        state = {"run_id":run.name, "creator_main_session_id":"parent-session"}
        for status, turn, expected in (
            ("completed", None, "read the handoff; use explicit resume"),
            ("running", None, "starting or between turns"),
            ("running", "old-turn", "owner may be stopping or unavailable"),
            ("interrupted", None, "run stopped"),
        ):
            with self.subTest(status=status, turn=turn):
                state.update(status=status, active_turn=turn, revision=2)
                manifest.write_text(json.dumps(state))
                before = {str(p): p.read_bytes() for p in run.rglob("*") if p.is_file()}
                for op in ("steer", "interrupt"):
                    flags = ("--task", "more work") if op == "steer" else ()
                    result = self.access(op, run.name, *flags)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(f"persisted status={status}, revision=2", result.stderr)
                    self.assertIn(expected, result.stderr)
                    self.assertEqual(result.stdout, "")
                self.assertEqual({str(p): p.read_bytes() for p in run.rglob("*") if p.is_file()}, before)

        manifest.write_text("invalid JSON")
        result = self.access("interrupt", run.name)
        self.assertEqual(result.stderr, "pira_team: run unavailable to this main session\n")

    def test_environment_inheritance_exclusions_and_resume(self) -> None:
        for key in ("CARGO_HOME", "RUSTUP_HOME", "CARGO_TARGET_DIR", "TMPDIR"):
            self.env[key] = str(self.root / key.lower())
        Path(self.env["TMPDIR"]).mkdir()
        self.env["TEAM_ASSERT_BUILD_ENV"] = "1"
        self.env.update({
            "PRIVATE_ACCESS_TOKEN": "synthetic-not-a-secret",
            "CODEX_API_KEY": "synthetic-backend-auth",
            "AWS_SECRET_ACCESS_KEY": "synthetic-aws-key",
            "GH_TOKEN": "synthetic-github-token",
            "SSH_AUTH_SOCK": "/synthetic/agent.sock",
            "CODEX_SESSION_ID": "parent-session",
            "PIRA_CTX_THREAD_ID": "parent-context",
            "FONTCONFIG_FILE": str(self.root / "fonts config.conf"),
            "CARGO_BUILD_JOBS": "2",
            "UNRECOGNIZED_TASK_OPTION": "spaces 'quotes'\nλ",
            "TASK_KEYWORDS": "not-a-credential",
        })
        result = self.launch("review")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.env["UNRECOGNIZED_TASK_OPTION"] = "changed on resume"
        resumed = self.access("resume", json.loads(result.stdout)["run_id"])
        self.assertEqual(resumed.returncode, 0, resumed.stderr)

    def test_backend_capability_rejection_precedes_a_model_turn(self):
        for fault in ("method", "field", "required"):
            with self.subTest(fault=fault):
                self.env["TEAM_BAD_BACKEND"] = fault
                result = self.launch("review")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("unsupported Codex backend", result.stderr)
                self.assertFalse(list((self.root / "logs").rglob("requests.jsonl")))

    def test_configured_build_grants_survive_resume_and_format_repair(self):
        cache = tempfile.TemporaryDirectory(prefix="team-cache-")
        self.addCleanup(cache.cleanup)
        cache_root = Path(cache.name).resolve()
        context = self.permission_context()
        context["sandbox_policy"]["writable_roots"] = [str(cache_root)]
        self.parent([context])
        roots = []
        for key in ("CARGO_HOME", "CARGO_TARGET_DIR", "UV_CACHE_DIR", "npm_config_cache", "GOCACHE", "GRADLE_USER_HOME"):
            directory = cache_root / key
            directory.mkdir()
            self.env[key] = str(directory)
            roots.append(str(directory))
        extra = cache_root / "explicit build output"
        extra.mkdir()
        roots.append(str(extra))
        self.env["PIRA_TEAM_BUILD_ROOTS"] = json.dumps([str(extra), roots[0]])
        unknown = cache_root / "unknown"
        unknown.mkdir()
        self.env["UNRECOGNIZED_OUTPUT_DIR"] = str(unknown)
        self.env["TEAM_EXPECT_BUILD_ROOTS"] = json.dumps(roots)
        self.env["TEAM_FORBIDDEN_BUILD_ROOTS"] = json.dumps([str(unknown)])
        self.env["TEAM_CANDIDATE"] = json.dumps({"format":"json", "content":"invalid json"})
        self.env["TEAM_REPAIRED"] = json.dumps({"format":"json", "content":"{}"})
        first = self.launch("review", "--format", "json")
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        self.assertEqual(self.metadata(receipt)["repairs"], 1)
        self.assertTrue(set(roots) <= set(self.metadata(receipt)["build_roots"]))
        changed = cache_root / "changed cache"
        changed.mkdir()
        self.env["UV_CACHE_DIR"] = str(changed)
        roots.remove(str(cache_root / "UV_CACHE_DIR"))
        roots.append(str(changed))
        self.env["TEAM_EXPECT_BUILD_ROOTS"] = json.dumps(roots)
        resumed = self.access("resume", receipt["run_id"])
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertTrue(set(roots) <= set(self.metadata(receipt)["build_roots"]))

    def test_partial_worker_context_is_rejected(self) -> None:
        self.env["PIRA_TEAM_CHILD"] = "1"
        for op in ("run", "resume", "steer", "interrupt", "read", "path", "wait", "tier", "resolve"):
            with self.subTest(op=op):
                result = subprocess.run([str(self.bin), op], env=self.env, capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("incomplete/malformed Team launch context", result.stderr)
                self.assertFalse((self.root / "logs").exists())

    def test_task_file_and_space_paths(self) -> None:
        task_file = self.root / "review task.txt"
        task_file.write_text("review multiple\nlines")
        cwd = self.root / "source with spaces"
        cwd.mkdir()
        result = subprocess.run(
            [str(self.bin), "run", "--completion-gate", "Report findings and actual checks", "--model", "test-model", "--effort", "high",
             "--store", str(self.root / "logs with spaces"), "--cwd", str(cwd),
             "--task-file", str(task_file)],
            env=self.env, capture_output=True, text=True, timeout=10,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(Path(json.loads(result.stdout)["handoff_path"]).read_text(), "ANSWER review multiple\nlines")

    def test_file_auth_reused_and_detached_on_run_and_resume(self) -> None:
        source = self.root / "original-home/auth.json"
        original = b'{"synthetic": "not-a-real-credential"}'
        source.write_bytes(original)
        self.env["TEAM_TEST_AUTH_SOURCE"] = str(source)
        first = self.launch("review")
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        link = Path(receipt["run_root"]) / "codex-home/auth.json"
        self.assertFalse(link.exists())
        self.assertFalse(link.is_symlink())
        resumed = self.access("resume", receipt["run_id"], "--task", "followup")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertFalse(link.exists())
        self.assertFalse(link.is_symlink())
        self.assertEqual(source.read_bytes(), original)

    def test_empty_codex_home_uses_home_auth_and_detaches_on_startup_failure(self) -> None:
        home = self.root / "synthetic-user-home"
        source = home / ".codex/auth.json"
        source.parent.mkdir(parents=True)
        original = b'{"synthetic": "not-a-real-credential"}'
        source.write_bytes(original)
        import shutil
        shutil.copytree(self.root / "original-home/sessions", home / ".codex/sessions")
        self.env.update(CODEX_HOME="", HOME=str(home), USERPROFILE=str(home),
                        TEAM_TEST_AUTH_SOURCE=str(source), TEAM_BAD_PERMISSION="1")
        # Permission rejection is intentional: validate startup/auth without a paid turn
        # or the live control endpoint required by turn execution.
        result = self.launch("review")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("did not confirm workspace-write", result.stderr)
        run = next(run_directories(self.root / "logs"))
        self.assertEqual((run / "stderr.log").read_text(), "")
        requests = [json.loads(line) for line in (run / "requests.jsonl").read_text().splitlines()]
        self.assertNotIn("turn/start", [r["method"] for r in requests])
        self.assertFalse((run / "codex-home/auth.json").exists())
        self.assertFalse((run / "codex-home/auth.json").is_symlink())
        self.assertEqual(source.read_bytes(), original)

    def test_explicit_api_auth_does_not_link_file_auth(self) -> None:
        (self.root / "original-home/auth.json").write_text("synthetic unused credential")
        self.env["CODEX_API_KEY"] = "synthetic-test-value"
        result = self.launch("review")
        self.assertEqual(result.returncode, 0, result.stderr)

    @unittest.skipUnless(os.name == "posix", "POSIX ownership and permission checks")
    def test_rejects_symlink_and_shared_writable_stores(self) -> None:
        target = self.root / "target"
        target.mkdir()
        store = self.root / "logs"
        store.symlink_to(target, target_is_directory=True)
        result = self.launch("review")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(list(target.iterdir()), [])
        store.unlink()
        store.mkdir(mode=0o700)
        store.chmod(0o777)
        result = self.launch("review")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(list(store.iterdir()), [])
        self.assertEqual(store.stat().st_mode & 0o777, 0o777)
        store.chmod(0o700)
        self.root.chmod(0o777)
        try:
            result = self.launch("review")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("unsafe store ancestor", result.stderr)
            self.assertEqual(list(store.iterdir()), [])
        finally:
            self.root.chmod(0o700)

    @unittest.skipUnless(os.name == "posix", "POSIX signal lifecycle")
    def test_interrupt_reaps_worker_and_cleans_home(self) -> None:
        read_fd, write_fd = os.pipe()
        self.env["TEAM_READY_FD"] = str(write_fd)
        proc = subprocess.Popen([str(self.bin), "run", "--completion-gate", "Report findings and actual checks", "--model", "test-model", "--effort", "high",
            "--store", str(self.root / "logs"), "--cwd", str(self.root), "interrupt"],
            env=self.env, pass_fds=(write_fd,), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        os.close(write_fd)
        try:
            self.assert_worker_ready(proc, read_fd)
            proc.terminate()
            stdout, _ = proc.communicate(timeout=5)
            self.assertNotEqual(proc.returncode, 0)
            self.assertEqual(stdout, "")
            run = next(run_directories(self.root / "logs"))
            self.assertTrue((run / "codex-home").is_dir())
            self.assertFalse((run / "codex-home/auth.json").exists())
            self.assertEqual(json.loads((run / "manifest.json").read_text())["status"], "interrupted")
        finally:
            os.close(read_fd)
            if proc.poll() is None: proc.terminate(); proc.communicate(timeout=5)

    @unittest.skipUnless(os.name == "posix", "POSIX terminal integration")
    def test_terminal_wrapper_exposes_live_control_id(self) -> None:
        import pty
        import re
        import select
        import shutil
        import time
        ctx = shutil.which("pira_ctx")
        if not ctx: self.skipTest("optional PIRA wrapper integration requires pira_ctx")
        master, slave = pty.openpty()
        command = [ctx, "exact", "--store-dir", str(self.root / "ctx-store"),
            "--intent", "Exercise live Team control in a terminal", "--", str(self.bin),
            "run", "--completion-gate", "Report findings and actual checks", "--model", "test-model", "--effort", "high", "--store", str(self.root / "logs"),
            "--cwd", str(self.root), "steerable"]
        proc = subprocess.Popen(command, env=self.env, cwd=self.root, stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        try:
            output = b""
            deadline = time.monotonic() + 5
            while b"pira_team active:" not in output and time.monotonic() < deadline:
                if select.select([master], [], [], .1)[0]:
                    output += os.read(master, 65536)
            self.assertIn(b"pira_team active:", output, output.decode(errors="replace"))
            run_id = re.search(rb"pira_team run_id: ([a-zA-Z0-9_-]+)", output).group(1).decode()
            response = self.access("steer", run_id, "terminal-controlled")
            self.assertEqual(response.returncode, 0, response.stderr)
            # Drain the terminal while waiting: receipts must not block on PTY backpressure.
            deadline = time.monotonic() + 5
            while proc.poll() is None and time.monotonic() < deadline:
                if select.select([master], [], [], .1)[0]:
                    try: output += os.read(master, 65536)
                    except OSError: break
            self.assertEqual(proc.wait(timeout=1), 0, output.decode(errors="replace"))
            self.assertEqual(self.access("read", run_id).stdout, "ANSWER terminal-controlled")
        finally:
            os.close(master)
            if proc.poll() is None: proc.terminate(); proc.wait(timeout=8)

    @unittest.skipUnless(os.name == "posix", "POSIX signal lifecycle")
    def test_signal_cancels_blocked_request_write(self) -> None:
        read_fd, write_fd = os.pipe()
        self.env.update(TEAM_READY_FD=str(write_fd), TEAM_BLOCK_INPUT="1")
        task = self.root / "large-task.txt"
        task.write_text("read-only inspection " * 50000)
        proc = subprocess.Popen([str(self.bin), "run", "--completion-gate", "Report findings and actual checks", "--model", "test-model", "--effort", "high",
            "--store", str(self.root / "logs"), "--cwd", str(self.root), "--task-file", str(task)],
            env=self.env, pass_fds=(write_fd,), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        os.close(write_fd)
        try:
            self.assert_worker_ready(proc, read_fd)
            import time
            run = next(run_directories(self.root / "logs"))
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                path = run / "manifest.json"
                if path.exists() and json.loads(path.read_text()).get("thread_id"): break
                time.sleep(.005)
            self.assertTrue(json.loads((run / "manifest.json").read_text()).get("thread_id"))
            # turn/start writes before checking cancellation; the peer no longer drains stdin.
            proc.terminate()
            out, err = proc.communicate(timeout=8)
            self.assertNotEqual(proc.returncode, 0)
            self.assertFalse(out)
            run = next(run_directories(self.root / "logs"))
            self.assertEqual(json.loads((run / "manifest.json").read_text())["status"], "interrupted")
        finally:
            os.close(read_fd)
            if proc.poll() is None: proc.kill(); proc.communicate(timeout=5)

    def test_repair_rejects_steer_but_accepts_interrupt(self) -> None:
        self.env["TEAM_CANDIDATE"] = self.candidate("[")
        self.env["TEAM_REPAIR_WAIT"] = "1"
        proc = subprocess.Popen([str(self.bin), "run", "--completion-gate", "Report findings and actual checks", "--model", "test-model", "--effort", "high",
            "--store", str(self.root / "logs"), "--cwd", str(self.root), "review"],
            env=self.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            run_id = self.wait_stderr_notice(proc, "pira_team run_id:").strip().split(": ", 1)[1]
            self.wait_stderr_notice(proc, "repair=true")
            self.assertIn("steering unavailable", self.access("steer", run_id, "change evidence").stderr)
            self.assertEqual(self.access("interrupt", run_id).returncode, 0)
            out, err = proc.communicate(timeout=5)
            self.assertNotEqual(proc.returncode, 0)
            self.assertFalse(out)
            manifest = json.loads(self.access("read", run_id, "manifest.json").stdout)
            self.assertEqual(manifest["status"], "interrupted")
            self.assertEqual(manifest["usage"]["input_tokens"], 17)
            self.assertEqual(manifest["repairs"], 1)
        finally:
            if proc.poll() is None: proc.terminate(); proc.communicate(timeout=8)

    @unittest.skipUnless(os.name == "posix", "POSIX lifecycle fixture")
    def test_stalled_cancellation_is_bounded_and_resumable(self) -> None:
        read_fd, write_fd = os.pipe()
        self.env["TEAM_READY_FD"] = str(write_fd)
        self.env["TEAM_IGNORE_INTERRUPT"] = "1"
        proc = subprocess.Popen([str(self.bin), "run", "--completion-gate", "Report findings and actual checks", "--model", "test-model", "--effort", "high",
            "--store", str(self.root / "logs"), "--cwd", str(self.root), "--task", "interrupt"],
            env=self.env, pass_fds=(write_fd,), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        os.close(write_fd)
        try:
            self.assert_worker_ready(proc, read_fd)
            self.wait_stderr_notice(proc, "pira_team active:")
            run = next(run_directories(self.root / "logs"))
            control = subprocess.run([str(self.bin), "interrupt", run.name,
                "--store", str(self.root / "logs")], env=self.env,
                capture_output=True, text=True, timeout=10)
            self.assertNotEqual(control.returncode, 0)  # no acknowledgement was received
            out, err = proc.communicate(timeout=9)
            self.assertNotEqual(proc.returncode, 0, err)
            self.assertFalse(out)
            run = next(run_directories(self.root / "logs"))
            self.assertEqual(json.loads((run / "manifest.json").read_text())["status"], "interrupted")
            self.assertFalse((run / "control.json").exists())
            self.env.pop("TEAM_IGNORE_INTERRUPT")
            self.env.pop("TEAM_READY_FD")
            self.assertEqual(self.access("resume", run.name, "recall").returncode, 0)
        finally:
            os.close(read_fd)
            if proc.poll() is None:
                proc.kill()
                proc.communicate(timeout=5)

    def test_resume_retains_context_revisions_and_profile(self) -> None:
        first = json.loads(self.launch("remember-blue").stdout)
        run = first["run_id"]
        resumed = self.access("resume", run, "recall")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        second = json.loads(resumed.stdout)
        self.assertEqual(self.metadata(second)["revision"], 2)
        self.assertEqual(self.metadata(second)["usage"]["input_tokens"], 34)
        self.assertEqual(self.metadata(second)["revision_usage"]["input_tokens"], 17)
        self.assertTrue(self.metadata(second)["usage_complete"])
        self.assertEqual(json.loads(self.access("read", run).stdout), ["remember-blue", "recall"])
        self.assertEqual(self.access("read", run, str(Path(first["handoff_path"]).relative_to(first["run_root"]))).stdout, "ANSWER remember-blue")
        old = json.loads(self.access("read", run, "revisions/000001/manifest.json").stdout)
        new = json.loads(self.access("read", run, "manifest.json").stdout)
        self.assertEqual(old["revision"], 1)
        self.assertEqual(new["thread_id"], old["thread_id"])
        self.assertEqual(new["profile_sources"], {"model":"run", "effort":"run"})
        self.assertNotEqual(self.access("steer", run, "late").returncode, 0)
        self.assertNotEqual(self.access("interrupt", run).returncode, 0)
        self.assertNotEqual(self.access("resume", run, "--cwd", str(self.root), "bad").returncode, 0)

    def test_resume_keeps_embedded_contract_and_allows_explicit_profile(self) -> None:
        schema = self.root / "schema.json"
        schema.write_text('{"type":"integer"}')
        self.env["TEAM_CANDIDATE"] = self.candidate("1")
        first = json.loads(self.launch("extract", "--format", "json", "--schema", str(schema)).stdout)
        schema.unlink()
        self.env.update(TEAM_EXPECT_MODEL="other", TEAM_EXPECT_EFFORT="low")
        resumed = self.access("resume", first["run_id"], "continue", "--model", "other", "--effort", "low")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.env["TEAM_CANDIDATE"] = self.candidate('"not integer"')
        invalid = self.access("resume", first["run_id"], "continue")
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn("validation failed", invalid.stderr)
        self.assertEqual(self.access("read", first["run_id"], str(Path(first["handoff_path"]).relative_to(first["run_root"]))).stdout, "1")

    def test_legacy_or_orphaned_runs_do_not_resume(self) -> None:
        receipt = json.loads(self.launch("review").stdout)
        manifest_path = Path(receipt["run_root"]) / "manifest.json"
        manifest = json.loads(manifest_path.read_text())
        manifest["status"] = "running"
        manifest_path.write_text(json.dumps(manifest))
        before = manifest_path.read_bytes()
        refused = self.access("resume", receipt["run_id"])
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("refusing automatic replay", refused.stderr)
        self.assertIn("interrupt -r RUN_ID", refused.stderr)
        self.assertEqual(manifest_path.read_bytes(), before)
        manifest["status"] = "completed"
        del manifest["transport"]
        manifest_path.write_text(json.dumps(manifest))
        self.assertIn("legacy ephemeral", self.access("resume", receipt["run_id"]).stderr)
        self.assertEqual(self.access("read", receipt["run_id"]).stdout, "ANSWER review")

    def test_runtime_must_confirm_exact_caller_permissions(self) -> None:
        self.env["TEAM_BAD_PERMISSION"] = "1"
        result = self.launch("review")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("did not confirm workspace-write", result.stderr)
        run = next(run_directories(self.root / "logs"))
        self.assertNotIn('"method":"turn/start"', (run / "requests.jsonl").read_text())

    @unittest.skipUnless(os.name == "posix", "POSIX lifecycle fixture")
    def test_interrupt_is_not_blocked_by_pending_steer_acknowledgement(self) -> None:
        import select
        import time
        read_fd, write_fd = os.pipe()
        self.env.update(TEAM_STALL_STEER="1", TEAM_STEER_READY_FD=str(write_fd))
        proc = subprocess.Popen([str(self.bin), "run", "--completion-gate", "Report actual checks",
            "--model", "test-model", "--effort", "high", "--cwd", str(self.root),
            "--store", str(self.root / "logs"), "--task", "steerable"],
            env=self.env, pass_fds=(write_fd,), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        os.close(write_fd)
        steer = None
        try:
            self.wait_stderr_notice(proc, "pira_team active:")
            endpoints = list((self.root / "logs").glob("*/control.json"))
            self.assertEqual(len(endpoints), 1)
            run = endpoints[0].parent
            steer = subprocess.Popen([str(self.bin), "steer", run.name, "--task", "replacement",
                "--completion-gate", "Replacement reported", "--store", str(self.root / "logs")],
                env=self.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            # Backend receipt, not a timing guess: the steer is in flight without an ACK.
            self.assertTrue(select.select([read_fd], [], [], 5)[0])
            self.assertEqual(os.read(read_fd, 1), b"1")
            result = self.access("interrupt", run.name)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout)["status"], "accepted")
            stdout, stderr = proc.communicate(timeout=8)
            self.assertNotEqual(proc.returncode, 0, stderr)
            self.assertEqual(stdout, "")
            state = json.loads((run / "manifest.json").read_text())
            self.assertEqual(state["status"], "interrupted")
            self.assertEqual(state["task"], "steerable")
            self.assertFalse((run / "control.json").exists())
            stdout, stderr = steer.communicate(timeout=5)
            self.assertNotEqual(steer.returncode, 0)
            self.assertEqual(stdout, "")
            self.assertIn("delivery outcome unknown", stderr)
        finally:
            os.close(read_fd)
            for child in (steer, proc):
                if child is not None:
                    if child.poll() is None:
                        child.terminate()
                    child.communicate(timeout=8)

    @unittest.skipUnless(os.name == "posix", "POSIX stalled-pipe fixture")
    def test_remote_interrupt_stops_backend_that_no_longer_reads_stdin(self):
        import socket
        self.env["TEAM_BLOCK_ACTIVE_INPUT"] = "1"
        proc, run, endpoint = self.start_control_fixture()
        streams = []
        try:
            # Exceed ordinary pipe capacity without exceeding control admission limits.
            # The peer has stopped reading immediately after acknowledging turn/start.
            address, port = endpoint["address"].rsplit(":", 1)
            for _ in range(24):
                stream = socket.create_connection((address, int(port)), timeout=3)
                streams.append(stream)
                frame = {"token": endpoint["token"], "turn_id": endpoint["turn_id"],
                         "operation": "steer", "task": "x" * 60000, "completion_gate": "Report"}
                stream.sendall((json.dumps(frame) + "\n").encode())
            control = subprocess.run([str(self.bin), "interrupt", run.name,
                "--store", str(self.root / "logs")], env=self.env,
                capture_output=True, text=True, timeout=12)
            self.assertNotEqual(control.returncode, 0)  # peer never acknowledged
            self.assertIn("delivery outcome unknown", control.stderr)
            out, err = proc.communicate(timeout=8)
            self.assertNotEqual(proc.returncode, 0, err)
            self.assertEqual(out, "")
            state = json.loads((run / "manifest.json").read_text())
            self.assertEqual(state["status"], "interrupted")
            self.assertEqual(state["task"], "steerable")
            self.assertFalse((run / "control.json").exists())
            self.env.pop("TEAM_BLOCK_ACTIVE_INPUT")
            self.assertEqual(self.access("resume", run.name, "recall").returncode, 0)
        finally:
            for stream in streams:
                stream.close()

    @unittest.skipUnless(os.name == "posix", "POSIX lifecycle fixture")
    def test_interrupt_retains_admission_when_steer_replies_are_saturated(self) -> None:
        import select
        import socket
        read_fd, write_fd = os.pipe()
        self.addCleanup(os.close, read_fd)
        self.env.update(TEAM_STALL_STEER="1", TEAM_STEER_READY_FD=str(write_fd))
        try:
            proc, run, endpoint = self.start_control_fixture(pass_fds=(write_fd,))
        finally:
            os.close(write_fd)
        host, port = endpoint["address"].split(":")
        def request(operation="steer", token=None):
            client = socket.create_connection((host, int(port)), timeout=5)
            self.addCleanup(client.close)
            client.sendall((json.dumps({"token":endpoint["token"] if token is None else token,
                "turn_id":endpoint["turn_id"], "operation":operation,
                "task":"replacement", "completion_gate":"Replacement reported"}) + "\n").encode())
            return client
        clients = []
        for _ in range(64):
            clients.append(request())
            # Ensure every slot represents a delivered, unacknowledged native steer,
            # not requests still queued for processing by the owner.
            self.assertTrue(select.select([read_fd], [], [], 5)[0])
            self.assertEqual(os.read(read_fd, 1), b"1")
        for client, error in [(request(), "too many pending"),
                              (request("interrupt", "bad"), "invalid control capability")]:
            with client.makefile("rb") as stream:
                reply = json.loads(stream.readline())
            self.assertEqual(reply["status"], "rejected")
            self.assertIn(error, reply["error"])
        result = self.access("interrupt", run.name)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["status"], "accepted")
        stdout, stderr = proc.communicate(timeout=8)
        self.assertNotEqual(proc.returncode, 0, stderr)
        self.assertEqual(stdout, "")
        state = json.loads((run / "manifest.json").read_text())
        self.assertEqual(state["status"], "interrupted")
        self.assertEqual(state["task"], "steerable")
        self.assertFalse((run / "control.json").exists())
        for client in clients:
            with client.makefile("rb") as stream:
                reply = json.loads(stream.readline())
            self.assertEqual(reply["status"], "rejected")
            self.assertIn("delivery outcome unknown", reply["error"])

    @unittest.skipUnless(os.name == "posix", "POSIX lifecycle fixture")
    def test_slow_control_frame_has_total_budget_and_does_not_hold_shutdown(self) -> None:
        import socket
        import threading
        proc, run, endpoint = self.start_control_fixture()
        host, port = endpoint["address"].split(":")
        stopped = threading.Event()
        clients = []
        threads = []
        def trickle(client):
            while not stopped.is_set():
                try:
                    client.sendall(b" ")
                except OSError:
                    return
                stopped.wait(.05)
        try:
            client = socket.create_connection((host, int(port)), timeout=5)
            clients.append(client)
            thread = threading.Thread(target=trickle, args=(client,))
            threads.append(thread)
            thread.start()
            # Bytes arrive much faster than the old per-read three-second timeout;
            # only a total assembly budget can reject this unfinished frame.
            with client.makefile("rb") as stream:
                reply = json.loads(stream.readline())
            self.assertEqual(reply["status"], "rejected")
            self.assertIn("control frame assembly timed out", reply["error"])
            # A second unfinished connection must not trap Endpoint::drop while
            # the native turn is ending. Signal cancellation retains normal semantics.
            client = socket.create_connection((host, int(port)), timeout=5)
            clients.append(client)
            client.sendall(b" ")
            thread = threading.Thread(target=trickle, args=(client,))
            threads.append(thread)
            thread.start()
            proc.terminate()
            stdout, stderr = proc.communicate(timeout=2)
            self.assertNotEqual(proc.returncode, 0, stderr)
            self.assertEqual(stdout, "")
            self.assertEqual(json.loads((run / "manifest.json").read_text())["status"], "interrupted")
            self.assertFalse((run / "control.json").exists())
        finally:
            stopped.set()
            for client in clients:
                client.close()
            for thread in threads:
                thread.join(timeout=2)
                self.assertFalse(thread.is_alive())

    @unittest.skipUnless(os.name == "posix", "POSIX lifecycle fixture")
    def test_active_steer_interrupt_and_exclusive_resume(self) -> None:
        import socket
        for operation in ("steer", "interrupt"):
            read_fd, write_fd = os.pipe()
            self.env["TEAM_READY_FD"] = str(write_fd)
            proc = subprocess.Popen([str(self.bin), "run", "--completion-gate", "Report findings and actual checks", "--model", "test-model", "--effort", "high",
                "--store", str(self.root / "logs"), "--cwd", str(self.root), "steerable"],
                env=self.env, pass_fds=(write_fd,), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            os.close(write_fd)
            try:
                self.assert_worker_ready(proc, read_fd)
                # Endpoint creation now precedes schema/startup; wait for the active turn.
                run_id = self.wait_stderr_notice(proc, "pira_team run_id:").strip().split(": ", 1)[1]
                run = self.root / "logs" / run_id
                self.wait_stderr_notice(proc, "pira_team active:")
                endpoint = json.loads((run / "control.json").read_text())
                self.assertIn("active owner", self.access("resume", run_id, "collision").stderr)
                self.assertNotEqual(self.access("read", run_id, "control.json").returncode, 0)
                for token, turn in [("bad", endpoint["turn_id"]), (endpoint["token"], "stale")]:
                    host, port = endpoint["address"].split(":")
                    with socket.create_connection((host, int(port)), 2) as client:
                        client.sendall((json.dumps({"token":token, "turn_id":turn, "operation":"interrupt", "task":""})+"\n").encode())
                        reply = json.loads(client.makefile().readline())
                    self.assertEqual(reply["status"], "rejected")
                extra = ["--task", "changed task", "--completion-gate", "Redirected task reported"] if operation == "steer" else []
                controlled = self.access(operation, run_id, *extra)
                self.assertEqual(controlled.returncode, 0, controlled.stderr)
                self.assertEqual(json.loads(controlled.stdout)["status"], "accepted")
                stdout, stderr = proc.communicate(timeout=5)
                if operation == "steer":
                    self.assertEqual(proc.returncode, 0, stderr)
                    self.assertEqual(Path(json.loads(stdout)["handoff_path"]).read_text(), "ANSWER changed task")
                    state = json.loads((run / "manifest.json").read_text())
                    self.assertEqual(state["completion_gate"], "Redirected task reported")
                    self.assertEqual(state["task"], "changed task")
                    self.assertEqual(self.metadata(json.loads(stdout))["completion_gate"], state["completion_gate"])
                else:
                    self.assertNotEqual(proc.returncode, 0)
                    self.assertEqual(stdout, "")
                    self.assertEqual(json.loads((run / "manifest.json").read_text())["status"], "interrupted")
                self.assertFalse((run / "control.json").exists())
                del self.env["TEAM_READY_FD"]
                resumed = self.access("resume", run_id, "recall")
                self.assertEqual(resumed.returncode, 0, resumed.stderr)
                self.assertIn("steerable", json.loads(self.access("read", run_id).stdout))
            finally:
                os.close(read_fd)
                if proc.poll() is None: proc.terminate(); proc.communicate(timeout=8)


if __name__ == "__main__":
    unittest.main()
