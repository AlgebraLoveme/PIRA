"""Retained outcomes remain truthful and recoverable after rejected revisions."""
import json
import os
from pathlib import Path
import subprocess
import unittest

from team_fixture import TeamFixture


class RetainedOutcomeTests(unittest.TestCase):
    def setUp(self):
        self.f = TeamFixture(self.addCleanup)

    def test_latest_cannot_redirect_execution_or_acknowledge_policy(self):
        peer = self.f.root / "codex"
        marker = self.f.root / "attempted-native"
        source = peer.read_text()
        anchor = "args = sys.argv[1:]"
        self.assertEqual(source.count(anchor), 1)
        peer.write_text(source.replace(anchor, anchor + f"\nPath({str(marker)!r}).touch()"))
        launched = self.f.launch("original")
        self.assertEqual(launched.returncode, 0, launched.stderr)
        run = self.f.root / "logs" / json.loads(launched.stdout)["run_id"]
        latest = run / "manifest.json"
        snapshot = run / "revisions/000001/manifest.json"
        original = snapshot.read_bytes()
        marker.unlink()
        for key, altered, command in [
            ("dec_workspace", str(self.f.root / "logs"), ("resume",)),
            ("ctx_store", str(self.f.root), ("goal", "clear")),
            ("dec_store", str(self.f.root), ("resume", "--task", "replace")),
            ("worker_policy_version", 1, ("goal", "resume")),
            ("coordinator_policy_version", 1, ("resume",)),
            *((key, True, ("resume",)) for key in
              ("inject_review", "inject_implement", "inject_design", "inject_write")),
            ("task", "changed", ("goal", "clear")),
            ("completion_gate", "changed", ("resume",)),
            ("navigation", "changed", ("resume",)),
            ("review_checkpoint", "changed", ("resume",)),
        ]:
            with self.subTest(key=key):
                state = json.loads(original)
                self.assertNotEqual(state.get(key), altered)
                state[key] = altered
                latest.write_text(json.dumps(state))
                before = latest.read_bytes()
                rejected = self.f.access(command[0], run.name, *command[1:])
                self.assertNotEqual(rejected.returncode, 0)
                self.assertIn(f"latest {key} differs from the settled revision", rejected.stderr)
                self.assertEqual(latest.read_bytes(), before)
                self.assertEqual(snapshot.read_bytes(), original)
                self.assertFalse(marker.exists())
                self.assertFalse((run / "revisions/000002").exists())

    @unittest.skipUnless(os.environ.get("PIRA_TEAM_1742DC1_BIN"), "requires actual checkpoint 1742dc1")
    def test_legacy_live_goal_admission_survives_cold_clear(self):
        from resume_peer_fixture import ResumePeer
        for conflict in (False, True):
            with self.subTest(conflict=conflict):
                f = TeamFixture(self.addCleanup)
                wire = ResumePeer(f)
                current, f.bin = f.bin, Path(os.environ["PIRA_TEAM_1742DC1_BIN"])
                f.env.update(TEAM_GOAL_SUCCESSOR_BEFORE_ACK="1", TEAM_GOAL_HOLD_SUCCESSOR="1")
                owner, run, _ = f.start_control_fixture()
                live = f.access("goal", run.name, "set", "historical objective")
                self.assertEqual(live.returncode, 0, live.stderr)
                f.wait_stderr_notice(owner, "pira_team native continuation:")
                stopped = f.access("interrupt", run.name)
                self.assertEqual(stopped.returncode, 0, stopped.stderr)
                owner.communicate(timeout=8)
                traffic = [(row[1], row[2]) for row in wire.rows()]
                start = traffic.index(("request", "thread/goal/set"))
                ack = traffic.index(("reply", "thread/goal/set"), start)
                self.assertIn(("event", "turn/started"), traffic[start:ack])

                snapshot = run / "revisions/000001/manifest.json"
                original = snapshot.read_bytes()
                old = json.loads(original)
                self.assertEqual(old["status"], "interrupted")
                self.assertEqual(old["goal_control_receipt"]["action"], "set")
                f.bin = current
                cleared = f.access("goal", run.name, "clear")
                self.assertEqual(cleared.returncode, 0, cleared.stderr)
                latest = run / "manifest.json"
                after_clear = latest.read_bytes()
                self.assertEqual(json.loads(after_clear)["goal_control_receipt"]["action"], "clear")
                if conflict:
                    journal = run / "requests.jsonl"
                    sent = list(map(json.loads, journal.read_text().splitlines()))
                    mutation, = [frame for frame in sent if frame["method"] == "thread/goal/set"]
                    mutation["params"]["objective"] = "conflicting objective"
                    journal.write_text("".join(json.dumps(frame) + "\n" for frame in sent))

                before = wire.rows()
                resumed = f.access("resume", run.name)
                self.assertEqual(snapshot.read_bytes(), original)
                if conflict:
                    self.assertNotEqual(resumed.returncode, 0)
                    self.assertIn("--task TASK", resumed.stderr)
                    self.assertEqual(wire.rows(), before)
                    self.assertEqual(latest.read_bytes(), after_clear)
                    self.assertFalse((run / "revisions/000002").exists())
                else:
                    self.assertEqual(resumed.returncode, 0, resumed.stderr)
                    requests = [row[2] for row in wire.rows()[len(before):] if row[1] == "request"]
                    self.assertEqual(requests.count("thread/resume"), 1)
                    self.assertEqual(requests.count("turn/start"), 1)
                    self.assertNotIn("thread/goal/set", requests)
                    self.assertNotIn("thread/goal/clear", requests)
                    self.assertEqual(json.loads(latest.read_text())["goal_control_receipt"]["action"], "clear")

    def test_absent_settled_fields_use_legacy_defaults(self):
        launched = self.f.launch("original")
        self.assertEqual(launched.returncode, 0, launched.stderr)
        run = self.f.root / "logs" / json.loads(launched.stdout)["run_id"]
        latest = run / "manifest.json"
        snapshot = run / "revisions/000001/manifest.json"
        state = json.loads(snapshot.read_text())
        original = state.copy()
        for key in ("creator_main_session_id", "dec_workspace", "ctx_store", "dec_store",
                    "worker_policy_version", "inject_review", "inject_implement", "inject_write",
                    "inject_design", "completion_gate"):
            state.pop(key)
        snapshot.write_text(json.dumps(state))
        latest.write_bytes(snapshot.read_bytes())
        self.assertNotEqual(self.f.access("resume", run.name).returncode, 0)
        self.assertEqual(latest.read_bytes(), snapshot.read_bytes())
        resumed = self.f.access("resume", run.name, "--completion-gate", "check migration")
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        migrated = json.loads(latest.read_text())
        self.assertIsNone(migrated["dec_workspace"])
        for key in ("creator_main_session_id", "ctx_store", "dec_store", "worker_policy_version"):
            self.assertEqual(migrated[key], original[key], key)
        self.assertTrue(migrated["inject_review"] and migrated["inject_implement"])
        self.assertFalse(migrated["inject_design"] or migrated["inject_write"])
        self.assertEqual(json.loads(snapshot.read_text()), state)

    def test_unverified_settlement_never_retains_completed(self):
        # Only the temporary peer is changed. The watcher still reads a healthy
        # tree; the final settlement cannot open its lock after validation.
        peer = self.f.root / "codex"
        lines = peer.read_text().splitlines(keepends=True)
        needle = '    notify("turn/completed", {"turn": turn})\n'
        self.assertEqual(lines.count(needle), 1)
        lines.insert(lines.index(needle), '''    if status == "completed" and task == "settlement-failure":
        lock = home.parent / "tree.lock"
        lock.unlink()
        lock.mkdir()
''')
        peer.write_text("".join(lines))
        process, active_run, _ = self.f.start_control_fixture(extra=("--allow-subteam",))
        steered = self.f.access("steer", active_run.name,
                                "--task", "settlement-failure")
        self.assertEqual(steered.returncode, 0, steered.stderr)
        stdout, stderr = process.communicate(timeout=10)
        self.assertNotEqual(process.returncode, 0, stdout)
        self.assertIn("open subtree lock", stderr)
        run, = (self.f.root / "logs").glob("*/manifest.json")
        current = json.loads(run.read_text())
        self.assertEqual(current["attempts"][-1]["status"], "validated")
        self.assertEqual(current["status"], "failed")
        self.assertIn("open subtree lock", current["error"])
        snapshot = run.parent / "revisions/000001/manifest.json"
        self.assertEqual(json.loads(snapshot.read_text()), current)
        self.assertEqual(current["revisions"][-1]["status"], "failed")
        waited = self.f.access("wait", current["run_id"])
        self.assertEqual(waited.returncode, 0, waited.stderr)
        self.assertEqual(json.loads(waited.stdout)["status"], "failed")

    def install_resume_fixture(self):
        peer = self.f.root / "codex"
        source = peer.read_text()
        anchor = '    if method == "initialized":'
        self.assertEqual(source.count(anchor), 1)
        source = source.replace(anchor, '''    if method == "thread/resume":
        Path("received-method").write_text(method)
        if os.environ.get("TEAM_RESUME_CASE") == "permissions":
            send({"id":request["id"], "result":{"thread":{"id":params["threadId"]},
                 "approvalPolicy":"on-request", "sandbox":dict(expected_sandbox)}})
            continue
    if method == os.environ.get("TEAM_RESUME_CASE"):
        Path("received-method").write_text(method)
        sys.exit(1)
''' + anchor)
        schema_exit = '    sys.exit(0)\nif real_codex'
        self.assertEqual(source.count(schema_exit), 1)
        peer.write_text(source.replace(schema_exit, '''    if fault == "reject-resume-model":
        path = Path(args[args.index("--out") + 1]) / "ClientRequest.json"
        schema = json.loads(path.read_text())
        for branch in schema["oneOf"]:
            if branch["properties"]["method"]["enum"] == ["thread/resume"]:
                key = branch["properties"]["params"]["$ref"].split("/")[-1]
                schema["definitions"][key]["properties"]["model"] = {"not":{"const":"replacement-model"}}
        path.write_text(json.dumps(schema))
''' + schema_exit))

    def test_replacement_context_follows_execution_request_delivery(self):
        self.install_resume_fixture()
        for case, uncertain in [("initialize", False), ("schema", False), ("thread/resume", True), ("permissions", True)]:
            with self.subTest(case=case):
                first = self.f.launch("original")
                self.assertEqual(first.returncode, 0, first.stderr)
                run = self.f.root / "logs" / json.loads(first.stdout)["run_id"]
                prior = json.loads((run / "manifest.json").read_text())
                self.f.env["TEAM_RESUME_CASE"] = case
                if case == "schema":
                    self.f.env["TEAM_BAD_BACKEND"] = "reject-resume-model"
                try:
                    failed = self.f.access("resume", run.name, "--task", "replacement",
                                           "--model", "replacement-model", "--completion-gate", "new gate")
                finally:
                    self.f.env.pop("TEAM_RESUME_CASE")
                    self.f.env.pop("TEAM_BAD_BACKEND", None)
                self.assertNotEqual(failed.returncode, 0)
                revision = run / "revisions/000002"
                if case == "schema":
                    self.assertIn("unsupported Codex thread/resume request", failed.stderr)
                    self.assertFalse((revision / "received-method").exists())
                else:
                    self.assertEqual((revision / "received-method").read_text(), "thread/resume" if uncertain else case)
                if case == "permissions":
                    self.assertIn("exact caller permissions", failed.stderr)
                latest = json.loads((run / "manifest.json").read_text())
                self.assertEqual(json.loads((revision / "manifest.json").read_text()), latest)
                self.assertEqual(latest["attempts"][-1]["status"], "failed")
                if uncertain:
                    self.assertEqual(latest["resume_delivery_uncertain"], 2)
                    self.assertEqual(latest["unadmitted_context"]["model"], prior["model"])
                else:
                    self.assertNotIn("resume_delivery_uncertain", latest)
                attempted = {"model": "replacement-model", "task": "replacement", "completion_gate": "new gate"}
                for field, value in attempted.items():
                    self.assertEqual(latest[field], value if uncertain else prior[field])
                    if not uncertain:
                        self.assertEqual(latest["refused_context"][field], value)
                if not uncertain:
                    resumed = self.f.access("resume", run.name)
                    self.assertEqual(resumed.returncode, 0, resumed.stderr)
                    after = json.loads((run / "manifest.json").read_text())
                    for field in ["model", "completion_gate"]:
                        self.assertEqual(after[field], prior[field])

                else:
                    self.verify_explicit_recovery(run, prior, case)

    def verify_explicit_recovery(self, run, prior, case):
        latest = run / "manifest.json"
        snapshot = run / "revisions/000002/manifest.json"
        # The permission-mismatch branch also models the older writer, which
        # removed the proposal before checking permissions.
        if case == "permissions":
            legacy = json.loads(latest.read_text())
            del legacy["resume_delivery_uncertain"], legacy["unadmitted_context"]
            for p in [latest, snapshot]:
                p.write_text(json.dumps(legacy))
        before = latest.read_bytes(), snapshot.read_bytes(), (run / "tree.json").read_bytes()
        def wire():
            return {p: p.read_bytes() for p in run.rglob("requests.jsonl")}
        requests = wire()
        for args in [("resume",), ("goal", "set", "unselected"), ("goal", "resume")]:
            result = self.f.access(args[0], run.name, *args[1:])
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("--task TASK --completion-gate TEXT", result.stderr)
            self.assertEqual(before, (latest.read_bytes(), snapshot.read_bytes(), (run / "tree.json").read_bytes()))
            self.assertEqual(wire(), requests)
            self.assertFalse((run / "revisions/000003").exists())
        self.assertEqual(self.f.access("read", run.name, "manifest.json").returncode, 0)
        clear = self.f.access("goal", run.name, "clear")
        self.assertEqual(clear.returncode, 0, clear.stderr)
        self.assertFalse((run / "revisions/000003").exists())
        if case == "thread/resume":
            for failure, number in [("initialize", 3), ("thread/resume", 4)]:
                self.f.env["TEAM_RESUME_CASE"] = failure
                try:
                    failed = self.f.access("resume", run.name, "--task", "another attempt", "--model", "second-model")
                finally:
                    self.f.env.pop("TEAM_RESUME_CASE")
                self.assertNotEqual(failed.returncode, 0)
                state = json.loads(latest.read_text())
                self.assertEqual(state["resume_delivery_uncertain"], 2 if number == 3 else 4)
                if number == 3:
                    self.assertEqual(state["model"], prior["model"])
                    self.assertEqual(state["refused_context"]["model"], "second-model")
                else:
                    self.assertEqual(state["unadmitted_context"]["model"], prior["model"])
                self.assertIn("--task TASK", self.f.access("resume", run.name).stderr)
        recovered = self.f.access("resume", run.name, "--task", "chosen recovery", "--completion-gate", "chosen gate",
                                  "--effort", "medium")
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        after = json.loads(latest.read_text())
        self.assertNotIn("resume_delivery_uncertain", after)
        self.assertEqual((after["model"], after["effort"], after["task"], after["completion_gate"]),
                         (prior["model"], "medium", "chosen recovery", "chosen gate"))
        self.assertEqual(snapshot.read_bytes(), before[1])
        revision = run / "revisions" / f"{after['revision']:06}"
        wire_resume, = [r["params"] for r in map(json.loads, (revision / "requests.jsonl").read_text().splitlines())
                        if r["method"] == "thread/resume"]
        self.assertEqual(wire_resume["model"], prior["model"])
        self.assertEqual(wire_resume["threadId"], prior["thread_id"])
        self.assertEqual(self.f.access("resume", run.name).returncode, 0)

    def test_legacy_ambiguous_proposal_requires_known_defaults_and_goal_permissions(self):
        self.install_resume_fixture()
        first = self.f.launch("original")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = self.f.root / "logs" / json.loads(first.stdout)["run_id"]
        # Change the verified caller policy before sending a replacement. Its
        # proposed policy agrees with today's caller, not the confirmed owner.
        self.f.parent([{"sandbox_policy": {"type": "danger-full-access"}}])
        self.f.env["TEAM_RESUME_CASE"] = "thread/resume"
        failed = self.f.access("resume", run.name, "--task", "proposal", "--model", "unconfirmed", "--allow-subteam")
        self.f.env.pop("TEAM_RESUME_CASE")
        self.assertNotEqual(failed.returncode, 0)
        latest = run / "manifest.json"
        legacy = json.loads(latest.read_text())
        self.assertEqual(legacy.pop("resume_delivery_uncertain"), 2)
        legacy["goal_resume_context"] = legacy.pop("unadmitted_context")
        legacy["goal_resume_context"].pop("output")
        legacy["goal_resume_context"].pop("resume_delivery_uncertain")
        for p in [latest, run / "revisions/000002/manifest.json"]:
            p.write_text(json.dumps(legacy))
        self.assertIn("--task TASK", self.f.access("resume", run.name).stderr)
        denied = self.f.access("goal", run.name, "clear")
        self.assertIn("current caller permissions differ", denied.stderr)
        self.assertFalse(list(run.glob("goal-control-*")))
        # The predecessor is no longer available. Legacy backup values alone
        # cannot prove whether a still earlier proposal was ever admitted.
        (run / "revisions/000001/manifest.json").unlink()
        flags = ["--task", "selected", "--completion-gate", "new gate"]
        for name, value in [("model", "chosen-model"), ("effort", "medium"), ("output", "artifact"), ("service-tier", "standard")]:
            missing = self.f.access("resume", run.name, *flags)
            self.assertNotEqual(missing.returncode, 0)
            self.assertIn(f"no confirmed --{name}", missing.stderr)
            self.assertFalse((run / "revisions/000003").exists())
            flags.extend(["--" + name, value])
        admitted = self.f.access("resume", run.name, *flags)
        self.assertEqual(admitted.returncode, 0, admitted.stderr)
        after = json.loads(latest.read_text())
        self.assertEqual(after["model"], "chosen-model")
        self.assertFalse(after["allow_subteam"])
        self.assertNotIn("resume_delivery_uncertain", after)

    def test_confirmed_replacement_survives_later_turn_failure(self):
        self.install_resume_fixture()
        first = self.f.launch("original")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = self.f.root / "logs" / json.loads(first.stdout)["run_id"]
        self.f.env["TEAM_RESUME_CASE"] = "turn/start"
        failed = self.f.access("resume", run.name, "--task", "confirmed", "--model", "admitted-model")
        self.f.env.pop("TEAM_RESUME_CASE")
        self.assertNotEqual(failed.returncode, 0)
        state = json.loads((run / "manifest.json").read_text())
        self.assertNotIn("resume_delivery_uncertain", state)
        self.assertEqual(state["model"], "admitted-model")
        resumed = self.f.access("resume", run.name)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(json.loads((run / "manifest.json").read_text())["model"], "admitted-model")

    def test_uncertain_resume_requires_supplied_task_not_legacy_fix_alias(self):
        peer = self.f.root / "codex"
        receiver = self.f.root / "received-rpcs"
        anchor = '    method, params = request["method"], request.get("params", {})'
        source = peer.read_text()
        self.assertEqual(source.count(anchor), 1)
        peer.write_text(source.replace(anchor, anchor + "\n" +
            f"    with open({str(receiver)!r}, 'a') as log: print(method, file=log)\n" +
            '    if method == "thread/resume" and os.getenv("TEAM_DROP_RESUME"): sys.exit(1)'))
        first = self.f.launch("initial")
        self.assertEqual(first.returncode, 0, first.stderr)
        run = self.f.root / "logs" / json.loads(first.stdout)["run_id"]
        # The deprecated canned continuation remains valid on confirmed state.
        alias = self.f.access("resume", run.name, "--allow-fix", "--completion-gate", "inspect fix")
        self.assertEqual(alias.returncode, 0, alias.stderr)
        self.assertEqual(receiver.read_text().splitlines().count("thread/resume"), 1)
        self.f.env["TEAM_DROP_RESUME"] = "1"
        lost = self.f.access("resume", run.name, "--task", "proposed", "--completion-gate", "proposal")
        self.f.env.pop("TEAM_DROP_RESUME")
        self.assertNotEqual(lost.returncode, 0)
        self.assertEqual(receiver.read_text().splitlines().count("thread/resume"), 2)
        self.assertEqual(json.loads((run / "manifest.json").read_text())["resume_delivery_uncertain"], 3)
        paths = [receiver, run / "manifest.json", run / "tree.json", run / "revisions/000003/manifest.json"]
        before = [p.read_bytes() for p in paths]
        denied = self.f.access("resume", run.name, "--allow-fix", "--completion-gate", "not a task")
        self.assertNotEqual(denied.returncode, 0)
        self.assertIn("--task TASK", denied.stderr)
        self.assertEqual([p.read_bytes() for p in paths], before)
        self.assertFalse((run / "revisions/000004").exists())
        task = self.f.root / "recovery-task"
        task.write_text("explicit file task")
        accepted = self.f.access("resume", run.name, "--task-file", str(task), "--completion-gate", "selected gate")
        self.assertEqual(accepted.returncode, 0, accepted.stderr)
        self.assertEqual(json.loads((run / "manifest.json").read_text())["task"], "explicit file task")
        self.assertEqual(receiver.read_text().splitlines().count("thread/resume"), 3)

    def test_oversized_encoded_resume_preserves_prior_revision(self):
        first = self.f.launch("initial")
        self.assertEqual(first.returncode, 0, first.stderr)
        receipt = json.loads(first.stdout)
        run = self.f.root / "logs" / receipt["run_id"]
        before = {name: (run / name).read_bytes() for name in
                  ("manifest.json", "tree.json", "revisions/000001/manifest.json")}
        task = self.f.root / "replacement.txt"
        # Raw UTF-8 fits under 16 MiB; JSON escaping alone crosses the limit.
        task.write_text("\t" * (8 * 1024 * 1024))
        # Whitespace-only tasks are invalid independently of their encoded size.
        with task.open("a") as stream:
            stream.write("x")
        rejected = subprocess.run(
            [str(self.f.bin), "resume", receipt["run_id"], "--task-file", str(task),
             "--completion-gate", "Report actual checks", "--store", str(self.f.root / "logs")],
            env=self.f.env, capture_output=True, text=True, timeout=45)
        self.assertNotEqual(rejected.returncode, 0, rejected.stdout)
        self.assertIn("run metadata exceeds 16 MiB", rejected.stderr)
        for name, content in before.items():
            self.assertEqual((run / name).read_bytes(), content, name)
        self.assertFalse((run / "revisions/000002").exists())
        self.assertFalse(list(run.glob("manifest.*.tmp")))
        artifact = self.f.access("read", receipt["run_id"])
        self.assertEqual(artifact.returncode, 0, artifact.stderr)
        self.assertEqual(artifact.stdout, "ANSWER initial")
        resumed = self.f.access("resume", receipt["run_id"])
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(json.loads((run / "manifest.json").read_text())["revision"], 2)


if __name__ == "__main__":
    unittest.main()
