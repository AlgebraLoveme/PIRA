"""End-to-end production resume deadline against a silent, otherwise healthy peer."""
import json
import socket
import subprocess
import unittest

from native_fixture import Boundary
from team_fixture import TeamFixture
from resume_peer_fixture import ResumePeer


def assert_bad_resume_reply(case, wire, run):
    manifest = json.loads((run / "manifest.json").read_text())
    case.assertEqual(manifest["resume_delivery_uncertain"], 2)
    rows = [r for r in wire.rows() if r[0] == "000002"]
    requests = [r for r in rows if r[1] == "request"]
    case.assertNotIn("thread/inject_items", [r[2] for r in requests])
    case.assertNotIn("turn/start", [r[2] for r in requests])
    request, = [r for r in requests if r[2] == "thread/resume"]
    reply, = [r for r in rows if r[1:3] == ["reply", "thread/resume"]]
    case.assertEqual(request[4], manifest["thread_id"])
    case.assertEqual(reply[3:5], request[3:5])
    case.assertEqual(reply[5][0], "never")
    case.assertNotEqual(reply[5][1]["type"], manifest["execution_permissions"]["sandbox_policy"]["type"])


def assert_no_implicit_replay(case, wire, access, run):
    before = wire.rows()
    # TeamFixture.access supplies a default gate for a replacement task.
    # Run the bound fixture's binary directly so missing arguments stay missing.
    fixture = access.__self__
    explicit = "--task TASK --completion-gate TEXT"
    for args, diagnostic in [((), explicit), (("--task", "replacement"), "requires --completion-gate"),
                             (("--completion-gate", "Report checks"), explicit)]:
        with case.subTest(args=args):
            blocked = subprocess.run([fixture.bin, "resume", run.name, *args, "--store", run.parent],
                                     env=fixture.env, capture_output=True, text=True, timeout=20)
            case.assertNotEqual(blocked.returncode, 0)
            case.assertIn(diagnostic, blocked.stderr)
            case.assertEqual(wire.rows(), before)


class ResumeHandshakeTests(unittest.TestCase):
    def test_silent_peer_retains_unknown_without_start_or_retry(self):
        fixture = TeamFixture(self.addCleanup)
        wire = ResumePeer(fixture)
        first = fixture.launch("original")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = fixture.root / "logs" / json.loads(first.stdout)["run_id"]
        peer = fixture.root / "codex"
        source = peer.read_text()
        anchor = '    if method == "initialized":'
        self.assertEqual(source.count(anchor), 1)
        peer.write_text(source.replace(anchor, '    if method == "thread/resume":\n        continue\n' + anchor))
        result = subprocess.run(
            [fixture.bin, "resume", run.name, "--task", "replacement",
             "--completion-gate", "Report actual checks", "--store", run.parent],
            env=fixture.env, capture_output=True, text=True, timeout=80)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("queued, delivery outcome unknown", result.stderr)
        self.assertIn("launcher running, backend running; last relevant event: silence", result.stderr)
        manifest = json.loads((run / "manifest.json").read_text())
        self.assertEqual(manifest["resume_delivery_uncertain"], 2)
        self.assertEqual(manifest["unadmitted_context"]["task"], "original")
        requests = (run / "revisions/000002/requests.jsonl").read_text().splitlines()
        methods = [json.loads(line)["method"] for line in requests]
        self.assertEqual(methods.count("thread/resume"), 1)
        self.assertEqual(methods[-1], "thread/resume")
        self.assertEqual([(r[1], r[2]) for r in wire.execution()], [
            ("request", "thread/start"), ("reply", "thread/start"),
            ("request", "turn/start"), ("reply", "turn/start"), ("request", "thread/resume")])

    def test_matching_work_survives_deadline_without_admission(self):
        fixture = TeamFixture(self.addCleanup)
        wire = ResumePeer(fixture)
        first = fixture.launch("original")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = fixture.root / "logs" / json.loads(first.stdout)["run_id"]
        peer = fixture.root / "codex"
        source = peer.read_text()
        anchor = '    if method == "initialized":'
        self.assertEqual(source.count(anchor), 1)
        with socket.socket() as gate:
            gate.bind(("127.0.0.1", 0))
            gate.listen()
            gate.settimeout(10)
            peer.write_text(source.replace(anchor, f'''    if method == "thread/resume":
        import socket
        thread = params["threadId"]
        def turn_event(method, thread, turn, status):
            send({{"method":method,"params":{{"threadId":thread,"turn":{{"id":turn,"status":status}}}}}})
        turn_event("turn/started", thread, "native", "inProgress")
        turn_event("turn/completed", "unrelated", "native", "completed")
        with socket.create_connection({gate.getsockname()!r}, timeout=80) as gate:
            assert gate.recv(1) == b"1"
        send({{"id":request["id"], "result":{{"thread":{{"id":thread}},
              "sandbox":dict(expected_sandbox), "approvalPolicy":"never"}}}})
        Path("finished-naturally").touch()
        turn_event("turn/completed", thread, "native", "completed")
        continue
''' + anchor))
            proc = subprocess.Popen([fixture.bin, "resume", run.name, "--store", run.parent],
                env=fixture.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            try:
                stream, _ = gate.accept()
                with stream:
                    notice = fixture.wait_stderr_notice(proc, "retaining passive ownership", timeout=80)
                    self.assertIn("matching turn started", notice)
                    self.assertIsNone(proc.poll())
                    endpoint = json.loads((run / "control.json").read_text())
                    self.assertIsNone(endpoint["turn_id"])
                    self.assertFalse(endpoint["goal_control"])
                    stream.sendall(b"1")
                _, stderr = proc.communicate(timeout=10)
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("matching turn terminal", stderr)
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    proc.communicate(timeout=10)
        rev = run / "revisions/000002"
        self.assertTrue((rev / "finished-naturally").exists())
        manifest = json.loads((run / "manifest.json").read_text())
        self.assertEqual(manifest["resume_delivery_uncertain"], 2)
        self.assertIn("unadmitted_context", manifest)
        methods = [json.loads(line)["method"] for line in (rev / "requests.jsonl").read_text().splitlines()]
        self.assertEqual(methods.count("thread/resume"), 1)
        self.assertEqual(methods[-1], "thread/resume")
        rows = wire.rows()
        start, = [i for i, r in enumerate(rows) if r[1:3] == ["request", "thread/resume"]]
        after = rows[start:]
        self.assertEqual([r[1:3] for r in after], [
            ["request", "thread/resume"], ["event", "turn/started"], ["event", "turn/completed"],
            ["reply", "thread/resume"], ["event", "turn/completed"]])
        thread = manifest["thread_id"]
        self.assertEqual([r[4] for r in after], [thread, thread, "unrelated", thread, thread])
        self.assertEqual(after[3][3], after[0][3])
        self.assertEqual(after[3][5], ["never", manifest["execution_permissions"]["sandbox_policy"]])

    def test_native_turn_before_bad_permission_reply_is_not_replayed(self):
        fixture = TeamFixture(self.addCleanup)
        wire = ResumePeer(fixture)
        fixture.env["TEAM_GOAL_MODE"] = "exit"
        self.assertNotEqual(fixture.launch("original").returncode, 0)
        manifest, = (fixture.root / "logs").glob("*/manifest.json")
        run = manifest.parent
        self.assertEqual(json.loads(manifest.read_text())["native_goal"]["status"], "active")
        # Hold the peer at native completion so passive ownership is observable
        # regardless of how quickly the launcher drains the bad reply.
        gate = Boundary()
        self.addCleanup(gate.close)
        fixture.env.update(gate.environment, TEAM_GOAL_MODE="resume", TEAM_BAD_PERMISSION="1",
                           TEAM_PAUSE_AT="native-finish", TEAM_PAUSE_DIRECTORY="000002")
        proc = subprocess.Popen([fixture.bin, "resume", run.name, "--store", run.parent],
            env=fixture.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            gate.reached()
            notice = fixture.wait_stderr_notice(proc, "retaining passive ownership")
            self.assertIn("Codex did not confirm", notice)
            endpoint = json.loads((run / "control.json").read_text())
            self.assertIsNone(endpoint["turn_id"])
            self.assertFalse(endpoint["goal_control"])
            gate.release()
            _, stderr = proc.communicate(timeout=10)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("matching turn terminal", stderr)
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.communicate(timeout=10)
        assert_bad_resume_reply(self, wire, run)
        rows = [r for r in wire.rows() if r[0] == "000002"]
        start, = [r for r in rows if r[1:3] == ["event", "turn/started"]]
        request, = [r for r in rows if r[1:3] == ["request", "thread/resume"]]
        reply, = [r for r in rows if r[1:3] == ["reply", "thread/resume"]]
        self.assertLess(rows.index(request), rows.index(start))
        self.assertLess(rows.index(start), rows.index(reply))
        self.assertEqual(start[4], request[4])
        state = json.loads((run / "codex-home/fixture-state.json").read_text())
        native, = state["native_turns"]
        self.assertEqual(native["id"], start[5])
        fixture.env.pop("TEAM_BAD_PERMISSION")
        assert_no_implicit_replay(self, wire, fixture.access, run)
        fixture.env.pop("TEAM_GOAL_MODE")
        recovered = fixture.access("resume", run.name, "--task", "explicit recovery",
                                   "--completion-gate", "Report checks")
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        handoff = fixture.access("read", run.name)
        self.assertEqual(handoff.returncode, 0, handoff.stderr)
        self.assertEqual(handoff.stdout, "ANSWER explicit recovery")
