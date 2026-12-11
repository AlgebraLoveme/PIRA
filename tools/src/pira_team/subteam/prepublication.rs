//! A retained owner can die after reserving its tree member, before publishing latest.
use super::*;
use sha2::{Digest, Sha256};
use std::fs;

fn exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

// An empty allocation removed after a failed publication must not reappear
// after its reversible tree reservation is retired.
pub(super) fn confirm_unallocated(run: &Path, revision: &Value) -> Result<(), String> {
    let next = revision.as_u64().ok_or("invalid reserved revision")?;
    let revisions = run.join("revisions");
    if exists(&revisions.join(format!("{next:06}")))? {
        return Err("unpublished revision allocation still exists; refusing rollback".into());
    }
    crate::storage::sync_directory(&revisions).map_err(|e| format!("sync revision rollback: {e}"))
}

fn journal(
    run: &Path,
    root: &Path,
    epoch: &Value,
    member: &Value,
    latest: &Value,
    previous: &Value,
) -> Result<Value, String> {
    let snapshot = settlement::committed_snapshot(run, latest)?;
    // Bind all immutable inputs; only the interrupted member's blocked bit may change.
    let bytes = serde_json::to_vec(&(
        id(root),
        id(run),
        epoch,
        member,
        latest,
        &snapshot,
        previous,
    ))
    .unwrap();
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(json!({"previous":previous,"digest":digest,"epoch":epoch,
        "launcher_pid":member["launcher_pid"],"launcher_birth":member["launcher_birth"]}))
}

pub(super) fn prepare(
    run: &Path,
    root: &Path,
    tree: &Value,
    latest: &Value,
    previous: &Value,
) -> Result<Value, String> {
    let member = &tree["members"][id(run)];
    let next = member["revision"].as_u64().ok_or("invalid next revision")?;
    if exists(&run.join(format!("revisions/{next:06}")))? {
        return Err(format!("File exists at revisions/{next:06}; no admission"));
    }
    journal(run, root, &tree["epoch"], member, latest, previous)
}

// Gate capture released tree.lock; the caller now holds this run's exclusive owner lock.
pub(super) fn rollback(
    run: &Path,
    latest: &Value,
    revision: &Value,
    captured: &Value,
) -> Result<Value, String> {
    let root = tree_root(run, latest)?;
    let _lock = lock(&root)?;
    let mut tree = read_tree(&root)?;
    let member = &tree["members"][id(run)];
    let prior = &captured["previous"];
    let number = latest["revision"]
        .as_u64()
        .ok_or("missing predecessor revision")?;
    let next = revision.as_u64().ok_or("missing prepublication revision")?;
    let blocked = member["blocked"]
        .as_bool()
        .ok_or("invalid prepublication gate")?;
    if number.checked_add(1) != Some(next)
        || member["revision"] != *revision
        || member.get("prepublication") != Some(captured)
        || member["active"] != true
        || member["credential_claimed"] != false
        || (tree["blocked"] != true && !blocked)
        || prior["active"] != false
        || prior["revision"] != number
    {
        return Err("prepublication transaction does not match stopped revision".into());
    }
    let mut expected = member.clone();
    expected.as_object_mut().unwrap().remove("prepublication");
    expected["blocked"] = json!(false);
    if journal(run, &root, &tree["epoch"], &expected, latest, prior)? != *captured {
        return Err("prepublication transaction evidence changed".into());
    }
    let (pid, birth) = recorded_identity(member, "launcher")?;
    if bound_backend_alive(pid, birth, crate::native::identity)? {
        return Err("prepublication launcher is still alive".into());
    }
    let revisions = run.join("revisions");
    let dir = revisions.join(format!("{next:06}"));
    for name in ["runtime.json", "control.json", "goal-metadata.json"] {
        let path = run.join(name);
        if exists(&path)? {
            let binding = read_json(&path)?;
            if !binding["revision"].as_u64().is_some_and(|r| r <= number)
                || ["logs", "attempt_logs"].iter().any(|k| {
                    binding[*k]
                        .as_str()
                        .is_some_and(|p| Path::new(p).starts_with(&dir))
                })
            {
                return Err("runtime evidence contradicts prepublication rollback".into());
            }
        }
    }
    if exists(&dir)? {
        crate::lifecycle::private_path(&dir, true)?;
        let mut files = Vec::new();
        let initial = json!({"state":"not_started","launcher_pid":pid,"launcher_birth":birth});
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if !matches!(
                entry.file_name().to_str(),
                Some("schema-process.json" | "backend-process.json")
            ) || read_json(&entry.path())? != initial
            {
                return Err("unrecognized or possibly started prepublication allocation".into());
            }
            files.push(entry.path());
        }
        // Validate every entry before removing any. An interrupted cleanup can retry.
        for file in files {
            fs::remove_file(file).map_err(|e| e.to_string())?;
        }
        fs::remove_dir(&dir).map_err(|e| e.to_string())?;
    }
    crate::storage::sync_directory(&revisions).map_err(|e| e.to_string())?;
    tree["members"][id(run)] = prior.clone();
    if blocked {
        tree["members"][id(run)]["blocked"] = json!(true);
    }
    save_json(&root.join("tree.json"), &tree)?;
    crate::storage::sync_directory(&root).map_err(|e| e.to_string())?;
    Ok(
        json!({"run_id":id(run),"status":latest["status"],"stopped":true,"unpublished_revision":next}),
    )
}
