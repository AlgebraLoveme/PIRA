#!/usr/bin/env python3
"""Deterministic protocol peer, not a model; all writes simulate runtime metadata."""
import hashlib
import json
import os
from pathlib import Path
import select
import sys
import time

# The backend wire protocol is UTF-8/LF, independent of the host locale.
sys.stdin.reconfigure(encoding="utf-8")
sys.stdout.reconfigure(encoding="utf-8", newline="\n")
sys.stderr.reconfigure(encoding="utf-8", newline="\n")

def pause_at(stage):
    if os.environ.get("TEAM_PAUSE_AT") == stage and os.environ.get("TEAM_PAUSE_DIRECTORY", Path.cwd().name) == Path.cwd().name:
        if endpoint := os.environ.get("TEAM_BOUNDARY_ENDPOINT"):
            import socket
            with socket.create_connection(tuple(json.loads(endpoint)), timeout=20) as connection:
                connection.sendall(b"1")
                assert connection.recv(1) == b"1"
        else:
            os.write(int(os.environ["TEAM_BOUNDARY_READY_FD"]), b"1")
            assert os.read(int(os.environ["TEAM_BOUNDARY_RELEASE_FD"]), 1) == b"1"


# The real metadata connection intentionally clears ambient environment. This
# deterministic peer loads only synthetic test controls from its fixture directory.
fixture_settings = Path(__file__).with_suffix(".fixture.json")
metadata_peer = "TEAM_TEST_BACKEND_CONTRACT" not in os.environ
if metadata_peer:
    os.environ.update(json.loads(fixture_settings.read_text(encoding="utf-8")))
else:
    fixture_settings.write_text(json.dumps({k:v for k,v in os.environ.items()
        if k.startswith("TEAM_") and k not in ("TEAM_TEST_AUTH_SOURCE", "TEAM_EXPECT_AUTH_SHA256", "TEAM_EXPECT_BACKEND_URL")}), encoding="utf-8", newline="\n")
args = sys.argv[1:]
if args and args[0] == "native-fixture-app-server":
    args[0] = "app-server"
if args[:2] == ["app-server", "generate-json-schema"]:
    import runpy
    pause_at("schema")
    if os.environ.get("TEAM_SCHEMA_FAIL"):
        print("fixture schema process failure", file=sys.stderr)
        sys.exit(7)
    contract = json.loads(Path(os.environ["TEAM_TEST_BACKEND_CONTRACT"]).read_text(encoding="utf-8"))
    fixture_path = Path(os.environ["TEAM_TEST_BACKEND_FIXTURE"]).resolve()
    fixture = runpy.run_path(str(fixture_path))
    fault = os.environ.get("TEAM_BAD_BACKEND", "")
    # The base inventory can be overridden by fault tests in a temporary directory.
    goal_path = fixture_path.parents[3] / "src/pira_team/harness/codex/goal_contract.json"
    goal_contract = None if fault == "no-goals" else json.loads(goal_path.read_text(encoding="utf-8"))
    if goal_contract is not None and fault != "no-goal-control":
        control = json.loads(goal_path.with_name("goal_control_contract.json").read_text(encoding="utf-8"))
        for name, sections in control.items():
            for section, entries in sections.items():
                base = goal_contract.setdefault(name, {}).setdefault(section, {} if isinstance(entries, dict) else [])
                base.update(entries) if isinstance(entries, dict) else base.extend(entries)
    fixture["write_schemas"](args[args.index("--out") + 1], contract, fault, goal_contract=goal_contract)
    sys.exit(0)
if real_codex := os.environ.get("TEAM_REAL_COORDINATOR_CODEX"):
    home = Path(os.environ["CODEX_HOME"])
    manifest = json.loads((home.parent / "manifest.json").read_text(encoding="utf-8"))
    if manifest["parent_run_id"] is None:
        from urllib.parse import urlparse
        url = os.environ["TEAM_LOCAL_RESPONSES_URL"]
        endpoint = urlparse(url)
        assert endpoint.scheme == "http" and endpoint.hostname == "127.0.0.1" and endpoint.port
        assert endpoint.username is None and endpoint.password is None
        config = [
            'model_provider="relocation_probe"',
            'model_providers.relocation_probe.name="Offline abandonment fixture"',
            "model_providers.relocation_probe.base_url=" + json.dumps(url),
            'model_providers.relocation_probe.wire_api="responses"',
            'model_providers.relocation_probe.requires_openai_auth=false',
            'model_providers.relocation_probe.request_max_retries=0',
            'model_providers.relocation_probe.stream_max_retries=0',
            'features.shell_snapshot=false',
        ]
        command = [real_codex, *args, *[arg for value in config for arg in ("-c", value)]]
        if os.environ.get("TEAM_PAUSE_AT") == "capacity-terminal":
            import subprocess
            # The Python proxy is Team's registered backend identity, not its
            # Codex subprocess. Keep the same shell settings without advertising
            # a second ancestry marker on the subprocess's command line.
            forwarded, settings = [], {}
            index = 0
            prefix = "shell_environment_policy.set."
            while index < len(command):
                if command[index] == "-c" and command[index + 1].startswith(prefix):
                    key, value = command[index + 1][len(prefix):].split("=", 1)
                    settings[key] = json.loads(value)
                    index += 2
                else:
                    forwarded.append(command[index])
                    index += 1
            forwarded += ["-c", "shell_environment_policy.set={" + ",".join(
                key + "=" + json.dumps(value) for key, value in settings.items()) + "}"]
            # Hold the terminal before Team sees it: scope cleanup cannot yet
            # have started. Keep stdin open so the real backend remains active.
            peer = subprocess.Popen(forwarded, stdin=sys.stdin, stdout=subprocess.PIPE, text=True, encoding="utf-8")
            for line in peer.stdout:
                event = json.loads(line)
                if event.get("method") == "turn/completed" and event["params"]["turn"]["status"] == "failed":
                    pause_at("capacity-terminal")
                sys.stdout.write(line)
                sys.stdout.flush()
            code = peer.wait(timeout=10)
            Path(os.environ["TEAM_REAL_COORDINATOR_EXIT"]).write_text(json.dumps({"returncode": code}), encoding="utf-8", newline="\n")
            sys.exit(code)
        os.execv(real_codex, command)
assert args[:3] == ["app-server", "--strict-config", "--stdio"]
sandbox = json.loads(next(a.split("=", 1)[1] for a in args if a.startswith("sandbox_mode=")))
if os.environ.get("TEAM_ASSERT_BUILD_ENV"):
    import fnmatch
    assert 'shell_environment_policy.inherit="all"' in args
    assert 'shell_environment_policy.ignore_default_excludes=true' in args
    prefix = "shell_environment_policy.exclude="
    excluded = json.loads(next(a[len(prefix):] for a in args if a.startswith(prefix)))
    shell = {k: v for k, v in os.environ.items()
             if not any(fnmatch.fnmatchcase(k.upper(), pat.upper()) for pat in excluded)}
    prefix = "shell_environment_policy.set."
    for arg in args:
        if arg.startswith(prefix):
            key, value = arg[len(prefix):].split("=", 1)
            shell[key] = json.loads(value)
    for key in ("CARGO_HOME", "RUSTUP_HOME", "CARGO_TARGET_DIR",
                "FONTCONFIG_FILE", "CARGO_BUILD_JOBS", "UNRECOGNIZED_TASK_OPTION", "TASK_KEYWORDS"):
        assert shell[key] == os.environ[key]
        assert not any(a.startswith(f"shell_environment_policy.set.{key}=") for a in args)
    for key in ("PRIVATE_ACCESS_TOKEN", "CODEX_API_KEY", "AWS_SECRET_ACCESS_KEY", "GH_TOKEN",
                "SSH_AUTH_SOCK", "CODEX_HOME",
                "CODEX_SESSION_ID", "PIRA_CTX_THREAD_ID", "PIRA_TEAM_DIR"):
        assert key not in shell
    assert shell["PIRA_TEAM_CHILD"] == "1"
    assert shell["PIRA_TEAM_HANDOFF"] != "stale-parent-handoff"
assert "agents.enabled=false" in args
assert "features.multi_agent=false" in args
scratch = Path(os.environ["TMPDIR"])
if not metadata_peer:
    assert Path(os.environ["CODEX_HOME"]).parent not in scratch.parents
    for key in ("TMPDIR", "TMP", "TEMP", "TMPPREFIX"):
        prefix = f"shell_environment_policy.set.{key}="
        expected = str(scratch / "zsh" if key == "TMPPREFIX" else scratch)
        assert json.loads(next(a[len(prefix):] for a in args if a.startswith(prefix))) == expected
        assert os.environ[key] == expected
if os.environ.get("TEAM_ASSERT_TEMP"):
    import tempfile
    import subprocess
    assert Path(tempfile.gettempdir()) == scratch
    with tempfile.NamedTemporaryFile() as file:
        assert Path(file.name).parent == scratch
        file.write(b"temporary write")
        file.flush()
    # Large heredoc exercises shell temporary storage on shells that spill to disk.
    for shell in ("/bin/sh", "/bin/zsh"):
        if Path(shell).is_file():
            subprocess.run([shell, "-c", "cat >/dev/null <<'END'\n" + "x" * 32768 + "\nEND\n"],
                           check=True, timeout=5, capture_output=True)
assert sandbox in ("workspace-write", "danger-full-access")
sandbox_type = "dangerFullAccess" if sandbox == "danger-full-access" else "workspaceWrite"
config = {a.split("=",1)[0]:json.loads(a.split("=",1)[1]) for a in args if a.startswith("sandbox_workspace_write.")}
expected_sandbox = ({"type":"dangerFullAccess"} if sandbox == "danger-full-access" else {
    "type":"workspaceWrite", "writableRoots":config["sandbox_workspace_write.writable_roots"],
    "networkAccess":config["sandbox_workspace_write.network_access"],
    "excludeTmpdirEnvVar":config["sandbox_workspace_write.exclude_tmpdir_env_var"],
    "excludeSlashTmp":config["sandbox_workspace_write.exclude_slash_tmp"]})
assert "project_doc_max_bytes=0" in args
assert "CODEX_THREAD_ID" not in os.environ
assert 'approval_policy="never"' in args
home = Path(os.environ["CODEX_HOME"])
assert not (home / "AGENTS.md").exists()
if os.environ.get("PIRA_TEAM_GOAL_METADATA"):
    assert 'cli_auth_credentials_store="ephemeral"' in args
    assert not (home / "auth.json").exists()
    assert not (home / "config.toml").exists()
    assert not any(key in os.environ for key in ("CODEX_API_KEY", "OPENAI_API_KEY", "AZURE_OPENAI_API_KEY"))
if source := os.environ.get("TEAM_TEST_AUTH_SOURCE"):
    assert (home / "auth.json").samefile(source)
if os.environ.get("CODEX_API_KEY"):
    assert not (home / "auth.json").exists()
if os.environ.get("TEAM_FORBID_API_KEY"):
    assert not os.environ.get("CODEX_API_KEY"), "unexpected API-key authentication selection"
if expected_url := os.environ.get("TEAM_EXPECT_BACKEND_URL"):
    assert os.environ.get("OPENAI_BASE_URL") == expected_url, "selected backend endpoint changed"
if expected := os.environ.get("TEAM_EXPECT_AUTH_SHA256"):
    import fnmatch
    import hashlib
    selected_key = os.environ.get("CODEX_API_KEY", "")
    assert hashlib.sha256(selected_key.encode()).hexdigest() == expected, "backend authentication selection mismatch"
    excluded = json.loads(next(a.split("=",1)[1] for a in args if a.startswith("shell_environment_policy.exclude=")))
    shell = {key:value for key,value in os.environ.items()
             if not any(fnmatch.fnmatchcase(key.upper(), pattern.upper()) for pattern in excluded)}
    prefix = "shell_environment_policy.set."
    for arg in args:
        if arg.startswith(prefix):
            key,value = arg[len(prefix):].split("=",1)
            shell[key] = json.loads(value)
    assert all(selected_key not in str(value) for value in shell.values()), "credential exposed to worker environment"
    assert all(selected_key not in arg for arg in args), "credential exposed in backend arguments"
    del selected_key
policy = Path(json.loads(next(a.split("=", 1)[1] for a in args if a.startswith("model_instructions_file=")))).read_bytes().decode("utf-8")
assert "Never read or expose secrets files" in policy and "pira_nav" in policy
assert Path.cwd() != home
state_path = home / "fixture-state.json"
state = json.loads(state_path.read_text(encoding="utf-8")) if state_path.exists() else {"thread": "fixture-thread", "turns": 0, "history": [], "usage": {}}
if os.environ.get("TEAM_SUBTEAM_FIXTURE") and not state_path.exists():
    state["thread"] = "worker-" + home.parent.name
active = None
loaded = False
goal_mode = os.environ.get("TEAM_GOAL_MODE", "")
goal_turns = 0
tier_updates = 0
due = None
subteam_service = None
service_read, service_write = os.pipe()
handoff = Path(json.loads(next(a.split("=", 1)[1] for a in args if a.startswith("shell_environment_policy.set.PIRA_TEAM_HANDOFF="))))

def send(value):
    print(json.dumps(value), flush=True)

def notify(method, params):
    send({"method": method, "params": {"threadId": state["thread"], "turnId": active, **params}})

def goal_update(status):
    previous = state.get("goal") or {"threadId":state["thread"], "objective":"synthetic proof",
        "tokensUsed":0, "timeUsedSeconds":0, "tokenBudget":1000, "createdAt":1, "updatedAt":1}
    state["goal"] = {**previous, "status":status}
    notify("thread/goal/updated", {"goal": state["goal"]})


def native_goal_start():
    global active, due, goal_turns, task, repair
    assert active is None
    previous = str(state["turns"])
    goal_turns += 1
    state["turns"] += 1
    active = str(state["turns"])
    task = "goal final"
    repair = False
    state.setdefault("native_turns", []).append({"id": active, "phase": state.get("phase"), "handoff": str(handoff)})
    state_path.write_text(json.dumps(state), encoding="utf-8", newline="\n")
    if goal_mode == "terminal-race":
        # Goal state can overtake public turn admission; thread/read still
        # authoritatively reports the already-running native turn.
        goal_update("complete")
        due = None
        return
    notify("turn/started", {"turn": {"id": active, "status": "inProgress"}})
    if os.environ.get("TEAM_REPEAT_TURN_EVENTS") == "active":
        notify("turn/started", {"turnId": previous, "turn": {"id": previous, "status": "inProgress"}})
        notify("turn/completed", {"turnId": previous, "turn": {"id": previous, "status": "completed"}})
    # Control mode stays silent until steer/interrupt. Status mode deliberately
    # runs longer than the admission grace; this is not a running-turn timeout.
    due = None if goal_mode == "control" or os.environ.get("TEAM_GOAL_HOLD_SUCCESSOR") else time.monotonic() + (5.4 if goal_mode == "status-active" else .001)


def notification_burst():
    for index in range(int(os.environ.get("TEAM_BURST_COUNT", "0"))):
        state["usage"] = {"inputTokens": index + 1, "cachedInputTokens": 0, "outputTokens": index + 1}
        notify("thread/tokenUsage/updated", {"tokenUsage": {"total": state["usage"]}})
        notify("item/completed", {"item": {"type": "agentMessage", "phase": "final_answer",
                                           "text": f"burst-{index}"}})
        notify("item/completed", {"item": {"type": "agentMessage", "phase": "commentary", "text": "progress"}})
        if delay := float(os.environ.get("TEAM_BURST_DELAY", "0")):
            time.sleep(delay)
    if os.environ.get("TEAM_BURST_MALFORMED"):
        print("not-json", flush=True)
        sys.exit(9)

def partial_evidence(*, acknowledged):
    notify("thread/tokenUsage/updated", {"tokenUsage": {"total": {"inputTokens": 11, "cachedInputTokens": 3, "outputTokens": 2}}})
    notify("item/completed", {"item": {"type": "agentMessage", "phase": "final_answer", "text": "partial diagnostic"}})
    # Foreign observations must not contaminate accounting or the retained candidate.
    for ids in [{"threadId": "foreign-thread"}] + ([{"turnId": "foreign-turn"}] if acknowledged else []):
        notify("thread/tokenUsage/updated", {**ids, "tokenUsage": {"total": {"inputTokens": 999, "cachedInputTokens": 9, "outputTokens": 99}}})
        notify("item/completed", {**ids, "item": {"type": "agentMessage", "phase": "final_answer", "text": "foreign diagnostic"}})
    notify("item/completed", {"item": {"type": "agentMessage", "phase": "commentary", "text": "not final"}})


def refuse_request():
    send({"id": "backend-1", "method": "item/tool/request", "params": {}})
    reply = json.loads(sys.stdin.readline())
    assert reply["id"] == "backend-1" and reply["error"]["code"] == -32601
    sys.exit(0)


def finish(status="completed"):
    global active, due
    pause_at("native-finish")
    if status == "completed":
        if state.get("native_turns") and os.environ.get("TEAM_GOAL_SUCCESSOR_END_STATE"):
            goal_update(os.environ["TEAM_GOAL_SUCCESSOR_END_STATE"])
        elif os.environ.get("TEAM_GOAL_ORDINARY_END_STATE"):
            goal_update(os.environ["TEAM_GOAL_ORDINARY_END_STATE"])
        if goal_mode and goal_turns:
            if goal_turns > 1 or goal_mode == "resume":
                goal_update("complete")
            elif goal_mode in ("paused", "blocked", "usageLimited", "budgetLimited", "cleared"):
                if goal_mode == "cleared":
                    state["goal"] = None
                    notify("thread/goal/cleared", {})
                else:
                    goal_update(goal_mode)
        for key, amount in {"inputTokens":17, "cachedInputTokens":3, "outputTokens":5, "reasoningOutputTokens":2, "cacheWriteInputTokens":1}.items():
            state["usage"][key] = state["usage"].get(key, 0) + amount
        if not os.environ.get("TEAM_NO_USAGE"):
            notify("thread/tokenUsage/updated", {"tokenUsage": {"total": state["usage"]}})
        notify("item/completed", {"item": {"type": "agentMessage", "phase": "commentary", "text": "not final"}})
        if task != "missing":
            candidate = {"filename":"review.md", "format":"markdown", "content":"ANSWER " + task}
            if goal_turns == 1 and goal_mode not in ("resume", "paused", "blocked", "usageLimited", "budgetLimited", "cleared") and not (state.get("native_turns") and os.environ.get("TEAM_GOAL_SUCCESSOR_END_STATE")):
                candidate["content"] = "CHECKPOINT " + task
                candidate["status"] = "completed" if goal_mode == "stage" else "incomplete"
            if task == "recall":
                candidate["content"] = json.dumps(state["history"])
            if task == "decision-probe":
                import fnmatch
                import subprocess
                excluded = json.loads(next(a.split("=", 1)[1] for a in args
                                           if a.startswith("shell_environment_policy.exclude=")))
                shell = {k: v for k, v in os.environ.items()
                         if not any(fnmatch.fnmatchcase(k.upper(), pat.upper()) for pat in excluded)}
                prefix = "shell_environment_policy.set."
                for arg in args:
                    if arg.startswith(prefix):
                        key, value = arg[len(prefix):].split("=", 1)
                        shell[key] = json.loads(value)
                shell["CODEX_THREAD_ID"] = state["thread"]
                results = []
                for request in json.loads(os.environ["TEAM_DEC_COMMANDS"]):
                    command = request["args"] if isinstance(request, dict) else request
                    cwd = request.get("cwd", state["cwd"]) if isinstance(request, dict) else state["cwd"]
                    proc = subprocess.run([os.environ["TEAM_DEC_BIN"], *command],
                                          cwd=cwd, env=shell, capture_output=True,
                                          text=True, timeout=5, encoding="utf-8")
                    results.append({"returncode": proc.returncode, "stdout": proc.stdout,
                                    "stderr": proc.stderr})
                candidate["content"] = json.dumps(results)
            if os.environ.get("TEAM_CANDIDATE"):
                candidate = json.loads(os.environ["TEAM_CANDIDATE"])
            if handoff.name.endswith("review-checkpoint.md") and os.environ.get("TEAM_REVIEW_CANDIDATE"):
                candidate = json.loads(os.environ["TEAM_REVIEW_CANDIDATE"])
            if repair and os.environ.get("TEAM_REPAIRED"):
                candidate = json.loads(os.environ["TEAM_REPAIRED"])
            if isinstance(candidate, dict) and "content" in candidate:
                keep_draft = os.environ.get("TEAM_GOAL_KEEP_DRAFT") if goal_turns > 1 else None
                content = candidate["content"].encode("utf-8")
                if os.environ.get("TEAM_HANDOFF_SYMLINK"):
                    if not handoff.is_symlink(): handoff.symlink_to(os.environ["TEAM_HANDOFF_SYMLINK"])
                elif os.environ.get("TEAM_HANDOFF_HARDLINK"):
                    if not handoff.exists(): os.link(os.environ["TEAM_HANDOFF_HARDLINK"], handoff)
                elif not os.environ.get("TEAM_SKIP_HANDOFF") and not keep_draft:
                    handoff.write_bytes(content)
                control = {"status": candidate.get("status", "completed"), "format": candidate["format"]}
                if keep_draft in ("adopt", "unattributed"):
                    control["handoff_sha256"] = hashlib.sha256(handoff.read_bytes()).hexdigest().upper()
                elif keep_draft != "unsubmitted":
                    control["handoff_sha256"] = hashlib.sha256(content).hexdigest()
                final = json.dumps(control)
            else:
                final = candidate if isinstance(candidate, str) else json.dumps(candidate)
            item = {"type": "agentMessage", "phase": "final_answer", "text": final}
            if goal_turns > 1 and os.environ.get("TEAM_GOAL_KEEP_DRAFT") == "unattributed":
                send({"method": "item/completed", "params": {"threadId": state["thread"], "item": item}})
            else:
                notify("item/completed", {"item": item})
    state_path.write_text(json.dumps(state), encoding="utf-8", newline="\n")
    turn = {"id": active, "status": "failed" if status == "capacity" else status}
    if status == "capacity":
        turn["error"] = {"message": "Selected model is at capacity. Please try a different model.",
                         "codexErrorInfo": "serverOverloaded"}
    error_stage = os.environ.get("TEAM_COMPLETED_ERROR")
    if status == "completed" and (error_stage == "all"
            or (error_stage == "implementation" and "IMPLEMENTATION STAGE." in state.get("phase", ""))
            or (error_stage == "repair" and repair)):
        turn["error"] = {"message": "fixture native completion error"}
    notify("turn/completed", {"turn": turn})
    if status == "completed" and os.environ.get("TEAM_REPEAT_TURN_EVENTS") == "gap":
        notify("turn/started", {"turn": {"id": active, "status": "inProgress"}})
        notify("turn/completed", {"turn": turn})
    active, due = None, None
    if status == "completed" and goal_turns == 1:
        if goal_mode == "exit":
            sys.exit(9)
        if goal_mode in ("continue", "control", "stage", "repair"):
            native_goal_start()

if os.name == "nt":
    import queue
    import threading
    native_input = queue.Queue()
    def read_input():
        # Raw reads cannot hold Python's buffered-stdin lock during failure exit.
        pending = b""
        while chunk := os.read(sys.stdin.fileno(), 65536):
            pending += chunk
            while b"\n" in pending:
                line, pending = pending.split(b"\n", 1)
                native_input.put(line)
        native_input.put(b"")
    threading.Thread(target=read_input, daemon=True).start()

buffer = b""
delayed_goal_refusal = None
late_goal_ack = None
while True:
    if delayed_goal_refusal is not None and time.monotonic() >= delayed_goal_refusal[1]:
        send({"id":delayed_goal_refusal[0], "error":{"code":-32600,"message":"fixture delayed native goal refusal"}})
        delayed_goal_refusal = None
    wait = max(0, due - time.monotonic()) if due else None
    if delayed_goal_refusal is not None:
        remaining = max(0, delayed_goal_refusal[1] - time.monotonic())
        wait = remaining if wait is None else min(wait, remaining)
    if os.name == "nt":
        try:
            line = native_input.get(timeout=wait)
        except queue.Empty:
            if delayed_goal_refusal is not None:
                continue
            finish("failed" if task == "failed" else "completed")
            continue
        if line is None:
            finish()
            continue
        if line == "capacity":
            finish("capacity")
            continue
        if not line:
            break
    elif b"\n" not in buffer:
        ready = select.select([sys.stdin, service_read], [], [], wait)[0]
        if service_read in ready:
            finish("capacity" if os.read(service_read, 1) == b"F" else "completed")
            continue
        if not ready:
            if delayed_goal_refusal is not None:
                continue
            finish("failed" if task == "failed" else "completed")
            continue
        chunk = os.read(sys.stdin.fileno(), 65536)
        if not chunk: break
        buffer += chunk
        if b"\n" not in buffer: continue
    if os.name != "nt":
        line, buffer = buffer.split(b"\n", 1)
    request = json.loads(line)
    method, params = request["method"], request.get("params", {})
    if method == "initialized":
        continue
    if os.environ.get("PIRA_TEAM_GOAL_METADATA"):
        assert method in ("initialize", "thread/goal/get", "thread/goal/set", "thread/goal/clear"), "metadata process received execution RPC"
    result = {}
    if method in ("thread/start", "thread/resume"):
        loaded = True
        state["cwd"] = params["cwd"]
        assert params["approvalPolicy"] == "never" and params["sandbox"] == sandbox
        if (state.get("goal") or {}).get("status") == "active" and method == "thread/resume":
            phase = Path("phase.md").read_bytes().decode("utf-8")
            assert params["baseInstructions"].startswith(policy + "\n\n")
            assert params["baseInstructions"].endswith(phase)
            assert "supersedes retained phase/output contracts" in params["baseInstructions"]
            state["phase"] = phase
        else:
            assert params["baseInstructions"] == policy
        assert params["developerInstructions"] == ""
        if "base_policy" in state and os.environ.get("TEAM_ASSERT_PREFIX"):
            assert state["base_policy"] == policy
        else:
            state["base_policy"] = policy
        if method == "thread/resume":
            assert params["threadId"] == state["thread"] and state_path.exists()
        if os.environ.get("TEAM_EXPECT_MODEL"):
            assert params["model"] == os.environ["TEAM_EXPECT_MODEL"]
        assert params["config"] == ({"sandbox_workspace_write":{k.split(".")[1]:v for k,v in config.items()}} if config else {})
        result = {"thread":{"id":state["thread"]}, "sandbox":dict(expected_sandbox), "approvalPolicy":"never"}
        if method == "thread/resume":
            assert "excludeTurns" not in params or os.environ.get("TEAM_BAD_BACKEND") != "legacy-resume"
            result["thread"]["turns"] = [] if params.get("excludeTurns") else [{
                "id": "historical-turn", "status": "completed", "items": [{
                    "type": "agentMessage", "id": "historical-item", "phase": "final_answer",
                    "text": "x" * int(os.environ.get("TEAM_RESUME_HISTORY_BYTES", "32")),
                }],
            }]
        if os.environ.get("TEAM_BAD_PERMISSION"):
            result["sandbox"]["type"] = (
                "readOnly" if result["sandbox"]["type"] == "dangerFullAccess" else "dangerFullAccess"
            )
        state_path.write_text(json.dumps(state), encoding="utf-8", newline="\n")
        if os.environ.get("TEAM_SUBTEAM_FIXTURE"):
            sessions = home / "sessions"
            sessions.mkdir(exist_ok=True)
            caller_policy = ({"type":"danger-full-access"} if sandbox == "danger-full-access" else {
                "type":"workspace-write", "writable_roots":expected_sandbox["writableRoots"],
                "network_access":expected_sandbox["networkAccess"],
                "exclude_tmpdir_env_var":expected_sandbox["excludeTmpdirEnvVar"],
                "exclude_slash_tmp":expected_sandbox["excludeSlashTmp"]})
            (sessions / f"rollout-worker-{state['thread']}.jsonl").write_text(
                json.dumps({"type":"session_meta", "payload":{"id":state["thread"]}}) + "\n" +
                json.dumps({"type":"turn_context", "payload":{"model":params["model"], "effort":"high", "cwd":state["cwd"],
                    "approval_policy":"never", "sandbox_policy":caller_policy}}) + "\n", encoding="utf-8", newline="\n")
    elif method == "thread/goal/get":
        if delayed_goal_refusal is not None:
            send({"id":request["id"], "error":{"code":-32603,"message":"fixture speculative readiness read failed before mutation outcome"}})
            continue
        if os.environ.get("TEAM_GOAL_SILENT_ACTIVE") == "1" and state.get("goal") is None:
            state["goal"] = {"threadId":state["thread"], "objective":"native unnotified goal", "status":"active"}
            state_path.write_text(json.dumps(state), encoding="utf-8", newline="\n")
        assert params["threadId"] == state["thread"]
        if goal_mode == "terminal-race" and state["turns"] == 1:
            native_goal_start()
        result = {"goal": state.get("goal")}
        if goal_mode in ("stale-snapshot", "stale-settlement"):
            result = {"goal": {**state["goal"], "status": "complete"}}
            if goal_mode == "stale-snapshot":
                goal_update("active")
        if os.environ.get("TEAM_GOAL_REPLY"):
            result = json.loads(os.environ["TEAM_GOAL_REPLY"])
        if os.environ.get("TEAM_GOAL_READ_RACE"):
            goal_update("active")
    elif method in ("thread/goal/set", "thread/goal/clear"):
        assert params["threadId"] == state["thread"]
        assert params["origin"] == "automatic"
        assert "tokenBudget" not in params, "Team must omit budgets, not send null"
        if os.environ.get("TEAM_GOAL_DELAYED_REFUSAL"):
            if active is not None:
                finish()
            delayed_goal_refusal = (request["id"], time.monotonic() + .4)
            continue
        if os.environ.get("TEAM_GOAL_MUTATION_ERROR"):
            if os.environ.get("TEAM_GOAL_FINISH_BEFORE_ACK") and active is not None:
                finish()
            send({"id": request["id"], "error": {"code": -32600, "message": "fixture native goal refusal"}})
            continue
        if method == "thread/goal/clear":
            result = {"cleared": state.get("goal") is not None}
            state["goal"] = None
            if not os.environ.get("TEAM_GOAL_NOTIFY_AFTER_ACK"):
                notify("thread/goal/cleared", {})
        else:
            goal = state.get("goal")
            if goal is None:
                assert params.get("objective")
                goal = {"threadId":state["thread"], "objective":params["objective"].strip(),
                        "status":"active", "tokensUsed":0, "timeUsedSeconds":0,
                        "tokenBudget":None, "createdAt":1, "updatedAt":1}
            elif "objective" in params and params["objective"].strip() != goal["objective"]:
                goal = {**goal, "objective":params["objective"].strip(), "tokensUsed":0, "timeUsedSeconds":0}
            if "status" in params and not (goal["status"] == "budgetLimited" and params["status"] == "paused"):
                goal["status"] = params["status"]
            state["goal"] = goal
            result = {"goal":goal}
            if not os.environ.get("TEAM_GOAL_NOTIFY_AFTER_ACK") and not os.environ.get("TEAM_GOAL_SUCCESSOR_BEFORE_ACK") and not os.environ.get("TEAM_GOAL_SILENT_MUTATION"):
                notify("thread/goal/updated", {"goal":goal})
        state_path.write_text(json.dumps(state), encoding="utf-8", newline="\n")
        if os.environ.get("TEAM_GOAL_MUTATION_REPLY"):
            result = json.loads(os.environ["TEAM_GOAL_MUTATION_REPLY"])
    elif method == "thread/read":
        if os.environ.get("TEAM_GOAL_CAPTURE_PENDING") and not state.get("fixture_first_status_held"):
            state["fixture_first_status_held"] = True
            pause_at("first-status")
        assert params == {"threadId": state["thread"], "includeTurns": False}
        admitted = active is not None or ((goal_mode == "status-active" or os.environ.get("TEAM_GOAL_STATUS_SUCCESSOR")) and (state.get("goal") or {}).get("status") == "active")
        if goal_mode.startswith("active-to-idle") and not state.get("idle_notified"):
            if goal_mode == "active-to-idle-stale-ack":
                send({"method":"thread/status/changed","params":{"threadId":state["thread"],"status":{"type":"idle"}}})
                state["idle_notified"] = True
            admitted = True
        result = {"thread": {"id": state["thread"], "status": {"type": "active" if admitted else "idle"}}}
    elif method == "thread/inject_items":
        assert params["threadId"] == state["thread"]
        item, = params["items"]
        assert item["role"] == "developer" and item["type"] == "message"
        state["phase"] = item["content"][0]["text"]
        state.setdefault("phases", []).append(state["phase"])
        state_path.write_text(json.dumps(state), encoding="utf-8", newline="\n")
    elif method == "turn/start":
        assert params["approvalPolicy"] == "never" and params["sandboxPolicy"]["type"] == sandbox_type
        if os.environ.get("TEAM_EXPECT_EFFORT"):
            assert params["effort"] == os.environ["TEAM_EXPECT_EFFORT"]
        assert params["sandboxPolicy"] == expected_sandbox
        if sandbox == "workspace-write":
            roots = params["sandboxPolicy"]["writableRoots"]
            def physical_path(path):
                value = str(Path(path).resolve())
                # ntpath.realpath deliberately preserves a supplied verbatim
                # prefix, but removes it for ordinary paths to the same file.
                if value.startswith("\\\\?\\UNC\\"):
                    value = "\\\\" + value[8:]
                elif value.startswith("\\\\?\\"):
                    value = value[4:]
                return Path(value)
            physical_roots = [physical_path(root) for root in roots]
            def within_roots(path):
                path = physical_path(path)
                return any(path.is_relative_to(root) for root in physical_roots)
            assert within_roots(params["cwd"])
            assert within_roots(handoff.parent)
            assert str(home) not in roots
            assert (within_roots(scratch) or not params["sandboxPolicy"]["excludeTmpdirEnvVar"]
                    or (not params["sandboxPolicy"]["excludeSlashTmp"]
                        and Path("/tmp").resolve() in scratch.parents))
            for expected in json.loads(os.environ.get("TEAM_EXPECT_BUILD_ROOTS", "[]")):
                assert within_roots(expected), (expected, roots)
            for forbidden in json.loads(os.environ.get("TEAM_FORBIDDEN_BUILD_ROOTS", "[]")):
                assert forbidden not in roots
            for forbidden in json.loads(os.environ.get("TEAM_FORBIDDEN_TEMP_ROOTS", "[]")):
                assert forbidden not in roots
            for key in ("PIRA_CTX_STORE_DIR", "PIRA_DEC_STORE_DIR"):
                prefix = f"shell_environment_policy.set.{key}="
                target = json.loads(next(a[len(prefix):] for a in args if a.startswith(prefix)))
                assert within_roots(target), (key, target, roots)

        task = params["input"][0]["text"]
        if task == "subteam-service" or (task == "Continue the existing assignment." and os.environ.get("TEAM_SUBTEAM_FIXTURE")):
            import runpy
            sys.path.insert(0, str(Path(os.environ["TEAM_SUBTEAM_FIXTURE"]).parent))
            fixture = runpy.run_path(os.environ["TEAM_SUBTEAM_FIXTURE"])
            def complete_subteam(status="completed"):
                if os.name == "nt":
                    native_input.put("capacity" if status == "capacity" else None)
                else:
                    os.write(service_write, b"F" if status == "capacity" else b"1")
            subteam_service = fixture["start"](args, state, home, complete_subteam)
        repair = task.startswith("Repair only the output format")
        if repair and os.environ.get("TEAM_REPAIR_CRASH"): sys.exit(8)
        if task == "crash": sys.exit(7)
        if task == "malformed":
            print("not-json", flush=True)
            sys.exit(0)
        state["turns"] += 1
        active = str(state["turns"])
        state["history"].append(task)
        state.setdefault("turn_details", []).append({"phase": state.get("phase"), "handoff": str(handoff), "policy": policy})
        state_path.write_text(json.dumps(state), encoding="utf-8", newline="\n")
        due = time.monotonic() + float(os.environ.get("TEAM_DELAY", "0.001"))
        if task in ("interrupt", "timeout", "steerable", "subteam-service") or subteam_service is not None or (repair and os.environ.get("TEAM_REPAIR_WAIT")): due = None
        if os.environ.get("TEAM_IMPLEMENT_WAIT") and "IMPLEMENTATION STAGE." in state.get("phase", ""):
            due = None
        result = {"turn":{"id":active}}
        if goal_mode and not (goal_mode == "stage" and "IMPLEMENTATION STAGE." in state.get("phase", "")) and not repair:
            goal_turns = 1
            goal_update("active")
            due = time.monotonic() + .001
    elif method == "turn/settings/update":
        assert params["threadId"] == state["thread"] and params["turnId"] == active
        assert set(params) == {"threadId", "turnId", "serviceTier"}
        assert params["serviceTier"] in ("default", "fast")
        replies = json.loads(os.environ.get("TEAM_TIER_REPLIES", '[{"result":{"status":"applied"}}]'))
        send({"id": request["id"], **replies[min(tier_updates, len(replies) - 1)]})
        tier_updates += 1
        continue
    elif method == "turn/steer":
        assert params["expectedTurnId"] == active
        if os.environ.get("TEAM_STALL_STEER"):
            os.write(int(os.environ["TEAM_STEER_READY_FD"]), b"1")
            continue
        text = params["input"][0]["text"]
        if "\n\nReplacement completion gate: " in text:
            task, gate = text.rsplit("\n\nReplacement completion gate: ", 1)
            assert gate.strip()
            state["history"].append(task)
            due = time.monotonic() + .02
        else:
            state.setdefault("messages", []).append(text)
            state_path.write_text(json.dumps(state), encoding="utf-8", newline="\n")
        result = {"turnId":active}
    elif method == "turn/interrupt":
        assert params["turnId"] == active
        if os.environ.get("TEAM_IGNORE_INTERRUPT"): continue
        send({"id":request["id"], "result":{}})
        finish("interrupted")
        continue
    elif method != "initialize":
        raise AssertionError(method)
    failure = os.environ.get("TEAM_PARTIAL_FAILURE", "")
    if method == "turn/start" and os.environ.get("TEAM_BURST_AT") == "before-ack":
        notification_burst()
    if method == "turn/start" and failure.startswith("before-"):
        partial_evidence(acknowledged=False)
        if failure == "before-refusal":
            refuse_request()
        if failure == "before-crash":
            sys.exit(9)
        if failure == "before-rpc-error":
            due = None  # A rejected startup cannot later complete successfully.
            send({"id": request["id"], "error": {"message": "fixture turn/start error"}})
            continue
    if method in ("thread/goal/set", "thread/goal/clear"):
        if os.environ.get("TEAM_GOAL_CHANGE_BEFORE_ACK"):
            goal_update("complete")
            state_path.write_text(json.dumps(state), encoding="utf-8", newline="\n")
        if os.environ.get("TEAM_GOAL_FINISH_BEFORE_ACK") and active is not None:
            finish()
        if os.environ.get("TEAM_GOAL_DROP_ACK"):
            if os.environ.get("TEAM_GOAL_LATE_ACK_AT_STATUS"):
                late_goal_ack = {"id":request["id"], "result":result}
            continue
    goal_stop_successor = method in ("thread/goal/set", "thread/goal/clear") and os.environ.get("TEAM_GOAL_STOP_SUCCESSOR_AFTER_ACK") and (method == "thread/goal/clear" or params.get("status") == "paused")
    if goal_stop_successor and active is not None:
        finish()
    if method == "thread/goal/set" and "objective" in params and os.environ.get("TEAM_GOAL_SUCCESSOR_BEFORE_ACK"):
        if active is not None:
            finish()
        time.sleep(float(os.environ.get("TEAM_GOAL_ADMISSION_DELAY", "0")))
        native_goal_start()
    pause_at(method)
    if method == "thread/resume" and state.get("goal") and state["goal"]["status"] == "active":
        # Deliberately deliver native admission before the RPC reply.
        native_goal_start()
    send({"id":request["id"], "result":result})
    if goal_stop_successor:
        native_goal_start()
    if method in ("thread/goal/set", "thread/goal/clear") and os.environ.get("TEAM_GOAL_NOTIFY_AFTER_ACK"):
        if method == "thread/goal/clear":
            notify("thread/goal/cleared", {})
        else:
            notify("thread/goal/updated", {"goal":result["goal"]})
    if method == "thread/read" and os.environ.get("TEAM_GOAL_STATUS_SUCCESSOR") and active is None and (state.get("goal") or {}).get("status") == "active":
        if late_goal_ack is not None:
            send(late_goal_ack)
            late_goal_ack = None
        if os.environ.get("TEAM_GOAL_STATUS_TECHNICAL_FAILURE"):
            sys.exit(9)
        native_goal_start()
    if method == "thread/read" and goal_mode.startswith("active-to-idle") and not state.get("idle_notified"):
        state["idle_notified"] = True
        if goal_mode == "active-to-idle-goal":
            goal_update("active")
        send({"method":"thread/status/changed","params":{"threadId":state["thread"],"status":{"type":"idle"}}})
        if goal_mode == "active-to-idle-successor":
            send({"method":"thread/status/changed","params":{"threadId":state["thread"],"status":{"type":"active","activeFlags":[]}}})
            native_goal_start()
    if method == "thread/read" and goal_mode == "stale-settlement" and not state.get("fresh_notified"):
        state["fresh_notified"] = True
        goal_update("active")
    if method == "thread/read" and goal_mode in ("status-active", "status-race") and active is None and (state.get("goal") or {}).get("status") == "active":
        native_goal_start()
    if method == "thread/read" and goal_mode == "terminal-race" and active is not None:
        notify("turn/started", {"turn": {"id": active, "status": "inProgress"}})
        due = time.monotonic() + .001
    if method == "turn/start" and os.environ.get("TEAM_BURST_AT") == "after-ack":
        notification_burst()
    if method == "turn/start" and failure == "after-refusal":
        partial_evidence(acknowledged=True)
        refuse_request()
    if method == "turn/start" and os.environ.get("TEAM_DETACHED_PIPE"):
        import subprocess
        holder = r"""import json, socket, sys, time
with socket.create_connection(tuple(json.loads(sys.argv[1])), timeout=3) as control:
    deadline = time.monotonic() + 30
    control.sendall(b'R')
    try:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            control.settimeout(remaining)
            command = control.recv(1)
            if not command:
                break
            assert command == b'P', command
            control.sendall(b'P')
    except (ConnectionError, TimeoutError):
        pass  # Bounded self-exit if the harness disappears or never releases us.
"""
        subprocess.Popen([sys.executable, "-c", holder, os.environ["TEAM_DETACHED_ENDPOINT"]],
                         stdin=subprocess.DEVNULL, start_new_session=True)
        os.write(int(os.environ["TEAM_BOUNDARY_READY_FD"]), b"1")
    if method == "turn/start" and task == "partial-crash":
        notify("thread/tokenUsage/updated", {"tokenUsage": {"total": {"inputTokens": 11, "cachedInputTokens": 3, "outputTokens": 2}}})
        notify("item/completed", {"item": {"type": "agentMessage", "phase": "final_answer", "text": "partial diagnostic"}})
        sys.exit(9)
    if method == "thread/start" and os.environ.get("TEAM_BLOCK_INPUT"):
        os.write(int(os.environ["TEAM_READY_FD"]), b"1")
        time.sleep(30)
    if method == "turn/start" and os.environ.get("TEAM_READY_FD"):
        os.write(int(os.environ["TEAM_READY_FD"]), b"1")
    if method == "turn/start" and os.environ.get("TEAM_BLOCK_ACTIVE_INPUT"):
        # The launcher can now expose controls, but this peer will never drain them.
        time.sleep(30)
