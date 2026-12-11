"""A new execution-capable resume needs a new delivery decision within a revision."""
import json
import unittest

from resume_peer_fixture import ResumePeer
from team_fixture import TeamFixture


class ResumeDispatchTests(unittest.TestCase):
    def setUp(self):
        self.f = TeamFixture(self.addCleanup)
        self.peer = ResumePeer(self.f)

    def assert_lost_internal_resume(self, run, expected, model, phase):
        rows = self.peer.execution()
        self.assertEqual([(r[1], r[2]) for r in rows],
                         [(kind, method) for method in expected for kind in ("request", "reply")]
                         + [("request", "thread/resume")])
        manifest = json.loads((run / "manifest.json").read_text())
        thread = manifest["thread_id"]
        for req, ack in zip(rows[:-1:2], rows[1:-1:2]):
            self.assertEqual((req[0], req[3]), (ack[0], ack[3]))
            if req[2] != "turn/start":
                self.assertEqual(ack[4:], [thread, ["never", manifest["execution_permissions"]["sandbox_policy"]]])
        self.assertEqual(rows[-1][0], phase)
        self.assertEqual(rows[-1][4:6], [thread, model])
        self.assertEqual(manifest.get("resume_delivery_uncertain"), manifest["revision"])
        self.assertNotIn("unadmitted_context", manifest)
        before = self.peer.rows()
        blocked = self.f.access("resume", run.name)
        self.assertNotEqual(blocked.returncode, 0)
        self.assertIn("--task TASK", blocked.stderr)
        self.assertEqual(self.peer.rows(), before)
        self.f.env.pop("TEAM_DROP_RESUME_IN")
        self.f.env.pop("TEAM_CANDIDATE", None)
        recovered = self.f.access("resume", run.name, "--task", "explicit recovery")
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        new = self.peer.execution()[len(rows):]
        self.assertEqual([(r[1], r[2]) for r in new], [
            ("request", "thread/resume"), ("reply", "thread/resume"),
            ("request", "turn/start"), ("reply", "turn/start")])
        self.assertEqual(new[0][4:6], [thread, model])
        for r in self.peer.execution():
            if r[1:3] == ["request", "thread/resume"]:
                revision, marker = r[6]
                self.assertEqual(marker, revision)
        self.assertNotIn("resume_delivery_uncertain", json.loads((run / "manifest.json").read_text()))

    def test_lost_repair_resume_after_confirmed_replacement(self):
        first = self.f.launch("original")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = self.f.root / "logs" / json.loads(first.stdout)["run_id"]
        self.f.env.update(TEAM_CANDIDATE=self.f.candidate("["), TEAM_DROP_RESUME_IN="repair")
        failed = self.f.access("resume", run.name, "--task", "proposal", "--model", "admitted-model")
        self.assertNotEqual(failed.returncode, 0)
        self.assert_lost_internal_resume(run, ["thread/start", "turn/start", "thread/resume", "turn/start"],
                                         "admitted-model", "repair")

    def test_lost_implementation_resume_after_confirmed_review(self):
        self.f.env["TEAM_DROP_RESUME_IN"] = "implementation"
        failed = self.f.launch("review and implement", "--inject-review", "--inject-implement")
        self.assertNotEqual(failed.returncode, 0)
        run = next((self.f.root / "logs").glob("*/manifest.json")).parent
        self.assert_lost_internal_resume(run, ["thread/start", "turn/start"], "test-model", "implementation")

    def test_unsent_legacy_tier_rollback_preserves_absence_not_null(self):
        first = self.f.launch("original")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = self.f.root / "logs" / json.loads(first.stdout)["run_id"]
        for path in (run / "manifest.json", run / "revisions/000001/manifest.json"):
            data = json.loads(path.read_text())
            del data["service_tier"]
            path.write_text(json.dumps(data))
        wire = self.peer.execution()
        self.f.env["TEAM_SCHEMA_FAIL"] = "1"
        failed = self.f.access("resume", run.name, "--task", "refused", "--service-tier", "fast")
        self.assertNotEqual(failed.returncode, 0)
        self.f.env.pop("TEAM_SCHEMA_FAIL")
        state = json.loads((run / "manifest.json").read_text())
        self.assertNotIn("service_tier", state)
        self.assertEqual(state["refused_context"]["service_tier"], "fast")
        self.assertEqual(self.peer.execution(), wire)
        resumed = self.f.access("resume", run.name)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        state = json.loads((run / "manifest.json").read_text())
        self.assertEqual(state["service_tier"], "standard")
        wire = self.peer.execution()
        for malformed in (None, "invalid-tier"):
            with self.subTest(malformed=malformed):
                for path in (run / "manifest.json", run / f"revisions/{state['revision']:06}/manifest.json"):
                    data = json.loads(path.read_text())
                    data["service_tier"] = malformed
                    path.write_text(json.dumps(data))
                invalid = self.f.access("resume", run.name)
                self.assertNotEqual(invalid.returncode, 0)
                self.assertIn("tier", invalid.stderr)
                self.assertEqual(self.peer.execution(), wire)
