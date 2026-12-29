"""Transparent remote CLI contracts, using only generated sessions/keys and peers.

Set PIRA_TEAM_BIN to a candidate build and run outside native worker ancestry.
Linux uses the real signed endpoint through a local subprocess proxy; macOS uses
a deterministic wire peer because the remote supervisor requires Linux. Neither
mode establishes genuine MAIN identity, real SSH connectivity, or model behavior.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import re
import select
import socket
import subprocess
import sys
import time
import unittest
from urllib.parse import urlsplit

from test_remote_fixture import RemoteFixture, SignedEndpointFixture, wait_for_file


# PIRA: the macOS peer models protocol retention, not backend execution. Run these
# same cases on Linux for real signed endpoint and synthetic backend coverage.
ROUTING_SSH = r'''#!/usr/bin/env python3
import json
import os
from pathlib import Path
import shlex
import socket
import subprocess
import sys

wire = sys.stdin.read()
envelope = json.loads(wire)
grant = envelope["grant"]
trace = Path(os.environ["TEAM_REMOTE_TRACE"])
with trace.open("a", encoding="utf-8") as out:
    out.write(json.dumps({"argv":sys.argv[1:], "wire":wire}) + "\n")
op = grant["op"]
observation = None
steps = trace.with_suffix(".wait.json")
if op == "read" and grant["args"] == ["read"] and steps.exists():
    observation, *remaining = json.loads(steps.read_text())
    if remaining:
        steps.write_text(json.dumps(remaining))
    else:
        steps.unlink()
    if observation in ("reset", "closed", "remote-close", "keepalive", "timeout", "partial", "host-key"):
        if observation == "partial":
            sys.stdout.write('{"version":2')
        sys.stderr.write({
            "reset": "Read from remote host fixture-alias: Connection reset by peer\n",
            "closed": "Connection closed by fixture-alias port 22\n",
            "remote-close": "Connection to fixture-alias closed by remote host.\n",
            "keepalive": "Timeout, server fixture-alias not responding.\n",
            "timeout": "ssh: connect to host fixture-alias port 22: Operation timed out\n",
            "partial": "Connection closed by fixture-alias port 22\n",
            "host-key": "Host key verification failed.\n",
        }[observation])
        sys.exit(255)
    if observation == "barrier":
        with socket.create_connection(tuple(json.loads(os.environ["TEAM_RECOVERY_BARRIER"])), timeout=15) as peer:
            peer.sendall(b"1")
            assert peer.recv(1) == b"1"
    if observation == "protocol":
        print('{"version":1,"ok":true}')
        sys.exit(0)
    if observation == "freshness":
        print(json.dumps({"version":2, "ok":False, "error":"signed grant is expired/not yet valid"}))
        sys.exit(0)
    if observation == "slow-settled":
        import time
        time.sleep(4)
    if observation == "noisy-stall":
        import time
        ready = trace.with_suffix(".retry-pid")
        marker = ready.with_suffix(".tmp")
        marker.write_text(str(os.getpid()))
        marker.replace(ready)
        sys.stderr.write("noisy SSH\n" * 16384 + "last actionable SSH diagnostic\n")
        sys.stderr.flush()
        time.sleep(20)  # fail-safe if the retry deadline regresses
        sys.exit(255)
if op == "read" and grant["args"] == ["goal-target"] and os.environ.get("TEAM_ROUTING_GOAL_TARGET_ENOENT"):
    print(json.dumps({"version":2, "ok":False, "error":"No such file or directory (os error 2)"}))
    sys.exit(0)
drop = os.environ.get("TEAM_ROUTING_DROP", "")
marker = trace.with_name("drop-" + drop)
if op == "submit" and os.environ.get("TEAM_ROUTING_BARRIER"):
    with socket.create_connection(tuple(json.loads(os.environ["TEAM_ROUTING_BARRIER"])), timeout=15) as peer:
        peer.sendall(b"1")
        assert peer.recv(1) == b"1"
if drop == op + "-before" and not marker.exists():
    marker.touch()
    sys.exit(255)
if os.environ["TEAM_ROUTING_MODE"] == "proxy":
    command = shlex.split(sys.argv[-1])
    assert command.pop(0) == "exec", command
    result = subprocess.run(command, input=wire, capture_output=True, text=True,
                            encoding="utf-8", timeout=30)
    stdout, stderr, code = result.stdout, result.stderr, result.returncode
else:
    state_path = trace.with_suffix(".server.json")
    state = json.loads(state_path.read_text()) if state_path.exists() else {"requests":{}, "controls":{}, "runs":{}}
    requests, controls, runs = state["requests"], state["controls"], state["runs"]
    request = grant["request_id"]
    def view(run_id):
        run = runs[run_id]
        return {"request_id":request, "run_id":run_id, "accepted":True,
                "supervisor":"unknown", "operation_result":None if run["manifest"]["status"] == "running" else {"ok":True},
                "manifest":run["manifest"], "notifications":run.get("notifications", []), "control_target":{
                    "revision":run["manifest"]["revision"], "subtree_epoch":0,
                    "control_epoch":"fixture-epoch", "turn_id":"fixture-turn"},
                "accounting_may_be_incomplete":False}
    def task(args):
        return args[args.index("--task") + 1] if "--task" in args else "fixture continuation"
    value, ok = None, True
    if op == "read" and grant["args"] == ["capabilities"]:
        value = {"protocol":2, "scope":"root-main-host-pinned", "capabilities":[
            "signed-delegation", "host-pinned-subteam", "durable-submit", "read", "resume", "steer", "interrupt",
            "goal-control-v1", "goal-target-generation-v1", "worker-notifications-v1", "message-steer-v1"]}
    elif op == "read" and grant["args"][0] == "search":
        from datetime import datetime, timezone
        _, selector, pattern, limit, batch = grant["args"]
        hits = []
        for requested, label in json.loads(batch):
            if requested not in requests:
                continue
            run_id = requests[requested]["run_id"]
            run = runs[run_id]
            m = run["manifest"]
            text = {"input":m["task"], "gate":m.get("completion_gate", ""),
                    "final":run["handoff"], "label":label or ""}[selector]
            if pattern.lower() not in text.lower():
                continue
            at = m.get("revision_started_at_ms")
            hits.append({"run_id":run_id, "label":label,"revision":m["revision"],"status":m["status"],
                         "revision_at":datetime.fromtimestamp(at / 1000, timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z") if at is not None else None,
                         "excerpt":text[:240]})
        hits.sort(key=lambda h: h["run_id"])
        hits.sort(key=lambda h: h["revision_at"] or "", reverse=True)
        value = {"matches":hits[:int(limit)], "has_more":len(hits)>int(limit), "errors":[]}
    elif op == "submit":
        if request in requests:
            retained = requests[request]["envelope"]["grant"]
            payload = lambda g: {k:v for k,v in g.items() if k not in ("issued_at", "expires_at")}
            assert payload(retained) == payload(grant), "retry changed retained operation"
            value = view(requests[request]["run_id"])
        else:
            if grant["args"][0] == "run":
                run_id = "remote-" + grant["nonce"]
                manifest = {"run_id":run_id, "creator_main_session_id":grant["issuer"],
                            "parent_run_id":None, "allow_subteam":"--allow-subteam" in grant["args"], "revision":1,
                            "status":"completed", "task":task(grant["args"])}
                runs[run_id] = {"manifest":manifest, "handoff":"ANSWER " + manifest["task"], "files":{}}
                if os.environ.get("TEAM_RECOVERY_BARRIER"):
                    manifest["status"] = "running"
                    steps.write_text(json.dumps(["barrier"]))
            else:
                assert grant["args"][0] == "resume"
                run_id = requests[grant["run_request"]]["run_id"]
                runs[run_id]["manifest"]["revision"] += 1
                runs[run_id]["manifest"]["task"] = task(grant["args"])
                runs[run_id]["handoff"] = "ANSWER " + task(grant["args"])
            requests[request] = {"envelope":envelope, "run_id":run_id}
            value = view(run_id)
    elif op == "read" and grant["operation_id"] is not None:
        operation = grant["operation_id"]
        value = controls.get(operation, {"operation_id":operation, "status":"not_found"})
    elif op == "read":
        if request not in requests:
            value = {"request_id":request, "accepted":False, "status":"not_found"}
        else:
            run_id = requests[request]["run_id"]
            value = view(run_id)
            if grant["artifact"]:
                value["content"] = runs[run_id]["handoff"]
            elif grant["file"] == "manifest.json":
                value["content"] = json.dumps(runs[run_id]["manifest"], ensure_ascii=False)
            elif grant["file"] is not None:
                value["content"] = runs[run_id]["files"][grant["file"]]
    elif op in ("steer", "interrupt"):
        operation = grant["operation_id"]
        intent = {k:v for k,v in grant.items() if k not in ("issued_at", "expires_at", "nonce", "target")}
        value = {"operation_id":operation, "target":grant["target"], "intent":intent,
                 "result":{"status":"acknowledged", "completion_confirmed":False,
                           "receipt":{"status":"accepted"}}}
        if operation in controls:
            assert controls[operation] == value, "control changed payload or target"
        else:
            controls[operation] = value
            run_id = requests[request]["run_id"]
            if op == "steer" and any(a.startswith("--completion-gate") for a in grant["args"]):
                runs[run_id]["manifest"]["task"] = task(grant["args"])
                runs[run_id]["handoff"] = "ANSWER " + task(grant["args"])
            elif op == "interrupt":
                if runs[run_id]["manifest"]["status"] == "running":
                    runs[run_id]["handoff"] = "INTERRUPTED " + runs[run_id]["manifest"]["task"]
                runs[run_id]["manifest"]["status"] = "interrupted"
    else:
        raise AssertionError("unexpected fixture operation: " + op)
    state_path.write_text(json.dumps(state), encoding="utf-8")
    stdout = json.dumps({"version":2, "ok":ok, "result" if ok else "error":value})
    stderr, code = "", 0
if observation == "running":
    reply = json.loads(stdout)
    result = reply["result"]
    result["manifest"]["status"] = "running"
    result["operation_result"] = None
    stdout = json.dumps(reply)
accepted = code == 0 and json.loads(stdout).get("ok") is True
if accepted and drop == op + "-after" and not marker.exists():
    marker.touch()
    sys.exit(255)
sys.stdout.write(stdout)
sys.stderr.write(stderr)
sys.exit(code)
'''


@unittest.skipUnless(os.name == "posix", "POSIX fake SSH executable")
class RemoteRoutingTests(unittest.TestCase):
    def setUp(self):
        self.proxy = sys.platform == "linux"
        self.f = (SignedEndpointFixture(self, issuer="parent-session") if self.proxy
                  else RemoteFixture(self))
        self.local_store = self.f.root / "local-team-store"
        self.f.env["PIRA_TEAM_DIR"] = str(self.local_store)
        keygen = self.f.keygen()
        self.assertEqual(keygen.returncode, 0, keygen.stderr)
        if self.proxy:
            self.f.enroll(self.f.issuer, self.f.root / "authority")
        transport = self.f.root / "ssh"
        transport.write_text(ROUTING_SSH.replace("#!/usr/bin/env python3", f"#!{sys.executable}"),
                             encoding="utf-8")
        self.f.env["TEAM_ROUTING_MODE"] = "proxy" if self.proxy else "fake"
        self.addCleanup(self.settle_owned)

    def options(self, request_id=None):
        overrides = {}
        if self.proxy:
            overrides = {"remote-user":self.f.endpoint_binding["user"],
                         "remote-exe":self.f.server,
                         "remote-backend":self.f.endpoint_binding["backend"]}
        options = self.f.client_options(request_id or "unused", **overrides)
        if request_id is None:
            index = options.index("--request-id")
            del options[index:index + 2]
        return options

    def launch(self, task="routing fixture λ\nsecond line", *extra):
        return self.f.invoke("run", *self.options(), "--store", self.local_store,
                             "--remote-cwd", self.f.cwd, "--detach", "--model", "test-model",
                             "--effort", "high", "--task", task,
                             "--completion-gate", "Deliver synthetic handoff", *extra)

    def ordinary(self, operation, run, *extra, store=None):
        return self.f.invoke(operation, run, *extra, "--store", store or self.local_store)

    def legacy_launch(self, request_id, task="legacy remote fixture"):
        return self.f.invoke("run", *self.options(request_id),
                             "--remote-cwd", self.f.cwd, "--detach", "--model", "test-model",
                             "--effort", "high", "--task", task,
                             "--completion-gate", "Deliver synthetic handoff")

    def success(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def receipt(self, result):
        value = self.success(result)
        self.assertEqual(set(value), {"run_id", "status", "run_root", "handoff_path"})
        self.assertRegex(value["run_id"], r"^remote-[0-9a-f]{64}$")
        self.assertIsInstance(value["status"], str)
        for key in ("run_root", "handoff_path"):
            path = value[key]
            if path is not None:
                self.assertIsInstance(path, str)
                self.assertTrue(urlsplit(path).scheme and urlsplit(path).netloc, path)
                self.assertFalse(Path(path).is_absolute(), path)
        return value

    def route_path(self, run):
        return self.local_store / ".remote-routes" / run / "route.json"

    def submissions(self):
        return self.f.grants("submit")

    def assert_same_operation(self, first, second):
        # Equivalent current authority can refresh expiry/signature. Allocation
        # nonce, request/control IDs, target epoch and execution payload stay fixed.
        payload = lambda grant: {k:v for k,v in grant.items() if k not in ("issued_at", "expires_at")}
        self.assertEqual(payload(first), payload(second))

    def settled(self, request):
        if self.proxy:
            directory = self.f.store / ".remote-v2" / request
            wait_for_file(directory / "result.json")
            from native_fixture import wait_owner
            wait_owner(directory / "supervisor.lock")

    def settle_owned(self):
        """Release only these generated runs; never use persisted PIDs or real SSH."""
        self.f.env.pop("TEAM_ROUTING_DROP", None)
        self.f.env.pop("TEAM_ROUTING_BARRIER", None)
        if not self.proxy:
            return
        seen = set()
        for request in self.submissions():
            if request["request_id"] in seen:
                continue
            seen.add(request["request_id"])
            directory = self.f.store / ".remote-v2" / request["request_id"]
            if not (directory / "request.json").exists():
                continue
            record = json.loads((directory / "request.json").read_text())
            run = Path(record["run"])
            if not (directory / "result.json").exists():
                if self.route_path(run.name).exists():
                    result = self.ordinary("interrupt", run.name)
                else:
                    result = self.f.invoke("interrupt", *self.options(request["request_id"]),
                                           "--operation-id", "cleanup-" + request["request_id"])
                self.assertEqual(result.returncode, 0, result.stderr)
            self.settled(request["request_id"])
            self.assertTrue((run / "manifest.json").exists())

    def started(self, task="routing fixture", *extra):
        receipt = self.receipt(self.launch(task, *extra))
        request = self.submissions()[-1]
        if task == "steerable" and self.proxy:
            directory = self.f.store / ".remote-v2" / request["request_id"]
            wait_for_file(directory / "stderr.log", lambda p: p.exists()
                          and "pira_team active:" in p.read_text())
        else:
            self.settled(request["request_id"])
        return receipt["run_id"]

    def test_design_selector_is_forwarded_on_run_and_resume_without_task_confusion(self):
        run = self.started("canonical design routing", "--inject-design")
        self.assertIn("--inject-design", self.submissions()[-1]["args"])
        resumed = self.receipt(self.ordinary("resume", run, "--inject-design",
                                           "--task", "--inject-design",
                                           "--completion-gate", "Report checks"))
        self.assertEqual(resumed["run_id"], run)
        grant = self.submissions()[-1]
        self.settled(grant["request_id"])
        self.assertEqual(grant["args"], ["resume", "--inject-design", "--task", "--inject-design",
                                         "--completion-gate", "Report checks"])
        self.receipt(self.ordinary("resume", run))
        self.settled(self.submissions()[-1]["request_id"])
        self.assertEqual(self.submissions()[-1]["args"], ["resume"])
        if self.proxy:
            manifest = self.success(self.ordinary("read", run, "manifest.json"))
            self.assertTrue(manifest["inject_design"])

    def test_selected_fast_is_forwarded_and_resume_preserves_remote_selection(self):
        self.f.local.parent_settings({"service_tier": "priority"})
        run = self.started("selected remote Fast")

        def assert_submission(tier):
            grant = self.submissions()[-1]
            args = grant["args"]
            # CLI overrides win; otherwise the signed caller context supplies selection.
            selected = (args[args.index("--service-tier") + 1] if "--service-tier" in args
                        else (grant["context"].get("service_tier") or "standard"))
            self.assertEqual(selected, tier)

        def assert_backend(tier):
            if self.proxy:
                manifest = self.success(self.ordinary("read", run, "manifest.json"))
                self.assertEqual(manifest["service_tier"], tier)
                requests = [json.loads(line) for line in
                            (Path(manifest["logs"]) / "requests.jsonl").read_text().splitlines()]
                turns = [item for item in requests if item["method"] == "turn/start"]
                self.assertEqual(len(turns), 1)
                self.assertEqual(turns[0]["params"]["serviceTierForTurn"],
                                 "fast" if tier == "fast" else "default")

        assert_submission("fast")
        assert_backend("fast")
        self.f.local.parent_settings({"service_tier": "default"})
        self.receipt(self.ordinary("resume", run))
        self.settled(self.submissions()[-1]["request_id"])
        self.assertNotIn("--service-tier", self.submissions()[-1]["args"])
        assert_backend("fast")
        self.receipt(self.ordinary("resume", run, "--service-tier", "standard"))
        self.settled(self.submissions()[-1]["request_id"])
        assert_submission("standard")
        assert_backend("standard")
        self.f.local.parent_settings({"service_tier": "priority"})
        run = self.started("explicit remote Standard", "--service-tier", "standard")
        assert_submission("standard")
        assert_backend("standard")
        self.f.local.parent([{"sandbox_policy": {"type": "danger-full-access"},
                              "service_tier": "fast"}])
        run = self.started("bare remote context")
        assert_submission("standard")
        assert_backend("standard")
        run = self.started("explicit remote Fast", "--service-tier", "fast")
        assert_submission("fast")
        assert_backend("fast")

    def test_launch_receipt_routes_default_and_manifest_reads_without_remote_options(self):
        task = "literal remote handoff λ\nno extra newline"
        run = self.started(task)
        grant = self.submissions()[0]
        self.assertEqual(run, "remote-" + grant["nonce"])
        self.assertTrue(grant["request_id"])
        self.assertTrue(self.route_path(run).is_file())
        self.assertFalse((self.local_store / run / "manifest.json").exists())
        before = len(self.submissions())
        artifact = self.ordinary("read", run)
        self.assertEqual(artifact.returncode, 0, artifact.stderr)
        self.assertEqual(artifact.stdout.encode("utf-8"), ("ANSWER " + task).encode("utf-8"))
        manifest = self.success(self.ordinary("read", run, "manifest.json"))
        self.assertEqual(manifest["run_id"], run)
        self.assertEqual(manifest["creator_main_session_id"], "parent-session")
        self.assertEqual(manifest["status"], "completed")
        self.assertEqual(len(self.submissions()), before, "read must not start a model turn")

    def test_search_merges_newest_ten_with_projection_route_failures_and_no_fetch_fanout(self):
        remote_ids = [self.started("retained phrase") for _ in range(7)]
        expected = []
        for n, run_id in enumerate(remote_ids):
            at = (n * 2 + 1) * 1000
            if self.proxy:
                path = self.f.store / run_id / "manifest.json"
                manifest = json.loads(path.read_text())
                manifest["revision_started_at_ms"] = at
                path.write_text(json.dumps(manifest))
            else:
                path = self.f.trace.with_suffix(".server.json")
                state = json.loads(path.read_text())
                state["runs"][run_id]["manifest"]["revision_started_at_ms"] = at
                path.write_text(json.dumps(state))
            expected.append((at, run_id))
        for n in range(7):
            run_id = f"local-{n}"
            run = self.local_store / run_id
            run.mkdir(mode=0o700)
            at = n * 2000
            (run / "manifest.json").write_text(json.dumps({"run_id":run_id,
                "creator_main_session_id":"parent-session", "revision":1,"status":"completed",
                "revision_started_at_ms":at,"task":"retained phrase"}))
            expected.append((at, run_id))
        expected.sort(key=lambda pair: (-pair[0], pair[1]))
        before = len(self.f.exchanges())
        submissions = len(self.submissions())
        result = self.success(self.f.invoke("search", "input", "retained phrase"))
        self.assertEqual([h["run_id"] for h in result["matches"]], [p[1] for p in expected[:10]])
        self.assertTrue(result["has_more"])
        self.assertNotIn("incomplete", result)
        self.assertEqual(len(self.f.exchanges()) - before, 1, "one batch, no handoff/manifest fetch fan-out")
        search = self.f.grants("read")[-1]
        self.assertEqual(search["args"][:4], ["search", "input", "retained phrase", "10"])
        self.assertFalse(search["artifact"])
        self.assertIsNone(search["file"])
        projected = self.success(self.f.invoke("search", "input", "retained phrase", "--fields", "run_id"))
        self.assertEqual(projected, {"matches":[{"run_id":h["run_id"]} for h in result["matches"]], "has_more":True})
        all_hits = self.success(self.f.invoke("search", "input", "retained phrase", "--limit", "14"))
        self.assertEqual([h["run_id"] for h in all_hits["matches"]], [p[1] for p in expected])
        self.assertFalse(all_hits["has_more"])
        empty = self.success(self.f.invoke("search", "input", "absent phrase"))
        self.assertEqual(empty, {"matches":[],"has_more":False})
        self.f.env["TEAM_ROUTING_DROP"] = "read-before"
        failed = self.success(self.f.invoke("search", "input", "retained phrase"))
        self.assertTrue(failed["incomplete"])
        self.assertEqual(len(failed["errors"]), 1)
        self.assertEqual({h["run_id"] for h in failed["matches"]}, {f"local-{n}" for n in range(7)})
        self.assertEqual(len(self.submissions()), submissions, "search never submits a model turn")
        self.f.env.pop("TEAM_ROUTING_DROP")
        self.assertEqual(self.success(self.f.invoke("search", "input", "retained phrase", "--store", self.f.root / "empty")),
                         {"matches":[],"has_more":False})

    def test_search_diagnostics_are_scoped_to_successful_batches_of_one_signed_group(self):
        self.f.env["TEAM_ROUTING_MODE"] = "fake"
        first_run = self.receipt(self.launch("retained phrase"))["run_id"]
        original = self.submissions()[0]
        authority = self.f.root / "batch-authority"
        self.success(self.f.invoke("remote-keygen", "--authority-key", authority))
        for n in range(129):
            nonce = f"{n:064x}"
            grant = dict(original, request_id=f"batch-{n}", nonce=nonce)
            route = self.route_path("remote-" + nonce)
            route.parent.mkdir(mode=0o700)
            signature = self.f.sign(grant, authority, SignedEndpointFixture.namespace)
            route.write_text(json.dumps({"version":1, "run_id":route.parent.name,
                "authority":str(authority), "envelope":{"version":2, "grant":grant,
                "signature":signature}}), encoding="utf-8")
            route.chmod(0o600)
        self.f.env.update(TEAM_SEARCH_FIRST_REQUEST=original["request_id"],
                          TEAM_SEARCH_FIRST_RUN=first_run)
        transport = self.f.root / "ssh"
        source = transport.read_text(encoding="utf-8")
        peer = r'''
if op == "read" and grant["args"][0] == "search":
    request, _ = json.loads(grant["args"][4])[0]
    original = request == os.environ["TEAM_SEARCH_FIRST_REQUEST"]
    mode = os.environ["TEAM_SEARCH_DIAGNOSTICS"]
    sys.stderr.write("fixture search banner\n")
    if not original and mode == "oversized":
        sys.stderr.write("x" * 65536 + " end of oversized fixture warning\n")
    if request == "batch-128":
        if mode == "changed":
            sys.stderr.write("changed fixture warning\n")
        if mode == "exit":
            sys.exit(255)
        if mode == "protocol":
            print(json.dumps({"version":2,"ok":False,"error":"fixture failure"}))
            sys.exit(0)
    run_id = os.environ["TEAM_SEARCH_FIRST_RUN"] if original else f"remote-{int(request[6:]):064x}"
    if request == "batch-128" and mode == "provenance":
        run_id = os.environ["TEAM_SEARCH_FIRST_RUN"]
    errors = [{"request_id":request}] if request == "batch-128" and mode == "partial" else []
    hit = {"run_id":run_id, "excerpt":"retained phrase"}
    print(json.dumps({"version":2,"ok":True,"result":{"matches":[hit],
          "has_more":False,"errors":errors}}))
    sys.exit(0)
'''
        transport.write_text(source.replace('op = grant["op"]', 'op = grant["op"]\n' + peer, 1),
                             encoding="utf-8")

        for mode in ("success", "changed", "oversized", "exit", "protocol", "provenance", "partial"):
            with self.subTest(mode=mode):
                self.f.env["TEAM_SEARCH_DIAGNOSTICS"] = mode
                before = len(self.f.grants())
                process = self.f.invoke("search", "input", "retained phrase")
                result = self.success(process)
                grants = self.f.grants()[before:]
                batches = [[request for request, _ in json.loads(g["args"][4])] for g in grants]
                self.assertEqual(batches, [[original["request_id"]],
                    [f"batch-{n}" for n in range(128)], ["batch-128"]])
                self.assertEqual({json.dumps(g["endpoint"], sort_keys=True) for g in grants},
                                 {json.dumps(original["endpoint"], sort_keys=True)})
                failed = mode in ("exit", "protocol", "provenance", "partial")
                expected = {first_run, f"remote-{0:064x}"}
                if not failed or mode == "partial":
                    expected.add(f"remote-{128:064x}")
                self.assertEqual({hit["run_id"] for hit in result["matches"]}, expected)
                self.assertTrue(all(hit["excerpt"] == "retained phrase" for hit in result["matches"]))
                if failed:
                    self.assertTrue(result["incomplete"])
                    self.assertEqual([error["run_ids"] for error in result["errors"]],
                                     [[f"remote-{128:064x}"]])
                else:
                    self.assertNotIn("incomplete", result)
                self.assertEqual(process.stderr.count("fixture search banner\n"), 2 if mode == "success" else 3)
                self.assertEqual(process.stderr.count("changed fixture warning\n"), int(mode == "changed"))
                self.assertEqual(process.stderr.count("x" * 65536 + " end of oversized fixture warning\n"),
                                 2 if mode == "oversized" else 0)

    def test_explicit_request_id_retains_lower_level_structured_transport(self):
        result = self.legacy_launch("legacy-request")
        value = self.success(result)
        self.assertEqual(value["request_id"], "legacy-request")
        self.assertIs(value["accepted"], True)
        run = "remote-" + self.submissions()[0]["nonce"]
        self.assertEqual(value["run_id"], run)
        self.assertTrue(self.route_path(run).is_file())
        self.assertTrue((self.f.state / "legacy-request.json").is_file())
        self.assertFalse((self.f.state / ".remote-routes").exists())
        self.settled("legacy-request")
        read = self.success(self.f.invoke("read", *self.options("legacy-request"), "--artifact"))
        self.assertEqual(read["content"], "ANSWER legacy remote fixture")
        raw = self.ordinary("read", run)
        self.assertEqual(raw.returncode, 0, raw.stderr)
        self.assertEqual(raw.stdout, "ANSWER legacy remote fixture")
        self.assertEqual(self.success(self.ordinary("read", run, "manifest.json"))["run_id"], run)
        before = len(self.f.exchanges())
        resolved = self.receipt(self.f.invoke("resolve", "legacy-request"))
        self.assertEqual(resolved["run_id"], run)
        self.assertEqual(len(self.f.exchanges()), before, "resolve is a local retained-handle lookup")

    def test_public_request_resolution_recovers_legacy_launch_with_no_run_receipt(self):
        for drop in ("submit-before", "submit-after"):
            with self.subTest(drop=drop):
                request = "legacy-lost-" + drop
                self.f.env["TEAM_ROUTING_DROP"] = drop
                first = self.legacy_launch(request, "recover " + request)
                self.assertNotEqual(first.returncode, 0)
                self.assertEqual(first.stdout, "", "structured run receipt was not delivered")
                # Recover using only the caller's known request ID, even if all
                # launch output (including stderr's allocated run ID) was lost.
                before = len(self.f.exchanges())
                resolved = self.receipt(self.f.invoke("resolve", request))
                self.assertEqual(len(self.f.exchanges()), before)
                run = resolved["run_id"]
                initial = next(g for g in self.submissions() if g["request_id"] == request)
                self.assertEqual(run, "remote-" + initial["nonce"])
                self.assertTrue(self.route_path(run).is_file())
                observation = self.ordinary("read", run, "manifest.json")
                if drop == "submit-before":
                    self.assertNotEqual(observation.returncode,0)
                    self.assertIn("never starts work",observation.stderr)
                    self.assertEqual(len([g for g in self.submissions() if g["request_id"]==request]),1)
                    self.receipt(self.ordinary("resume",run,"--detach"))
                self.settled(request)
                raw = self.ordinary("read", run)
                self.assertEqual(raw.returncode, 0, raw.stderr)
                self.assertEqual(raw.stdout, "ANSWER recover " + request)
                attempts = [g for g in self.submissions() if g["request_id"] == request]
                self.assertEqual(len(attempts), 2 if drop == "submit-before" else 1)
                for grant in attempts:
                    self.assert_same_operation(grant, initial)
                self.assertTrue(all(g["args"][0] == "run" for g in self.submissions()))
                self.f.env.pop("TEAM_ROUTING_DROP", None)

    def test_relative_artifact_read_returns_raw_content_not_protocol_json(self):
        run = self.started()
        content = "# Fixture report λ\nraw $HOME; not JSON\nlast line"
        relative = "artifacts/report.md"
        if self.proxy:
            path = self.f.store / run / relative
            path.parent.mkdir(exist_ok=True, mode=0o700)
            path.write_text(content, encoding="utf-8")
            path.chmod(0o600)
        else:
            path = self.f.trace.with_suffix(".server.json")
            state = json.loads(path.read_text())
            state["runs"][run]["files"][relative] = content
            path.write_text(json.dumps(state), encoding="utf-8")
        before = len(self.submissions())
        result = self.ordinary("read", run, relative)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.encode("utf-8"), content.encode("utf-8"))
        request = self.f.grants("read")[-1]
        self.assertEqual(request["file"], relative)
        self.assertIs(request["artifact"], False)
        self.assertEqual(len(self.submissions()), before)

    def test_manifest_preserves_descendant_lifecycle_and_usage_summary(self):
        run = self.started("summary fixture", "--allow-subteam")
        child = "retained-fixture-child"
        usage = {"input_tokens":7, "output_tokens":3}
        expected = {"runs":[{"run_id":child, "status":"completed", "active":False,
                             "usage":usage, "usage_complete":True}],
                    "usage":usage, "usage_complete":True, "interruption_gate":False, "epoch":4}
        # Seed retained topology only; this is summary transport coverage, not a
        # child lifecycle test or a claim of actual delegated worker execution.
        if self.proxy:
            directory = self.f.store / child
            directory.mkdir(mode=0o700)
            manifest = directory / "manifest.json"
            manifest.write_text(json.dumps({"run_id":child, "status":"completed", "usage":usage,
                                            "usage_complete":True, "task":"not descendant content"}),
                                encoding="utf-8")
            manifest.chmod(0o600)
            path = self.f.store / run / "tree.json"
            tree = json.loads(path.read_text())
            tree.update(blocked=False, epoch=4)
            tree["members"][child] = {"active":False, "revision":1, "blocked":False}
            path.write_text(json.dumps(tree), encoding="utf-8")
        else:
            path = self.f.trace.with_suffix(".server.json")
            state = json.loads(path.read_text())
            state["runs"][run]["manifest"]["descendants"] = expected
            path.write_text(json.dumps(state), encoding="utf-8")
        before = len(self.submissions())
        manifest = self.success(self.ordinary("read", run, "manifest.json"))
        self.assertEqual(manifest["run_id"], run)
        self.assertEqual(manifest["creator_main_session_id"], "parent-session")
        self.assertIsNone(manifest["parent_run_id"])
        self.assertIs(manifest["allow_subteam"], True)
        self.assertEqual(manifest["descendants"], expected)
        self.assertEqual(len(self.submissions()), before)

    def test_each_explicit_resume_allocates_next_request_but_reads_do_not(self):
        run = self.started()
        initial = self.submissions()[0]
        for turn in (2, 3):
            result = self.ordinary("resume", run, "--detach", "--task", f"turn {turn}",
                                   "--completion-gate", "Deliver resumed synthetic handoff")
            self.assertEqual(self.receipt(result)["run_id"], run)
            request = self.submissions()[-1]
            self.assertEqual(request["args"][0], "resume")
            self.assertEqual(request["run_request"], initial["request_id"])
            self.settled(request["request_id"])
            manifest = self.success(self.ordinary("read", run, "manifest.json"))
            self.assertEqual(manifest["revision"], turn)
            self.assertEqual(self.ordinary("read", run).stdout, f"ANSWER turn {turn}")
            self.assertEqual(len(self.submissions()), turn)
        self.assertEqual(len({g["request_id"] for g in self.submissions()}), 3)

    def test_remote_path_fails_without_fabricating_local_path_or_starting_turn(self):
        run = self.started()
        before = len(self.submissions())
        result = self.ordinary("path", run, ".")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertRegex(result.stderr.lower(), r"remote.*(path|local)|(path|local).*remote")
        self.assertEqual(len(self.submissions()), before)

    def test_notification_wait_streams_before_settlement_and_reconnect_does_not_duplicate(self):
        run = self.started("notification fixture")
        records = [{"sequence":1, "run_id":run, "revision":1,
                    "manager_session_id":"parent-session", "parent_run_id":None,
                    "worker_supplied":True, "text":"remote pending question λ"}]
        if self.proxy:
            (self.f.store / run / "notifications.json").write_text(json.dumps(records))
        else:
            path = self.f.trace.with_suffix(".server.json")
            state = json.loads(path.read_text())
            state["runs"][run]["notifications"] = records
            path.write_text(json.dumps(state))
        before = len(self.submissions())
        self.script_wait("running", "reset", "running", "completed")
        owner = subprocess.Popen([str(self.f.bin), "wait", run, "--store", str(self.local_store)],
                                 env=self.f.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        def close_client():
            if owner.poll() is None:
                owner.terminate()
            try:
                owner.communicate(timeout=10)
            except subprocess.TimeoutExpired:
                owner.kill()
                owner.communicate(timeout=5)
        self.addCleanup(close_client)
        line = self.f.local.wait_stderr_notice(owner, "pira_team notification (worker-supplied data):")
        self.assertIn("remote pending question λ", line)
        self.assertIsNone(owner.poll())
        self.assertFalse(select.select([owner.stdout], [], [], 0)[0])
        stdout, stderr = owner.communicate(timeout=20)
        self.assertEqual(owner.returncode, 0, stderr)
        self.assertEqual(json.loads(stdout)["status"], "completed")
        self.assertNotIn("remote pending question", stderr)
        self.assertIn("attempted one SSH reconnect", stderr)
        self.assertNotIn("pira_team notification", self.ordinary("wait", run).stderr)
        # Output may have reached a prior client before its cursor was committed.
        route = self.route_path(run).parent
        (route / f"notifications-{run}.json").write_text("0")
        replay = self.ordinary("wait", run)
        self.assertEqual(self.receipt(replay)["status"], "completed")
        self.assertIn("remote pending question", replay.stderr)
        self.assertEqual(len(self.submissions()), before)

    def test_tightened_wait_delivers_pending_notifications_without_controller_writes(self):
        run = self.started("restricted wait fixture")
        records = [{"sequence":1, "run_id":run, "revision":1,
                    "manager_session_id":"parent-session", "parent_run_id":None,
                    "worker_supplied":True, "text":"pending routed wait question"}]
        def retain():
            if self.proxy:
                (self.f.store / run / "notifications.json").write_text(json.dumps(records))
            else:
                path = self.f.trace.with_suffix(".server.json")
                state = json.loads(path.read_text())
                state["runs"][run]["notifications"] = records
                path.write_text(json.dumps(state))
        def snapshot():
            return {str(p.relative_to(self.local_store)):
                    (p.stat().st_mtime_ns, p.read_bytes() if p.is_file() else None)
                    for p in self.local_store.rglob("*")}
        retain()
        submissions = len(self.submissions())
        for policy in (self.f.local.permission_context()["sandbox_policy"], {"type":"read-only"}):
            self.f.local.parent([{"sandbox_policy":policy}])
            before = snapshot()
            for _ in range(2):
                # Repeated live observations within one wait must not duplicate.
                self.script_wait("running", "running", "completed")
                result = self.ordinary("wait", run)
                self.assertEqual(self.receipt(result)["status"], "completed")
                self.assertEqual(result.stderr.count("pending routed wait question"), 1)
                self.assertEqual(snapshot(), before)
                manifest = self.success(self.ordinary("read", run, "manifest.json"))
                self.assertEqual(manifest["revision"], 1)
                self.assertEqual(snapshot(), before)
        self.f.local.parent([{"sandbox_policy":{"type":"danger-full-access"}}])
        result = self.ordinary("wait", run)
        self.receipt(result)
        self.assertIn("pending routed wait question", result.stderr)
        cursor = self.route_path(run).parent / f"notifications-{run}.json"
        self.assertEqual(json.loads(cursor.read_text()), 1)
        result = self.ordinary("wait", run)
        self.receipt(result)
        self.assertNotIn("pending routed wait question", result.stderr)
        records.append({**records[0], "sequence":2, "text":"new routed wait update"})
        retain()
        self.f.local.parent([{"sandbox_policy":{"type":"read-only"}}])
        before = snapshot()
        result = self.ordinary("wait", run)
        self.receipt(result)
        self.assertIn("new routed wait update", result.stderr)
        self.assertNotIn("pending routed wait question", result.stderr)
        self.assertEqual(snapshot(), before)
        self.assertEqual(len(self.submissions()), submissions)

    def test_wait_by_run_id_and_bookmark_observes_without_new_turn(self):
        run = self.started("wait fixture", "--label", "wait-remote")
        before = len(self.submissions())
        for reference in (run, "@wait-remote"):
            with self.subTest(reference=reference):
                receipt = self.receipt(self.ordinary("wait", reference))
                self.assertEqual(receipt["run_id"], run)
                self.assertEqual(receipt["status"], "completed")
        self.assertEqual(len(self.submissions()), before)
        self.assertEqual(self.success(self.ordinary("read", run, "manifest.json"))["revision"], 1)

    def script_wait(self, *steps):
        self.f.trace.with_suffix(".wait.json").write_text(json.dumps(steps))
        return len(self.f.exchanges())

    def assert_wait_frames(self, start, selected, observations):
        frames = self.f.exchanges()[start:]
        envelopes = [json.loads(frame["wire"]) for frame in frames]
        grants = [envelope["grant"] for envelope in envelopes]
        self.assertEqual([grant["args"] for grant in grants],
                         [["capabilities"]] + [["read"]] * observations)
        self.assertEqual(len({tuple(frame["argv"]) for frame in frames}), 1)
        self.assertEqual(len({envelope["signature"] for envelope in envelopes}), len(frames))
        self.assertEqual(len({grant["nonce"] for grant in grants}), len(frames))
        for grant in grants:
            self.assertRegex(grant["nonce"], r"^[0-9a-f]{64}$")
            self.assertNotEqual(grant["nonce"], selected["nonce"])
            self.assertEqual(grant["op"], "read")
            for field in ("request_id", "endpoint", "issuer"):
                self.assertEqual(grant[field], selected[field])
            for field in ("context", "run_request", "operation_id", "file", "cwd", "target"):
                self.assertIsNone(grant[field])
            self.assertFalse(grant["artifact"])

    def test_wait_reconnects_to_same_signed_request_including_accepted_pending_resume(self):
        run = self.started()
        initial = self.submissions()[0]["request_id"]
        for pending in (False, True):
            with self.subTest(pending=pending):
                if pending:
                    self.f.env["TEAM_ROUTING_DROP"] = "submit-after"
                    result = self.ordinary("resume", run, "--detach", "--task", "accepted next turn",
                                           "--completion-gate", "Deliver next fixture")
                    self.f.env.pop("TEAM_ROUTING_DROP")
                    self.assertEqual(result.returncode, 1, result.stderr)
                    resumed = self.submissions()[-1]
                    self.assertEqual(resumed["args"][0], "resume", result.stderr)
                    self.assertNotEqual(resumed["request_id"], initial)
                    self.settled(resumed["request_id"])
                selected = self.submissions()[-1]
                fault = "timeout" if pending else "closed"
                start = self.script_wait("running", fault, "settled")
                result = self.ordinary("wait", run)
                receipt = self.receipt(result)
                self.assertEqual((receipt["run_id"], receipt["status"]), (run, "completed"))
                self.assertIsNone(receipt["run_root"])
                self.assertIsNone(receipt["handoff_path"])
                self.assertIn("attempted one SSH reconnect", result.stderr)
                self.assert_wait_frames(start, selected, 3)

    def test_wait_reconnects_again_after_a_valid_running_observation(self):
        run = self.started()
        selected = self.submissions()[-1]
        start = self.script_wait("running", "remote-close", "running", "keepalive", "slow-settled")
        result = self.ordinary("wait", run)
        receipt = self.receipt(result)
        self.assertEqual((receipt["run_id"], receipt["status"]), (run, "completed"))
        self.assertIsNone(receipt["run_root"])
        self.assertIsNone(receipt["handoff_path"])
        self.assertEqual(result.stderr.count("attempted one SSH reconnect"), 2)
        self.assert_wait_frames(start, selected, 5)

    def test_wait_stops_on_consecutive_drops_or_hard_failure(self):
        run = self.started()
        selected = self.submissions()[-1]
        for steps, message, reconnect in (
            (("running", "reset", "timeout"), "SSH reconnect failed: SSH process failed", True),
            (("running", "partial"), "SSH process failed", False),
            (("running", "host-key"), "Host key verification failed", False),
            (("running", "protocol"), "remote protocol version mismatch", False),
            (("running", "freshness"), "signed grant is expired/not yet valid", False),
            (("reset",), "SSH process failed", False),  # acceptance not yet observed
        ):
            with self.subTest(steps=steps):
                start = self.script_wait(*steps, "settled")
                result = self.ordinary("wait", run)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertEqual(result.stdout, "")
                self.assertIn(message, result.stderr)
                self.assertIn(run, result.stderr)
                self.assertEqual(result.stderr.count("attempted one SSH reconnect"), int(reconnect))
                self.assert_wait_frames(start, selected, len(steps))

        start = self.script_wait("reset", "settled")
        result = self.ordinary("read", run, "manifest.json")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertNotIn("attempted one SSH reconnect", result.stderr)
        self.assert_wait_frames(start, selected, 1)

    def test_wait_reaps_noisy_reconnect_before_draining_a_full_stderr_pipe(self):
        run = self.started()
        start = self.script_wait("running", "reset", "noisy-stall")
        marker = self.f.trace.with_suffix(".retry-pid")
        args = [self.f.bin, "wait", run, "--store", self.local_store]

        def await_condition(predicate, seconds, error):
            deadline = time.monotonic() + seconds
            while not predicate():
                self.assertLess(time.monotonic(), deadline, error)
                time.sleep(0.02)

        reader, writer = os.pipe()
        try:
            os.set_blocking(writer, False)
            for block in (b"x" * 4096, b"x"):
                try:
                    while True:
                        os.write(writer, block)
                except BlockingIOError:
                    pass
            os.set_blocking(writer, True)
            process = subprocess.Popen(args, env=self.f.env, stdout=subprocess.PIPE, stderr=writer)
        except BaseException:
            os.close(reader)
            raise
        finally:
            os.close(writer)
        try:
            await_condition(marker.exists, 6, "full stderr prevented reconnect launch")
            pid = int(marker.read_text())

            def reaped():
                try:
                    os.kill(pid, 0)  # Check only the test peer's liveness; send no signal.
                except ProcessLookupError:
                    return True
                return False

            await_condition(reaped, 14, "full stderr prevented timed SSH cleanup")
            # Only now release the caller's diagnostic backpressure.
            stderr = bytearray()
            while select.select([reader], [], [], 5)[0]:
                chunk = os.read(reader, 65536)
                if not chunk:
                    break
                stderr.extend(chunk)
            stdout, _ = process.communicate(timeout=5)
        finally:
            os.close(reader)
            if process.poll() is None:
                process.kill()
                process.communicate(timeout=5)
        self.assertEqual(process.returncode, 1, stderr[-512:])
        self.assertEqual(stdout, b"")
        self.assertIn(b"SSH reconnect deadline exceeded", stderr)
        self.assertIn(b"SSH diagnostics truncated", stderr)
        self.assertIn(b"last actionable SSH diagnostic", stderr)
        self.assert_wait_frames(start, self.submissions()[-1], 3)

    def test_repeated_ssh_diagnostics_are_concise_but_failures_remain_visible(self):
        self.f.env["TEAM_ROUTING_MODE"] = "fake"
        transport = self.f.root / "ssh"
        source = transport.read_text(encoding="utf-8")
        injection = r'''
sys.stderr.write("synthetic SSH banner\n")
reply = json.loads(stdout)
result = reply["result"]
if result.get("manifest"):
    observations = sum(
        json.loads(entry["wire"])["grant"]["request_id"] == grant["request_id"]
        and json.loads(entry["wire"])["grant"]["args"] == ["read"]
        for entry in map(json.loads, trace.read_text().splitlines())
    )
    if observations < 2:
        result["manifest"]["status"] = "running"
        result["operation_result"] = None
        result["supervisor"] = "live"
    else:
        outcome = os.environ["TEAM_DIAGNOSTIC_OUTCOME"]
        if outcome in ("changed", "failed-distinct"):
            sys.stderr.write("synthetic SSH new diagnostic\n")
        if outcome.startswith("failed"):
            sys.exit(255)
stdout = json.dumps(reply)
'''
        transport.write_text(source.replace("sys.stdout.write(stdout)", injection + "\nsys.stdout.write(stdout)"),
                             encoding="utf-8")
        for outcome in ("success", "changed", "failed-identical", "failed-distinct"):
            with self.subTest(outcome=outcome):
                self.f.env["TEAM_DIAGNOSTIC_OUTCOME"] = outcome
                result = self.f.invoke("run", *self.options(), "--store", self.local_store,
                    "--remote-cwd", self.f.cwd, "--model", "test-model", "--effort", "high",
                    "--task", "diagnostic fixture", "--completion-gate", "Report fixture result")
                if outcome.startswith("failed"):
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("SSH process failed", result.stderr)
                    self.assertIn("observation only; this request did not interrupt the remote worker", result.stderr)
                else:
                    self.assertEqual(self.receipt(result)["status"], "completed")
                self.assertEqual(result.stderr.count("synthetic SSH new diagnostic\n"),
                                 1 if outcome in ("changed", "failed-distinct") else 0)
                self.assertEqual(result.stderr.count("synthetic SSH banner\n"),
                                 1 if outcome == "success" else 2)

    def test_diagnostics_span_routed_resume_controls_and_pending_read_fallback(self):
        self.f.env["TEAM_ROUTING_MODE"] = "fake"
        transport = self.f.root / "ssh"
        source = transport.read_text(encoding="utf-8")
        banner = "fixture routed login diagnostic\n"
        transport.write_text(source.replace("wire = sys.stdin.read()",
            f"sys.stderr.write({banner!r})\nwire = sys.stdin.read()"), encoding="utf-8")
        result = self.launch("diagnostic routing")
        run = self.receipt(result)["run_id"]
        self.assertEqual(result.stderr.count(banner), 1, result.stderr)
        for op, extra in (("resume", ("--task", "next", "--completion-gate", "Return fixture")),
                          ("steer", ("--task", "steered", "--completion-gate", "Return fixture")),
                          ("interrupt", ()), ("wait", ())):
            with self.subTest(operation=op):
                result = self.ordinary(op, run, *extra)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stderr.count(banner), 1, result.stderr)
                json.loads(result.stdout)
        self.f.env["TEAM_ROUTING_DROP"] = "submit-before"
        result = self.ordinary("resume", run, "--detach")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stderr.count(banner), 2, result.stderr)
        before = len(self.submissions())
        # Pending resume was never accepted: observation switches to the initial client.
        result = self.ordinary("read", run, "manifest.json")
        self.assertEqual(self.success(result)["revision"], 2)
        self.assertEqual(result.stderr.count(banner), 1, result.stderr)
        self.assertEqual(len(self.submissions()), before)

    def test_goal_identifies_original_target_observation_enoent_without_submission(self):
        self.f.env["TEAM_ROUTING_MODE"] = "fake"
        run = self.receipt(self.launch("goal diagnostic fixture"))["run_id"]
        before = self.f.grants()
        original = self.submissions()[-1]
        path = self.route_path(run)
        route = path.read_bytes()

        self.f.env["TEAM_ROUTING_GOAL_TARGET_ENOENT"] = "1"
        result = self.ordinary("goal", run, "resume")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, "")
        self.assertIn("remote goal original target observation: No such file or directory (os error 2)",
                      result.stderr)
        grants = self.f.grants()[len(before):]
        self.assertEqual([(g["op"], g["args"]) for g in grants],
                         [("read", ["capabilities"]), ("read", ["goal-target"])])
        for grant in grants:
            for field in ("request_id", "issuer", "endpoint"):
                self.assertEqual(grant[field], original[field])
            self.assertIsNone(grant["context"])
        self.assertEqual(path.read_bytes(), route)
        self.assertFalse(path.with_name("pending-goal.json").exists())

    def test_local_bookmark_routes_read_resume_steer_and_interrupt(self):
        run = self.started("steerable", "--label", "remote λ")
        self.assertEqual(self.success(self.ordinary("read", "@remote λ", "manifest.json"))["run_id"], run)
        self.success(self.ordinary("steer", "@remote λ", "--task", "redirected literal $HOME λ",
                                   "--completion-gate", "Deliver redirected synthetic handoff"))
        self.settled(self.submissions()[-1]["request_id"])
        self.assertEqual(self.ordinary("read", "@remote λ").stdout, "ANSWER redirected literal $HOME λ")
        receipt = self.receipt(self.ordinary("resume", "@remote λ", "--detach", "--task", "steerable",
                                             "--completion-gate", "Deliver resumed synthetic handoff"))
        self.assertEqual(receipt["run_id"], run)
        if self.proxy:
            directory = self.f.store / ".remote-v2" / self.submissions()[-1]["request_id"]
            wait_for_file(directory / "stderr.log", lambda p: p.exists() and "pira_team active:" in p.read_text())
        self.success(self.ordinary("interrupt", "@remote λ"))
        self.settled(self.submissions()[-1]["request_id"])
        self.assertEqual(self.success(self.ordinary("read", run, "manifest.json"))["status"], "interrupted")
        self.assertEqual([g["args"][0] for g in self.submissions()], ["run", "resume"])

    def test_lost_launch_ack_read_observes_one_initial_turn_without_resume(self):
        self.f.env["TEAM_ROUTING_DROP"] = "submit-after"
        first = self.launch("accepted despite dropped ack")
        self.assertNotEqual(first.returncode, 0)
        self.assertIn("unknown", first.stderr.lower())
        grant = self.submissions()[0]
        run = "remote-" + grant["nonce"]
        self.assertIn(run, first.stderr)
        self.assertTrue(self.route_path(run).is_file())
        self.settled(grant["request_id"])
        before = len(self.submissions())
        recovered = self.ordinary("read", run)
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        self.assertEqual(recovered.stdout, "ANSWER accepted despite dropped ack")
        self.assertEqual(self.success(self.ordinary("read", run, "manifest.json"))["revision"], 1)
        self.assertEqual(len(self.submissions()), before)

    def incomplete_parent_tail(self):
        parent=self.f.local.parent([{"sandbox_policy":{"type":"danger-full-access"}}])
        with parent.open("a") as stream:
            stream.write('{"type":')

    def test_incomplete_transcript_allows_remote_read_wait_and_legacy_read_not_execution(self):
        run=self.started("identity-only observation")
        request=self.submissions()[0]["request_id"]
        self.incomplete_parent_tail()
        for operation in ("read","wait"):
            result=self.ordinary(operation,run,*(["manifest.json"] if operation=="read" else []))
            self.assertEqual(result.returncode,0,result.stderr)
        legacy=self.f.invoke("read",*self.options(request))
        self.assertEqual(legacy.returncode,0,legacy.stderr)
        for operation in ("resume","steer"):
            before=len(self.f.exchanges())
            result=self.ordinary(operation,run,"--task","not authorized by partial log","--completion-gate","No launch")
            self.assertNotEqual(result.returncode,0)
            self.assertIn("incomplete record",result.stderr)
            self.assertEqual(len(self.f.exchanges()),before)

    def test_incomplete_transcript_does_not_block_remote_interrupt(self):
        run=self.started("steerable")
        self.incomplete_parent_tail()
        result=self.ordinary("interrupt",run)
        self.assertEqual(result.returncode,0,result.stderr)
        self.settled(self.submissions()[0]["request_id"])
        manifest=self.success(self.ordinary("read",run,"manifest.json"))
        self.assertEqual(manifest["status"],"interrupted")

    @unittest.skipUnless(sys.platform == "linux", "native immutable handoff snapshots")
    def test_large_initial_and_later_handoffs_remain_readable_after_resume(self):
        run=self.started("initial large handoff")
        root=self.f.store/run
        first=json.loads((root/"manifest.json").read_text())
        original="initial λ\n"+"x"*(2*1024*1024)
        (root/first["artifact"]).write_text(original)
        self.receipt(self.ordinary("resume",run,"--task","second handoff","--completion-gate","Return fixture","--detach"))
        self.settled(self.submissions()[-1]["request_id"])
        second=json.loads((root/"manifest.json").read_text())
        later="second λ\n"+"y"*(2*1024*1024)
        (root/second["artifact"]).write_text(later)
        self.receipt(self.ordinary("resume",run,"--task","third handoff","--completion-gate","Return fixture","--detach"))
        self.settled(self.submissions()[-1]["request_id"])
        before=len(self.submissions())
        for artifact,expected in ((first["artifact"],original),(second["artifact"],later)):
            result=self.ordinary("read",run,artifact)
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertEqual(result.stdout,expected)
        self.assertEqual(len(self.submissions()),before)

    def test_read_never_submits_initial_request_rejected_by_capability_negotiation(self):
        ssh=self.f.root/"ssh"
        original=ssh.read_text()
        marker='accepted = code == 0 and json.loads(stdout).get("ok") is True'
        rejection='if op == "read" and grant["args"] == ["capabilities"]:\n    reply=json.loads(stdout)\n    reply["result"]["capabilities"]=[c for c in reply["result"]["capabilities"] if c != "durable-submit"]\n    stdout=json.dumps(reply)\n'
        self.assertIn(marker,original)
        ssh.write_text(original.replace(marker,rejection+marker))
        failed=self.launch("definitively not submitted")
        self.assertNotEqual(failed.returncode,0)
        self.assertIn("no operation submitted",failed.stderr)
        self.assertEqual(self.submissions(),[])
        run=re.search(r"remote-[a-f0-9]{64}",failed.stderr).group()
        ssh.write_text(original)
        for operation in ("read","wait"):
            observed=self.ordinary(operation,run,*(["manifest.json"] if operation=="read" else []))
            self.assertNotEqual(observed.returncode,0)
            self.assertIn("never starts work",observed.stderr)
        self.assertEqual(self.submissions(),[])

    @unittest.skipUnless(sys.platform == "linux", "native chunk endpoint")
    def test_accepted_large_handoff_is_retrieved_without_another_submission(self):
        run=self.started("large handoff fixture")
        manifest=json.loads((self.f.store/run/"manifest.json").read_text())
        artifact=self.f.store/run/manifest["artifact"]
        content="a"*(1024*1024-1)+"λ"+"\x01"*(8*1024*1024-1024*1024-1)
        self.assertEqual(len(content.encode()),8*1024*1024)
        artifact.write_text(content)
        before=len(self.submissions())
        result=self.ordinary("read",run)
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(result.stdout,content)
        self.assertEqual(len(self.submissions()),before)
        chunks=[g for g in self.f.grants("read") if g["args"][0]=="read-chunk"]
        self.assertGreater(len(chunks),1)
        self.assertEqual(chunks[1]["args"][1],str(1024*1024-1))

    def test_unaccepted_launch_read_is_inert_and_explicit_resume_retries_exact_initial_operation(self):
        self.f.env["TEAM_ROUTING_DROP"] = "submit-before"
        first = self.launch("not accepted yet")
        self.assertNotEqual(first.returncode, 0)
        first_wire = [e["wire"] for e in self.f.exchanges()
                      if json.loads(e["wire"])["grant"]["op"] == "submit"][0]
        grant = json.loads(first_wire)["grant"]
        run = "remote-" + grant["nonce"]
        self.assertIn(run, first.stderr)
        # Recovery can precede creation of the remote manifest. Validate the
        # retained submission now, then the read result after endpoint settlement.
        for operation in ("read","wait"):
            observed = self.ordinary(operation,run,*(["manifest.json"] if operation=="read" else []))
            self.assertNotEqual(observed.returncode,0)
            self.assertIn("never starts work", observed.stderr)
        self.assertEqual(len(self.submissions()),1)
        self.receipt(self.ordinary("resume",run,"--detach"))
        wires = [e["wire"] for e in self.f.exchanges()
                 if json.loads(e["wire"])["grant"]["op"] == "submit"]
        self.assertEqual(len(wires), 2)
        self.assert_same_operation(json.loads(wires[0])["grant"], json.loads(wires[1])["grant"])
        self.settled(grant["request_id"])
        self.assertEqual(self.success(self.ordinary("read", run, "manifest.json"))["revision"], 1)
        recovered = self.ordinary("read", run)
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        self.assertEqual(recovered.stdout, "ANSWER not accepted yet")
        self.assertTrue(all(g["args"][0] == "run" for g in self.submissions()))

    def test_unaccepted_launch_recovery_delivers_original_signed_answer(self):
        self.f.env["TEAM_ROUTING_DROP"] = "submit-before"
        task = "signed answer λ"
        first = self.launch(task, "--output", "answer")
        self.assertNotEqual(first.returncode, 0)
        original, = self.submissions()
        run = "remote-" + original["nonce"]
        self.assertIn(run, first.stderr)
        changed = self.ordinary("resume", run, "--output", "artifact")
        self.assertNotEqual(changed.returncode, 0)
        self.assertIn("without changed task/options", changed.stderr)
        self.assertEqual(self.submissions(), [original])

        recovered = self.ordinary("resume", run)
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        self.assertEqual(recovered.stdout, "ANSWER " + task)
        _, replay = self.submissions()
        self.assert_same_operation(original, replay)
        fetch, = [g for g in self.f.grants("read") if g["artifact"]]
        self.assertEqual(fetch["request_id"], original["request_id"])

    def test_initial_recovery_allows_interrupt_while_observing(self):
        self.f.env.update(TEAM_ROUTING_MODE="fake", TEAM_ROUTING_DROP="submit-before")
        task = "concurrent recovery"
        first = self.launch(task, "--output", "answer")
        self.assertNotEqual(first.returncode, 0)
        original, = self.submissions()
        run = "remote-" + original["nonce"]
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen(1)
            listener.settimeout(15)
            env = dict(self.f.env, TEAM_RECOVERY_BARRIER=json.dumps(listener.getsockname()))
            args = [self.f.bin, "resume", run, "--store", self.local_store]
            process = subprocess.Popen(args, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            try:
                with listener.accept()[0] as peer:
                    peer.settimeout(15)
                    self.assertEqual(peer.recv(1), b"1")
                    try:
                        receipt = self.success(self.ordinary("interrupt", run))
                        self.assertEqual(receipt, {"status":"accepted"})
                    finally:
                        peer.sendall(b"1")
                stdout, stderr = process.communicate(timeout=15)
                self.assertEqual(process.returncode, 0, stderr)
            finally:
                if process.poll() is None:
                    process.terminate()
                    process.communicate(timeout=15)
        self.assertEqual(stdout, "INTERRUPTED " + task)
        _, replay = self.submissions()
        self.assert_same_operation(original, replay)
        interrupt, = self.f.grants("interrupt")
        fetch, = [g for g in self.f.grants("read") if g["artifact"]]
        for grant in (interrupt, fetch):
            for key in ("issuer", "request_id", "endpoint"):
                self.assertEqual(grant[key], original[key])

    def test_run_id_is_on_stderr_while_uncertain_submit_is_still_blocked(self):
        self.f.env["TEAM_ROUTING_DROP"] = "submit-before"
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen(1)
            listener.settimeout(15)
            self.f.env["TEAM_ROUTING_BARRIER"] = json.dumps(listener.getsockname())
            args = [str(self.f.bin), "run", *self.options(), "--store", str(self.local_store),
                    "--remote-cwd", str(self.f.cwd), "--detach", "--model", "test-model",
                    "--effort", "high", "--task", "barrier fixture", "--completion-gate", "Deliver fixture"]
            process = subprocess.Popen(args, env=self.f.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            prefix = b""
            try:
                with listener.accept()[0] as peer:
                    peer.settimeout(15)
                    self.assertEqual(peer.recv(1), b"1")
                    try:
                        deadline = time.monotonic() + 10
                        while not re.search(rb"remote-[0-9a-f]{64}", prefix):
                            remaining = deadline - time.monotonic()
                            self.assertGreater(remaining, 0, prefix)
                            self.assertTrue(select.select([process.stderr], [], [], remaining)[0], prefix)
                            chunk = os.read(process.stderr.fileno(), 65536)
                            self.assertTrue(chunk, prefix)
                            prefix += chunk
                    finally:
                        peer.sendall(b"1")
                stdout, stderr = process.communicate(timeout=15)
                self.assertNotEqual(process.returncode, 0, stderr)
                self.assertEqual(stdout, b"")
                run = re.search(rb"remote-[0-9a-f]{64}", prefix).group().decode()
                self.assertEqual(run, "remote-" + self.submissions()[0]["nonce"])
                self.assertTrue(self.route_path(run).is_file())
            finally:
                if process.poll() is None:
                    process.terminate()
                    process.communicate(timeout=15)
                self.f.env.pop("TEAM_ROUTING_BARRIER", None)

    def test_uncertain_resume_reuses_request_and_rejects_changed_pending_payload(self):
        run = self.started()
        self.f.env["TEAM_ROUTING_DROP"] = "submit-before"
        flags = ("--detach", "--task", "same explicit next turn", "--completion-gate", "Deliver next fixture")
        first = self.ordinary("resume", run, *flags)
        self.assertNotEqual(first.returncode, 0)
        pending = self.submissions()[-1]
        before = len(self.submissions())
        changed = self.ordinary("resume", run, "--detach", "--task", "different next turn",
                                "--completion-gate", "Deliver next fixture")
        self.assertNotEqual(changed.returncode, 0)
        self.assertRegex(changed.stderr.lower(), r"pending|payload|intent|different")
        self.assertEqual(len(self.submissions()), before)
        self.assertEqual(self.success(self.ordinary("read", run, "manifest.json"))["revision"], 1)
        self.assertEqual(len(self.submissions()), before, "read must not submit a pending resume")
        raw = self.ordinary("read", run)
        self.assertEqual(raw.returncode, 0, raw.stderr)
        self.assertEqual(raw.stdout, "ANSWER routing fixture")
        self.assertEqual(len(self.submissions()), before, "default read must not submit a pending resume")
        self.assertEqual(self.receipt(self.ordinary("wait", run))["status"], "completed")
        self.assertEqual(len(self.submissions()), before, "wait must not submit a pending resume")
        self.assertEqual(self.receipt(self.ordinary("resume", run, *flags))["run_id"], run)
        self.settled(pending["request_id"])
        attempts = self.submissions()[1:]
        self.assertEqual(len(attempts), 2)
        self.assert_same_operation(attempts[0], attempts[1])
        self.assertEqual(self.success(self.ordinary("read", run, "manifest.json"))["revision"], 2)

    def test_lost_resume_ack_reconciles_without_creating_another_turn(self):
        run = self.started()
        self.f.env["TEAM_ROUTING_DROP"] = "submit-after"
        flags = ("--detach", "--task", "accepted next turn", "--completion-gate", "Deliver next fixture")
        first = self.ordinary("resume", run, *flags)
        self.assertNotEqual(first.returncode, 0)
        pending = self.submissions()[-1]
        self.settled(pending["request_id"])
        self.assertEqual(self.receipt(self.ordinary("resume", run, *flags))["run_id"], run)
        resumes = self.submissions()[1:]
        self.assertTrue(resumes)
        for grant in resumes:
            self.assert_same_operation(grant, pending)
        count = len(self.submissions())
        self.assertEqual(self.success(self.ordinary("read", run, "manifest.json"))["revision"], 2)
        self.assertEqual(self.ordinary("read", run).stdout, "ANSWER accepted next turn")
        self.assertEqual(len(self.submissions()), count)

    def test_uncertain_controls_keep_id_epoch_payload_and_do_not_create_turn(self):
        for operation in ("steer", "interrupt"):
            with self.subTest(operation=operation):
                run = self.started("steerable")
                self.f.env["TEAM_ROUTING_DROP"] = operation + "-before"
                flags = (("--task", "literal changed λ $HOME", "--completion-gate", "Deliver controlled fixture")
                         if operation == "steer" else ())
                first = self.ordinary(operation, run, *flags)
                self.assertNotEqual(first.returncode, 0)
                attempted = self.f.grants(operation)[-1]
                self.assertTrue(attempted["operation_id"])
                self.assertEqual(set(attempted["target"]),
                                 {"revision", "subtree_epoch", "control_epoch", "turn_id"})
                if operation == "steer":
                    before = len(self.f.grants(operation))
                    rejected = self.ordinary(operation, run, "--task", "different pending steer",
                                             "--completion-gate", "Deliver controlled fixture")
                    self.assertNotEqual(rejected.returncode, 0)
                    self.assertEqual(len(self.f.grants(operation)), before)
                count = len(self.submissions())
                self.success(self.ordinary(operation, run, *flags))
                attempts = [g for g in self.f.grants(operation) if g["operation_id"] == attempted["operation_id"]]
                self.assertEqual(len(attempts), 2)
                self.assert_same_operation(attempts[0], attempts[1])
                self.settled(self.submissions()[-1]["request_id"])
                self.assertEqual(len(self.submissions()), count)
                self.f.env.pop("TEAM_ROUTING_DROP", None)

    def test_lost_control_ack_is_observed_without_second_control_effect(self):
        run = self.started("steerable")
        self.f.env["TEAM_ROUTING_DROP"] = "interrupt-after"
        first = self.ordinary("interrupt", run)
        self.assertNotEqual(first.returncode, 0)
        attempted = self.f.grants("interrupt")[-1]
        self.settled(self.submissions()[-1]["request_id"])
        self.success(self.ordinary("interrupt", run))
        self.assertEqual(len(self.f.grants("interrupt")), 1)
        observations = [g for g in self.f.grants("read") if g["operation_id"] == attempted["operation_id"]]
        self.assertTrue(observations)
        self.assertEqual(len(self.submissions()), 1)

    def test_caller_mismatch_cannot_route_by_id_or_bookmark(self):
        run = self.started("caller fixture", "--label", "owned-remote")
        route = self.route_path(run).read_bytes()
        directory = self.f.root / "original-home/sessions/2026/10/01"
        context = {**self.f.local.permission_context(), "sandbox_policy":{"type":"danger-full-access"}}
        (directory / "rollout-another-owner.jsonl").write_text(
            json.dumps({"type":"session_meta", "payload":{"id":"another-owner"}}) + "\n" +
            json.dumps({"type":"turn_context", "payload":context}) + "\n", encoding="utf-8")
        self.f.env["CODEX_THREAD_ID"] = "another-owner"
        before = len(self.f.exchanges())
        for reference in (run, "@owned-remote"):
            with self.subTest(reference=reference):
                result = self.ordinary("read", reference)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
        self.assertEqual(self.route_path(run).read_bytes(), route)
        self.assertEqual(len(self.f.exchanges()), before)

    def test_unknown_or_malformed_routes_fail_closed_without_transport(self):
        unknown = "remote-" + "e" * 64
        before = len(self.f.exchanges())
        rejected = self.ordinary("read", unknown)
        self.assertNotEqual(rejected.returncode, 0)
        self.assertEqual(rejected.stdout, "")
        self.assertEqual(len(self.f.exchanges()), before)
        run = self.started()
        path = self.route_path(run)
        original = path.read_bytes()
        before = len(self.f.exchanges())
        for invalid in (b'{"version":', b"null", b"{}"):
            with self.subTest(invalid=invalid):
                path.write_bytes(invalid)
                try:
                    refused = self.ordinary("read", run)
                    self.assertNotEqual(refused.returncode, 0)
                    self.assertEqual(refused.stdout, "")
                    self.assertEqual(path.read_bytes(), invalid)
                    self.assertEqual(len(self.f.exchanges()), before)
                finally:
                    path.write_bytes(original)

    def test_symlinked_route_file_or_directory_cannot_authorize_transport(self):
        run = self.started()
        path = self.route_path(run)
        original = path.read_bytes()
        target = self.f.root / "outside-route.json"
        target.write_bytes(original)
        before = len(self.f.exchanges())
        path.unlink()
        path.symlink_to(target)
        try:
            rejected = self.ordinary("read", run)
            self.assertNotEqual(rejected.returncode, 0)
            self.assertEqual(rejected.stdout, "")
            self.assertEqual(len(self.f.exchanges()), before)
            self.assertEqual(target.read_bytes(), original)
        finally:
            path.unlink()
            path.write_bytes(original)
            path.chmod(0o600)
        retained = path.parent.with_name(run + "-retained")
        path.parent.rename(retained)
        path.parent.symlink_to(retained, target_is_directory=True)
        try:
            rejected = self.ordinary("read", run)
            self.assertNotEqual(rejected.returncode, 0)
            self.assertEqual(rejected.stdout, "")
            self.assertEqual(len(self.f.exchanges()), before)
        finally:
            path.parent.unlink()
            retained.rename(path.parent)

    def test_local_runs_and_other_stores_do_not_inherit_remote_route(self):
        remote = self.started()
        before = len(self.f.exchanges())
        other = self.f.root / "other-local-store"
        rejected = self.ordinary("read", remote, store=other)
        self.assertNotEqual(rejected.returncode, 0)
        self.assertEqual(rejected.stdout, "")
        self.assertEqual(len(self.f.exchanges()), before)
        result = self.f.local.launch("ordinary local fixture")
        local = self.success(result)
        self.assertEqual(set(local), {"run_id", "status", "run_root", "handoff_path"})
        self.assertTrue(Path(local["run_root"]).is_dir())
        self.assertEqual(Path(local["handoff_path"]).read_text(), "ANSWER ordinary local fixture")
        read = self.f.local.access("read", local["run_id"])
        self.assertEqual(read.returncode, 0, read.stderr)
        self.assertEqual(read.stdout, "ANSWER ordinary local fixture")
        manifest = self.success(self.f.local.access("read", local["run_id"], "manifest.json"))
        self.assertEqual(manifest["run_id"], local["run_id"])
        waited = self.success(self.f.local.access("wait", local["run_id"]))
        self.assertEqual(waited["run_id"], local["run_id"])
        self.assertEqual(waited["status"], "completed")
        self.assertEqual(waited["run_root"], local["run_root"])
        self.assertEqual(len(self.f.exchanges()), before)
        self.assertFalse((self.f.root / "logs/.remote-routes").exists())


if __name__ == "__main__":
    unittest.main()
