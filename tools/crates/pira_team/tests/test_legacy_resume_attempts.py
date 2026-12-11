"""Run with PIRA_TEAM_1742DC1_BIN pointing at an offline build of that checkpoint."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import time
import unittest

from native_fixture import Boundary
from resume_peer_fixture import ResumePeer
from team_fixture import TeamFixture


@unittest.skipUnless(os.environ.get("PIRA_TEAM_1742DC1_BIN"), "requires actual checkpoint 1742dc1")
class LegacyResumeAttempts(unittest.TestCase):
    def exercise(self, boundary, fault, uncertain, damage=None):
        f = TeamFixture(self.addCleanup)
        current = f.bin
        f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
        wire = ResumePeer(f)
        target = {"early": "000002", "repair": "repair", "later-repair":"repair", "stage": "implementation"}[boundary]
        method = fault.split(":")[0]
        if fault in ("lost", "lost-no-journal"):
            f.env["TEAM_DROP_RESUME_IN"] = target
        elif fault == "spawn-fail":
            peer = f.root / "codex"
            anchor = '    fixture["write_schemas"]('
            source = peer.read_text()
            self.assertEqual(source.count(anchor), 1)
            peer.write_text(source.replace(anchor, f"""    if Path.cwd().name == {target!r}:
        Path(__file__).chmod(0o600)
""" + anchor))
        elif fault == "schema-exit":
            peer = f.root / "codex"
            anchor = 'if args[:2] == ["app-server", "generate-json-schema"]:'
            source = peer.read_text()
            self.assertEqual(source.count(anchor), 1)
            peer.write_text(source.replace(anchor, anchor + f"""
    if Path.cwd().name == {target!r}:
        Path(__file__).with_suffix(".schema-exit").write_text(str(Path.cwd()))
        sys.exit(7)
"""))
        elif fault == "read-error":
            peer = f.root / "codex"
            anchor = '    if method == "initialized":'
            source = peer.read_text()
            self.assertEqual(source.count(anchor), 1)
            peer.write_text(source.replace(anchor, f"""    if Path.cwd().name == {target!r} and method == "thread/goal/get":
        send({{"id":request["id"], "error":{{"code":-32603, "message":"fixture read refused"}}}})
        continue
""" + anchor))
        elif fault == "permissions":
            peer = f.root / "codex"
            anchor = '    if method == "initialized":'
            source = peer.read_text()
            self.assertEqual(source.count(anchor), 1)
            peer.write_text(source.replace(anchor, f'''    if Path.cwd().name == {target!r} and method == "thread/resume":
        send({{"id":request["id"],"result":{{"thread":{{"id":params["threadId"]}},"sandbox":dict(expected_sandbox),"approvalPolicy":"on-request"}}}})
        continue
''' + anchor))
        else:
            # Exit after receipt, with no reply. The wire distinguishes a
            # pre-resume initialize failure from a post-confirmation turn failure.
            peer = f.root / "codex"
            anchor = '    if method == "initialized":'
            source = peer.read_text()
            self.assertEqual(source.count(anchor), 1)
            peer.write_text(source.replace(anchor, f"    if Path.cwd().name == {target!r} and method == {method!r}: sys.exit(7)\n" + anchor))
        if boundary == "repair":
            f.env["TEAM_CANDIDATE"] = f.candidate("[")
        result = f.launch("original", *(["--inject-review", "--inject-implement"] if boundary == "stage" else []))
        run, = (f.root / "logs").glob("*/manifest.json")
        run = run.parent
        if boundary in ("early", "later-repair"):
            self.assertEqual(result.returncode, 0, result.stderr)
            if boundary == "later-repair":
                f.env["TEAM_CANDIDATE"] = f.candidate("[")
            result = f.access("resume", run.name, "--task", "replacement", "--completion-gate", "chosen", "--model", "new-model")
        self.assertNotEqual(result.returncode, 0)
        manifest = run / "manifest.json"
        before = json.loads(manifest.read_text())
        if boundary != "early":
            self.assertEqual([a["status"] for a in before["attempts"]],
                             ["checkpoint_validated" if boundary == "stage" else "invalid", "failed"])
        rows = [r for r in wire.rows() if r[0] == target]
        resume = [r for r in rows if r[2] == "thread/resume"]
        self.assertEqual([r[1] for r in resume], (["request"] if fault.startswith("lost") else [] if fault in ("initialize", "read-error", "schema-exit", "spawn-fail") else ["request", "reply"]))
        if resume:
            self.assertEqual(resume[0][4], before["thread_id"])
        if method in ("turn/start", "thread/inject_items"):
            self.assertEqual(resume[1][3:6], [resume[0][3], before["thread_id"], ["never", before["execution_permissions"]["sandbox_policy"]]])
        if fault == "spawn-fail":
            peer.chmod(0o700)
            self.assertEqual(rows, [])
            self.assertIn("launch codex:", before["error"])
            attempt = Path(before["attempts"][-1]["logs"])
            self.assertEqual(json.loads((attempt / "backend-process.json").read_text())["state"], "not_spawned")
            for name in ("stderr.log", "requests.jsonl", "events.jsonl"):
                self.assertEqual((attempt / name).read_bytes(), b"")
        elif fault == "schema-exit":
            self.assertEqual(rows, [])
            self.assertEqual((f.root / "codex.schema-exit").read_text(), before["attempts"][-1]["logs"])
            self.assertIn("native schema generation failed", before["error"])
        elif fault == "read-error":
            self.assertEqual([r[1:3] for r in rows[-2:]], [["request", "thread/goal/get"], ["reply", "thread/goal/get"]])
            self.assertEqual(rows[-2][3], rows[-1][3])
            self.assertIn("fixture read refused", before["error"])
        elif fault == "permissions":
            self.assertEqual(resume[1][5][0], "on-request")
        else:
            self.assertEqual(rows[-1][1:3], ["request", "thread/resume" if fault.startswith("lost") else fault.split(":")[0]])
        attempt = Path(before["attempts"][-1]["logs"])
        if damage == "candidate-output":
            (attempt / "candidate.txt").write_text("model output inconsistent with preflight")
        elif damage == "schema-not-started":
            path = attempt / "schema-process.json"
            record = json.loads(path.read_text())
            self.assertEqual(record["state"], "bound")
            path.write_text(json.dumps({k:v for k,v in record.items() if k.startswith("launcher_")} | {"state":"not_started"}))
        elif damage == "append-dispatch":
            with (attempt / "requests.jsonl").open("a") as out:
                parent = Path(before["attempts"][-2]["logs"])
                start, = [v for v in map(json.loads,(parent/"requests.jsonl").read_text().splitlines()) if v.get("method")=="thread/start"]
                params = dict(start["params"], threadId=before["thread_id"])
                params.pop("ephemeral")
                print(json.dumps({"id":3, "method":"thread/resume","params":params}), file=out)
        elif damage == "duplicate-ack":
            path = attempt / "events.jsonl"
            ack, = [v for v in map(json.loads, path.read_text().splitlines()) if v.get("id") == resume[1][3]]
            ack["result"]["approvalPolicy"] = "on-request"
            with path.open("a") as out:
                print(json.dumps(ack), file=out)
        elif damage == "altered-ack":
            path = attempt / "events.jsonl"
            frames = list(map(json.loads, path.read_text().splitlines()))
            ack, = [v for v in frames if v.get("id") == resume[1][3]]
            self.assertEqual(ack["result"]["approvalPolicy"], "on-request")
            ack["result"]["approvalPolicy"] = "never"
            path.write_text("".join(json.dumps(v)+"\n" for v in frames))
        elif damage == "swapped-phases":
            old_phase = Path(before["attempts"][-2]["logs"]) / "phase.md"
            new_phase = attempt / "phase.md"
            old, new = old_phase.read_bytes(), new_phase.read_bytes()
            self.assertNotEqual(old, new)
            self.assertEqual(old.decode(), before["phase_instructions"])
            new_phase.write_bytes(old)
            old_phase.write_bytes(new)
        elif damage == "unexpected-stderr":
            path = attempt / "stderr.log"
            self.assertFalse(path.exists())
            path.touch()
        elif damage == "missing-stderr":
            (attempt / "stderr.log").unlink()
        elif damage == "nonempty-stderr":
            (attempt / "stderr.log").write_bytes(b"backend output")
        elif damage == "unexpected-rpc":
            (Path(before["attempts"][-1]["logs"]) / "requests.jsonl").write_text('{"id":3,"method":"thread/resume"}\n')
        elif damage:
            attempt = Path(before["attempts"][-1]["logs"])
            requests = attempt / "requests.jsonl"
            events = attempt / "events.jsonl"
            sent = list(map(json.loads, requests.read_text().splitlines()))
            received = list(map(json.loads, events.read_text().splitlines()))
            if fault == "permissions":
                self.assertIn("exact caller permissions", before["error"])
                self.assertNotIn("goal_resume_context", before)
                sent = [v for v in sent if v.get("method") != "thread/resume"]
                received = [v for v in received if v.get("id") in (1, 2)]
                received[-1] = {"id":2, "result":{"goal":{"threadId":"wrong"}}}
            elif damage == "missing-init-request":
                sent = sent[1:]
            elif damage == "incomplete-init-request":
                del sent[0]["params"]["clientInfo"]["version"]
            elif damage == "missing-init-reply":
                received = received[1:]
            elif damage == "incomplete-read-reply":
                received[-1] = {"id":2}
            elif damage == "different-error":
                received[-1]["error"]["message"] = "different failure"
            elif damage == "later-reply":
                received.append({"id":3, "result":{}})
            requests.write_text("".join(json.dumps(v)+"\n" for v in sent))
            events.write_text("".join(json.dumps(v)+"\n" for v in received))
        if fault.endswith("no-journal"):
            attempt = Path(before["attempts"][-1]["logs"])
            (attempt / "requests.jsonl").write_bytes(b'{"id":')

        f.bin = current
        f.env.pop("TEAM_DROP_RESUME_IN", None)
        f.env.pop("TEAM_CANDIDATE", None)
        prior = [p.read_bytes() for p in (manifest, run / "tree.json", wire.path)]
        resumed = f.access("resume", run.name)
        if uncertain:
            self.assertNotEqual(resumed.returncode, 0, resumed.stderr)
            self.assertIn("--task TASK --completion-gate TEXT", resumed.stderr)
            activation = f.access("goal", run.name, "set", "must not activate")
            self.assertIn("--task TASK --completion-gate TEXT", activation.stderr)
            self.assertEqual([p.read_bytes() for p in (manifest, run / "tree.json", wire.path)], prior)
            n = before["revision"] + 1
            self.assertFalse((run / f"revisions/{n:06}").exists())
            clear = f.access("goal", run.name, "clear")
            self.assertEqual(clear.returncode, 0, clear.stderr)
            resumed = f.access("resume", run.name, "--task", "explicit recovery", "--completion-gate", "new gate")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        latest = json.loads(manifest.read_text())
        self.assertEqual(latest["revision"], before["revision"] + 1)
        self.assertEqual(latest["model"], "new-model" if boundary == "later-repair" else "test-model")

    def test_schema_and_dispatch_contradictions(self):
        cases = [("schema-exit", "candidate-output"), ("read-error", "candidate-output"), ("schema-exit", "schema-not-started"), ("read-error", "schema-not-started"),
                 ("read-error", "append-dispatch"), ("turn/start", "duplicate-ack")]
        if os.name == "posix":
            cases.append(("spawn-fail", "schema-not-started"))
        for fault, damage in cases:
            with self.subTest(fault=fault, damage=damage):
                self.exercise("stage", fault, True, damage)

    def test_completed_and_prior_attempts_require_consistent_evidence(self):
        for staged, damage in [(False, "reply"), (False, "binding"), (False, "reply-order"), (False, "wrong-turn"), (False, "substitute-turn"), (False, "duplicate-kickoff"), (True, "reply"), (True, "phase-permissions"), (True, "reused-process")]:
            with self.subTest(staged=staged, damage=damage):
                f = TeamFixture(self.addCleanup)
                current = f.bin
                f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
                wire = ResumePeer(f)
                if staged:
                    f.env["TEAM_DROP_RESUME_IN"] = "implementation"
                result = f.launch("original", *(["--inject-review", "--inject-implement"] if staged else []))
                self.assertEqual(result.returncode == 0, not staged, result.stderr)
                latest, = (f.root / "logs").glob("*/manifest.json")
                run = latest.parent
                old = json.loads(latest.read_text())
                self.assertEqual(old["attempts"][0]["status"], "checkpoint_validated" if staged else "validated")
                rows = [r for r in wire.rows() if r[0] == run.name and r[2] == "thread/start"]
                self.assertEqual([r[1] for r in rows], ["request", "reply"])
                self.assertEqual(rows[1][4:6], [old["thread_id"], ["never", old["execution_permissions"]["sandbox_policy"]]])
                if damage == "reply":
                    path = run / "events.jsonl"
                    frames = list(map(json.loads, path.read_text().splitlines()))
                    ack, = [v for v in frames if v.get("id") == rows[0][3]]
                    ack["result"]["approvalPolicy"] = "on-request"
                    path.write_text("".join(json.dumps(v)+"\n" for v in frames))
                elif damage == "phase-permissions":
                    path = run / "phase.md"
                    lines = path.read_text().splitlines(keepends=True)
                    idx, = [i for i, line in enumerate(lines) if line.startswith("{") and '"handoff_path"' in line]
                    contract = json.loads(lines[idx])
                    contract["execution_permissions"]["approval_policy"] = "on-request"
                    lines[idx] = json.dumps(contract)+"\n"
                    path.write_text("".join(lines))
                elif damage in ("wrong-turn", "substitute-turn"):
                    path = run / "events.jsonl"
                    frames = list(map(json.loads, path.read_text().splitlines()))
                    done, = [v for v in frames if v.get("method")=="turn/completed"]
                    done["params"]["turn"]["id"] = "not-the-started-turn"
                    if damage == "substitute-turn":
                        frames.insert(frames.index(done), {"method":"turn/started", "params":{
                            "threadId":old["thread_id"], "turn":{"id":"not-the-started-turn","status":"inProgress"}}})
                    path.write_text("".join(json.dumps(v)+"\n" for v in frames))
                elif damage == "duplicate-kickoff":
                    path = run / "events.jsonl"
                    frames = list(map(json.loads, path.read_text().splitlines()))
                    kickoff, = [v for v in frames if "turn" in v.get("result", {})]
                    frames.insert(frames.index(kickoff), {"id":kickoff["id"], "error":{"code":-1,"message":"rejected"}})
                    path.write_text("".join(json.dumps(v)+"\n" for v in frames))
                elif damage == "reply-order":
                    path = run / "events.jsonl"
                    frames = list(map(json.loads, path.read_text().splitlines()))
                    frames[0], frames[1] = frames[1], frames[0]
                    path.write_text("".join(json.dumps(v)+"\n" for v in frames))
                elif damage == "reused-process":
                    path = run / "schema-process.json"
                    record = json.loads(path.read_text())
                    peer = json.loads((run / "backend-process.json").read_text())
                    for k in ("backend_pid", "backend_birth"):
                        record[k] = peer[k]
                    path.write_text(json.dumps(record))
                else:
                    path = run / "backend-process.json"
                    record = json.loads(path.read_text())
                    self.assertTrue(record["rpc_ready"])
                    record["rpc_ready"] = False
                    path.write_text(json.dumps(record))
                f.bin = current
                tracked = [latest, run / "tree.json", wire.path]
                before = [p.read_bytes() for p in tracked]
                bare = f.access("resume", run.name)
                self.assertIn("--task TASK", bare.stderr)
                explicit = f.access("resume", run.name, "--task", "chosen")
                self.assertIn("no confirmed --model", explicit.stderr)
                self.assertEqual([p.read_bytes() for p in tracked], before)
                self.assertFalse((run / "revisions/000002").exists())

    def test_latest_cannot_replace_settled_authority(self):
        for field in ("confirmed_context_revision", "effort", "allow_subteam", "runtime"):
            with self.subTest(field=field):
                f = TeamFixture(self.addCleanup)
                current = f.bin
                f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
                wire = ResumePeer(f)
                lost = field == "confirmed_context_revision"
                if lost:
                    f.env["TEAM_DROP_RESUME_IN"] = "implementation"
                result = f.launch("original", *(["--inject-review", "--inject-implement"] if lost else []))
                self.assertEqual(result.returncode == 0, not lost, result.stderr)
                latest, = (f.root / "logs").glob("*/manifest.json")
                run = latest.parent
                path = run / "runtime.json" if field == "runtime" else latest
                record = json.loads(path.read_text())
                key, value = ("revision", 2) if field == "runtime" else (field, {
                    "confirmed_context_revision":1, "effort":"low", "allow_subteam":True}[field])
                self.assertNotEqual(record.get(key), value)
                record[key] = value
                path.write_text(json.dumps(record))
                f.bin = current
                tracked = [latest, run / "tree.json", wire.path]
                before = [p.read_bytes() for p in tracked]
                denied = f.access("resume", run.name)
                self.assertIn("settled revision", denied.stderr)
                self.assertEqual([p.read_bytes() for p in tracked], before)
                self.assertFalse((run / "revisions/000002").exists())

    def test_old_duplicate_turns_and_live_pending_successor(self):
        for mode in ("gap", "active", "set", "edit"):
            with self.subTest(mode=mode):
                f = TeamFixture(self.addCleanup)
                current = f.bin
                f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
                wire = ResumePeer(f)
                if mode in ("gap", "active"):
                    f.env.update(TEAM_GOAL_MODE="continue", TEAM_REPEAT_TURN_EVENTS=mode)
                    result = f.launch("proof with repeated notifications")
                    self.assertEqual(result.returncode, 0, result.stderr)
                    run = Path(json.loads(result.stdout)["run_root"])
                    self.assertEqual(result.stderr.count("pira_team native continuation:"), 1)
                    self.assertEqual(f.access("read", run.name).stdout, "ANSWER goal final")
                else:
                    f.env.update(TEAM_GOAL_SUCCESSOR_BEFORE_ACK="1", TEAM_GOAL_HOLD_SUCCESSOR="1")
                    owner, run, _ = f.start_control_fixture()
                    result = f.access("goal", run.name, mode, "native upsert continuation")
                    receipt = json.loads(result.stdout)
                    self.assertEqual(receipt["status"], "accepted")
                    f.wait_stderr_notice(owner, "pira_team native continuation:")
                    self.assertIsNone(owner.poll())
                    self.assertEqual(f.access("interrupt", run.name).returncode, 0)
                    owner.communicate(timeout=8)
                    frames = [json.loads(v) for v in (run / "events.jsonl").read_text().splitlines()]
                    started, = [i for i,v in enumerate(frames) if v.get("method") == "turn/started"]
                    ack, = [i for i,v in enumerate(frames) if v.get("id") == receipt["request_id"]]
                    self.assertLess(started, ack)
                    self.assertNotIn("thread/goal/updated", [v.get("method") for v in frames[:ack]])
                self.assertEqual(sum(r[1:3] == ["request","turn/start"] for r in wire.rows()), 1)
                f.bin = current
                for k in ("TEAM_GOAL_MODE", "TEAM_REPEAT_TURN_EVENTS", "TEAM_GOAL_HOLD_SUCCESSOR",
                          "TEAM_GOAL_SUCCESSOR_BEFORE_ACK"):
                    f.env.pop(k, None)
                if mode == "edit":
                    # A retained receipt cannot certify an unrelated outgoing objective.
                    journal = run / "requests.jsonl"
                    saved = journal.read_bytes()
                    frames = [json.loads(v) for v in saved.splitlines()]
                    upsert, = [v for v in frames if v.get("method") == "thread/goal/set"]
                    upsert["params"]["objective"] = "unrelated"
                    journal.write_text("".join(json.dumps(v)+"\n" for v in frames))
                    tracked = [run/"manifest.json", run/"tree.json", wire.path]
                    unchanged = [p.read_bytes() for p in tracked]
                    self.assertIn("--task TASK", f.access("resume", run.name).stderr)
                    self.assertEqual([p.read_bytes() for p in tracked], unchanged)
                    self.assertFalse((run/"revisions/000002").exists())
                    journal.write_bytes(saved)
                # The old live fixture leaves an active goal. Native resume,
                # not a replacement kickoff, owns its next turn.
                f.env["TEAM_GOAL_MODE"] = "resume"
                args = ("--task", "explicit with confirmed defaults") if mode == "gap" else ()
                result = f.access("resume", run.name, *args)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual([r[5] for r in wire.rows() if r[:3] == ["000002","request","thread/resume"]], ["test-model"])

    def test_live_goal_read_interleaved_with_tier_change(self):
        for missing in (False, True):
            with self.subTest(missing_requests=missing):
                f = TeamFixture(self.addCleanup)
                current = f.bin
                f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
                wire = ResumePeer(f)
                boundary = Boundary()
                self.addCleanup(boundary.close)
                f.env.update(boundary.environment, TEAM_PAUSE_AT="clear-read",
                             TEAM_GOAL_SUCCESSOR_BEFORE_ACK="1", TEAM_GOAL_HOLD_SUCCESSOR="1")
                peer = f.root / "codex"
                src = peer.read_text()
                anchor = '    if method == "initialized":'
                self.assertEqual(src.count(anchor), 1)
                peer.write_text(src.replace(anchor,
                    '    if method == "thread/goal/get" and state.get("goal"): pause_at("clear-read")\n' + anchor))
                owner, run, _ = f.start_control_fixture()
                self.assertEqual(f.access("goal", run.name, "set", "old objective").returncode, 0)
                requests = run / "requests.jsonl"
                with ThreadPoolExecutor(2) as pool:
                    clear = pool.submit(f.access, "goal", run.name, "clear")
                    boundary.reached()
                    try:
                        tier = pool.submit(f.access, "tier", run.name, "fast")
                        deadline = time.monotonic() + 2
                        while b'"turn/settings/update"' not in requests.read_bytes():
                            self.assertLess(time.monotonic(), deadline, "tier not sent during read")
                            time.sleep(.01)
                    finally:
                        boundary.release()
                    self.assertEqual(json.loads(tier.result().stdout)["publication"], "applied")
                    receipt = json.loads(clear.result().stdout)
                    self.assertEqual(receipt["status"], "accepted")
                self.assertEqual(f.access("interrupt", run.name).returncode, 0)
                owner.communicate(timeout=8)
                rows = [r for r in wire.rows() if r[1] == "request"]
                self.assertEqual([(r[3], r[2]) for r in rows[-6:]], [
                    (5,"thread/goal/get"), (6,"thread/goal/set"), (7,"thread/goal/get"),
                    (8,"turn/settings/update"), (9,"thread/goal/clear"), (10,"turn/interrupt")])
                self.assertEqual(receipt["request_id"], 9)
                events = run / "events.jsonl"
                data = events.read_bytes()
                end = receipt["events_offset"]
                before = data[:end].splitlines(keepends=True)
                read = json.loads(before[-1])
                self.assertEqual(read["id"], 7)
                self.assertEqual(read["result"]["goal"]["threadId"], rows[-2][4])
                peer.write_text(src)
                for k in ("TEAM_PAUSE_AT", "TEAM_GOAL_SUCCESSOR_BEFORE_ACK", "TEAM_GOAL_HOLD_SUCCESSOR"):
                    f.env.pop(k)
                f.bin = current
                # Preserve the receipt and its offset; contradict only the read evidence.
                if missing:
                    requests.unlink()
                    # Same byte size: the authenticated snapshot is still at the
                    # offset but its ID now belongs to the earlier set mutation.
                    altered = before[-1].replace(b'"id": 7', b'"id": 6', 1)
                    self.assertNotEqual(altered, before[-1])
                    path, original = events, data
                    events.write_bytes(b"".join(before[:-1]) + altered + data[end:])
                else:
                    path, original = requests, requests.read_bytes()
                    frames = [json.loads(v) for v in original.splitlines()]
                    get, = [v for v in frames if v.get("id") == 7]
                    get["params"]["threadId"] = "other-thread"
                    requests.write_text("".join(json.dumps(v)+"\n" for v in frames))
                tracked = [run/"manifest.json", run/"tree.json", wire.path]
                unchanged = [p.read_bytes() for p in tracked]
                self.assertIn("--task TASK", f.access("resume", run.name).stderr)
                self.assertEqual([p.read_bytes() for p in tracked], unchanged)
                self.assertFalse((run/"revisions/000002").exists())
                path.write_bytes(original)
                result = f.access("resume", run.name)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual([r[5] for r in wire.rows() if r[:3] == ["000002","request","thread/resume"]], ["test-model"])

    def test_archived_turn_control_and_preflight_boundaries(self):
        for mode in ("early-start", "set-clear", "refusal", "read-timeout"):
            with self.subTest(mode=mode):
                f = TeamFixture(self.addCleanup)
                current = f.bin
                f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
                wire = ResumePeer(f)
                peer = f.root / "codex"
                original = peer.read_text()
                if mode == "set-clear":
                    f.env.update(TEAM_GOAL_SUCCESSOR_BEFORE_ACK="1", TEAM_GOAL_HOLD_SUCCESSOR="1")
                    owner, run, _ = f.start_control_fixture()
                    for args in (("set", "archived upsert"), ("clear",)):
                        result = f.access("goal", run.name, *args)
                        self.assertEqual(json.loads(result.stdout)["status"], "accepted", result.stderr)
                    self.assertEqual(f.access("interrupt", run.name).returncode, 0)
                    owner.communicate(timeout=8)
                    path = run / "controls.jsonl"
                elif mode == "read-timeout":
                    run = Path(json.loads(f.launch("original").stdout)["run_root"])
                    anchor = '    if method == "initialized":'
                    self.assertEqual(original.count(anchor), 1)
                    peer.write_text(original.replace(anchor,
                        '    if Path.cwd().name == "000002" and method == "thread/goal/get": continue\n' + anchor))
                    result = f.access("goal", run.name, "set", "never delivered")
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("mutation not sent", result.stderr)
                    rows = [r[2] for r in wire.rows() if r[:2] == ["000002","request"]]
                    self.assertEqual(rows, ["initialize","initialized","thread/goal/get"])
                    path = run / "revisions/000002/requests.jsonl"
                else:
                    if mode == "early-start":
                        anchor = '    if method == "turn/start" and os.environ.get("TEAM_BURST_AT") == "before-ack":'
                        self.assertEqual(original.count(anchor), 1)
                        peer.write_text(original.replace(anchor,
                            '    if method == "turn/start": notify("turn/started", {"turn":{"id":active,"status":"inProgress"}})\n' + anchor))
                    else:
                        f.env["TEAM_PARTIAL_FAILURE"] = "after-refusal"
                    result = f.launch("original")
                    self.assertEqual(result.returncode == 0, mode == "early-start", result.stderr)
                    latest, = (f.root / "logs").glob("*/manifest.json")
                    run = latest.parent
                    path = run / ("events.jsonl" if mode == "early-start" else "requests.jsonl")
                peer.write_text(original)
                for key in ("TEAM_GOAL_SUCCESSOR_BEFORE_ACK", "TEAM_GOAL_HOLD_SUCCESSOR", "TEAM_PARTIAL_FAILURE"):
                    f.env.pop(key, None)
                latest = run / "manifest.json"
                state = json.loads(latest.read_text())
                n = state["revision"] + 1
                saved = path.read_bytes()
                frames = [json.loads(v) for v in saved.splitlines()]
                if mode == "early-start":
                    start, = [v for v in frames if v.get("method") == "turn/started"]
                    ack, = [v for v in frames if "turn" in v.get("result", {})]
                    self.assertLess(frames.index(start), frames.index(ack))
                    self.assertEqual(start["params"]["turn"]["id"], ack["result"]["turn"]["id"])
                    start["params"]["turn"]["id"] = "unrelated"
                elif mode == "set-clear":
                    receipts = [v["response"] for v in frames if v.get("operation") == "goal"]
                    self.assertEqual([r["action"] for r in receipts], ["set","clear"])
                    self.assertEqual(state["goal_control_receipt"], receipts[-1])
                    self.assertEqual(receipts[0]["goal"]["objective"], "archived upsert")
                    receipts[0]["goal"]["objective"] = "not the received goal"
                elif mode == "refusal":
                    self.assertEqual(state["error"], "unexpected approval/tool request refused")
                    request, = [r for r in wire.rows() if r[2] == "item/tool/request"]
                    self.assertEqual(request[1], "event")
                    server, = [v for v in map(json.loads,(run/"events.jsonl").read_bytes().splitlines()) if v.get("method") == "item/tool/request"]
                    self.assertEqual(frames[-1]["id"], server["id"])
                    self.assertEqual(frames[-1]["error"]["code"], -32601)
                    frames[-1]["id"] = "other-server-request"
                else:
                    self.assertTrue(state["native_goal_only"])
                    self.assertEqual(frames[-1]["params"]["threadId"], state["thread_id"])
                    frames[-1]["params"]["threadId"] = "wrong-thread"
                path.write_text("".join(json.dumps(v)+"\n" for v in frames))
                f.bin = current
                tracked = [latest, run / "tree.json", wire.path]
                before = [p.read_bytes() for p in tracked]
                denied = f.access("resume", run.name)
                self.assertIn("--task TASK", denied.stderr)
                self.assertEqual([p.read_bytes() for p in tracked], before)
                self.assertFalse((run / f"revisions/{n:06}").exists())
                path.write_bytes(saved)
                result = f.access("resume", run.name)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual([r[5] for r in wire.rows() if r[:3] == [f"{n:06}","request","thread/resume"]], ["test-model"])

    def test_cold_native_resume_without_full_outgoing_journal(self):
        for prefix in (None, "initialize", "thread/goal/set", "fresh-read"):
            with self.subTest(prefix=prefix):
                f = TeamFixture(self.addCleanup)
                current = f.bin
                f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
                wire = ResumePeer(f)
                first = f.launch("initial")
                run = Path(json.loads(first.stdout)["run_root"])
                f.env["TEAM_GOAL_MODE"] = "resume"
                result = f.access("goal", run.name, "set", "cold activation")
                self.assertEqual(result.returncode, 0, result.stderr)
                receipt = json.loads(result.stdout)
                journal = run / "revisions/000002/requests.jsonl"
                rows = journal.read_bytes().splitlines(keepends=True)
                frames = [json.loads(v) for v in rows]
                resume, = [v for v in frames if v["method"] == "thread/resume"]
                self.assertGreater(resume["id"], 3)
                ack, = [r for r in wire.rows() if r[:3] == ["000002","reply","thread/resume"]]
                self.assertEqual(ack[3:5], [resume["id"], json.loads((run/"manifest.json").read_text())["thread_id"]])
                self.assertEqual(frames[frames.index(resume)-1]["method"], "thread/goal/get")
                if prefix is None:
                    journal.unlink()
                else:
                    pos = frames.index(resume)-1 if prefix == "fresh-read" else next(
                        i for i,v in enumerate(frames) if v["method"] == prefix)
                    journal.write_bytes(b"".join(rows[:pos+1]) + b'{"id":')
                f.bin = current
                f.env.pop("TEAM_GOAL_MODE")
                if prefix is None:
                    # The retained receipt alone cannot substitute for its wire ACK.
                    events = journal.with_name("events.jsonl")
                    saved = events.read_bytes()
                    altered = [json.loads(v) for v in saved.splitlines()]
                    mutation, = [v for v in altered if v.get("id") == receipt["request_id"]]
                    mutation["result"]["goal"]["objective"] = "unrelated"
                    events.write_text("".join(json.dumps(v)+"\n" for v in altered))
                    tracked = [run/"manifest.json", run/"tree.json", wire.path]
                    unchanged = [p.read_bytes() for p in tracked]
                    self.assertIn("--task TASK", f.access("resume", run.name).stderr)
                    self.assertEqual([p.read_bytes() for p in tracked], unchanged)
                    self.assertFalse((run/"revisions/000003").exists())
                    events.write_bytes(saved)
                result = f.access("resume", run.name)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual([r[5] for r in wire.rows() if r[:3] == ["000003","request","thread/resume"]], ["test-model"])

    def test_staged_ordinary_and_active_native_continuations(self):
        for native in (False, True):
            with self.subTest(native=native):
                f = TeamFixture(self.addCleanup)
                current = f.bin
                f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
                wire = ResumePeer(f)
                first = f.launch("original", "--inject-review", "--inject-implement")
                self.assertEqual(first.returncode, 0, first.stderr)
                run = f.root / "logs" / json.loads(first.stdout)["run_id"]
                if native:
                    f.env["TEAM_GOAL_MODE"] = "resume"
                    result = f.access("goal", run.name, "set", "new objective")
                else:
                    peer = f.root / "codex"
                    src = peer.read_text()
                    anchor = '    pause_at("native-finish")'
                    self.assertEqual(src.count(anchor), 1)
                    peer.write_text(src.replace(anchor, anchor + """
    for _ in range(33):
        notify("fixture/output", {"text": "x" * (1024 * 1024)})
"""))
                    result = f.access("resume", run.name)
                    peer.write_text(src)
                self.assertEqual(result.returncode, 0, result.stderr)
                rows = [r for r in wire.rows() if r[0] == "000002"]
                self.assertEqual([r[1] for r in rows if r[2] == "thread/resume"], ["request", "reply"])
                self.assertEqual(any(r[2] == "turn/start" for r in rows), not native)
                if not native:
                    self.assertGreater((run / "revisions/000002/events.jsonl").stat().st_size, 32 << 20)
                f.bin = current
                f.env.pop("TEAM_GOAL_MODE", None)
                if native:
                    # Native resume carries the current assignment in baseInstructions;
                    # an unrelated phase plus a real ACK is not confirmation of it.
                    journal = run / "revisions/000002/requests.jsonl"
                    saved = journal.read_bytes()
                    frames = [json.loads(line) for line in saved.splitlines()]
                    dispatch, = [v for v in frames if v.get("method") == "thread/resume"]
                    phase = (journal.parent / "phase.md").read_text()
                    self.assertTrue(dispatch["params"]["baseInstructions"].endswith(phase))
                    dispatch["params"]["baseInstructions"] = dispatch["params"]["baseInstructions"][:-len(phase)]
                    journal.write_text("".join(json.dumps(v) + "\n" for v in frames))
                    tracked = [run / "manifest.json", run / "tree.json", wire.path]
                    unchanged = [p.read_bytes() for p in tracked]
                    self.assertIn("--task TASK", f.access("resume", run.name).stderr)
                    self.assertEqual([p.read_bytes() for p in tracked], unchanged)
                    self.assertFalse((run / "revisions/000003").exists())
                    journal.write_bytes(saved)
                result = f.access("resume", run.name)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual([r[5] for r in wire.rows() if r[:3] == ["000003","request","thread/resume"]], ["test-model"])

    def test_completed_missing_optional_requests(self):
        f = TeamFixture(self.addCleanup)
        current = f.bin
        f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
        wire = ResumePeer(f)
        first = f.launch("original")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = f.root / "logs" / json.loads(first.stdout)["run_id"]
        (run / "requests.jsonl").unlink()
        f.bin = current
        result = f.access("resume", run.name)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([r[5] for r in wire.rows() if r[:3] == ["000002","request","thread/resume"]], ["test-model"])

    def test_unanswered_resume(self):
        for boundary, fault in [("early", "lost"), ("repair", "lost"), ("stage", "lost"), ("repair", "lost-no-journal"), ("later-repair", "lost"), ("stage", "permissions")]:
            with self.subTest(boundary=boundary, fault=fault):
                self.exercise(boundary, fault, True)

    def test_known_unsent_and_confirmed_later_attempts(self):
        for boundary, fault in [("repair", "initialize"), ("stage", "turn/start"), ("stage", "thread/inject_items"), ("repair", "turn/start:no-journal")]:
            with self.subTest(boundary=boundary, fault=fault):
                self.exercise(boundary, fault, False)

    def test_conflicting_admission_and_transport_evidence(self):
        cases = [("permissions", "altered-ack"), ("permissions", "swapped-phases"),
                 ("schema-exit", "unexpected-stderr")]
        if os.name == "posix":
            cases.extend(("spawn-fail", damage) for damage in (None, "missing-stderr", "nonempty-stderr"))
        for fault, damage in cases:
            with self.subTest(fault=fault, damage=damage):
                self.exercise("stage", fault, damage is not None, damage)

    def test_internal_read_refusal_requires_complete_consistent_evidence(self):
        self.exercise("stage", "schema-exit", False)
        self.exercise("stage", "schema-exit", True, "unexpected-rpc")
        self.exercise("stage", "permissions", True, "contradictory-read")
        for damage in (None, "missing-init-request", "incomplete-init-request", "missing-init-reply", "incomplete-read-reply", "different-error", "later-reply"):
            with self.subTest(damage=damage):
                self.exercise("stage", "read-error", damage is not None, damage)

    def test_old_preflight_refusal_inherits_predecessor_delivery(self):
        for lost, refusal in [(lost, refusal) for lost in (True, False)
                              for refusal in ("disconnect", "invalid", "race")]:
            with self.subTest(lost=lost, refusal=refusal):
                disconnect = refusal == "disconnect"
                f = TeamFixture(self.addCleanup)
                current = f.bin
                f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
                wire = ResumePeer(f)
                first = f.launch("original")
                self.assertEqual(first.returncode, 0, first.stderr)
                run = f.root / "logs" / json.loads(first.stdout)["run_id"]
                latest = run / "manifest.json"
                if lost:
                    f.env["TEAM_DROP_RESUME_IN"] = "000002"
                second = f.access("resume", run.name, "--task", "second", "--model", "second-model")
                self.assertEqual(second.returncode == 0, not lost, second.stderr)
                rows = [r for r in wire.rows() if r[0] == "000002" and r[2] == "thread/resume"]
                self.assertEqual([r[1] for r in rows], ["request"] if lost else ["request", "reply"])
                self.assertEqual(rows[0][5], "second-model")
                f.env.pop("TEAM_DROP_RESUME_IN", None)
                if disconnect:
                    peer = f.root / "codex"
                    source = peer.read_text()
                    anchor = '    if method == "initialized":'
                    self.assertEqual(source.count(anchor), 1)
                    peer.write_text(source.replace(anchor, '    if Path.cwd().name == "000003" and method == "thread/goal/get": sys.exit(7)\n' + anchor))
                if refusal == "race":
                    f.env["TEAM_GOAL_READ_RACE"] = "1"
                else:
                    f.env["TEAM_GOAL_REPLY"] = '{"goal":{"threadId":"wrong","status":"active"}}'
                third = f.access("resume", run.name, "--task", "third" if disconnect else "second", "--model", "third-model")
                f.env.pop("TEAM_GOAL_REPLY", None)
                f.env.pop("TEAM_GOAL_READ_RACE", None)
                self.assertNotEqual(third.returncode, 0)
                old = json.loads(latest.read_text())
                self.assertEqual((old["revision"], old["model"]), (3, "second-model"))
                self.assertNotIn("goal_resume_context", old)
                rows = [r for r in wire.rows() if r[0] == "000003"]
                self.assertEqual([r[1] for r in rows if r[2] == "thread/goal/get"],
                                 ["request"] if disconnect else ["request", "reply"])
                self.assertFalse(any(r[2] == "thread/resume" for r in rows))
                if refusal == "race":
                    self.assertIn("retry taskless resume", third.stderr)
                    self.assertEqual([r[1:3] for r in rows[-3:]], [
                        ["request", "thread/goal/get"], ["event", "thread/goal/updated"], ["reply", "thread/goal/get"]])
                    self.assertEqual(rows[-3][3], rows[-1][3])
                    self.assertEqual(rows[-2][4], old["thread_id"])


                f.bin = current
                tracked = [latest, run / "tree.json", wire.path]
                before = [p.read_bytes() for p in tracked]
                if refusal == "race" and not lost:
                    # Keep the authentic refusal diagnostic, but remove either
                    # the ordering or identity proof from its inbound journal.
                    path = run / "revisions/000003/events.jsonl"
                    original = path.read_bytes()
                    try:
                        for damage in ("late", "foreign"):
                            frames = [json.loads(line) for line in original.splitlines()]
                            idx, = [i for i, v in enumerate(frames) if v.get("method") == "thread/goal/updated"]
                            if damage == "late":
                                frames.append(frames.pop(idx))
                            else:
                                frames[idx]["params"]["threadId"] = "other-thread"
                            path.write_text("".join(json.dumps(v) + "\n" for v in frames))
                            denied = f.access("resume", run.name)
                            self.assertIn("--task TASK", denied.stderr, damage)
                            self.assertEqual([p.read_bytes() for p in tracked], before)
                            self.assertFalse((run / "revisions/000004").exists())
                    finally:
                        path.write_bytes(original)
                fourth = f.access("resume", run.name)
                if lost:
                    self.assertIn("--task TASK --completion-gate TEXT", fourth.stderr)
                    self.assertEqual([p.read_bytes() for p in tracked], before)
                    self.assertFalse((run / "revisions/000004").exists())
                    if disconnect:
                        # A contradictory intermediate snapshot cannot be
                        # skipped to select older, otherwise valid defaults.
                        path = run / "revisions/000002/manifest.json"
                        original = path.read_bytes()
                        different = json.loads(original)
                        different["thread_id"] = "another-conversation"
                        path.write_text(json.dumps(different))
                        try:
                            rejected = f.access("resume", run.name, "--task", "recover")
                            self.assertIn("prior confirmed context does not match", rejected.stderr)
                            self.assertEqual([p.read_bytes() for p in tracked], before)
                            self.assertFalse((run / "revisions/000004").exists())
                        finally:
                            path.write_bytes(original)
                    fourth = f.access("resume", run.name, "--task", "recover", "--completion-gate", "chosen")
                self.assertEqual(fourth.returncode, 0, fourth.stderr)
                rows = [r for r in wire.rows() if r[:3] == ["000004", "request", "thread/resume"]]
                self.assertEqual([r[5] for r in rows], ["test-model" if lost else "second-model"])

    def test_damaged_same_task_proposal_does_not_prove_rollback(self):
        f = TeamFixture(self.addCleanup)
        current = f.bin
        f.bin = Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
        wire = ResumePeer(f)
        first = f.launch("original")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = f.root / "logs" / json.loads(first.stdout)["run_id"]
        manifest = run / "manifest.json"
        f.env["TEAM_DROP_RESUME_IN"] = "000002"
        failed = f.access("resume", run.name, "--task", "original")
        self.assertNotEqual(failed.returncode, 0)
        del f.env["TEAM_DROP_RESUME_IN"]
        old = json.loads(manifest.read_text())
        self.assertIn("goal_resume_context", old)
        rows = [r for r in wire.rows() if r[0] == "000002" and r[2] == "thread/resume"]
        self.assertEqual([r[1] for r in rows], ["request"])
        self.assertEqual(rows[0][4], old["thread_id"])
        attempt = run / "revisions/000002"
        journal = attempt / "requests.jsonl"
        lines = journal.read_bytes().splitlines(keepends=True)
        self.assertEqual(json.loads(lines[-1])["method"], "thread/resume")
        journal.write_bytes(b"".join(lines[:-1]))
        (attempt / "task.txt").write_text("damaged input")
        tracked = [manifest, attempt / "manifest.json", run / "tree.json", wire.path]
        before = [p.read_bytes() for p in tracked]
        f.bin = current
        denied = f.access("resume", run.name)
        self.assertIn("--task TASK --completion-gate TEXT", denied.stderr)
        self.assertEqual([p.read_bytes() for p in tracked], before)
        self.assertFalse((run / "revisions/000003").exists())
