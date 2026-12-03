"""Signed goal mutation receipts are independent of synthetic native work."""
import json
import subprocess
import sys
import unittest

from native_fixture import Boundary, wait_owner
from test_remote_fixture import SignedEndpointFixture, wait_for_file
from test_remote_routing import ROUTING_SSH


def load(path):
    return json.loads(path.read_text(encoding="utf-8"))


@unittest.skipUnless(sys.platform == "linux", "signed remote endpoint requires Linux")
class RemoteGoalReceiptTests(unittest.TestCase):
    def setUp(self):
        self.f = SignedEndpointFixture(self, issuer="parent-session")
        self.local_store = self.f.root / "local-team-store"
        self.f.env.update(PIRA_TEAM_DIR=str(self.local_store), TEAM_ROUTING_MODE="proxy")
        signing = self.f.keygen()
        self.assertEqual(signing.returncode, 0, signing.stderr)
        self.f.enroll(self.f.issuer, self.f.root / "authority")
        (self.f.root / "ssh").write_text(
            ROUTING_SSH.replace("#!/usr/bin/env python3", f"#!{sys.executable}"),
            encoding="utf-8",
        )
        options = self.f.client_options(
            **{"remote-user": self.f.endpoint_binding["user"], "remote-exe": self.f.server,
               "remote-backend": self.f.endpoint_binding["backend"]},
        )
        index = options.index("--request-id")
        del options[index:index + 2]
        initial = self.f.invoke(
            "run", *options, "--store", self.local_store, "--remote-cwd", self.f.cwd,
            "--model", "test-model", "--effort", "high", "--task", "fixture work",
            "--completion-gate", "Report fixture result",
        )
        self.run_id = self.success(initial)["run_id"]
        self.run_path = self.f.store / self.run_id
        self.route = self.local_store / ".remote-routes" / self.run_id
        self.ledger = self.f.store / ".remote-v2"
        self.addCleanup(self.settle_fixture)

    def settle_fixture(self):
        # A gated client failure must not leave its synthetic owner alive.
        manifest = load(self.run_path / "manifest.json")
        if manifest["status"] == "running":
            self.command("interrupt")
        for grant in self.f.grants("submit"):
            lock = self.ledger / grant["request_id"] / "supervisor.lock"
            if lock.exists():
                wait_owner(lock)

    def success(self, command):
        self.assertEqual(command.returncode, 0, command.stderr)
        return json.loads(command.stdout)

    def command(self, name, *args):
        return self.f.invoke(name, self.run_id, *args, "--store", self.local_store)

    def goal_submissions(self):
        return [g for g in self.f.grants("submit") if g["args"][0] == "goal"]

    def observe(self, request_id):
        grant = self.f.grant("read", request_id, args=["goal-target"])
        reply = self.success(self.f.endpoint(self.f.envelope(grant, self.f.root / "authority")))
        self.assertTrue(reply["ok"], reply)
        return reply["result"]

    def start_gated_goal(self, *args):
        gate = Boundary()
        self.addCleanup(gate.close)
        self.f.env.update(gate.environment, TEAM_PAUSE_AT="thread/resume")
        client = subprocess.Popen(
            [str(self.f.bin), "goal", self.run_id, *args, "--store", str(self.local_store)],
            env=self.f.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )

        def close_client():
            if client.poll() is None:
                client.kill()
            client.communicate(timeout=5)

        self.addCleanup(close_client)
        gate.reached()
        stdout, stderr = client.communicate(timeout=5)
        self.assertEqual(client.returncode, 0, stderr)
        view = json.loads(stdout)
        result = view["operation_result"]
        self.assertTrue(result["ok"], result)
        self.assertEqual(result["receipt"]["status"], "accepted")
        self.assertEqual(result["receipt"]["action"], args[0])
        self.assertFalse(view["goal_ready"])
        self.assertNotIn("continuation_result", view)
        request = view["request_id"]
        self.assertEqual(load(self.ledger / request / "result.json"), result)
        self.assertTrue((self.route / f"delivered-{request}.json").is_file())
        return gate, request, result

    def outcome(self, request):
        path = self.ledger / request / "continuation.json"
        wait_for_file(path)
        return self.observe(request)

    def test_resume_returns_before_ready_and_new_edit_waits_for_valid_target(self):
        self.f.env["TEAM_GOAL_MODE"] = "resume"
        seed = self.success(self.command("goal", "set", "seed goal"))
        self.assertEqual(self.outcome(seed["request_id"])["continuation_result"]["status"], "completed")
        self.assertEqual(self.success(self.command("goal", "pause"))["operation_result"]["receipt"]["status"], "accepted")
        self.f.env["TEAM_GOAL_HOLD_SUCCESSOR"] = "1"
        gate, request, accepted = self.start_gated_goal("resume")
        self.assertEqual(accepted["receipt"]["goal"]["objective"], "seed goal")
        revision = accepted["receipt"]["revision"]
        pending = self.route / "pending-goal.json"
        retained_pending = pending.read_bytes()
        before = self.goal_submissions()
        premature = self.command("goal", "edit", "new target")
        self.assertNotEqual(premature.returncode, 0, premature.stdout)
        self.assertIn("live goal owner is not ready", premature.stderr)
        self.assertEqual(pending.read_bytes(), retained_pending)
        manifest = self.success(self.command("read", "manifest.json"))
        self.assertEqual(manifest["revision"], revision)
        self.assertEqual(manifest["status"], "running")
        self.assertEqual(pending.read_bytes(), retained_pending)
        self.assertEqual(self.goal_submissions(), before)

        gate.release()
        wait_for_file(self.run_path / "control.json", lambda p: p.exists()
                      and (endpoint := load(p))["goal_control"] and endpoint["turn_id"] is not None)
        edit = self.success(self.command("goal", "edit", "new target"))
        receipt = edit["operation_result"]["receipt"]
        self.assertEqual(receipt["goal"]["objective"], "new target")
        self.assertEqual(receipt["revision"], revision)
        self.assertNotEqual(edit["request_id"], request)
        self.assertEqual(self.goal_submissions()[:-1], before)
        self.assertEqual(self.goal_submissions()[-1]["args"], ["goal", "edit", "new target"])
        self.assertEqual(self.command("interrupt").returncode, 0)
        final = self.outcome(request)
        self.assertEqual(final["operation_result"], accepted)
        self.assertEqual(final["continuation_result"]["revision"], revision)
        self.assertEqual(final["continuation_result"]["status"], "interrupted")

    def test_set_ack_is_immutable_when_continuation_fails(self):
        # Backend accepts the mutation but reports different permissions on thread/resume.
        self.f.env["TEAM_BAD_PERMISSION"] = "1"
        gate, request, accepted = self.start_gated_goal("set", "new goal")
        self.assertEqual(accepted["receipt"]["goal"]["objective"], "new goal")
        path = self.ledger / request / "result.json"
        snapshot = path.read_bytes()
        gate.release()
        observed = self.outcome(request)
        self.assertEqual(path.read_bytes(), snapshot)
        self.assertEqual(observed["operation_result"], accepted)
        continuation = observed["continuation_result"]
        self.assertEqual(continuation["revision"], accepted["receipt"]["revision"])
        self.assertEqual(continuation["status"], "failed")
        self.assertIn("did not confirm", continuation["error"])
        revision = self.success(self.command(
            "read", f"revisions/{continuation['revision']:06}/manifest.json",
        ))
        self.assertEqual(revision["revision"], continuation["revision"])
        self.assertEqual(revision["status"], "failed")
        self.assertIn("did not confirm", revision["error"])
        self.assertEqual(len(self.goal_submissions()), 1)

    def test_malformed_native_ack_does_not_release_signed_pending(self):
        self.f.env["TEAM_GOAL_MUTATION_REPLY"] = "{}"
        result = self.command("goal", "set", "unconfirmed goal")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        view = json.loads(result.stdout)
        self.assertFalse(view["operation_result"]["ok"])
        self.assertEqual(view["operation_result"]["receipt"]["status"], "unknown")
        self.assertEqual(load(self.run_path / "codex-home/fixture-state.json")["goal"]["status"], "active")
        pending = self.route / "pending-goal.json"
        before = pending.read_bytes()
        request = view["request_id"]
        self.success(self.command("read", "manifest.json"))
        self.assertEqual(pending.read_bytes(), before)
        self.assertFalse((self.route / f"delivered-{request}.json").exists())
        for args in [("set", "unconfirmed goal"), ("edit", "replacement")]:
            again = self.command("goal", *args)
            self.assertNotEqual(again.returncode, 0, again.stdout)
            self.assertEqual(json.loads(again.stdout)["request_id"], request)
        self.assertEqual(len(self.goal_submissions()), 1)
        self.assertEqual(pending.read_bytes(), before)
        self.assertFalse((self.route / f"delivered-{request}.json").exists())
        self.assertFalse((self.ledger / request / "continuation.json").exists())
