"""Native goal command boundaries using only an isolated fake App Server."""
import json
import socket
import os
import subprocess
import time
from pathlib import Path
from native_fixture import Boundary, process_exit_waiter
import unittest

from team_fixture import TeamFixture


class GoalControlTests(unittest.TestCase):
    def setUp(self):
        self.f = TeamFixture(self.addCleanup)

    def run_path(self):
        path, = (self.f.root / "logs").glob("*/manifest.json")
        return path.parent

    def state(self, run):
        return json.loads((run / "codex-home/fixture-state.json").read_text())

    def manifest(self, run):
        return json.loads((run / "manifest.json").read_text())

    def requests(self, run):
        return [json.loads(line) for path in run.rglob("requests.jsonl")
                for line in path.read_text().splitlines()]

    def metadata_fixture(self):
        (self.f.root / "codex.fixture.json").write_text(json.dumps({k:v for k,v in self.f.env.items()
            if k.startswith("TEAM_") and k not in ("TEAM_TEST_AUTH_SOURCE", "TEAM_EXPECT_AUTH_SHA256", "TEAM_EXPECT_BACKEND_URL")}))

    def goal(self, run, action, objective=None, *, accepted=True):
        self.metadata_fixture()
        result = self.f.access("goal", run.name, action, *([objective] if objective is not None else []))
        if accepted:
            self.assertEqual(result.returncode, 0, result.stderr)
            receipt = json.loads(result.stdout)
            self.assertEqual(receipt["status"], "accepted", receipt)
            return receipt
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def completed_goal(self):
        first = self.f.launch("original assignment")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = self.run_path()
        self.f.env["TEAM_GOAL_MODE"] = "resume"
        receipt = self.goal(run, "set", "new objective")
        self.assertEqual(receipt["goal"]["objective"], "new objective")
        self.assertEqual(receipt["continuation_status"], "completed")
        return run

    def test_set_and_resume_use_one_retained_native_continuation_without_kickoff(self):
        run = self.completed_goal()
        before = self.state(run)
        self.assertEqual(before["turns"], 2)
        self.assertEqual(len(before["native_turns"]), 1)
        self.assertEqual(before["history"], ["original assignment"])
        paused = self.goal(run, "pause")["goal"]
        resumed = self.goal(run, "resume")
        for key in ("objective", "tokenBudget", "tokensUsed", "timeUsedSeconds", "createdAt"):
            self.assertEqual(resumed["goal"][key], paused[key])
        requests = self.requests(run)
        self.assertEqual(sum(r["method"] == "turn/start" for r in requests), 1)
        self.assertEqual(sum(r["method"] == "thread/resume" for r in requests), 2)
        updates = [r["params"] for r in requests if r["method"] == "thread/goal/set"]
        self.assertTrue(all("tokenBudget" not in p for p in updates))
        self.assertEqual(sum("objective" in p for p in updates), 1)
        self.assertEqual(self.manifest(run)["revision"], 3)
        self.assertFalse((run / "control.json").exists())
        self.assertEqual(self.state(run)["thread"], before["thread"])

    def test_settled_edit_pause_clear_preserve_handoff_binding_and_admission(self):
        run = self.completed_goal()
        before = self.manifest(run)
        handoff = self.f.access("read", run.name).stdout
        binding = (run / "runtime.json").read_bytes()
        tree = (run / "tree.json").read_bytes()
        self.goal(run, "pause")
        edited = self.goal(run, "edit", "replacement objective")
        self.assertEqual(edited["goal"]["objective"], "replacement objective")
        self.assertEqual(edited["goal"]["status"], "paused")
        self.assertTrue(self.goal(run, "clear")["native"]["cleared"])
        self.assertFalse(self.goal(run, "clear")["native"]["cleared"])
        after = self.manifest(run)
        for key in ("revision", "status", "task", "completion_gate", "result", "artifact", "revisions", "usage", "attempts", "execution_permissions"):
            self.assertEqual(after[key], before[key], key)
        self.assertEqual(handoff, self.f.access("read", run.name).stdout)
        self.assertEqual(binding, (run / "runtime.json").read_bytes())
        self.assertEqual(tree, (run / "tree.json").read_bytes())
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)
        self.assertEqual(sum(r["method"] == "thread/resume" for r in self.requests(run)), 1)
        self.assertIsNone(after["native_goal"])

    def test_ordinary_resume_never_reactivates_paused_goal(self):
        run = self.completed_goal()
        paused = self.goal(run, "pause")["goal"]
        mutations = sum(r["method"] == "thread/goal/set" for r in self.requests(run))
        self.f.env.pop("TEAM_GOAL_MODE")
        result = self.f.access("resume", run.name)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.state(run)["goal"], paused)
        self.assertEqual(sum(r["method"] == "thread/goal/set" for r in self.requests(run)), mutations)
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 2)

    def test_live_actions_use_current_owner_and_preserve_accounting(self):
        owner, run, endpoint = self.f.start_control_fixture()
        identity = (run / "runtime.json").read_bytes()
        set_receipt = self.goal(run, "set", "live objective")
        before = set_receipt["goal"]
        paused = self.goal(run, "pause")["goal"]
        resumed = self.goal(run, "resume")["goal"]
        for key in ("objective", "tokenBudget", "tokensUsed", "timeUsedSeconds", "createdAt"):
            self.assertEqual(before[key], paused[key])
            self.assertEqual(paused[key], resumed[key])
        self.assertEqual(self.goal(run, "edit", "edited live objective")["goal"]["objective"], "edited live objective")
        self.goal(run, "clear")
        self.assertIsNone(owner.poll())
        self.assertEqual(identity, (run / "runtime.json").read_bytes())
        self.assertEqual(self.manifest(run)["revision"], 1)
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)
        self.assertFalse(any(r["method"] == "thread/resume" for r in self.requests(run)))
        interrupted = self.f.access("interrupt", run.name)
        self.assertEqual(interrupted.returncode, 0, interrupted.stderr)
        owner.communicate(timeout=8)

    def test_cold_resume_receipt_survives_later_live_edit(self):
        run = self.completed_goal()
        self.goal(run, "pause")
        self.f.env["TEAM_GOAL_HOLD_SUCCESSOR"] = "1"
        owner = self.start_cli(run, "goal", run.name, "resume")
        self.f.wait_stderr_notice(owner, "pira_team native continuation:")
        edit = self.goal(run, "edit", "later live objective")
        self.assertEqual(edit["action"], "edit")
        self.assertIsNone(owner.poll(), "local cold goal command still owns the continuation")
        self.assertEqual(self.manifest(run)["goal_control_receipt"]["action"], "edit")
        self.assertEqual(self.f.access("interrupt", run.name).returncode, 0)
        stdout, stderr = owner.communicate(timeout=10)
        self.assertEqual(owner.returncode, 0, stderr)
        resume = json.loads(stdout)
        self.assertEqual(resume["action"], "resume")
        self.assertEqual(resume["status"], "accepted")
        self.assertEqual(resume["revision"], edit["revision"])
        self.assertEqual(resume["goal"]["objective"], "new objective")
        self.assertEqual(resume["continuation_status"], "interrupted")

    def test_live_stale_and_changed_policy_controls_do_not_send_mutations(self):
        owner, run, endpoint = self.f.start_control_fixture()
        address, port = endpoint["address"].rsplit(":", 1)
        with socket.create_connection((address, int(port)), timeout=3) as peer:
            peer.sendall((json.dumps({"token":endpoint["token"], "turn_id":"stale", "operation":"goal/set", "task":"wrong"}) + "\n").encode())
            reply = json.loads(peer.makefile("r").readline())
        self.assertEqual(reply["status"], "rejected")
        self.f.parent([{"sandbox_policy": {"type":"danger-full-access"}, "permission_profile":{"type":"disabled"}}])
        rejected = self.goal(run, "set", "wrong policy", accepted=False)
        self.assertIn("permissions differ", rejected.stderr)
        self.assertFalse(any(r["method"] == "thread/goal/set" for r in self.requests(run)))
        self.f.parent([{}])
        self.f.access("interrupt", run.name)
        owner.communicate(timeout=8)

    def test_settled_absent_goal_preconditions_return_definitive_unsent_receipts(self):
        self.assertEqual(self.f.launch("retained no-goal handoff").returncode, 0)
        run = self.run_path()
        before = self.manifest(run)
        manifest = (run / "manifest.json").read_bytes()
        runtime = (run / "runtime.json").read_bytes()
        tree = (run / "tree.json").read_bytes()
        handoff = self.f.access("read", run.name).stdout
        for action in ("pause", "edit", "resume"):
            with self.subTest(action=action):
                refused = self.goal(run, action, "unused objective" if action == "edit" else None, accepted=False)
                receipt = json.loads(refused.stdout)
                self.assertEqual(receipt["status"], "rejected")
                self.assertIs(receipt["effect_sent"], False)
                self.assertEqual(receipt["operation"], "goal")
                self.assertEqual(receipt["action"], action)
                self.assertEqual(receipt["run_id"], run.name)
                self.assertEqual(receipt["revision"], before["revision"])
                self.assertIsNone(receipt["goal"])
                self.assertIn("no native goal exists", receipt["error"])
                self.assertEqual((run / "manifest.json").read_bytes(), manifest)
                self.assertEqual((run / "runtime.json").read_bytes(), runtime)
                self.assertEqual((run / "tree.json").read_bytes(), tree)
                self.assertFalse((run / "goal-metadata.json").exists())
                self.assertEqual(self.f.access("read", run.name).stdout, handoff)
        requests = self.requests(run)
        self.assertFalse(any(r["method"] in ("thread/goal/set", "thread/goal/clear", "thread/resume") for r in requests))
        self.assertEqual(sum(r["method"] == "turn/start" for r in requests), 1)

    def test_set_existing_and_unsupported_backend_preserve_settled_revision(self):
        run = self.completed_goal()
        manifest = (run / "manifest.json").read_bytes()
        peer = self.state(run)
        rejected = self.goal(run, "set", "must not replace", accepted=False)
        self.assertIn("already exists", rejected.stderr)
        receipt = json.loads(rejected.stdout)
        self.assertEqual(receipt["status"], "rejected")
        self.assertIs(receipt["effect_sent"], False)
        self.assertEqual(receipt["run_id"], run.name)
        self.assertEqual(receipt["goal"], peer["goal"])
        self.assertEqual((run / "manifest.json").read_bytes(), manifest)
        self.assertEqual(self.state(run), peer)
        self.assertFalse(json.loads((run / "tree.json").read_text())["members"][run.name]["active"])
        self.f.env["TEAM_BAD_BACKEND"] = "no-goal-control"
        rejected = self.goal(run, "pause", accepted=False)
        self.assertIn("unsupported native goal control", rejected.stderr)
        self.assertEqual((run / "manifest.json").read_bytes(), manifest)
        self.assertEqual(self.state(run), peer)

    def test_native_refusal_and_unknown_ack_are_not_fabricated_success(self):
        run = self.completed_goal()
        before = self.manifest(run)
        self.f.env["TEAM_GOAL_MUTATION_ERROR"] = "1"
        refusal = self.goal(run, "pause", accepted=False)
        self.assertEqual(json.loads(refusal.stdout)["status"], "rejected")
        self.assertIsNot(json.loads(refusal.stdout).get("effect_sent"), False)
        self.assertIn("fixture native goal refusal", refusal.stdout)
        self.f.env.pop("TEAM_GOAL_MUTATION_ERROR")
        self.f.env["TEAM_GOAL_MUTATION_REPLY"] = "{}"
        unknown = self.goal(run, "pause", accepted=False)
        self.assertEqual(json.loads(unknown.stdout)["status"], "unknown")
        self.assertIsNot(json.loads(unknown.stdout).get("effect_sent"), False)
        self.assertIn("do not blindly retry", unknown.stdout)
        self.assertIsInstance(json.loads(unknown.stdout)["request_id"], int)
        self.assertTrue(json.loads(unknown.stdout)["logs"].startswith(str(run)))
        self.assertEqual(self.state(run)["goal"]["status"], "paused")
        self.assertEqual(self.manifest(run)["result"], before["result"])
        self.assertEqual(self.manifest(run)["revision"], before["revision"])

    def test_new_command_never_returns_older_unknown_delivery(self):
        self.assertEqual(self.f.launch("ordinary handoff").returncode, 0)
        run = self.run_path()
        self.f.env["TEAM_GOAL_MUTATION_REPLY"] = "{}"
        unknown = json.loads(self.goal(run, "clear", accepted=False).stdout)
        self.assertEqual(unknown["status"], "unknown")
        pending = self.manifest(run)["goal_control_pending"]
        self.f.env.pop("TEAM_GOAL_MUTATION_REPLY")
        for action in ("pause", "resume", "set"):
            with self.subTest(action=action):
                if action == "set":
                    self.f.env["TEAM_GOAL_REPLY"] = "{}"
                result = self.goal(run, action, "not admitted" if action == "set" else None, accepted=False)
                if action == "set":
                    self.assertIn("missing required native Goal snapshot", result.stderr)
                else:
                    rejected = json.loads(result.stdout)
                    self.assertEqual((rejected["status"], rejected["action"]), ("rejected", action))
                    self.assertIs(rejected["effect_sent"], False)
                self.assertEqual(self.manifest(run)["revision"], 1)
                self.assertEqual(self.manifest(run)["goal_control_pending"], pending)
        self.assertEqual(sum(r["method"] == "thread/goal/clear" for r in self.requests(run)), 1)
        self.assertFalse(any(r["method"] == "thread/goal/set" for r in self.requests(run)))

    def test_cold_selection_refuses_reserved_predecessor_before_recovery_or_metadata(self):
        self.assertEqual(self.f.launch("retained assignment").returncode, 0)
        run = self.run_path()
        self.f.env["TEAM_GOAL_MUTATION_REPLY"] = "{}"
        self.assertEqual(json.loads(self.goal(run, "clear", accepted=False).stdout)["status"], "unknown")
        self.f.env.pop("TEAM_GOAL_MUTATION_REPLY")
        tree_path = run / "tree.json"
        tree = json.loads(tree_path.read_text())
        member = tree["members"][run.name]
        member.update(active=True, revision=2, prepublication={"previous":dict(member)})
        tree_path.write_text(json.dumps(tree))
        path = run / "manifest.json"
        # Make the effect of even an unsolicited ACK rescan observable.
        latest = self.manifest(run)
        latest["goal_control_receipt"]["error"] = "retained diagnostic from prior owner"
        path.write_text(json.dumps(latest))
        before = path.read_bytes(), tree_path.read_bytes(), self.requests(run), self.state(run)
        for args in [("goal", "clear"), ("goal", "set", "never dispatched"), ("resume",)]:
            with self.subTest(args=args):
                result = self.f.access(args[0], run.name, *args[1:])
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("guarded recovery", result.stderr)
                self.assertEqual(before, (path.read_bytes(), tree_path.read_bytes(), self.requests(run), self.state(run)))
                self.assertFalse((run / "revisions/000002").exists())

    def test_new_goal_archives_older_unknown_pair_and_returns_its_own_ack(self):
        self.assertEqual(self.f.launch("retained assignment").returncode, 0)
        run = self.run_path()
        self.f.env["TEAM_GOAL_MUTATION_REPLY"] = "{}"
        self.assertEqual(json.loads(self.goal(run, "clear", accepted=False).stdout)["status"], "unknown")
        self.f.env.pop("TEAM_GOAL_MUTATION_REPLY")
        # Reconcile the current attempt first, without dispatching a second mutation.
        self.goal(run, "pause", accepted=False)
        before = self.manifest(run)
        pair = {"pending":before["goal_control_pending"], "receipt":before["goal_control_receipt"]}
        self.assertEqual(pair["receipt"]["status"], "unknown")
        self.f.env["TEAM_GOAL_MODE"] = "resume"
        receipt = self.goal(run, "set", "fresh objective")
        final = self.manifest(run)
        self.assertEqual((receipt["action"], receipt["revision"], receipt["goal"]["objective"]),
                         ("set", 2, "fresh objective"))
        self.assertEqual(final["goal_control_unresolved"], before.get("goal_control_unresolved", []) + [pair])
        self.assertEqual(final["goal_control_receipt"]["logs"], receipt["logs"])
        self.assertNotIn("goal_control_pending", final)
        self.assertEqual([r["method"] for r in self.requests(run)].count("thread/goal/clear"), 1)
        self.assertEqual([r["method"] for r in self.requests(run)].count("thread/goal/set"), 1)

    @unittest.skipUnless(os.name == "posix", "POSIX native tree lock fixture")
    def test_deadline_while_waiting_for_enqueue_lock_sends_no_effect(self):
        import fcntl
        for live in (False, True):
            with self.subTest(live=live):
                self.f = TeamFixture(self.addCleanup)
                boundary = Boundary()
                self.addCleanup(boundary.close)
                self.f.env.update(boundary.environment, TEAM_PAUSE_AT="thread/goal/get")
                if live:
                    owner, run, _ = self.f.start_control_fixture()
                    action = ["edit", "never sent"]
                else:
                    self.assertEqual(self.f.launch("ordinary handoff").returncode, 0)
                    run = self.run_path()
                    action = ["clear"]
                command = self.start_cli(run, "goal", run.name, *action)
                boundary.reached()
                with (run / "tree.lock").open("rb") as lock:
                    fcntl.flock(lock, fcntl.LOCK_EX)
                    boundary.release()
                    time.sleep(3.4)  # Hold past the native control's three-second deadline.
                stdout, stderr = command.communicate(timeout=8)
                self.assertNotEqual(command.returncode, 0, stderr)
                receipt = json.loads(stdout)
                self.assertEqual(receipt["status"], "rejected", receipt)
                self.assertIs(receipt["effect_sent"], False)
                self.assertNotIn("goal_control_pending", self.manifest(run))
                self.assertIsNone(self.state(run).get("goal"))
                self.assertFalse(any(r["method"] in ("thread/goal/set", "thread/goal/clear") for r in self.requests(run)))
                if live:
                    self.f.access("interrupt", run.name)
                    owner.communicate(timeout=8)

    def test_native_budget_limited_pause_reports_effective_status_without_repair(self):
        self.f.env["TEAM_GOAL_MODE"] = "budgetLimited"
        result = self.f.launch("budget-limited goal")
        self.assertNotEqual(result.returncode, 0)
        run = self.run_path()
        before = self.state(run)["goal"]
        result = self.goal(run, "pause", accepted=False)
        receipt = json.loads(result.stdout)
        self.assertEqual(receipt["status"], "rejected")
        self.assertEqual(receipt["goal"], before)
        self.assertEqual(receipt["goal"]["status"], "budgetLimited")
        self.assertIn("did not apply", receipt["error"])
        self.assertEqual(self.state(run)["goal"], before)
        mutation, = [r for r in self.requests(run) if r["method"] == "thread/goal/set"]
        self.assertEqual(set(mutation["params"]), {"threadId", "status", "origin"})

    def test_bookmark_selection_uses_the_retained_run_and_creator(self):
        run = self.completed_goal()
        bookmark = self.f.access("bookmark", run.name, "--label", "proof")
        self.assertEqual(bookmark.returncode, 0, bookmark.stderr)
        result = self.f.access("goal", "@proof", "pause")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["run_id"], run.name)
        self.assertEqual(self.manifest(run)["native_goal"]["status"], "paused")

    def test_pause_between_native_turns_uses_the_same_owner_without_kickoff(self):
        self.f.env["TEAM_GOAL_MODE"] = "gap"
        owner, run, _ = self.f.start_control_fixture()
        self.f.wait_stderr_notice(owner, "pira_team awaiting native continuation")
        self.assertIsNone(json.loads((run / "control.json").read_text())["turn_id"])
        receipt = self.goal(run, "pause")
        self.assertEqual(receipt["goal"]["status"], "paused")
        owner.communicate(timeout=8)
        self.assertEqual(self.state(run)["turns"], 1)
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)
        self.assertEqual(self.manifest(run)["native_goal"]["status"], "paused")

    def test_live_native_refusal_or_unknown_ack_does_not_stop_the_workload(self):
        for variable, value, status in [("TEAM_GOAL_MUTATION_ERROR", "1", "rejected"),
                                        ("TEAM_GOAL_MUTATION_REPLY", "{}", "unknown")]:
            with self.subTest(status=status):
                self.f = TeamFixture(self.addCleanup)
                self.f.env[variable] = value
                owner, run, _ = self.f.start_control_fixture()
                result = self.goal(run, "set", "native outcome", accepted=False)
                self.assertEqual(json.loads(result.stdout)["status"], status)
                self.assertIsNone(owner.poll())
                self.assertEqual(self.manifest(run)["status"], "running")
                self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)
                self.f.access("interrupt", run.name)
                owner.communicate(timeout=8)

    def test_cold_publication_failure_cannot_mutate_goal_or_strand_owner(self):
        first = self.f.launch("retained handoff")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = self.run_path()
        before = (run / "manifest.json").read_bytes()
        (run / "revisions/000002").mkdir(mode=0o700)
        result = self.goal(run, "set", "must not activate before publication", accepted=False)
        self.assertIn("File exists", result.stderr)
        self.assertEqual((run / "manifest.json").read_bytes(), before)
        self.assertIsNone(self.state(run).get("goal"))
        self.assertFalse(any(r["method"] == "thread/goal/set" for r in self.requests(run)))
        self.assertFalse(json.loads((run / "tree.json").read_text())["members"][run.name]["active"])
        self.assertFalse(any(r["method"] == "thread/resume" for r in self.requests(run)))

    def start_cli(self, run, *args):
        self.metadata_fixture()
        process = subprocess.Popen([str(self.f.bin), *args, "--store", str(self.f.root / "logs")],
            env=self.f.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        def cleanup():
            if process.poll() is None:
                process.kill()
            process.communicate(timeout=8)
        self.addCleanup(cleanup)
        return process

    def wait_request(self, run, method):
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            if any(r.get("method") == method for r in self.requests(run)):
                return
            time.sleep(.01)
        self.fail("request not observed: " + method)

    def test_native_only_absent_state_never_falls_back_to_client_turn(self):
        self.assertEqual(self.f.launch("retained").returncode, 0)
        run = self.run_path()
        self.f.env["TEAM_GOAL_REPLY"] = '{"goal":null}'
        receipt = self.goal(run, "set", "native only")
        self.assertIn("no active native goal", receipt["continuation_error"])
        self.assertIsNone(receipt["observed_goal"])
        self.assertIsNone(self.manifest(run)["native_goal"])
        self.assertFalse(any(r["method"] == "thread/resume" for r in self.requests(run)))
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)
        self.assertEqual(sum(r["method"] == "thread/inject_items" for r in self.requests(run)), 1)

    def test_native_only_invalid_handoff_never_launches_format_repair(self):
        self.f.env["TEAM_CANDIDATE"] = self.f.candidate('{"ok":true}')
        self.assertEqual(self.f.launch("JSON handoff", "--format", "json").returncode, 0)
        run = self.run_path()
        before = self.f.access("read", run.name).stdout
        self.f.env.update(TEAM_GOAL_MODE="resume", TEAM_CANDIDATE=self.f.candidate("{"),
                          TEAM_REPAIRED=self.f.candidate('{"repair":true}'))
        receipt = self.goal(run, "set", "native only JSON")
        self.assertEqual(receipt["continuation_status"], "incomplete")
        self.assertIn("no ordinary format repair", receipt["continuation_error"])
        self.assertFalse((run / "revisions/000002/repair").exists())
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)
        self.assertEqual(self.f.access("read", run.name).stdout, before)

    def test_closed_subtree_rejection_does_not_reopen_or_change_epoch(self):
        run = self.completed_goal()
        result = self.f.access("interrupt", "-r", run.name)
        self.assertEqual(result.returncode, 0, result.stderr)
        tree = (run / "tree.json").read_bytes()
        manifest = (run / "manifest.json").read_bytes()
        mutations = sum(r["method"] == "thread/goal/set" for r in self.requests(run))
        rejected = self.goal(run, "set", "do not reopen", accepted=False)
        self.assertIn("gate is closed", rejected.stderr)
        self.assertEqual((run / "tree.json").read_bytes(), tree)
        self.assertEqual((run / "manifest.json").read_bytes(), manifest)
        self.assertEqual(sum(r["method"] == "thread/goal/set" for r in self.requests(run)), mutations)

    def test_live_native_change_invalidates_get_before_mutation(self):
        self.f.env["TEAM_GOAL_READ_RACE"] = "1"
        owner, run, _ = self.f.start_control_fixture()
        result = self.goal(run, "set", "stale", accepted=False)
        self.assertIn("changed during control state read", result.stdout)
        self.assertFalse(any(r["method"] == "thread/goal/set" for r in self.requests(run)))
        self.f.access("interrupt", run.name)
        owner.communicate(timeout=8)

    def test_interrupt_admitted_during_read_prevents_later_goal_mutation(self):
        boundary = Boundary()
        self.addCleanup(boundary.close)
        self.f.env.update(boundary.environment, TEAM_PAUSE_AT="thread/goal/get")
        owner, run, _ = self.f.start_control_fixture()
        goal = self.start_cli(run, "goal", run.name, "set", "must not send")
        boundary.reached()
        interrupt = self.start_cli(run, "interrupt", run.name)
        self.wait_request(run, "turn/interrupt")
        boundary.release()
        stdout, stderr = goal.communicate(timeout=8)
        self.assertNotEqual(goal.returncode, 0, stderr)
        self.assertEqual(json.loads(stdout)["status"], "rejected")
        self.assertIn("not sent", stdout)
        _, stderr = interrupt.communicate(timeout=8)
        self.assertEqual(interrupt.returncode, 0, stderr)
        owner.communicate(timeout=8)
        self.assertFalse(any(r["method"] == "thread/goal/set" for r in self.requests(run)))

    def test_late_ack_across_turn_settlement_is_retained_without_replay(self):
        self.f.env["TEAM_GOAL_FINISH_BEFORE_ACK"] = "1"
        owner, run, _ = self.f.start_control_fixture()
        receipt = self.goal(run, "set", "ACK survives final turn")
        self.assertEqual(receipt["status"], "accepted")
        owner.communicate(timeout=10)
        self.assertEqual(self.manifest(run)["goal_control_receipt"]["status"], "accepted")
        self.assertEqual(sum(r["method"] == "thread/goal/set" for r in self.requests(run)), 1)
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)

    def test_missing_live_ack_is_bounded_and_does_not_end_research_turn(self):
        self.f.env["TEAM_GOAL_DROP_ACK"] = "1"
        owner, run, _ = self.f.start_control_fixture()
        start = time.monotonic()
        result = self.goal(run, "set", "unknown ACK", accepted=False)
        self.assertLess(time.monotonic() - start, 5)
        self.assertEqual(json.loads(result.stdout)["status"], "unknown")
        self.assertIsNone(owner.poll())
        self.assertEqual(self.manifest(run)["goal_control_receipt"]["status"], "unknown")
        self.f.access("interrupt", run.name)
        owner.communicate(timeout=10)

    def test_metadata_rpc_deadline_cleans_its_own_process(self):
        self.assertEqual(self.f.launch("retained").returncode, 0)
        run = self.run_path()
        before = (run / "manifest.json").read_bytes()
        for stage in ("schema", "initialize"):
            with self.subTest(stage=stage):
                boundary = Boundary()
                self.addCleanup(boundary.close)
                self.f.env.update(boundary.environment, TEAM_PAUSE_AT=stage)
                goal = self.start_cli(run, "goal", run.name, "clear")
                boundary.reached()
                start = time.monotonic()
                _, stderr = goal.communicate(timeout=9)
                self.assertNotEqual(goal.returncode, 0)
                self.assertIn("deadline", stderr)
                self.assertLess(time.monotonic() - start, 8)
                self.assertEqual((run / "manifest.json").read_bytes(), before)

    @unittest.skipUnless(os.name == "posix", "POSIX deterministic owner death fixture")
    def test_owner_death_after_mutation_has_bound_recoverable_revision(self):
        self.assertEqual(self.f.launch("old handoff").returncode, 0)
        run = self.run_path()
        old_handoff = self.f.access("read", run.name).stdout
        old_artifact = self.manifest(run)["artifact"]
        boundary = Boundary()
        self.addCleanup(boundary.close)
        self.f.env.update(boundary.environment, TEAM_PAUSE_AT="thread/goal/set", TEAM_PAUSE_DIRECTORY="000002", TEAM_GOAL_MODE="resume")
        goal = self.start_cli(run, "goal", run.name, "set", "crash after mutation")
        boundary.reached()
        manifest = self.manifest(run)
        runtime = json.loads((run / "runtime.json").read_text())
        self.assertEqual(manifest["status"], "running")
        self.assertEqual(manifest["revision"], runtime["revision"])
        self.assertEqual(manifest["attempts"][-1]["logs"], runtime["attempt_logs"])
        backend_exited = process_exit_waiter(runtime["backend_pid"])
        goal.kill()
        boundary.release()
        backend_exited()
        goal.communicate(timeout=8)
        recovered = self.f.access("interrupt", "-r", run.name)
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        self.assertFalse(json.loads((run / "tree.json").read_text())["members"][run.name]["active"])
        retained = self.f.access("read", run.name, old_artifact)
        self.assertEqual(retained.returncode, 0, retained.stderr)
        self.assertEqual(retained.stdout, old_handoff)
        self.assertEqual(self.manifest(run)["artifact"], old_artifact)
        self.assertEqual(self.manifest(run)["goal_control_receipt"]["status"], "unknown")
        self.f.env.pop("TEAM_PAUSE_AT")
        self.f.env.pop("TEAM_PAUSE_DIRECTORY")
        resumed = self.f.access("resume", run.name)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(sum(r["method"] == "thread/goal/set" for r in self.requests(run)), 1)

    def test_native_observation_after_mutation_is_not_overwritten_by_older_ack(self):
        self.f.env["TEAM_GOAL_CHANGE_BEFORE_ACK"] = "1"
        owner, run, _ = self.f.start_control_fixture()
        receipt = self.goal(run, "set", "native changed meanwhile")
        self.assertEqual(receipt["goal"]["status"], "active")
        self.assertEqual(receipt["observed_goal"]["status"], "complete")
        self.assertEqual(self.manifest(run)["native_goal"]["status"], "complete")
        self.f.access("interrupt", run.name)
        owner.communicate(timeout=8)

    def test_cold_native_ack_then_confirming_notification_still_uses_native_resume(self):
        self.f.env["TEAM_GOAL_NOTIFY_AFTER_ACK"] = "1"
        run = self.completed_goal()
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)
        self.assertEqual(sum(r["method"] == "thread/resume" for r in self.requests(run)), 1)

    def test_unknown_cold_mutation_requires_goal_read_before_ordinary_legacy_resume(self):
        self.assertEqual(self.f.launch("retained").returncode, 0)
        run = self.run_path()
        self.f.env["TEAM_GOAL_MUTATION_REPLY"] = "{}"
        result = self.goal(run, "set", "possibly active", accepted=False)
        self.assertEqual(json.loads(result.stdout)["status"], "unknown")
        self.f.env.pop("TEAM_GOAL_MUTATION_REPLY")
        self.f.env["TEAM_BAD_BACKEND"] = "no-goals"
        resumed = self.f.access("resume", run.name)
        self.assertNotEqual(resumed.returncode, 0, resumed.stdout)
        self.assertIn("thread/goal/get unavailable", resumed.stderr)
        self.assertFalse(any(r["method"] == "thread/resume" for r in self.requests(run)))
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)

    def test_owned_native_only_initial_read_has_deadline_before_mutation(self):
        self.assertEqual(self.f.launch("retained").returncode, 0)
        run = self.run_path()
        boundary = Boundary()
        self.addCleanup(boundary.close)
        self.f.env.update(boundary.environment, TEAM_PAUSE_AT="thread/goal/get", TEAM_PAUSE_DIRECTORY="000002")
        goal = self.start_cli(run, "goal", run.name, "set", "read must be bounded")
        boundary.reached()
        start = time.monotonic()
        _, stderr = goal.communicate(timeout=9)
        self.assertNotEqual(goal.returncode, 0)
        self.assertIn("deadline", stderr)
        self.assertIn("mutation not sent", stderr)
        self.assertLess(time.monotonic() - start, 8)
        self.assertFalse(any(r["method"] in ("thread/goal/set", "thread/resume") for r in self.requests(run)))
        self.assertIsNone(self.state(run).get("goal"))

    def test_native_only_staged_review_stops_at_checkpoint_without_phase_kickoff(self):
        self.f.env["TEAM_GOAL_MODE"] = "exit"
        self.assertNotEqual(self.f.launch("review then implement", "--inject-review", "--inject-implement").returncode, 0)
        run = self.run_path()
        self.f.env["TEAM_GOAL_MODE"] = "resume"
        receipt = self.goal(run, "resume")
        self.assertEqual(receipt["continuation_status"], "incomplete")
        self.assertIn("review checkpoint", receipt["continuation_error"])
        state = self.manifest(run)
        self.assertEqual(state["stage"], "review")
        self.assertTrue(state["review_checkpoint"])
        self.assertFalse((run / "revisions/000002/implementation").exists())
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)
        self.assertEqual(sum(r["method"] == "thread/resume" for r in self.requests(run)), 1)

    def test_live_objective_upserts_follow_native_semantics_without_presence_distinction(self):
        owner, run, _ = self.f.start_control_fixture()
        created = self.goal(run, "edit", "native create by edit")
        self.assertEqual(created["goal"]["status"], "active")
        self.goal(run, "pause")
        replaced = self.goal(run, "set", "native replace by set")
        self.assertEqual(replaced["goal"]["status"], "paused")
        self.assertEqual(replaced["goal"]["objective"], "native replace by set")
        objectives = [r["params"] for r in self.requests(run) if r["method"] == "thread/goal/set" and "objective" in r["params"]]
        self.assertEqual(len(objectives), 2)
        self.assertTrue(all("status" not in params for params in objectives))
        self.f.access("interrupt", run.name)
        owner.communicate(timeout=8)

    def test_coordinator_stopped_child_metadata_is_credentialless_and_execution_is_admitted(self):
        import hashlib
        import test_subteams
        case = test_subteams.SubteamTests()
        case.setUp()
        self.addCleanup(case.doCleanups)
        key = "synthetic-goal-parent-key"
        case.env.update(CODEX_API_KEY=key, TEAM_EXPECT_AUTH_SHA256=hashlib.sha256(key.encode()).hexdigest())
        owner, coordinator = case.start()
        child = case.child(coordinator)
        case.finish(child["run_id"])
        self.assertEqual(case.command(coordinator, operation="wait", handle=child["handle"])["returncode"], 0)
        run = case.root / "logs" / child["run_id"]
        parent_endpoint = case.root / "logs" / coordinator / "control.json"
        retained_endpoint = parent_endpoint.read_bytes()
        legacy = json.loads(retained_endpoint)
        legacy.pop("goal_metadata_node")
        parent_endpoint.write_text(json.dumps(legacy))
        try:
            refused = case.command(coordinator, "goal", child["run_id"], "clear")
            self.assertNotEqual(refused["returncode"], 0, refused)
            self.assertIn("Node pin", refused["stderr"])
        finally:
            parent_endpoint.write_bytes(retained_endpoint)
        def command(action, objective=None):
            args = ["goal", child["run_id"], action] + ([objective] if objective is not None else [])
            result = case.command(coordinator, *args, env={"TEAM_GOAL_MODE":"resume"})
            self.assertEqual(result["returncode"], 0, result)
            receipt = json.loads(result["stdout"])
            self.assertEqual(receipt["status"], "accepted", receipt)
            return receipt
        command("set", "owned child goal")
        self.assertEqual(case.manifest(child["run_id"])["revision"], 2)
        before = case.manifest(child["run_id"])
        handoff = case.command(coordinator, "read", child["run_id"])["stdout"]
        binding = (run / "runtime.json").read_bytes()
        tree = (case.root / "logs" / coordinator / "tree.json").read_bytes()
        command("pause")
        command("edit", "updated child objective")
        self.assertEqual((run / "runtime.json").read_bytes(), binding)
        self.assertEqual((case.root / "logs" / coordinator / "tree.json").read_bytes(), tree)
        self.assertEqual(case.command(coordinator, "read", child["run_id"])["stdout"], handoff)
        self.assertEqual(case.manifest(child["run_id"])["revision"], before["revision"])
        rejected = case.command(coordinator, "goal", child["run_id"], "clear", env={"CODEX_THREAD_ID":"wrong-owner"})
        self.assertNotEqual(rejected["returncode"], 0, rejected)
        resumed = command("resume")
        self.assertEqual(resumed["continuation_status"], "completed")
        self.assertEqual(case.manifest(child["run_id"])["revision"], 3)
        current_tree = json.loads((case.root / "logs" / coordinator / "tree.json").read_text())
        self.assertTrue(current_tree["members"][child["run_id"]]["credential_claimed"])
        self.assertFalse(current_tree["members"][child["run_id"]]["active"])
        command("clear")
        self.assertEqual(case.manifest(child["run_id"])["revision"], 3)
        requests = [json.loads(line) for path in run.rglob("requests.jsonl") for line in path.read_text().splitlines()]
        self.assertEqual(sum(r["method"] == "turn/start" for r in requests), 1)
        self.assertEqual(sum(r["method"] == "thread/resume" for r in requests), 2)
        case.finish(coordinator)
        self.assertEqual(case.wait(owner)[0], 0)

    def test_claude_coordinator_controls_stopped_codex_child_with_codex_launcher(self):
        import test_subteams
        from test_claude import install_claude
        case = test_subteams.SubteamTests()
        case.setUp()
        self.addCleanup(case.doCleanups)
        case.parent([{"sandbox_policy":{"type":"danger-full-access"}}])
        install_claude(case.root, case.env)
        case.env["TEAM_CANDIDATE"] = json.dumps({"status":"completed", "format":"text", "content":"mixed parent handoff"})
        owner = subprocess.Popen([str(case.bin), "run", "--model", "claude-fixture", "--effort", "low",
            "--task", "mixed-service", "--completion-gate", "Integrate child", "--allow-subteam",
            "--cwd", str(case.root), "--store", str(case.root / "logs")], env=case.env,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        case.wait_stderr_notice(owner, "pira_team active:")
        run, = (case.root / "logs").glob("*/control.json")
        coordinator = run.parent.name
        case.processes.append((owner, coordinator))
        endpoint = json.loads(run.read_text())
        self.assertEqual(Path(endpoint["goal_metadata_program"]).stem, "codex")
        child = case.command(coordinator, "run", "--model", "test-model", "--effort", "high",
            "--task", "subteam-service", "--completion-gate", "Finish child", operation="start")
        case.finish(child["run_id"])
        self.assertEqual(case.command(coordinator, operation="wait", handle=child["handle"])["returncode"], 0)
        for action, objective in (("set", "mixed goal"), ("pause", None), ("edit", "mixed replacement"), ("resume", None), ("clear", None)):
            args = ["goal", child["run_id"], action] + ([objective] if objective else [])
            result = case.command(coordinator, *args, env={"TEAM_GOAL_MODE":"resume"})
            self.assertEqual(result["returncode"], 0, result)
            self.assertEqual(json.loads(result["stdout"])["status"], "accepted", result)
        self.assertEqual(case.manifest(child["run_id"])["revision"], 3)
        case.finish(coordinator)
        self.assertEqual(case.wait(owner)[0], 0)

    @unittest.skipUnless(os.name == "posix", "POSIX npm launcher fixture")
    def test_missing_optional_codex_node_does_not_block_ordinary_claude_run(self):
        import sys
        from test_claude import install_claude
        self.f.parent([{"sandbox_policy":{"type":"danger-full-access"}}])
        install_claude(self.f.root, self.f.env)
        claude = self.f.root / "claude"
        claude.write_text(claude.read_text().replace("#!/usr/bin/env python3", f"#!{sys.executable} -B", 1))
        codex = self.f.root / "codex"
        lines = codex.read_text().splitlines(keepends=True)
        lines[0] = "#!/usr/bin/env node\n"
        codex.write_text("".join(lines))
        self.f.env["PATH"] = str(self.f.root)
        result = subprocess.run([str(self.f.bin), "run", "--model", "claude-fixture", "--effort", "low",
            "--task", "ordinary Claude", "--completion-gate", "Return handoff", "--cwd", str(self.f.root),
            "--store", str(self.f.root / "logs")], env=self.f.env, text=True, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.manifest(self.run_path())["status"], "completed")

    @unittest.skipUnless(os.name == "posix", "POSIX npm env-node launcher fixture")
    def test_root_and_coordinator_pin_env_node_metadata_without_child_path_fallback(self):
        import shlex
        import sys
        import test_subteams
        def stage_node(root):
            codex = root / "codex"
            lines = codex.read_text().splitlines(keepends=True)
            lines[0] = "#!/usr/bin/env node\n"
            codex.write_text("".join(lines))
            node = root / "node"
            node.write_text("#!/bin/sh\nscript=$1; shift\nexec " + shlex.quote(sys.executable) + ' -B "$script" "$@"\n')
            node.chmod(0o700)
            return node
        stage_node(self.f.root)
        self.assertEqual(self.f.launch("root npm fixture").returncode, 0)
        root_run = self.run_path()
        self.assertFalse(self.goal(root_run, "clear")["native"]["cleared"])
        case = test_subteams.SubteamTests()
        case.setUp()
        self.addCleanup(case.doCleanups)
        node = stage_node(case.root)
        owner, coordinator = case.start()
        endpoint = json.loads((case.root / "logs" / coordinator / "control.json").read_text())
        self.assertEqual(Path(endpoint["goal_metadata_program"]), case.root / "codex")
        self.assertEqual(Path(endpoint["goal_metadata_node"]), node)
        child = case.child(coordinator)
        case.finish(child["run_id"])
        self.assertEqual(case.command(coordinator, operation="wait", handle=child["handle"])["returncode"], 0)
        poison = case.root / "poison"
        poison.mkdir()
        wrong_node = poison / "node"
        wrong_node.write_text("#!/bin/sh\nexit 72\n")
        wrong_node.chmod(0o700)
        result = case.command(coordinator, "goal", child["run_id"], "clear", env={"PATH":str(poison) + os.pathsep + os.defpath})
        self.assertEqual(result["returncode"], 0, result)
        self.assertEqual(json.loads(result["stdout"])["status"], "accepted")
        case.finish(coordinator)
        self.assertEqual(case.wait(owner)[0], 0)

    def test_live_set_and_edit_admit_native_successor_before_ack_without_goal_notification(self):
        for action in ("set", "edit"):
            with self.subTest(action=action):
                self.f.env.update(TEAM_GOAL_SUCCESSOR_BEFORE_ACK="1", TEAM_GOAL_HOLD_SUCCESSOR="1")
                owner, run, _ = self.f.start_control_fixture()
                receipt = self.goal(run, action, "native upsert continuation")
                self.assertEqual(receipt["status"], "accepted")
                self.f.wait_stderr_notice(owner, "pira_team native continuation:")
                self.assertIsNone(owner.poll())
                self.assertEqual(len(self.state(run)["native_turns"]), 1)
                self.f.access("interrupt", run.name)
                owner.communicate(timeout=8)

    def test_between_turn_idle_read_cannot_settle_a_new_native_upsert(self):
        for action in ("set", "edit"):
            with self.subTest(action=action):
                boundary = Boundary()
                self.addCleanup(boundary.close)
                self.f.env.update(boundary.environment, TEAM_PAUSE_AT="thread/read", TEAM_GOAL_MODE="gap",
                    TEAM_GOAL_SUCCESSOR_BEFORE_ACK="1", TEAM_GOAL_HOLD_SUCCESSOR="1", TEAM_GOAL_ADMISSION_DELAY=".3")
                owner, run, _ = self.f.start_control_fixture()
                boundary.reached()
                before = sum(r["method"] == "thread/goal/get" for r in self.requests(run))
                goal = self.start_cli(run, "goal", run.name, action, "fresh native admission")
                deadline = time.monotonic() + 3
                while sum(r["method"] == "thread/goal/get" for r in self.requests(run)) == before:
                    self.assertLess(time.monotonic(), deadline, "goal get was not dispatched")
                    time.sleep(.01)
                boundary.release()
                stdout, stderr = goal.communicate(timeout=8)
                self.assertEqual(goal.returncode, 0, stderr)
                self.assertEqual(json.loads(stdout)["status"], "accepted")
                self.f.wait_stderr_notice(owner, "pira_team native continuation:")
                self.assertIsNone(owner.poll())
                self.f.access("interrupt", run.name)
                owner.communicate(timeout=8)

    def test_pause_and_clear_ack_does_not_discard_already_admitted_successor(self):
        for action, notified in (("pause", True), ("clear", True), ("pause", False), ("clear", False)):
            with self.subTest(action=action, notified=notified):
                self.f.env.update(TEAM_GOAL_STOP_SUCCESSOR_AFTER_ACK="1", TEAM_GOAL_HOLD_SUCCESSOR="1", TEAM_GOAL_SILENT_ACTIVE="0" if notified else "1")
                owner, run, _ = self.f.start_control_fixture()
                if notified:
                    self.goal(run, "set", "goal with admitted successor")
                self.goal(run, action)
                self.f.wait_stderr_notice(owner, "pira_team native continuation:")
                self.assertIsNone(owner.poll())
                endpoint = json.loads((run / "control.json").read_text())
                self.assertEqual(endpoint["turn_id"], self.state(run)["native_turns"][-1]["id"])
                self.assertEqual(self.manifest(run)["status"], "running")
                self.f.access("interrupt", run.name)
                owner.communicate(timeout=8)

    @unittest.skipUnless(os.name == "posix", "POSIX owner death fixture")
    def test_published_native_startup_death_before_bind_requires_empty_schema_scope(self):
        self.assertEqual(self.f.launch("retained handoff").returncode, 0)
        run = self.run_path()
        prior = self.f.access("read", run.name).stdout
        artifact = self.manifest(run)["artifact"]
        boundary = Boundary()
        self.addCleanup(boundary.close)
        self.f.env.update(boundary.environment, TEAM_PAUSE_AT="schema", TEAM_PAUSE_DIRECTORY="000002")
        goal = self.start_cli(run, "goal", run.name, "set", "never delivered")
        boundary.reached()
        state = self.manifest(run)
        self.assertEqual(state["revision"], 2)
        self.assertEqual(state["status"], "running")
        record = run / "revisions/000002/schema-process.json"
        deadline = time.monotonic() + 3
        while True:
            scope = json.loads(record.read_text())
            if scope["state"] == "bound":
                break
            self.assertLess(time.monotonic(), deadline, "schema native identity publication stalled")
            time.sleep(.01)
        exited = process_exit_waiter(scope["backend_pid"])
        goal.kill()
        goal.communicate(timeout=8)
        refused = self.f.access("interrupt", "-r", run.name)
        self.assertNotEqual(refused.returncode, 0, refused.stdout)
        self.assertTrue(json.loads((run / "tree.json").read_text())["members"][run.name]["active"])
        boundary.release()
        exited()
        recovered = self.f.access("interrupt", "-r", run.name)
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        self.assertFalse(json.loads((run / "tree.json").read_text())["members"][run.name]["active"])
        self.assertFalse(any(r["method"] == "thread/goal/set" for r in self.requests(run)))
        self.assertEqual(self.f.access("read", run.name, artifact).stdout, prior)
        self.assertEqual(self.manifest(run)["status"], "interrupted")

    @unittest.skipUnless(os.name == "posix", "POSIX owner death fixture")
    def test_metadata_backend_surviving_launcher_blocks_recovery_and_new_mutation(self):
        run = self.completed_goal()
        boundary = Boundary()
        self.addCleanup(boundary.close)
        self.f.env.update(boundary.environment, TEAM_PAUSE_AT="thread/goal/set")
        goal = self.start_cli(run, "goal", run.name, "edit", "sent once")
        boundary.reached()
        marker = json.loads((run / "goal-metadata.json").read_text())
        scope = json.loads((Path(marker["logs"]) / "backend-process.json").read_text())
        exited = process_exit_waiter(scope["backend_pid"])
        pending = self.manifest(run)["goal_control_pending"]
        goal.kill()
        goal.communicate(timeout=8)
        self.f.env.pop("TEAM_PAUSE_AT")
        rejected = self.goal(run, "clear", accepted=False)
        self.assertIn("scope", rejected.stderr)
        self.assertEqual(self.manifest(run)["goal_control_pending"], pending)
        self.assertTrue((run / "goal-metadata.json").exists())
        interrupted = self.f.access("interrupt", "-r", run.name)
        self.assertNotEqual(interrupted.returncode, 0, interrupted.stdout)
        boundary.release()
        exited()
        recovered = self.f.access("interrupt", "-r", run.name)
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        self.assertFalse((run / "goal-metadata.json").exists())
        self.assertEqual(self.manifest(run)["goal_control_receipt"]["status"], "unknown")
        self.goal(run, "clear")
        unresolved = self.manifest(run)["goal_control_unresolved"][-1]
        self.assertEqual(unresolved["pending"], pending)
        self.assertEqual(unresolved["receipt"]["status"], "unknown")
        edits = [r for r in self.requests(run) if r["method"] == "thread/goal/set" and r["params"].get("objective") == "sent once"]
        self.assertEqual(len(edits), 1)

    def test_clean_metadata_pin_refusal_retires_pre_process_ownership_and_can_retry(self):
        import test_subteams
        case = test_subteams.SubteamTests()
        case.setUp()
        self.addCleanup(case.doCleanups)
        owner, coordinator = case.start()
        child = case.child(coordinator)
        case.finish(child["run_id"])
        self.assertEqual(case.command(coordinator, operation="wait", handle=child["handle"])["returncode"], 0)
        run = case.root / "logs" / child["run_id"]
        before = case.manifest(child["run_id"])
        handoff = case.command(coordinator, "read", child["run_id"])["stdout"]
        tree = (case.root / "logs" / coordinator / "tree.json").read_bytes()
        binding = (run / "runtime.json").read_bytes()
        control = case.root / "logs" / coordinator / "control.json"
        original = control.read_bytes()
        invalid = json.loads(original)
        invalid["goal_metadata_node"] = str(case.root / ("codex.exe" if os.name == "nt" else "codex"))
        control.write_text(json.dumps(invalid))
        try:
            rejected = case.command(coordinator, "goal", child["run_id"], "clear")
            self.assertNotEqual(rejected["returncode"], 0, rejected)
            self.assertIn("unexpected Node pin", rejected["stderr"])
            self.assertFalse((run / "goal-metadata.json").exists())
            self.assertEqual(case.manifest(child["run_id"]), before)
        finally:
            control.write_bytes(original)
        retried = case.command(coordinator, "goal", child["run_id"], "clear")
        self.assertEqual(retried["returncode"], 0, retried)
        self.assertEqual(json.loads(retried["stdout"])["status"], "accepted")
        self.assertEqual((run / "runtime.json").read_bytes(), binding)
        self.assertEqual((case.root / "logs" / coordinator / "tree.json").read_bytes(), tree)
        self.assertEqual(case.command(coordinator, "read", child["run_id"])["stdout"], handoff)
        case.finish(coordinator)
        self.assertEqual(case.wait(owner)[0], 0)

    def test_published_activation_clean_pre_spawn_failure_keeps_handoff_and_allows_retry(self):
        self.assertEqual(self.f.launch("retained ordinary work").returncode, 0)
        run = self.run_path()
        before = self.manifest(run)
        handoff = self.f.access("read", run.name).stdout
        tree = json.loads((run / "tree.json").read_text())
        config = Path(self.f.env["CODEX_HOME"]) / "pira-team-worker.toml"
        original = config.read_bytes() if config.exists() else None
        config.write_text("= invalid synthetic provider config\n")
        try:
            rejected = self.goal(run, "set", "not delivered", accepted=False)
            self.assertIn("configuration", rejected.stderr)
            failed = self.manifest(run)
            self.assertEqual(failed["revision"], 2)
            self.assertEqual(failed["status"], "failed")
            for name in ("schema-process.json", "backend-process.json"):
                record = json.loads((run / "revisions/000002" / name).read_text())
                self.assertEqual(record["state"], "not_started")
            self.assertEqual(failed["artifact"], before["artifact"])
            self.assertEqual(self.f.access("read", run.name, before["artifact"]).stdout, handoff)
            current_tree = json.loads((run / "tree.json").read_text())
            self.assertFalse(current_tree["members"][run.name]["active"])
            self.assertEqual(current_tree["epoch"], tree["epoch"])
            self.assertFalse(any(r["method"] == "thread/goal/set" for r in self.requests(run)))
        finally:
            if original is None:
                config.unlink()
            else:
                config.write_bytes(original)
        self.f.env["TEAM_GOAL_MODE"] = "resume"
        retried = self.goal(run, "set", "valid restored action")
        self.assertEqual(retried["continuation_status"], "completed")
        self.assertEqual(self.manifest(run)["revision"], 3)
        self.assertEqual(sum(r["method"] == "thread/goal/set" for r in self.requests(run)), 1)

    def test_unknown_live_upsert_without_notification_cannot_certify_ordinary_completion(self):
        self.f.env.update(TEAM_GOAL_MUTATION_REPLY="{}", TEAM_GOAL_FINISH_BEFORE_ACK="1", TEAM_GOAL_SILENT_MUTATION="1")
        owner, run, _ = self.f.start_control_fixture()
        unknown = self.goal(run, "edit", "uncertain native effect", accepted=False)
        self.assertEqual(json.loads(unknown.stdout)["status"], "unknown")
        owner.communicate(timeout=10)
        self.assertNotEqual(owner.returncode, 0)
        self.assertEqual(self.manifest(run)["status"], "incomplete")
        self.assertEqual(self.manifest(run)["goal_control_receipt"]["status"], "unknown")
        self.assertEqual(self.state(run)["goal"]["objective"], "uncertain native effect")
        self.assertEqual(sum(r["method"] == "thread/goal/set" for r in self.requests(run)), 1)
        self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)

    def test_unknown_ack_keeps_bounded_readiness_and_late_ack_for_native_successor(self):
        for action, reply in (("set", "lost"), ("edit", "malformed"), ("edit", "late")):
            with self.subTest(action=action, reply=reply):
                self.f = TeamFixture(self.addCleanup)
                self.f.env.update(TEAM_GOAL_FINISH_BEFORE_ACK="1", TEAM_GOAL_SILENT_MUTATION="1",
                    TEAM_GOAL_STATUS_SUCCESSOR="1", TEAM_GOAL_HOLD_SUCCESSOR="1")
                if reply == "malformed":
                    self.f.env["TEAM_GOAL_MUTATION_REPLY"] = "{}"
                else:
                    self.f.env["TEAM_GOAL_DROP_ACK"] = "1"
                    if reply == "late":
                        self.f.env["TEAM_GOAL_LATE_ACK_AT_STATUS"] = "1"
                owner, run, _ = self.f.start_control_fixture()
                unknown = self.goal(run, action, "status-admitted native work", accepted=False)
                self.assertEqual(json.loads(unknown.stdout)["status"], "unknown")
                self.f.wait_stderr_notice(owner, "pira_team native continuation:", timeout=9)
                self.assertIsNone(owner.poll())
                self.assertEqual(len(self.state(run)["native_turns"]), 1)
                self.assertEqual(sum(r["method"] == "thread/read" for r in self.requests(run)), 1)
                self.assertEqual(self.manifest(run)["goal_control_receipt"]["status"], "accepted" if reply == "late" else "unknown")
                self.f.access("interrupt", run.name)
                owner.communicate(timeout=10)
                self.assertEqual(sum(r["method"] == "thread/goal/set" for r in self.requests(run)), 1)
                self.assertEqual(sum(r["method"] == "turn/start" for r in self.requests(run)), 1)
                self.assertEqual(self.manifest(run)["goal_control_receipt"]["status"], "accepted" if reply == "late" else "unknown")

    def test_native_work_completion_and_unknown_mutation_receipt_settle_independently(self):
        for successor, end_state, late_ack, expected in (
                (True, "complete", False, "completed"),
                (False, "complete", False, "incomplete"),
                (True, "paused", False, "incomplete"),
                (True, "complete", True, "completed")):
            with self.subTest(successor=successor, end_state=end_state, late_ack=late_ack):
                self.f = TeamFixture(self.addCleanup)
                boundary = Boundary()
                self.addCleanup(boundary.close)
                self.f.env.update(boundary.environment, TEAM_PAUSE_AT="first-status", TEAM_GOAL_CAPTURE_PENDING="1",
                    TEAM_GOAL_FINISH_BEFORE_ACK="1", TEAM_GOAL_SILENT_MUTATION="1", TEAM_GOAL_DROP_ACK="1")
                if successor:
                    self.f.env.update(TEAM_GOAL_STATUS_SUCCESSOR="1", TEAM_GOAL_SUCCESSOR_END_STATE=end_state)
                else:
                    self.f.env["TEAM_GOAL_ORDINARY_END_STATE"] = end_state
                if late_ack:
                    self.f.env["TEAM_GOAL_LATE_ACK_AT_STATUS"] = "1"
                owner, run, _ = self.f.start_control_fixture()
                unknown = self.goal(run, "edit", "unknown mutation with independently observed work", accepted=False)
                receipt = json.loads(unknown.stdout)
                self.assertEqual(receipt["status"], "unknown")
                pending = self.manifest(run)["goal_control_pending"]
                boundary.reached()
                boundary.release()
                _, stderr = owner.communicate(timeout=16)
                retained = self.manifest(run)
                self.assertEqual(retained["status"], expected, json.dumps({"error":retained.get("error"), "goal":retained.get("native_goal"), "receipt":retained.get("goal_control_receipt")}) + stderr)
                self.assertEqual(owner.returncode, 0 if expected == "completed" else 1, stderr)
                self.assertEqual(retained["goal_control_receipt"]["status"], "accepted" if late_ack else "unknown")
                if late_ack:
                    self.assertNotIn("goal_control_pending", retained)
                else:
                    self.assertEqual(retained["goal_control_pending"], pending)
                    for key in ("request_id", "logs", "events_offset"):
                        self.assertEqual(retained["goal_control_receipt"][key], pending[key])
                self.assertEqual(len(self.state(run).get("native_turns", [])), 1 if successor else 0)
                requests = self.requests(run)
                self.assertEqual(sum(r["method"] == "thread/goal/set" for r in requests), 1)
                self.assertEqual(sum(r["method"] == "turn/start" for r in requests), 1)
                if successor:
                    self.assertEqual(sum(r["method"] == "thread/read" for r in requests), 2)
                    events = [json.loads(line) for p in run.rglob("events.jsonl") for line in p.read_text().splitlines()]
                    native_id = self.state(run)["native_turns"][0]["id"]
                    ended = next(i for i,e in enumerate(events) if e.get("method") == "turn/completed" and e["params"]["turn"]["id"] == native_id)
                    goal_done = next(i for i,e in enumerate(events) if e.get("method") == "thread/goal/updated" and e["params"]["goal"]["status"] == end_state)
                    self.assertLess(goal_done, ended)
                    idle = next(i for i,e in enumerate(events) if e.get("result", {}).get("thread", {}).get("status", {}).get("type") == "idle")
                    self.assertLess(ended, idle)
                if expected == "completed":
                    self.assertEqual(self.f.access("read", run.name).stdout, "ANSWER goal final")

    def test_unknown_ack_readiness_does_not_hide_backend_failure(self):
        self.f.env.update(TEAM_GOAL_FINISH_BEFORE_ACK="1", TEAM_GOAL_SILENT_MUTATION="1", TEAM_GOAL_DROP_ACK="1",
            TEAM_GOAL_STATUS_SUCCESSOR="1", TEAM_GOAL_STATUS_TECHNICAL_FAILURE="1")
        owner, run, _ = self.f.start_control_fixture()
        unknown = self.goal(run, "set", "technical failure remains visible", accepted=False)
        self.assertEqual(json.loads(unknown.stdout)["status"], "unknown")
        owner.communicate(timeout=10)
        self.assertNotEqual(owner.returncode, 0)
        self.assertEqual(self.manifest(run)["status"], "failed")
        self.assertEqual(self.manifest(run)["goal_control_receipt"]["status"], "unknown")
        self.assertEqual(sum(r["method"] == "thread/read" for r in self.requests(run)), 1)
        self.assertEqual(sum(r["method"] == "thread/goal/set" for r in self.requests(run)), 1)

    def test_delayed_upsert_refusal_cannot_be_overtaken_by_speculative_read_error(self):
        for action in ("set", "edit"):
            with self.subTest(action=action):
                self.f = TeamFixture(self.addCleanup)
                self.f.env["TEAM_GOAL_DELAYED_REFUSAL"] = "1"
                owner, run, _ = self.f.start_control_fixture()
                refused = self.goal(run, action, "ordinary outcome must survive", accepted=False)
                receipt = json.loads(refused.stdout)
                self.assertEqual(receipt["status"], "rejected", receipt)
                self.assertIn("delayed native goal refusal", receipt["error"])
                _, stderr = owner.communicate(timeout=8)
                self.assertEqual(owner.returncode, 0, stderr)
                self.assertEqual(self.manifest(run)["status"], "completed")
                self.assertEqual(self.f.access("read", run.name).stdout, "ANSWER steerable")
                self.assertIsNone(self.state(run).get("goal"))
                requests = self.requests(run)
                self.assertEqual(sum(r["method"] == "turn/start" for r in requests), 1)
                # The only get is the control's required pre-mutation snapshot.
                self.assertEqual(sum(r["method"] == "thread/goal/get" for r in requests), 1)
                self.assertFalse(any(r["method"] == "thread/read" for r in requests))

    def test_rejected_live_upserts_do_not_engage_or_lose_the_ordinary_run(self):
        for action in ("set", "edit"):
            for finished_before_ack in (False, True):
                with self.subTest(action=action, finished_before_ack=finished_before_ack):
                    self.f = TeamFixture(self.addCleanup)
                    self.f.env["TEAM_GOAL_MUTATION_ERROR"] = "1"
                    if finished_before_ack:
                        self.f.env["TEAM_GOAL_FINISH_BEFORE_ACK"] = "1"
                    owner, run, _ = self.f.start_control_fixture()
                    rejected = self.goal(run, action, "must be refused", accepted=False)
                    self.assertEqual(json.loads(rejected.stdout)["status"], "rejected")
                    if not finished_before_ack:
                        steered = self.f.access("steer", run.name, "--task", "finished ordinary work")
                        self.assertEqual(steered.returncode, 0, steered.stderr)
                    _, stderr = owner.communicate(timeout=10)
                    self.assertEqual(owner.returncode, 0, stderr)
                    self.assertEqual(self.manifest(run)["status"], "completed")
                    self.assertIsNone(self.state(run).get("goal"))
                    expected = "ANSWER steerable" if finished_before_ack else "ANSWER finished ordinary work"
                    self.assertEqual(self.f.access("read", run.name).stdout, expected)
                    requests = self.requests(run)
                    self.assertEqual(sum(r["method"] == "turn/start" for r in requests), 1)
                    self.assertFalse(any(r["method"] == "thread/read" for r in requests))

    def test_live_older_owner_is_unsupported_without_backend_mutation(self):
        self.f.env["TEAM_BAD_BACKEND"] = "no-goal-control"
        owner, run, _ = self.f.start_control_fixture()
        rejected = self.goal(run, "set", "unsupported", accepted=False)
        self.assertIn("no native goal control capability", rejected.stderr)
        self.assertFalse(any(r["method"].startswith("thread/goal/") for r in self.requests(run)))
        self.f.access("interrupt", run.name)
        owner.communicate(timeout=8)


if __name__ == "__main__":
    unittest.main()
