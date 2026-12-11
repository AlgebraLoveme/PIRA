//! Durable evidence for non-turn processes and pre-bind startup recovery.
use super::*;

/// Prepare initial evidence before publishing an operation or attempt.
/// Existing live/ambiguous evidence is never reset by preparation.
pub(crate) fn prepare_processes(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let launcher = crate::native::current()?;
    let initial = json!({"state":"not_started", "launcher_pid":launcher.pid,
        "launcher_birth":launcher.birth});
    let mut created = Vec::new();
    let result = (|| {
        for name in ["schema-process.json", "backend-process.json"] {
            let path = dir.join(name);
            if path.try_exists().map_err(|e| e.to_string())? {
                lifecycle::private_path(&path, false)?;
                if lifecycle::read_json(&path)? != initial {
                    return Err("process preparation cannot replace existing scope evidence".into());
                }
                continue;
            }
            let mut file = create(&path)?;
            created.push(path);
            writeln!(file, "{initial}")
                .and_then(|()| file.sync_all())
                .map_err(|e| e.to_string())?;
        }
        crate::storage::sync_directory(dir)
            .map_err(|e| format!("sync initial process evidence: {e}"))?;
        Ok(())
    })();
    if let Err(error) = result {
        for path in created {
            fs::remove_file(path)
                .map_err(|cleanup| format!("{error}; initial evidence cleanup: {cleanup}"))?;
        }
        return Err(error);
    }
    Ok(created)
}

/// Publish ambiguity before spawn and native identity before any RPC delivery.
/// An interrupted spawn-to-bind window deliberately requires manual inspection.
pub(crate) fn spawn_recorded(
    command: &mut std::process::Command,
    record: &Path,
) -> Result<(Child, crate::native::process::Scope), String> {
    let launcher = crate::native::current()?;
    let mut identity = json!({"state":"spawning", "launcher_pid":launcher.pid,
        "launcher_birth":launcher.birth});
    lifecycle::save_json(record, &identity)?;
    let (mut child, scope) = match crate::native::process::spawn(command) {
        Ok(process) => process,
        Err(error) => {
            identity["state"] = json!("not_spawned");
            lifecycle::save_json(record, &identity)?;
            return Err(error);
        }
    };
    let bind = (|| {
        let backend =
            crate::native::identity(scope.pid).map_err(|_| "cannot record process identity")?;
        #[cfg(windows)]
        let session = Some(
            crate::native::windows::session_id(scope.pid)
                .map_err(|_| "cannot record process job session")?,
        );
        #[cfg(not(windows))]
        let session: Option<u32> = None;
        identity["state"] = json!("bound");
        identity["backend_pid"] = json!(scope.pid);
        identity["backend_birth"] = json!(backend.birth);
        identity["backend_job"] = json!(scope.job_name());
        identity["backend_job_session"] = json!(session);
        lifecycle::save_json(record, &identity)
    })();
    if let Err(error) = bind {
        scope.terminate();
        let _ = child.kill();
        let _ = scope.wait(&mut child);
        return Err(error);
    }
    Ok((child, scope))
}

fn require_process_stopped(record: &Path, required: bool) -> Result<(), String> {
    if !record.try_exists().map_err(|e| e.to_string())? {
        return if required {
            Err("missing process scope evidence; exit unconfirmed".into())
        } else {
            Ok(())
        };
    }
    lifecycle::private_path(record, false)?;
    let identity = lifecycle::read_json(record)?;
    match identity["state"].as_str() {
        Some("not_started" | "not_spawned") => return Ok(()),
        Some("bound") => {}
        _ => {
            return Err(
                "process spawn identity unconfirmed; refusing recovery or another mutation".into(),
            );
        }
    }
    let (pid, birth) = crate::subteam::recorded_identity(&identity, "backend")?;
    if crate::subteam::bound_backend_alive(pid, birth, crate::native::identity)?
        || !crate::subteam::scope_empty(&identity, pid)?
    {
        return Err("recorded process scope is still alive or not empty; refusing recovery or another mutation".into());
    }
    Ok(())
}

/// Called only with the retained run owner; never signals persisted process IDs.
pub(crate) fn settle_metadata(run: &Path, revision: &Value) -> Result<(), String> {
    let path = run.join("goal-metadata.json");
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    lifecycle::private_path(&path, false)?;
    let record = lifecycle::read_json(&path)?;
    if record["revision"] != *revision {
        return Err("metadata scope revision mismatch; refusing recovery".into());
    }
    let (pid, birth) = crate::subteam::recorded_identity(&record, "launcher")?;
    let current = crate::native::current()?;
    if (pid != current.pid || birth != current.birth)
        && crate::subteam::bound_backend_alive(pid, birth, crate::native::identity)?
    {
        return Err("metadata launcher is still alive; refusing recovery".into());
    }
    let dir = PathBuf::from(
        record["logs"]
            .as_str()
            .ok_or("missing metadata scope logs")?,
    );
    if dir.parent() != Some(run) {
        return Err("metadata scope logs outside retained run".into());
    }
    let backend = dir.join("backend-process.json");
    // A published backend proves synchronous schema preflight already returned.
    // Without it, missing schema identity cannot prove no surviving schema scope.
    let backend_exists = backend.try_exists().map_err(|e| e.to_string())?;
    let prepared = record["processes_prepared"] == true;
    require_process_stopped(
        &dir.join("schema-process.json"),
        prepared || !backend_exists,
    )?;
    require_process_stopped(&backend, prepared)?;
    fs::remove_file(path).map_err(|e| format!("retire stopped metadata scope: {e}"))
}

pub(crate) fn require_startup_stopped(
    run: &Path,
    manifest: &Value,
    member: &Value,
) -> Result<(), String> {
    let startup = &manifest["startup"];
    if startup["revision"] != manifest["revision"]
        || startup["state"] != "preparing"
        || codex::goal::current_pending(manifest)?.is_some()
    {
        return Err("missing recoverable pre-bind startup state; delivery not disproven".into());
    }
    let (pid, birth) = crate::subteam::recorded_identity(startup, "launcher")?;
    if member["launcher_pid"] != pid
        || member["launcher_birth"] != birth
        || crate::subteam::bound_backend_alive(pid, birth, crate::native::identity)?
    {
        return Err("startup launcher identity differs or is still alive".into());
    }
    let prepared = startup["processes_prepared"] == true;
    if !prepared && manifest.get("goal_control_pending").is_some() {
        return Err("older goal delivery cannot establish current startup scope".into());
    }
    let revision = manifest["revision"]
        .as_u64()
        .ok_or("missing startup revision")?;
    let expected = if revision == 1 {
        run.to_owned()
    } else {
        run.join(format!("revisions/{revision:06}"))
    };
    if prepared {
        let dir = PathBuf::from(
            startup["logs"]
                .as_str()
                .ok_or("missing initial startup logs")?,
        );
        if dir != expected {
            return Err("startup logs differ from current revision".into());
        }
        require_prebind_stopped(&dir, true, (pid, birth))?;
    }
    for attempt in manifest["attempts"]
        .as_array()
        .ok_or("missing startup attempts")?
    {
        let dir = PathBuf::from(
            attempt["logs"]
                .as_str()
                .ok_or("missing startup attempt logs")?,
        );
        if !dir.starts_with(if prepared { expected.as_path() } else { run }) {
            return Err("startup logs differ from current revision".into());
        }
        require_prebind_stopped(
            &dir,
            prepared || attempt["processes_prepared"] == true,
            (pid, birth),
        )?;
    }
    Ok(())
}

fn require_prebind_stopped(dir: &Path, prepared: bool, launcher: (u32, u64)) -> Result<(), String> {
    if prepared {
        for name in ["schema-process.json", "backend-process.json"] {
            let path = dir.join(name);
            lifecycle::private_path(&path, false)?;
            if crate::subteam::recorded_identity(&lifecycle::read_json(&path)?, "launcher")?
                != launcher
            {
                return Err("prepared scope evidence belongs to a different launcher".into());
            }
        }
    }
    let backend = dir.join("backend-process.json");
    let backend_exists = backend.try_exists().map_err(|e| e.to_string())?;
    require_process_stopped(
        &dir.join("schema-process.json"),
        prepared || !backend_exists,
    )?;
    if backend_exists && lifecycle::read_json(&backend)?["rpc_ready"] == true {
        return Err("startup transport may have delivered RPCs but runtime binding is missing; refusing no-delivery recovery".into());
    }
    require_process_stopped(&backend, prepared)
}
