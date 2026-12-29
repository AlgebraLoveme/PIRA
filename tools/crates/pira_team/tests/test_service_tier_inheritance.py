"""Selected native Fast reaches retained CLI state and the actual turn request."""
import json
from pathlib import Path
import unittest

from team_fixture import TeamFixture
from test_remote_fixture import isolate_environment


class ServiceTierInheritanceTests(unittest.TestCase):
    def setUp(self):
        self.f = TeamFixture(self.addCleanup)
        isolate_environment(self.f.env, self.f.root)

    def launch(self, *extra):
        result = self.f.launch("selected tier fixture", *extra)
        self.assertEqual(result.returncode, 0, result.stderr)
        return Path(json.loads(result.stdout)["run_root"])

    def assert_tier(self, run, tier, revision=1):
        manifest = json.loads((run / "manifest.json").read_text())
        self.assertEqual(manifest["service_tier"], tier)
        self.assertEqual(manifest["revision"], revision)
        snapshot = run / "revisions" / f"{revision:06}" / "manifest.json"
        self.assertEqual(json.loads(snapshot.read_text())["service_tier"], tier)
        requests = [json.loads(line) for line in
                    (Path(manifest["logs"]) / "requests.jsonl").read_text().splitlines()]
        turns = [request for request in requests if request["method"] == "turn/start"]
        self.assertEqual(len(turns), 1)
        self.assertEqual(turns[0]["params"]["serviceTierForTurn"],
                         "fast" if tier == "fast" else "default")
        return manifest

    def test_selected_fast_aliases_reach_worker_despite_later_turn_context(self):
        for selected in ("priority", "fast"):
            with self.subTest(selected=selected):
                transcript = self.f.parent([{}])
                self.f.parent_settings({"service_tier": selected})
                # Native permission updates do not report current selected Fast.
                with transcript.open("a") as stream:
                    stream.write(json.dumps({"type": "turn_context", "payload": {
                        **self.f.permission_context(), "service_tier": "default"}}) + "\n")
                self.f.parent_settings({"service_tier": "default"}, thread_id="different-owner")
                self.assert_tier(self.launch(), "fast")

    def test_newest_off_missing_and_unknown_selection_use_standard(self):
        for settings in ({"service_tier": "default"}, {}, {"service_tier": "future-tier"}):
            with self.subTest(settings=settings):
                self.f.parent([{"service_tier": "fast"}])
                self.f.parent_settings({"service_tier": "priority"})
                self.f.parent_settings(settings)
                self.assert_tier(self.launch(), "standard")

    def test_bare_turn_context_and_other_owner_do_not_enable_fast(self):
        self.f.parent([{"service_tier": "fast"}])
        self.f.parent_settings({"service_tier": "priority"}, thread_id="different-owner")
        self.assert_tier(self.launch(), "standard")

    def test_explicit_tier_overrides_caller_selection_in_both_directions(self):
        for selected, explicit in (("priority", "standard"), ("default", "fast")):
            with self.subTest(selected=selected, explicit=explicit):
                self.f.parent([{}])
                self.f.parent_settings({"service_tier": selected})
                self.assert_tier(self.launch("--service-tier", explicit), explicit)

    def test_resume_keeps_retained_selection_until_explicit_override(self):
        self.f.parent_settings({"service_tier": "priority"})
        run = self.launch()
        initial = self.assert_tier(run, "fast")
        self.f.parent_settings({"service_tier": "default"})
        for revision, extra, expected in (
                (2, (), "fast"), (3, ("--service-tier", "standard"), "standard"),
                (4, (), "standard"), (5, ("--service-tier", "fast"), "fast")):
            with self.subTest(revision=revision):
                if revision == 4:
                    self.f.parent_settings({"service_tier": "priority"})
                result = self.f.access("resume", run.name, *extra)
                self.assertEqual(result.returncode, 0, result.stderr)
                current = self.assert_tier(run, expected, revision)
                self.assertEqual(current["thread_id"], initial["thread_id"])
                self.assertEqual(current["task"], "Continue the existing assignment.")
                self.assertEqual(current["completion_gate"], initial["completion_gate"])
        self.assertEqual(json.loads((run / "revisions/000001/manifest.json").read_text())
                         ["service_tier"], "fast")
