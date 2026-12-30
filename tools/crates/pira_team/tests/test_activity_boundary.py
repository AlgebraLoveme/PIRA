"""Ordered fake peer evidence at resume selection and between-turn readiness."""
import json
import socket
import subprocess
import unittest

from resume_peer_fixture import ResumePeer
from team_fixture import TeamFixture


class ActivityBoundaryTests(unittest.TestCase):
    def setUp(self):
        self.f = TeamFixture(self.addCleanup)
        self.wire = ResumePeer(self.f)
        self.gate = socket.socket()
        self.addCleanup(self.gate.close)
        self.gate.bind(("127.0.0.1", 0))
        self.gate.listen()
        self.gate.settimeout(12)

    def patch(self, body):
        peer = self.f.root / "codex"
        source = peer.read_text()
        anchor = '    if method == "initialized":'
        self.assertEqual(source.count(anchor), 1)
        peer.write_text(source.replace(anchor, body + "\n" + anchor))

    def owner(self, *args):
        proc = subprocess.Popen([self.f.bin, *args, "--store", self.f.root / "logs"],
            env=self.f.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        def cleanup():
            if proc.poll() is None:
                proc.terminate()
            proc.communicate(timeout=10)
        self.addCleanup(cleanup)
        return proc

    def test_timely_resume_ack_does_not_authorize_racing_work_or_replacement(self):
        self.racing_work("thread/resume")

    def test_work_during_phase_injection_prevents_client_kickoff(self):
        self.racing_work("thread/inject_items")

    def test_work_during_unanswered_phase_injection_prevents_client_kickoff(self):
        self.racing_work("thread/inject_items", reply=False)

    def test_active_resume_snapshot_without_start_protects_work_until_idle(self):
        self.racing_work("thread/resume", snapshot=True)

    def racing_work(self, race, reply=True, snapshot=False):
        first = self.f.launch("old")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = self.f.root / "logs" / json.loads(first.stdout)["run_id"]
        self.patch(f'''    if method == {race!r}:
        import socket
        thread = params["threadId"]
        if not {snapshot!r}:
            send({{"method":"turn/started","params":{{"threadId":thread,"turn":{{"id":"native","status":"inProgress"}}}}}})
        result = {{"thread":{{"id":thread}},"sandbox":dict(expected_sandbox),"approvalPolicy":"never"}} if method == "thread/resume" else {{}}
        if {snapshot!r}:
            result["thread"]["status"] = {{"type":"active"}}
        if {reply!r}:
            send({{"id":request["id"],"result":result}})
        with socket.create_connection({self.gate.getsockname()!r}, timeout=10) as gate:
            assert gate.recv(1) == b"1"
        if {snapshot!r}:
            send({{"method":"thread/status/changed","params":{{"threadId":thread,"status":{{"type":"idle"}}}}}})
        else:
            send({{"method":"turn/completed","params":{{"threadId":thread,"turn":{{"id":"native","status":"completed"}}}}}})
        continue''')
        proc = self.owner("resume", run.name, "--task", "replacement", "--completion-gate", "new gate", "--model", "new-model")
        stream, _ = self.gate.accept()
        with stream:
            self.f.wait_stderr_notice(proc, "retaining passive ownership", timeout=5)
            self.assertIsNone(json.loads((run / "control.json").read_text())["turn_id"])
            stream.sendall(b"1")
        _, stderr = proc.communicate(timeout=8)
        self.assertNotEqual(proc.returncode, 0, stderr)
        rows = self.wire.rows()
        start, = [i for i, r in enumerate(rows) if r[1:3] == ["request", race] and r[0] == "000002"]
        expected = [["request", race]]
        if not snapshot:
            expected.append(["event", "turn/started"])
        if reply:
            expected.append(["reply", race])
        self.assertEqual([r[1:3] for r in rows[start:]], expected + [["event", "thread/status/changed" if snapshot else "turn/completed"]])
        state = json.loads((run / "manifest.json").read_text())
        if race == "thread/resume":
            self.assertEqual(state["unadmitted_context"]["model"], "test-model")
            self.assertNotEqual(state.get("confirmed_context_revision"), state["revision"])
        else:
            self.assertEqual(state["confirmed_context_revision"], state["revision"])
        self.assertEqual(state["resume_delivery_uncertain"], state["revision"])
        self.assertIn("--task TASK", self.f.access("resume", run.name).stderr)

    def test_foreign_start_and_terminal_only_notification_allow_normal_resume(self):
        first = self.f.launch("old")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = self.f.root / "logs" / json.loads(first.stdout)["run_id"]
        self.patch('''    if method == "thread/resume":
        send({"method":"turn/started","params":{"threadId":"foreign","turn":{"id":"foreign","status":"inProgress"}}})
        send({"method":"turn/completed","params":{"threadId":params["threadId"],"turn":{"id":"old","status":"completed"}}})''')
        result = self.f.access("resume", run.name, "--task", "new")
        self.assertEqual(result.returncode, 0, result.stderr)
        after = [r[2] for r in self.wire.rows() if r[0] == "000002" and r[1] == "request"]
        self.assertEqual(after[after.index("thread/resume"):], ["thread/resume", "thread/inject_items", "turn/start"])

    def test_idle_snapshot_supersedes_preceding_active_status(self):
        first = self.f.launch("old")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = self.f.root / "logs" / json.loads(first.stdout)["run_id"]
        self.patch('''    if method == "thread/resume":
        thread = params["threadId"]
        send({"method":"thread/status/changed","params":{"threadId":thread,"status":{"type":"active"}}})
        send({"id":request["id"],"result":{"thread":{"id":thread,"status":{"type":"idle"}},
             "sandbox":dict(expected_sandbox),"approvalPolicy":"never"}})
        loaded = True
        continue''')
        result = self.f.access("resume", run.name, "--task", "new")
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [r[1:3] for r in self.wire.rows() if r[0] == "000002"]
        start = rows.index(["request", "thread/resume"])
        self.assertEqual(rows[start:start+6], [["request", "thread/resume"], ["event", "thread/status/changed"],
            ["reply", "thread/resume"], ["request", "thread/inject_items"], ["reply", "thread/inject_items"],
            ["request", "turn/start"]])

    def admitted_goal(self, resume_body):
        self.f.env["TEAM_GOAL_MODE"] = "exit"
        first = self.f.launch("proof")
        self.assertNotEqual(first.returncode, 0)
        run = next((self.f.root / "logs").glob("*/manifest.json")).parent
        self.assertEqual(json.loads((run / "manifest.json").read_text())["native_goal"]["status"], "active")
        self.f.env["TEAM_GOAL_MODE"] = "resume"
        peer = self.f.root / "codex"
        source = peer.read_text()
        anchor = "        # Deliberately deliver native admission before the RPC reply.\n        native_goal_start()"
        self.assertEqual(source.count(anchor), 1)
        peer.write_text(source.replace(anchor, resume_body))
        return run

    def test_admitted_goal_active_snapshot_alone_waits_for_real_successor(self):
        run = self.admitted_goal(f'''        import socket
        result["thread"]["status"] = {{"type":"active"}}
        send({{"id":request["id"], "result":result}})
        with socket.create_connection({self.gate.getsockname()!r}, timeout=20) as gate:
            assert gate.recv(1) == b"1"
        # Stay active until admission. An idle event permits a readiness read
        # while native_goal_start persists state, so test that separately.
        native_goal_start()
        continue''')
        proc = self.owner("resume", run.name)
        stream, _ = self.gate.accept()
        with stream:
            self.f.wait_stderr_notice(proc, "pira_team active:", timeout=5)
            # Outlast both the five-second grace and the three-second read deadline.
            with self.assertRaises(subprocess.TimeoutExpired):
                proc.wait(timeout=9)
            stream.sendall(b"1")
        _, stderr = proc.communicate(timeout=12)
        self.assertEqual(proc.returncode, 0, stderr)
        rows = [r[1:3] for r in self.wire.rows() if r[0] == "000002"]
        start = rows.index(["request", "thread/resume"])
        self.assertEqual(rows[start:start+3], [["request", "thread/resume"], ["reply", "thread/resume"],
            ["event", "turn/started"]])
        self.assertEqual([r[1] for r in rows[start:] if r[0] == "request"],
                         ["thread/resume", "thread/goal/get", "thread/read"])
        self.assertEqual(self.f.access("read", run.name).stdout, "ANSWER goal final")

    def test_admitted_goal_idle_before_successor_allows_read_without_client_kickoff(self):
        run = self.admitted_goal(f'''        import socket
        result["thread"]["status"] = {{"type":"active"}}
        send({{"id":request["id"], "result":result}})
        with socket.create_connection({self.gate.getsockname()!r}, timeout=20) as gate:
            assert gate.recv(1) == b"1"
        state["awaiting_successor"] = True
        notify("thread/status/changed", {{"status":{{"type":"idle"}}}})
        continue''')
        # The status request is the barrier: never rely on disk/scheduler timing
        # between idle and admission. Its reply then arrives during real work.
        self.patch('''    if method == "thread/read" and state.pop("awaiting_successor", False):
        native_goal_start()''')
        proc = self.owner("resume", run.name)
        stream, _ = self.gate.accept()
        with stream:
            self.f.wait_stderr_notice(proc, "pira_team active:", timeout=5)
            self.assertIsNone(json.loads((run / "control.json").read_text())["turn_id"])
            stream.sendall(b"1")
        _, stderr = proc.communicate(timeout=12)
        self.assertEqual(proc.returncode, 0, stderr)
        receipt = [r for r in self.wire.rows() if r[0] == "000002"]
        rows = [r[1:3] for r in receipt]
        start = rows.index(["request", "thread/resume"])
        self.assertEqual(rows[start:start+6], [
            ["request", "thread/resume"], ["reply", "thread/resume"],
            ["event", "thread/status/changed"], ["request", "thread/read"],
            ["event", "turn/started"], ["reply", "thread/read"]])
        self.assertEqual(receipt[start+3][3], receipt[start+5][3])
        self.assertEqual([r[1] for r in rows[start:] if r[0] == "request"],
                         ["thread/resume", "thread/read", "thread/goal/get", "thread/read"])
        state = json.loads((run / "manifest.json").read_text())
        self.assertEqual(state["native_goal"]["status"], "complete")
        peer = json.loads((run / "codex-home/fixture-state.json").read_text())
        self.assertEqual(len(peer["native_turns"]), 1)
        self.assertEqual(self.f.access("read", run.name).stdout, "ANSWER goal final")

    def test_admitted_goal_idle_snapshot_after_active_event_rechecks(self):
        run = self.admitted_goal('''        notify("thread/status/changed", {"status":{"type":"active"}})
        result["thread"]["status"] = {"type":"idle"}
        send({"id":request["id"], "result":result})
        result["thread"]["status"] = {"type":"active"}
        send({"id":request["id"]+100, "result":result})
        continue''')
        proc = self.owner("resume", run.name)
        _, stderr = proc.communicate(timeout=12)
        self.assertNotEqual(proc.returncode, 0, stderr)
        state = json.loads((run / "manifest.json").read_text())
        self.assertIn("backend status read is idle", state["error"])
        receipt = [r for r in self.wire.rows() if r[0] == "000002"]
        request, exact, foreign = [r[3] for r in receipt if r[2] == "thread/resume"]
        self.assertEqual(exact, request)
        self.assertNotEqual(foreign, request)
        rows = [r[1:3] for r in receipt]
        self.assertEqual(rows[rows.index(["request", "thread/resume"]):],
                         [["request", "thread/resume"], ["event", "thread/status/changed"],
                          ["reply", "thread/resume"], ["reply", "thread/resume"], ["request", "thread/read"], ["reply", "thread/read"]])

    def gap(self, interrupt):
        self.f.env["TEAM_GOAL_MODE"] = "gap"
        self.patch(f'''    if method == "thread/read" and not state.get("held_read"):
        import socket
        state["held_read"] = True
        send({{"method":"thread/status/changed","params":{{"threadId":state["thread"],"status":{{"type":"active"}}}}}})
        with socket.create_connection({self.gate.getsockname()!r}, timeout=16) as gate:
            if gate.recv(1) != b"1":
                sys.exit(0)
        send({{"method":"thread/status/changed","params":{{"threadId":state["thread"],"status":{{"type":"idle"}}}}}})
        send({{"id":request["id"],"result":{{"thread":{{"id":state["thread"],"status":{{"type":"active"}}}}}}}})
        continue''')
        proc = self.owner("run", "--model", "test-model", "--effort", "high", "--cwd", self.f.root,
                          "--task", "work", "--completion-gate", "Report actual checks")
        stream, _ = self.gate.accept()
        with stream:
            # An unacknowledged metadata read has a three-second budget. Bound
            # the observation by waiting for the owner itself, not a probe/retry.
            with self.assertRaises(subprocess.TimeoutExpired):
                proc.wait(timeout=4)
            run = next((self.f.root / "logs").glob("*/manifest.json")).parent
            if interrupt:
                stopped = self.f.access("interrupt", run.name)
                self.assertEqual(stopped.returncode, 0, stopped.stderr)
            else:
                stream.sendall(b"1")
            _, stderr = proc.communicate(timeout=10)
        state = json.loads((run / "manifest.json").read_text())
        self.assertEqual(state["status"], "interrupted" if interrupt else "incomplete", stderr)
        if not interrupt:
            self.assertIn("backend status read is idle", state["error"])
        rows = self.wire.rows()
        requests = [r[2] for r in rows if r[1] == "request"]
        first_read = requests.index("thread/read")
        self.assertEqual(requests[first_read:], ["thread/read"] * (1 if interrupt else 2))
        self.assertEqual(requests.count("turn/start"), 1)

    def test_active_during_unanswered_read_survives_until_inactivity(self):
        self.gap(False)

    def test_active_during_unanswered_read_remains_interruptible(self):
        self.gap(True)
