"""No inference: exercise Team through its CLI and synthetic app-server peer."""
import json
from pathlib import Path
import subprocess
import time
import unittest

from team_fixture import TeamFixture


class GoalLifetimeTests(unittest.TestCase):
    def setUp(self):
        self.f = TeamFixture(self.addCleanup)

    def run_path(self):
        paths = list((self.f.root / "logs").glob("*/manifest.json"))
        self.assertEqual(len(paths), 1)
        return paths[0].parent

    def manifest(self, run):
        return json.loads((run / "manifest.json").read_text())

    def peer(self, run):
        return json.loads((run / "codex-home/fixture-state.json").read_text())

    def requests(self, run):
        return [json.loads(line) for path in run.rglob("requests.jsonl")
                for line in path.read_text().splitlines()]

    def starts(self, run):
        return [r for r in self.requests(run) if r.get("method") == "turn/start"]

    def test_native_successor_keeps_one_revision_and_final_handoff_wins(self):
        self.f.env["TEAM_GOAL_MODE"] = "continue"
        result = self.f.launch("GRH-like proof")
        self.assertEqual(result.returncode, 0, result.stderr)
        run = self.run_path()
        manifest = self.manifest(run)
        self.assertEqual(manifest["status"], "completed")
        self.assertEqual(manifest["revision"], 1)
        self.assertEqual(len(manifest["attempts"]), 1)
        self.assertEqual(manifest["native_goal"]["status"], "complete")
        self.assertEqual(self.f.access("read", run.name).stdout, "ANSWER goal final")
        peer = self.peer(run)
        self.assertEqual(peer["turns"], 2)
        self.assertEqual(len(peer["native_turns"]), 1)
        self.assertEqual(len(self.starts(run)), 1)
        draft = Path(peer["native_turns"][0]["handoff"])
        publication = Path(json.loads(result.stdout)["handoff_path"])
        self.assertNotEqual(publication, draft)
        draft.write_bytes(b"changed draft after settlement")
        self.assertEqual(publication.read_bytes(), b"ANSWER goal final")
        self.assertEqual(manifest["thread_id"], peer["thread"])
        self.assertEqual(manifest["usage"]["input_tokens"], 34)
        self.assertEqual(manifest["usage"]["output_tokens"], 10)
        self.assertFalse((run / "repair").exists())

    def test_duplicate_lifecycle_events_do_not_readmit_ended_turns(self):
        for timing in ("gap", "active"):
            with self.subTest(timing=timing):
                f = TeamFixture(self.addCleanup)
                f.env.update(TEAM_GOAL_MODE="continue", TEAM_REPEAT_TURN_EVENTS=timing)
                result = f.launch("proof with repeated lifecycle notifications")
                self.assertEqual(result.returncode, 0, result.stderr)
                receipt = json.loads(result.stdout)
                run = Path(receipt["run_root"])
                self.assertEqual(result.stderr.count("pira_team native continuation:"), 1)
                self.assertEqual(len(self.starts(run)), 1)
                self.assertEqual(self.peer(run)["turns"], 2)
                self.assertEqual(receipt["status"], "completed")
                self.assertEqual(f.access("read", run.name).stdout, "ANSWER goal final")

    def test_unsubmitted_goal_draft_never_becomes_final_or_review_checkpoint(self):
        for mode, binding, error in (
            ("continue", "unsubmitted", "final control lacks handoff_sha256"),
            ("continue", "wrong", "handoff_sha256 does not match draft bytes"),
            ("stage", "unsubmitted", "final control lacks handoff_sha256"),
        ):
            with self.subTest(mode=mode, binding=binding):
                f = TeamFixture(self.addCleanup)
                f.env.update(TEAM_GOAL_MODE=mode, TEAM_GOAL_KEEP_DRAFT=binding)
                flags = ("--inject-review", "--inject-implement") if mode == "stage" else ()
                result = f.launch("first turn leaves a draft", *flags)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertEqual(result.stdout, "")
                run, = (f.root / "logs").glob("*/manifest.json")
                manifest = self.manifest(run.parent)
                self.assertIn(error, manifest["error"])
                self.assertIsNone(manifest.get("artifact"))
                self.assertIsNone(manifest.get("review_checkpoint"))
                peer = self.peer(run.parent)
                self.assertEqual(peer["turns"], 2)
                retained = Path(peer["native_turns"][0]["handoff"])
                self.assertEqual(retained.read_bytes(), b"CHECKPOINT first turn leaves a draft")
                self.assertEqual(len(self.starts(run.parent)), 1)
                self.assertFalse((run.parent / "artifacts/handoff").exists())
                self.assertFalse((run.parent / "artifacts/review-checkpoint.md").exists())
                self.assertFalse((run.parent / "repair").exists())
                self.assertFalse((run.parent / "implementation").exists())
                self.assertNotEqual(f.access("read", run.parent.name).returncode, 0)

    def test_native_successor_can_explicitly_adopt_identical_draft_bytes(self):
        self.f.env.update(TEAM_GOAL_MODE="continue", TEAM_GOAL_KEEP_DRAFT="adopt")
        result = self.f.launch("keep these bytes")
        self.assertEqual(result.returncode, 0, result.stderr)
        run = self.run_path()
        self.assertEqual(self.f.access("read", run.name).stdout, "CHECKPOINT keep these bytes")
        self.assertEqual(self.peer(run)["turns"], 2)
        self.assertEqual(len(self.starts(run)), 1)

    def test_unattributed_final_message_cannot_submit_draft(self):
        self.f.env.update(TEAM_GOAL_MODE="continue", TEAM_GOAL_KEEP_DRAFT="unattributed")
        result = self.f.launch("draft with an unattributed reply")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        run = self.run_path()
        self.assertEqual(self.peer(run)["turns"], 2)
        self.assertIsNone(self.manifest(run).get("artifact"))
        self.assertNotEqual(self.f.access("read", run.name).returncode, 0)

    def test_no_goal_is_one_turn_including_older_backend(self):
        self.f.env["TEAM_BAD_BACKEND"] = "no-goals"
        result = self.f.launch("ordinary")
        self.assertEqual(result.returncode, 0, result.stderr)
        run = self.run_path()
        self.assertEqual(self.peer(run)["turns"], 1)
        self.assertEqual(len(self.starts(run)), 1)
        self.assertFalse(any(r["method"] == "thread/read" for r in self.requests(run)))
        self.assertEqual(self.f.access("read", run.name).stdout, "ANSWER ordinary")
        published = Path(json.loads(result.stdout)["handoff_path"])
        old_control = '{"status":"completed","format":"markdown"}'
        old_policy = (run / "policy.md").read_text() + (
            "\nWrite to the injected handoff_path. Return exactly status and format: " + old_control
        )
        (run / "policy.md").write_text(old_policy)
        (run / "candidate.txt").write_text(old_control)
        resumed = self.f.access("resume", run.name)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(self.peer(run)["turns"], 2)
        second = run / "revisions/000002"
        self.assertEqual((second / "policy.md").read_text(), old_policy)
        phase = (second / "phase.md").read_text()
        self.assertIn("supersedes prior phase/output instructions", phase)
        self.assertIn("handoff_sha256", phase)
        self.assertNotEqual(Path(json.loads(resumed.stdout)["handoff_path"]), published)
        self.assertEqual(published.read_bytes(), b"ANSWER ordinary")
        self.assertEqual(self.f.access("read", run.name, "candidate.txt").stdout, old_control)

    def test_idle_grace_reads_status_preserves_goal_and_taskless_resume_has_no_kickoff(self):
        self.f.env["TEAM_GOAL_MODE"] = "gap"
        started = time.monotonic()
        result = self.f.launch("GRH-like proof")
        elapsed = time.monotonic() - started
        self.assertNotEqual(result.returncode, 0)
        self.assertGreaterEqual(elapsed, 5)
        run = self.run_path()
        manifest = self.manifest(run)
        self.assertEqual(manifest["status"], "incomplete")
        self.assertIn("readiness threshold", manifest["error"])
        self.assertIn("backend status read is idle", manifest["error"])
        goal = self.peer(run)["goal"]
        self.assertEqual(goal["status"], "active")
        self.assertEqual(sum(r["method"] == "thread/read" for r in self.requests(run)), 1)
        self.f.env["TEAM_GOAL_MODE"] = "resume"
        resumed = self.f.access("resume", run.name)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        state = self.manifest(run)
        self.assertEqual(state["status"], "completed")
        self.assertEqual(state["thread_id"], manifest["thread_id"])
        self.assertEqual(state["revision"], 2)
        self.assertEqual(len(self.starts(run)), 1)
        requests = self.requests(run)
        resumption, = [r for r in requests if r["method"] == "thread/resume"]
        self.assertTrue(resumption["params"]["baseInstructions"].startswith(
            (run / "revisions/000002/policy.md").read_text() + "\n\n"))
        self.assertTrue(resumption["params"]["baseInstructions"].endswith(
            (run / "revisions/000002/phase.md").read_text()))
        self.assertIn("handoff_sha256", resumption["params"]["baseInstructions"])
        self.assertEqual(self.f.access("read", run.name).stdout, "ANSWER goal final")
        # Replacing the task while an active goal persists must fail BEFORE resume.
        self.assertEqual(goal["objective"], self.peer(run)["goal"]["objective"])

    def test_active_goal_replacement_rejected_before_execution_capable_resume(self):
        self.f.env["TEAM_GOAL_MODE"] = "exit"
        self.assertNotEqual(self.f.launch("initial").returncode, 0)
        run = self.run_path()
        before = self.peer(run)
        result = self.f.access("resume", run.name, "--task", "replacement", "--model", "replacement-model")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no model work started", result.stderr)
        self.assertEqual(before, self.peer(run))
        requests = self.requests(run)
        self.assertFalse(any(r["method"] == "thread/resume" for r in requests))
        self.assertEqual(len(self.starts(run)), 1)
        self.assertEqual(self.manifest(run)["model"], "test-model")
        self.f.env["TEAM_GOAL_MODE"] = "resume"
        resumed = self.f.access("resume", run.name)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(self.manifest(run)["status"], "completed")
        self.assertEqual(len(self.starts(run)), 1)

    def test_idle_status_reply_does_not_hide_queued_native_admission(self):
        self.f.env["TEAM_GOAL_MODE"] = "status-race"
        result = self.f.launch("proof")
        self.assertEqual(result.returncode, 0, result.stderr)
        run = self.run_path()
        self.assertEqual(self.manifest(run)["status"], "completed")
        self.assertEqual(self.peer(run)["turns"], 2)
        self.assertEqual(len(self.starts(run)), 1)

    def test_terminal_goal_snapshot_cannot_end_an_unannounced_running_turn(self):
        self.f.env["TEAM_GOAL_MODE"] = "terminal-race"
        result = self.f.launch("proof")
        self.assertEqual(result.returncode, 0, result.stderr)
        run = self.run_path()
        self.assertEqual(self.manifest(run)["status"], "completed")
        self.assertEqual(self.f.access("read", run.name).stdout, "ANSWER goal final")
        self.assertEqual(self.peer(run)["turns"], 2)
        self.assertEqual(len(self.starts(run)), 1)
        self.assertTrue(any(r["method"] == "thread/read" for r in self.requests(run)))

    def test_known_active_goal_requires_capability_before_resume(self):
        self.f.env["TEAM_GOAL_MODE"] = "exit"
        self.assertNotEqual(self.f.launch("proof").returncode, 0)
        run = self.run_path()
        before = self.peer(run)
        self.f.env["TEAM_BAD_BACKEND"] = "no-goals"
        result = self.f.access("resume", run.name, "--model", "unsupported-replacement")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("thread/goal/get unavailable", result.stderr)
        self.assertEqual(before, self.peer(run))
        self.assertFalse(any(r["method"] == "thread/resume" for r in self.requests(run)))

        self.assertEqual(self.manifest(run)["model"], "test-model")
        self.f.env.pop("TEAM_BAD_BACKEND")
        self.f.env["TEAM_GOAL_MODE"] = "resume"
        resumed = self.f.access("resume", run.name)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(len(self.starts(run)), 1)

    def test_new_goal_events_invalidate_stale_reads_and_tentative_settlement(self):
        for mode in ("stale-snapshot", "stale-settlement"):
            with self.subTest(mode=mode):
                f = TeamFixture(self.addCleanup)
                f.env.update(TEAM_GOAL_MODE=mode, TEAM_CANDIDATE=json.dumps({
                    "status": "completed", "format": "markdown", "content": "UNFINISHED CHECKPOINT"}))
                started = time.monotonic()
                result = f.launch("proof still active")
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertGreaterEqual(time.monotonic() - started, 5)
                path, = (f.root / "logs").glob("*/manifest.json")
                state = json.loads(path.read_text())
                self.assertEqual(state["status"], "incomplete")
                self.assertEqual(state["native_goal"]["status"], "active")
                self.assertIn("readiness threshold", state["error"])
                self.assertFalse(state.get("result"))
                peer = json.loads((path.parent / "codex-home/fixture-state.json").read_text())
                self.assertEqual(peer["goal"]["status"], "active")

    def test_old_record_missing_goal_field_or_raced_read_cannot_admit_resume(self):
        for fault in ("missing", "changed"):
            with self.subTest(fault=fault):
                f = TeamFixture(self.addCleanup)
                f.env["TEAM_GOAL_MODE"] = "exit"
                self.assertNotEqual(f.launch("old Team proof").returncode, 0)
                path, = (f.root / "logs").glob("*/manifest.json")
                state = json.loads(path.read_text())
                state.pop("native_goal", None)  # Old Team 0.9.0 record shape.
                path.write_text(json.dumps(state))
                peer_path = path.parent / "codex-home/fixture-state.json"
                before = peer_path.read_bytes()
                f.env["TEAM_GOAL_MODE"] = "resume"
                if fault == "missing":
                    f.env["TEAM_GOAL_REPLY"] = "{}"
                    expected = "missing required native Goal snapshot.goal field"
                else:
                    f.env["TEAM_GOAL_READ_RACE"] = "1"
                    expected = "Goal changed during pre-resume state read"
                result = f.access("resume", path.parent.name, "--model", "unadmitted-model")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(expected, result.stderr)
                self.assertEqual(peer_path.read_bytes(), before)
                self.assertEqual(json.loads(path.read_text())["model"], "test-model")
                requests = self.requests(path.parent)
                self.assertFalse(any(r["method"] == "thread/resume" for r in requests))
                self.assertEqual(sum(r["method"] == "turn/start" for r in requests), 1)

    def test_active_without_turn_then_native_idle_rechecks_readiness_once(self):
        for mode in ("active-to-idle", "active-to-idle-goal", "active-to-idle-stale-ack", "active-to-idle-successor"):
            with self.subTest(mode=mode):
                self.f = TeamFixture(self.addCleanup)
                self.f.env["TEAM_GOAL_MODE"] = mode
                result = self.f.launch("proof")
                successor = mode == "active-to-idle-successor"
                run = self.run_path()
                self.assertEqual(result.returncode, 0 if successor else 1, result.stderr)
                self.assertEqual(self.manifest(run)["status"], "completed" if successor else "incomplete")
                if not successor:
                    self.assertIn("backend status read is idle", self.manifest(run)["error"])
                reads = [r["id"] for r in self.requests(run) if r["method"] == "thread/read"]
                self.assertEqual(len(reads), 2)
                events = [json.loads(line) for line in (run / "events.jsonl").read_text().splitlines()]
                replies = [next(i for i, e in enumerate(events) if e.get("id") == rid) for rid in reads]
                idle = next(i for i, e in enumerate(events) if e.get("method") == "thread/status/changed")
                self.assertEqual(events[replies[0]]["result"]["thread"]["status"]["type"], "active")
                self.assertEqual(idle < replies[0], mode == "active-to-idle-stale-ack")
                self.assertLess(idle, replies[1])
                self.assertEqual(events[replies[1]]["result"]["thread"]["status"]["type"], "idle")
                self.assertEqual(self.peer(run)["turns"], 2 if successor else 1)
                if successor:
                    native_id = self.peer(run)["native_turns"][0]["id"]
                    ended = next(i for i, e in enumerate(events) if e.get("method") == "turn/completed" and e["params"]["turn"]["id"] == native_id)
                    self.assertLess(ended, replies[1])
                    self.assertEqual(self.f.access("read", run.name).stdout, "ANSWER goal final")

    def test_status_active_at_threshold_protects_running_turn_without_text(self):
        self.f.env["TEAM_GOAL_MODE"] = "status-active"
        # First admission waits for the authoritative read; successor is silent
        # for >5 seconds. Only the BETWEEN-turn interval has a deadline.
        result = subprocess.run([str(self.f.bin), "run", "--task", "proof",
            "--completion-gate", "Finish proof", "--model", "test-model", "--effort", "high",
            "--store", str(self.f.root / "logs"), "--cwd", str(self.f.root)],
            env=self.f.env, text=True, capture_output=True, timeout=22)
        self.assertEqual(result.returncode, 0, result.stderr)
        run = self.run_path()
        self.assertEqual(self.manifest(run)["status"], "completed")
        self.assertEqual(self.peer(run)["turns"], 2)
        reads = [r["id"] for r in self.requests(run) if r["method"] == "thread/read"]
        self.assertEqual(len(reads), 2)
        events = [json.loads(line) for line in (run / "events.jsonl").read_text().splitlines()]
        native_turn = self.peer(run)["native_turns"][0]["id"]
        started = next(i for i, e in enumerate(events) if e.get("method") == "turn/started" and e["params"]["turn"]["id"] == native_turn)
        completed = next(i for i, e in enumerate(events) if e.get("method") == "turn/completed" and e["params"]["turn"]["id"] == native_turn)
        acknowledged = [next(i for i, e in enumerate(events) if e.get("id") == request) for request in reads]
        # Initial admission and final readiness only; never a running-turn deadline.
        self.assertLess(acknowledged[0], started)
        self.assertGreater(acknowledged[1], completed)
        self.assertFalse(any(r["method"] == "turn/interrupt" for r in self.requests(run)))

    def test_backend_exit_with_active_goal_is_visible_failure(self):
        self.f.env["TEAM_GOAL_MODE"] = "exit"
        result = self.f.launch("proof")
        self.assertNotEqual(result.returncode, 0)
        run = self.run_path()
        self.assertEqual(self.manifest(run)["status"], "failed")
        self.assertEqual(self.peer(run)["goal"]["status"], "active")
        self.assertIn("app-server", self.manifest(run)["error"])

    def test_stopped_goal_states_wait_for_final_turn_but_never_claim_success(self):
        for status in ("paused", "blocked", "usageLimited", "budgetLimited", "cleared"):
            with self.subTest(status=status):
                f = TeamFixture(self.addCleanup)
                f.env["TEAM_GOAL_MODE"] = status
                result = f.launch("proof")
                self.assertNotEqual(result.returncode, 0)
                run, = (f.root / "logs").glob("*/manifest.json")
                manifest = json.loads(run.read_text())
                self.assertEqual(manifest["status"], "incomplete")
                self.assertIn(status, manifest["error"])
                # Stopped update precedes final text in the fixture.
                self.assertIn('"status": "completed"', (run.parent / "candidate.txt").read_text())
                self.assertFalse((run.parent / "repair").exists())

    def test_stopped_goal_preserves_validated_blocker_handoff(self):
        self.f.env.update(TEAM_GOAL_MODE="blocked", TEAM_CANDIDATE=json.dumps({
            "status": "needs_decision", "format": "markdown", "content": "Need a proof assumption"}))
        result = self.f.launch("proof")
        self.assertEqual(result.returncode, 0, result.stderr)
        run = self.run_path()
        self.assertEqual(self.manifest(run)["status"], "needs_decision")
        self.assertEqual(self.f.access("read", run.name).stdout, "Need a proof assumption")
        self.assertEqual(self.manifest(run)["native_goal"]["status"], "blocked")

    def test_native_turn_controls_retarget_and_keep_same_owner(self):
        self.f.env["TEAM_GOAL_MODE"] = "control"
        owner, run, _ = self.f.start_control_fixture()
        self.f.wait_stderr_notice(owner, "pira_team native continuation:")
        endpoint = json.loads((run / "control.json").read_text())
        self.assertEqual(endpoint["turn_id"], "2")
        identity = json.loads((run / "runtime.json").read_text())
        steered = self.f.access("steer", run.name, "--task", "steered proof")
        self.assertEqual(steered.returncode, 0, steered.stderr)
        _, stderr = owner.communicate(timeout=8)
        self.assertEqual(owner.returncode, 0, stderr)
        self.assertEqual(self.f.access("read", run.name).stdout, "ANSWER steered proof")
        self.assertEqual(json.loads((run / "runtime.json").read_text()), identity)
        self.assertEqual(len(self.starts(run)), 1)
        steer, = [r for r in self.requests(run) if r["method"] == "turn/steer"]
        self.assertEqual(steer["params"]["expectedTurnId"], "2")

    def test_interrupt_and_tier_target_the_native_successor(self):
        self.f.env["TEAM_GOAL_MODE"] = "control"
        owner, run, _ = self.f.start_control_fixture()
        self.f.wait_stderr_notice(owner, "pira_team native continuation:")
        tier = self.f.access("tier", run.name, "fast")
        self.assertEqual(tier.returncode, 0, tier.stderr)
        self.assertEqual(json.loads(tier.stdout)["turn_id"], "2")
        interrupted = self.f.access("interrupt", run.name)
        self.assertEqual(interrupted.returncode, 0, interrupted.stderr)
        owner.communicate(timeout=8)
        self.assertEqual(self.manifest(run)["status"], "interrupted")
        self.assertEqual(self.peer(run)["goal"]["status"], "active")
        interrupt, = [r for r in self.requests(run) if r["method"] == "turn/interrupt"]
        self.assertEqual(interrupt["params"]["turnId"], "2")
        self.assertEqual(len(self.starts(run)), 1)

    def test_interrupt_between_turns_leaves_goal_resumable_without_new_turn(self):
        self.f.env["TEAM_GOAL_MODE"] = "gap"
        owner, run, _ = self.f.start_control_fixture()
        self.f.wait_stderr_notice(owner, "pira_team awaiting native continuation")
        self.assertIsNone(json.loads((run / "control.json").read_text())["turn_id"])
        rejected = self.f.access("steer", run.name, "--task", "gap replacement")
        self.assertNotEqual(rejected.returncode, 0)
        self.assertEqual(self.peer(run)["turns"], 1)
        result = self.f.access("interrupt", run.name)
        self.assertEqual(result.returncode, 0, result.stderr)
        owner.communicate(timeout=8)
        self.assertEqual(self.manifest(run)["status"], "interrupted")
        self.assertEqual(self.peer(run)["goal"]["status"], "active")
        self.assertEqual(self.peer(run)["turns"], 1)
        self.assertFalse(any(r["method"] == "turn/interrupt" for r in self.requests(run)))

    def test_review_does_not_advance_on_checkpoint_while_goal_active(self):
        self.f.env["TEAM_GOAL_MODE"] = "stage"
        result = self.f.launch("review then implement", "--inject-review", "--inject-implement")
        self.assertEqual(result.returncode, 0, result.stderr)
        run = self.run_path()
        state = self.peer(run)
        self.assertEqual(state["turns"], 3)
        self.assertEqual(len(state["native_turns"]), 1)
        self.assertEqual(len(self.starts(run)), 2)
        self.assertIn('"stage":"review"', state["native_turns"][0]["phase"])
        self.assertEqual(len(self.manifest(run)["attempts"]), 2)
        checkpoint = run / "artifacts/review-checkpoint.md"
        self.assertEqual(checkpoint.read_text(), "ANSWER goal final")
        # Implementation's inherited complete goal is not a new active goal.
        self.assertEqual(self.manifest(run)["status"], "completed")

    def test_repair_runs_only_after_goal_settles_and_does_not_resume_old_goal(self):
        self.f.env.update(TEAM_GOAL_MODE="continue", TEAM_CANDIDATE=self.f.candidate("{"),
                          TEAM_REPAIRED=self.f.candidate('{"ok":true}'))
        result = self.f.launch("proof JSON", "--format", "json")
        self.assertEqual(result.returncode, 0, result.stderr)
        run = self.run_path()
        self.assertEqual(self.peer(run)["turns"], 3)
        self.assertEqual(len(self.starts(run)), 2)
        self.assertEqual(len(self.manifest(run)["attempts"]), 2)
        self.assertEqual(self.f.access("read", run.name).stdout, '{"ok":true}')

    def test_unsubmitted_repair_cannot_publish_its_seed_draft(self):
        self.f.env.update(
            TEAM_CANDIDATE=self.f.candidate('{"ok":true}', format="text"),
            TEAM_REPAIRED='{"status":"completed","format":"json"}',
        )
        result = self.f.launch("submit JSON", "--format", "json")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        run = self.run_path()
        manifest = self.manifest(run)
        self.assertEqual([a["status"] for a in manifest["attempts"]], ["invalid", "invalid"])
        self.assertIn("final control lacks handoff_sha256", manifest["error"])
        self.assertFalse((run / "artifacts/handoff.json").exists())
        self.assertNotEqual(self.f.access("read", run.name).returncode, 0)


if __name__ == "__main__":
    unittest.main()
