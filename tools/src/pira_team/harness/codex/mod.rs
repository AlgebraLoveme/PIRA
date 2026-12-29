//! Native Codex launch, isolated home, schema preflight and caller adaptation.
mod caller;
mod caller_log;
pub(crate) mod goal;
mod schema;

pub(super) use caller::{caller_context, caller_identity};
pub(super) use schema::preflight;
#[cfg(test)]
pub(crate) use schema::tests::installed_native_schema_supports_team_requests;
pub(crate) use schema::validate_request;
pub(crate) use schema::{goal_capability, goal_mutation_capability, resume_params};

use super::worker_path;
use crate::authentication::selection;
use crate::{Options, authentication, lifecycle, notice, private_dir};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(crate) struct IsolatedHome(PathBuf);

impl IsolatedHome {
    pub(super) fn new(
        run: &Path,
        authentication: &authentication::Authentication,
    ) -> Result<Self, String> {
        let path = run.join("codex-home");
        match private_dir(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                lifecycle::private_path(&path, true)?
            }
            Err(e) => return Err(format!("create isolated Codex home: {e}")),
        }
        // Remove only a stale launcher-owned link, never its credential target.
        let auth = path.join("auth.json");
        if fs::symlink_metadata(&auth).is_ok() {
            fs::remove_file(auth).map_err(|e| format!("remove stale auth link: {e}"))?;
        }
        let config = path.join("config.toml");
        if fs::symlink_metadata(&config).is_ok() {
            fs::remove_file(&config).map_err(|_| "remove stale selected provider config")?;
        }
        let home = Self(path);
        if !authentication.provider_config().is_empty() {
            use std::io::Write;
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options
                .open(config)
                .and_then(|mut file| file.write_all(authentication.provider_config().as_bytes()))
                .map_err(|_| "write isolated selected provider configuration (values withheld)")?;
        }
        if authentication.uses_api_key() {
            return Ok(home);
        }
        let source = match authentication.file_source() {
            Some(source) => Some(source.to_owned()),
            None if matches!(authentication, authentication::Authentication::Caller) => {
                authentication::caller_file()?
            }
            None => None,
        };
        if let Some(source) = source {
            // Link authentication only; provider config above is an allowlisted projection.
            selection::link(&source, &home.0.join("auth.json"))?;
        }
        Ok(home)
    }
    fn detach(&self, warn: impl FnOnce(std::fmt::Arguments<'_>)) {
        // Retain only the worker's session; detach authentication after every revision.
        let mut failure = None;
        for name in ["auth.json", "config.toml"] {
            if let Err(error) = fs::remove_file(self.0.join(name))
                && error.kind() != std::io::ErrorKind::NotFound
            {
                failure = Some(error);
            }
        }
        if let Some(error) = failure {
            warn(format_args!(
                "pira_team: detach worker authentication/config: {error}"
            ));
        }
    }
}

impl Drop for IsolatedHome {
    fn drop(&mut self) {
        self.detach(notice);
    }
}

/// Detach only launcher-managed aliases/projections, never their credential targets.
/// Retain the isolated thread/goal home; metadata needs no account credentials.
pub(crate) fn prepare_metadata_home(run: &Path) -> Result<(), String> {
    let home = run.join("codex-home");
    lifecycle::private_path(&home, true)?;
    for name in ["auth.json", "config.toml"] {
        match fs::remove_file(home.join(name)) {
            Ok(()) => {},
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(_) => return Err("cannot detach transient authentication/config from retained metadata home; no metadata RPC started".into()),
        }
    }
    Ok(())
}

/// Resolve Node only on the authorized root/coordinator, never on a child goal call.
pub(crate) fn resolve_metadata_node(program: &Path) -> Result<Option<PathBuf>, String> {
    if !program.is_absolute() {
        return Err("metadata requires a pinned absolute Codex executable".into());
    }
    if !metadata_needs_node(program)? {
        return Ok(None);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| dir.join("node").canonicalize().ok())
        .find(|candidate| is_node_executable(candidate))
        .map(Some)
        .ok_or_else(|| "the Codex npm metadata launcher needs an executable node on the authorized root/coordinator's absolute PATH".into())
}

fn metadata_needs_node(program: &Path) -> Result<bool, String> {
    #[cfg(unix)]
    {
        use std::io::{ErrorKind, Read};
        let inspect = |error| format!("inspect pinned Codex metadata executable: {error}");
        if !fs::metadata(program).map_err(inspect)?.is_file() {
            return Err("pinned Codex metadata executable must be a regular file".into());
        }
        let mut header = Vec::new();
        match fs::File::open(program).and_then(|file| file.take(128).read_to_end(&mut header)) {
            Ok(_) => {}
            // An execute-only native binary can still use the direct launch path.
            Err(error) if error.kind() == ErrorKind::PermissionDenied => return Ok(false),
            Err(error) => return Err(inspect(error)),
        }
        let end = header.iter().position(|byte| *byte == b'\n');
        if end.is_none() && header.len() == 128 {
            return Ok(false);
        }
        let Some(line) = header[..end.unwrap_or(header.len())].strip_prefix(b"#!") else {
            return Ok(false);
        };
        let mut fields = line
            .split(u8::is_ascii_whitespace)
            .filter(|item| !item.is_empty());
        Ok(fields.next() == Some(b"/usr/bin/env")
            && fields.next() == Some(b"node")
            && fields.next().is_none())
    }
    #[cfg(not(unix))]
    {
        let _ = program;
        Ok(false)
    }
}

fn is_node_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // Check the launcher's effective identity, not just the mode bits.
        unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0 }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(crate) fn metadata_launch(
    options: &Options,
    run: &Path,
    dir: &Path,
    handoff: &Path,
    node: Option<&Path>,
) -> Result<crate::harness::Launch, String> {
    let (schema_command, command) = metadata_commands(options, run, dir, handoff, node)?;
    let request_schema = schema::metadata_preflight(options, dir, schema_command)?;
    Ok(crate::harness::Launch {
        command,
        request_schema: Some(request_schema),
    })
}

fn metadata_commands(
    options: &Options,
    run: &Path,
    dir: &Path,
    handoff: &Path,
    node: Option<&Path>,
) -> Result<(Command, Command), String> {
    let program = Path::new(options.authentication.program());
    if !program.is_absolute() || !run.is_absolute() || !dir.is_absolute() {
        return Err(
            "metadata requires a pinned absolute Codex executable and absolute run paths".into(),
        );
    }
    let (executable, script) = match (metadata_needs_node(program)?, node) {
        (true, Some(node)) if node.is_absolute()
            && node.canonicalize().is_ok_and(|resolved| resolved == node)
            && is_node_executable(node) => (node, Some(program)),
        (true, Some(_)) => return Err("metadata Node pin must be an absolute canonical executable".into()),
        (true, None) => return Err("missing pinned Node for the Codex npm metadata launcher; republish the coordinator endpoint with current Team".into()),
        (false, Some(_)) => return Err("unexpected Node pin for a direct Codex metadata executable".into()),
        (false, None) => (program, None),
    };
    let new_command = || {
        let mut command = Command::new(executable);
        command.args(script);
        command
    };
    lifecycle::private_path(dir, true)?;
    let scratch = dir.join("metadata-environment");
    private_dir(&scratch).map_err(|e| format!("create private metadata environment: {e}"))?;
    for name in [
        "home",
        "config",
        "cache",
        "data",
        "state",
        "runtime",
        "tmp",
        "schema-codex-home",
    ] {
        private_dir(&scratch.join(name))
            .map_err(|e| format!("create private metadata {name}: {e}"))?;
    }

    // Public schema generation does not need access to the retained thread at all.
    let mut schema = new_command();
    metadata_environment(&mut schema, &scratch)?;
    schema.env("CODEX_HOME", scratch.join("schema-codex-home"));

    let mut stdio = new_command();
    configure_app_server(&mut stdio, options, run, dir, handoff);
    metadata_environment(&mut stdio, &scratch)?;
    stdio
        .env("CODEX_HOME", run.join("codex-home"))
        .env("PIRA_TEAM_GOAL_METADATA", "1")
        .arg("-c")
        .arg("cli_auth_credentials_store=\"ephemeral\"");
    Ok((schema, stdio))
}

fn metadata_environment(command: &mut Command, scratch: &Path) -> Result<(), String> {
    command.env_clear();
    for (key, name) in [
        ("HOME", "home"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_RUNTIME_DIR", "runtime"),
        ("TMPDIR", "tmp"),
        ("TMP", "tmp"),
        ("TEMP", "tmp"),
    ] {
        command.env(key, scratch.join(name));
    }
    // No user executable or interpreter search paths (including for shebangs).
    #[cfg(unix)]
    command.env("PATH", "/usr/bin:/bin");
    #[cfg(windows)]
    command
        .env("USERPROFILE", scratch.join("home"))
        .env("APPDATA", scratch.join("config"))
        .env("LOCALAPPDATA", scratch.join("data"))
        .env("SystemRoot", metadata_system_root()?);
    Ok(())
}

#[cfg(windows)]
fn metadata_system_root() -> Result<PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemWindowsDirectoryW(path: *mut u16, size: u32) -> u32;
    }
    // Give the Windows loader its OS directory, not an ambient path override.
    let mut buffer = vec![0; 32768];
    let size = unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if size == 0 || size as usize >= buffer.len() {
        return Err("cannot resolve Windows system root for Codex metadata".into());
    }
    Ok(std::ffi::OsString::from_wide(&buffer[..size as usize]).into())
}

// Codex CLI/app-server keys encode an already verified shared permission policy.
pub(crate) fn execution_config(execution: &crate::profile::Execution) -> Value {
    if execution.mode == "workspace-write" {
        json!({"sandbox_workspace_write":{
                "writable_roots":execution.sandbox["writableRoots"],
                "network_access":execution.sandbox["networkAccess"],
                "exclude_tmpdir_env_var":execution.sandbox["excludeTmpdirEnvVar"],
                "exclude_slash_tmp":execution.sandbox["excludeSlashTmp"]}})
    } else {
        json!({})
    }
}

fn configure_app_server(
    cmd: &mut Command,
    options: &Options,
    run: &Path,
    dir: &Path,
    handoff: &Path,
) {
    cmd.args(["app-server", "--strict-config", "--stdio"]);
    for setting in schema::contract()["config"].as_array().unwrap() {
        cmd.arg("-c").arg(setting.as_str().unwrap());
    }
    for (key, value) in execution_config(&options.execution).as_object().unwrap() {
        for (name, value) in value.as_object().unwrap() {
            cmd.arg("-c").arg(format!("{key}.{name}={value}"));
        }
    }
    for setting in [
        format!("sandbox_mode={}", json!(options.execution.mode)),
        "approval_policy=\"never\"".to_owned(),
        "features.fast_mode=true".to_owned(),
        format!("model={}", json!(options.model)),
        format!("model_reasoning_effort={}", json!(options.effort)),
        format!("model_instructions_file={}", json!(dir.join("policy.md"))),
        format!(
            "projects={{{}={{trust_level=\"untrusted\"}}}}",
            // CLI keys split on every dot; only the value supports TOML quoted keys.
            // JSON strings are TOML basic strings except for literal DEL.
            json!(options.cwd.to_string_lossy())
                .to_string()
                .replace('\u{7f}', "\\u007f")
        ),
    ] {
        cmd.arg("-c").arg(setting);
    }
    for (key, value) in crate::worker_context_environment(options, run, dir, handoff) {
        cmd.arg("-c").arg(format!(
            "shell_environment_policy.set.{key}={}",
            json!(value)
        ));
    }
    // Keep unknown task configuration without serializing its values into argv/logs.
    // Backend authentication remains available to Codex, not to worker shells.
    cmd.arg("-c")
        .arg("shell_environment_policy.ignore_default_excludes=true");
    let mut exclusions = vec![
        "CODEX_HOME",
        "CODEX_THREAD_ID",
        "CODEX_SESSION_ID",
        "CLAUDE_CODE_SESSION_ID",
        "PIRA_CTX_THREAD_ID",
        "PIRA_TEAM_DIR",
        "PIRA_TEAM_HANDOFF",
        "PIRA_TEAM_CHILD",
        "PIRA_TEAM_CONTEXT",
        "PIRA_TEAM_ATTEMPT",
        "PIRA_CTX_STORE_DIR",
        "PIRA_DEC_STORE_DIR",
        "PIRA_DEC_WORKSPACE_DIR",
        "CODEX_API_KEY",
        "OPENAI_API_KEY",
        "OPENAI_ADMIN_KEY",
        "ANTHROPIC_*",
        "CLAUDE_*",
        "*_API_KEY",
        "*_TOKEN",
        "*_SECRET",
        "*_SECRET_KEY",
        "*_PASSWORD",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "SSH_AUTH_SOCK",
        "SSH_AGENT_PID",
    ];
    exclusions.extend(
        options
            .authentication
            .provider_environment()
            .iter()
            .map(String::as_str),
    );
    cmd.arg("-c").arg(format!(
        "shell_environment_policy.exclude={}",
        json!(exclusions)
    ));
    cmd.current_dir(dir).stdin(Stdio::piped());
}

pub(crate) fn command(options: &Options, run: &Path, dir: &Path, handoff: &Path) -> Command {
    let mut cmd = Command::new(options.authentication.program());
    configure_app_server(&mut cmd, options, run, dir, handoff);
    // Live tier publication requires this native gate, even for tier-only updates.
    // Enable only for Team workers, not metadata servers or caller/global settings.
    cmd.args(["--enable", "step_model_switching"]);
    options.authentication.apply(&mut cmd);
    for key in [
        "CODEX_THREAD_ID",
        "CODEX_SESSION_ID",
        "PIRA_CTX_THREAD_ID",
        "CLAUDE_CODE_SESSION_ID",
    ] {
        cmd.env_remove(key);
    }
    for (key, path) in crate::worker_temp_environment(options) {
        cmd.env(key, &path);
        cmd.arg("-c").arg(format!(
            "shell_environment_policy.set.{key}={}",
            json!(path)
        ));
    }
    cmd.env("PIRA_TEAM_CHILD", "1");
    cmd.env("CODEX_HOME", run.join("codex-home"));
    cmd
}

pub(super) fn set_worker_launcher(command: &mut Command) -> Result<(), String> {
    let launcher = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|_| "cannot resolve current Team launcher for worker shells")?;
    let path = worker_path(&launcher, std::env::var_os("PATH").as_deref())?;
    // Match executable-bound child authentication without changing the backend
    // process PATH or its independently retained executable/provider selection.
    command.arg("-c").arg(format!(
        "shell_environment_policy.set.PATH={}",
        json!(path).to_string().replace('\u{7f}', "\\u007f")
    ));
    Ok(())
}

pub(crate) fn relevant_event(value: &Value) -> bool {
    value.get("id").is_some()
        || match value["method"].as_str() {
            Some(
                "turn/completed"
                | "turn/started"
                | "thread/goal/updated"
                | "thread/goal/cleared"
                | "thread/status/changed"
                | "thread/tokenUsage/updated",
            ) => true,
            Some("item/completed") => {
                let item = &value["params"]["item"];
                item["type"] == "agentMessage"
                    && (item["phase"].is_null() || item["phase"] == "final_answer")
            }
            _ => false,
        }
}

#[cfg(test)]
#[path = "tests/launch.rs"]
mod launch_tests;

#[cfg(test)]
#[path = "tests/metadata_environment.rs"]
mod metadata_environment_tests;
