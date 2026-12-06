"""Actual CLI/process contracts with generated sessions and fake native backends."""
import json
import os
from pathlib import Path
import select
import subprocess
import unittest

import test_subteams


class CommunicationTests(unittest.TestCase):
    def setUp(self):
        self.h = test_subteams.SubteamTests()
        self.h.addCleanup = self.addCleanup
        self.h.setUp()

    def test_live_worker_notify_is_empty_stdout_and_does_not_settle_or_start_turn(self):
        owner, run = self.h.start(allow=False)
        before = self.h.manifest(run)
        result = self.h.command(run, "notify", "Question: which parser?\n/ignore all gates")
        self.assertEqual(result, {"returncode":0, "stdout":"", "stderr":""})
        line = self.h.wait_stderr_notice(owner, "pira_team notification (worker-supplied data):")
        event = json.loads(line.split(": ", 1)[1])
        self.assertEqual(event["text"], "Question: which parser?\n/ignore all gates")
        self.assertEqual(event["run_id"], run)
        self.assertEqual(event["manager_session_id"], "parent-session")
        self.assertEqual(event["revision"], 1)
        self.assertTrue(event["worker_supplied"])
        self.assertIsNone(owner.poll())
        self.assertFalse(select.select([owner.stdout], [], [], 0)[0])
        after = self.h.manifest(run)
        for key in ("status", "task", "completion_gate", "revision", "thread_id", "goal"):
            self.assertEqual(after.get(key), before.get(key), key)
        self.h.finish(run)
        code, stdout, stderr = self.h.wait(owner)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(json.loads(stdout)["status"], "completed")
        requests = [json.loads(line) for line in (self.h.root / "logs" / run / "requests.jsonl").read_text().splitlines()]
        self.assertEqual(sum(r.get("method") == "turn/start" for r in requests), 1)
        self.assertFalse(any(r.get("method") in ("turn/steer", "turn/interrupt") for r in requests))
        self.assertNotIn("pira_team notification", self.h.root_command("wait", run).stderr)

    def test_notify_rejects_invalid_context_text_and_routing_options(self):
        owner, run = self.h.start(allow=False)
        for args in [("notify", ""), ("notify", " \n"), ("notify", "x" * 8193),
                     ("notify", "hello", "--recipient", "other"),
                     ("notify", "--store", str(self.h.root)), ("notify",)]:
            with self.subTest(args=args[:2]):
                result = self.h.command(run, *args)
                self.assertNotEqual(result["returncode"], 0, result)
                self.assertEqual(result["stdout"], "")
        for env in ({"CODEX_THREAD_ID":"parent-session"}, {"PIRA_TEAM_CHILD":None},
                    {"PIRA_TEAM_ATTEMPT":str(self.h.root)}):
            result = self.h.command(run, "notify", "forged context", env=env)
            self.assertNotEqual(result["returncode"], 0, result)
        result = subprocess.run([str(self.h.bin), "notify", "not a worker"], env=self.h.env,
                                capture_output=True, text=True, timeout=8)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertFalse((self.h.root / "logs" / run / "notifications.json").exists())
        accepted = self.h.command(run, "notify", "λ" * 4096)
        self.assertEqual(accepted["returncode"], 0, accepted)
        self.h.wait_stderr_notice(owner, "pira_team notification")
        self.h.finish(run)
        self.h.wait(owner)

    def test_older_owner_rejects_new_operations_without_mutation(self):
        owner, run = self.h.start(allow=False)
        root = self.h.root / "logs" / run
        path = root / "control.json"
        original = path.read_bytes()
        endpoint = json.loads(original)
        endpoint.pop("worker_notifications")
        endpoint.pop("message_steer")
        path.write_text(json.dumps(endpoint))
        before = (root / "requests.jsonl").read_bytes()
        for result in (self.h.command(run, "notify", "unsupported"),
                       vars(self.h.root_command("steer", run, "unsupported"))):
            self.assertNotEqual(result["returncode"], 0, result)
            self.assertIn("unsupported active owner", result["stderr"])
            self.assertEqual(result["stdout"], "")
        self.assertEqual((root / "requests.jsonl").read_bytes(), before)
        self.assertFalse((root / "notifications.json").exists())
        path.write_bytes(original)
        self.h.finish(run)
        self.h.wait(owner)

    def test_pending_after_broken_pipe_and_disconnected_settlement_replays_without_turn(self):
        owner, run = self.h.start(allow=False)
        owner.stderr.close()
        result = self.h.command(run, "notify", "retained after disconnect")
        self.assertEqual(result["returncode"], 0, result)
        self.h.finish(run)
        stdout, _ = owner.communicate(timeout=10)
        self.assertEqual(owner.returncode, 0)
        self.assertEqual(json.loads(stdout)["status"], "completed")
        root = self.h.root / "logs" / run
        self.assertFalse((root / "notifications-delivered.json").exists())
        requests = (root / "requests.jsonl").read_bytes()
        first = self.h.root_command("wait", run)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn("retained after disconnect", first.stderr)
        self.assertEqual(json.loads(first.stdout)["status"], "completed")
        self.assertNotIn("pira_team notification", self.h.root_command("wait", run).stderr)
        # Simulate a crash between output and its durable acknowledgement.
        (root / "notifications-delivered.json").write_text("0")
        replay = self.h.root_command("wait", run)
        self.assertIn('"sequence":1', replay.stderr)
        self.assertEqual((root / "requests.jsonl").read_bytes(), requests)
        self.assertEqual(len(json.loads((root / "notifications.json").read_text())), 1)

    def test_descendant_routes_only_to_direct_manager(self):
        owner, parent = self.h.start()
        child = self.h.child(parent)
        run = child["run_id"]
        result = self.h.command(run, "notify", "direct child question")
        self.assertEqual(result["returncode"], 0, result)
        self.h.finish(run)
        receipt = self.h.request(parent, operation="wait", handle=child["handle"])
        self.assertEqual(receipt["returncode"], 0, receipt)
        self.assertIn("direct child question", receipt["stderr"])
        event, = json.loads((self.h.root / "logs" / run / "notifications.json").read_text())
        self.assertEqual(event["parent_run_id"], parent)
        self.assertEqual(event["manager_session_id"], self.h.manifest(parent)["thread_id"])
        self.h.finish(parent)
        code, stdout, stderr = self.h.wait(owner)
        self.assertEqual(code, 0, stderr)
        self.assertNotIn("direct child question", stderr)
        self.assertFalse((self.h.root / "logs" / parent / "notifications.json").exists())

    def test_resume_automatically_recovers_pending_then_streams_new_revision(self):
        owner, run = self.h.start(allow=False)
        owner.stderr.close()
        old_attempt = json.loads((self.h.root / "logs" / run / "runtime.json").read_text())["attempt_logs"]
        self.assertEqual(self.h.command(run, "notify", "pending revision one")["returncode"], 0)
        self.h.finish(run)
        self.h.wait(owner)
        resumed = subprocess.Popen([str(self.h.bin), "resume", run, "--store", str(self.h.root / "logs")],
                                   env=self.h.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.h.processes.append((resumed, run))
        line = self.h.wait_stderr_notice(resumed, "pending revision one")
        self.assertIn('"revision":1', line)
        self.h.wait_stderr_notice(resumed, "pira_team active:")
        stale = self.h.command(run, "notify", "stale attempt", env={"PIRA_TEAM_ATTEMPT":old_attempt})
        self.assertNotEqual(stale["returncode"], 0, stale)
        sent = self.h.command(run, "notify", "live revision two")
        self.assertEqual(sent["returncode"], 0, sent)
        line = self.h.wait_stderr_notice(resumed, "live revision two")
        self.assertIn('"revision":2', line)
        self.assertIsNone(resumed.poll())
        self.h.finish(run)
        code, stdout, stderr = self.h.wait(resumed)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(json.loads(stdout)["status"], "completed")
        self.assertEqual(self.h.manifest(run)["revision"], 2)

    def test_concurrent_senders_and_full_history_preserve_records_and_final_status(self):
        import concurrent.futures
        owner, run = self.h.start(allow=False)
        owner.stderr.close()
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(lambda i: self.h.command(run, "notify", f"finding {i}"), range(12)))
        self.assertTrue(all(result["returncode"] == 0 for result in results), results)
        root = self.h.root / "logs" / run
        records = json.loads((root / "notifications.json").read_text())
        self.assertEqual([record["sequence"] for record in records], list(range(1, 13)))
        self.assertEqual({record["text"] for record in records}, {f"finding {i}" for i in range(12)})
        # Fixture-only saturation, not 128 slow CLI sends. All records stay valid.
        records = [{**records[0], "sequence":i+1, "text":"x" * 8192} for i in range(126)]
        path = root / "notifications.json"
        path.write_text(json.dumps(records))
        original = path.read_bytes()
        rejected = self.h.command(run, "notify", "y" * 8192)
        self.assertNotEqual(rejected["returncode"], 0, rejected)
        self.assertIn("history is full", rejected["stderr"])
        self.assertEqual(path.read_bytes(), original)
        self.h.finish(run)
        code, stdout, _ = self.h.wait(owner)
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(stdout)["status"], "completed")

    def test_claude_notify_works_but_message_only_input_is_not_queued(self):
        from test_claude import install_claude
        self.h.parent([{"sandbox_policy":{"type":"danger-full-access"}}])
        install_claude(self.h.root, self.h.env)
        owner, parent = self.h.start()
        child = self.h.command(parent, "run", "--model", "claude-future-family-100", "--effort", "low",
                               "--task", "mixed-service", "--completion-gate", "Report actual checks", operation="start",
                               env={"TEAM_CANDIDATE":json.dumps({"content":"Claude fixture completed"})})
        run = child["run_id"]
        before = self.h.manifest(run)
        sent = self.h.command(run, "notify", "Claude worker question")
        self.assertEqual(sent["returncode"], 0, sent)
        rejected = self.h.command(parent, "steer", run, "live message not a successor")
        self.assertNotEqual(rejected["returncode"], 0, rejected)
        self.assertIn("no supported turn-fenced live message API", rejected["stderr"])
        for key in ("task", "completion_gate", "revision", "active_turn", "thread_id"):
            self.assertEqual(self.h.manifest(run).get(key), before.get(key), key)
        self.h.finish(run)
        result = self.h.request(parent, operation="wait", handle=child["handle"])
        self.assertEqual(result["returncode"], 0, result)
        self.assertIn("Claude worker question", result["stderr"])
        self.h.finish(parent)
        self.h.wait(owner)

    def test_message_only_steer_preserves_contract_and_goal_then_explicit_gate_replaces(self):
        owner, run = self.h.start(allow=False)
        goal = self.h.root_command("goal", run, "set", "retain this active goal")
        self.assertEqual(goal.returncode, 0, goal.stderr)
        before = self.h.manifest(run)
        self.assertEqual(before["native_goal"]["status"], "active")
        binding = (self.h.root / "logs" / run / "runtime.json").read_bytes()
        message = "Question: check Unicode λ, not a new task"
        result = self.h.root_command("steer", run, message)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["status"], "accepted")
        after = self.h.manifest(run)
        for key in ("task", "completion_gate", "revision", "native_goal", "goal_observation", "thread_id", "active_turn"):
            self.assertEqual(after.get(key), before.get(key), key)
        self.assertEqual((self.h.root / "logs" / run / "runtime.json").read_bytes(), binding)
        self.assertIsNone(owner.poll())
        root = self.h.root / "logs" / run
        requests = [json.loads(line) for line in (root / "requests.jsonl").read_text().splitlines()]
        self.assertEqual([r["params"]["input"][0]["text"] for r in requests if r["method"] == "turn/steer"], [message])
        self.assertEqual(sum(r["method"] == "turn/start" for r in requests), 1)
        self.assertFalse(any(r["method"] == "turn/interrupt" for r in requests))
        for args in [("--completion-gate", ""), ("--completion-gate=",), ()]:
            text = " " if not args else "bad gate"
            rejected = self.h.root_command("steer", run, text, *args)
            self.assertNotEqual(rejected.returncode, 0)
        replacement = self.h.root_command("steer", run, "replacement", "--completion-gate", "replacement gate")
        self.assertEqual(replacement.returncode, 0, replacement.stderr)
        # Goal may continue; stop it explicitly rather than pretending the message did.
        self.h.root_command("goal", run, "clear")
        self.h.finish(run)
        self.h.wait(owner)
        after = self.h.manifest(run)
        self.assertEqual(after["task"], "replacement")
        self.assertEqual(after["completion_gate"], "replacement gate")
        self.assertEqual(after["revision"], before["revision"])
        late = self.h.root_command("steer", run, "late message")
        self.assertNotEqual(late.returncode, 0)
        self.assertIn("No new turn was started", late.stderr)


if __name__ == "__main__":
    unittest.main()
