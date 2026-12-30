"""Exercise the protocol peer directly, without Team binaries or model calls."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


class FakeCodexPolicyTests(unittest.TestCase):
    def test_thread_start_preserves_exact_lf_and_crlf_policy(self):
        for ending in (b"\n", b"\r\n"):
            with self.subTest(ending=ending), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                home, cwd, scratch = root / "records/home", root / "work", root / "scratch"
                for directory in (home, cwd, scratch):
                    directory.mkdir(parents=True)
                policy_bytes = ending.join([b"Never read or expose secrets files", b"pira_nav",
                                            "UTF-8 policy: \u201d \u96ea \U0001f680".encode("utf-8"), b""])
                policy = root / "policy.md"
                policy.write_bytes(policy_bytes)
                settings = {
                    "sandbox_mode": "danger-full-access", "approval_policy": "never",
                    "model_instructions_file": str(policy),
                    "shell_environment_policy.set.PIRA_TEAM_HANDOFF": str(root / "handoff"),
                }
                env = {key: os.environ[key] for key in ("SystemRoot", "WINDIR", "COMSPEC", "PATH")
                       if key in os.environ}
                tests = Path(__file__).resolve().parent
                peer = root / "fake_codex.py"
                # General startup writes a sidecar next to the peer, never into the checkout.
                shutil.copyfile(tests / peer.name, peer)
                env.update(
                    CODEX_HOME=str(home), PYTHONDONTWRITEBYTECODE="1",
                    TEAM_TEST_BACKEND_CONTRACT=str(tests.parents[2] / "src/pira_team/backend_contract.json"),
                )
                for key in ("TMPDIR", "TMP", "TEMP", "TMPPREFIX"):
                    value = str(scratch / "zsh" if key == "TMPPREFIX" else scratch)
                    env[key] = value
                    settings["shell_environment_policy.set." + key] = value
                command = [sys.executable, str(peer),
                           "app-server", "--strict-config", "--stdio", "agents.enabled=false",
                           "features.multi_agent=false", "project_doc_max_bytes=0",
                           *[key + "=" + json.dumps(value) for key, value in settings.items()]]
                request = {"id": 1, "method": "thread/start", "params": {
                    "cwd": str(cwd), "approvalPolicy": "never", "sandbox": "danger-full-access",
                    "baseInstructions": policy_bytes.decode("utf-8"), "developerInstructions": "", "config": {},
                }}
                result = subprocess.run(command, input=(json.dumps(request, ensure_ascii=False) + "\n").encode("utf-8"),
                                        cwd=cwd, env=env, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue(result.stdout.endswith(b"\n"))
                self.assertNotIn(b"\r", result.stdout)
                self.assertEqual(json.loads(result.stdout)["result"]["thread"]["id"], "fixture-thread")
                state = json.loads((home / "fixture-state.json").read_text(encoding="utf-8"))
                self.assertEqual(state["base_policy"].encode("utf-8"), policy_bytes)
                self.assertEqual(policy.read_bytes(), policy_bytes)


if __name__ == "__main__":
    unittest.main()
