//! Revision records are published snapshot first, latest second.
use super::*;

pub(crate) fn terminal(status: &Value) -> bool {
    matches!(
        status.as_str(),
        Some(
            "completed" | "needs_decision" | "incomplete" | "interrupted" | "timed_out" | "failed"
        )
    )
}

pub(crate) fn committed_snapshot(run: &Path, latest: &Value) -> Result<Value, String> {
    let number = latest["revision"]
        .as_u64()
        .ok_or("missing retained revision")?;
    let revisions = run.join("revisions");
    private_path(&revisions, true)?;
    let dir = revisions.join(format!("{number:06}"));
    private_path(&dir, true)?;
    let snapshot = read_json(&dir.join("manifest.json"))
        .map_err(|e| format!("revision snapshot unavailable; refusing resume: {e}"))?;
    // Metadata-only legacy commands may backfill latest, never its immutable snapshot.
    let creator = "creator_main_session_id";
    let same_creator = latest.get(creator) == snapshot.get(creator)
        || (snapshot.get(creator).is_none()
            && latest[creator].as_str().is_some_and(|id| {
                crate::storage::original_creator_session(run, latest)
                    .is_ok_and(|original| original == id)
            }));
    let last = latest["revisions"].as_array().and_then(|r| r.last());
    if latest["run_id"].as_str() != run.file_name().and_then(|n| n.to_str())
        || !same_creator
        || !terminal(&latest["status"])
        || !last.is_some_and(|r| r["revision"] == number && r["status"] == latest["status"])
        || [
            "revision",
            "status",
            "run_id",
            "thread_id",
            "parent_run_id",
            "revisions",
        ]
        .iter()
        .any(|k| latest[*k] != snapshot[*k])
    {
        return Err("revision snapshot and terminal history do not match; refusing resume".into());
    }
    Ok(snapshot)
}

const CURRENT_GOAL_FIELDS: [&str; 4] = [
    "native_goal",
    "goal_control_pending",
    "goal_control_receipt",
    "goal_control_unresolved",
];

/// Use only after classifying admission: the numbered journal is historical evidence.
pub(super) fn with_current_goal(mut settled: Value, latest: &Value) -> Value {
    for key in CURRENT_GOAL_FIELDS {
        match latest.get(key) {
            Some(value) => settled[key] = value.clone(),
            None => {
                settled.as_object_mut().unwrap().remove(key);
            }
        }
    }
    settled
}

/// Checked under the run owner after tree admission, before any retained write.
pub(super) fn check_execution_snapshot(
    run: &Path,
    manifest: &Value,
    settled: &Value,
) -> Result<(), String> {
    // Apart from verified creator backfill and descriptive legacy fields,
    // latest must agree with the execution record (including absent fields).
    let latest = manifest.as_object().ok_or("invalid latest manifest")?;
    let snapshot = settled.as_object().ok_or("invalid settled manifest")?;
    for key in latest.keys().chain(snapshot.keys()) {
        match key.as_str() {
            key if CURRENT_GOAL_FIELDS.contains(&key) => continue,
            // Fields below still come from the snapshot, never from latest.
            "creator_main_session_id" | "sandbox" | "phase_instructions" | "timeout_seconds" => {
                continue;
            }
            "allow_subteam" if (manifest[key] == true) == (settled[key] == true) => continue,
            _ if manifest.get(key) == settled.get(key) => continue,
            _ => {
                return Err(format!(
                    "latest {key} differs from the settled revision; refusing resume"
                ));
            }
        }
    }
    let binding = run.join("runtime.json");
    if binding
        .try_exists()
        .map_err(|e| format!("inspect runtime binding: {e}"))?
        && read_json(&binding)?["revision"]
            .as_u64()
            .is_none_or(|n| Some(n) > settled["revision"].as_u64())
    {
        return Err("runtime binding exceeds the settled revision; refusing resume".into());
    }
    Ok(())
}

pub(crate) fn finish(
    run: &Path,
    manifest: &mut Value,
    settle_tree: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let number = manifest["revision"].as_u64().ok_or("missing revision")?;
    let snapshot = run.join(format!("revisions/{number:06}"));
    manifest["validation"] = json!(if manifest["status"] != "completed" {
        "format only; completion not claimed"
    } else {
        "format and supplied constraints only; not factual accuracy"
    });
    let summary = json!({"revision":number,"status":manifest["status"],"artifact":manifest["artifact"],
        "usage":manifest["revision_usage"],"manifest":format!("revisions/{number:06}/manifest.json")});
    manifest["revisions"]
        .as_array_mut()
        .ok_or("invalid revisions")?
        .push(summary);
    save_snapshot(run, &snapshot.join("manifest.json"), manifest)?;
    if let Err(error) = settle_tree() {
        // Finalization records the failed settlement instead of claiming completion.
        manifest["revisions"].as_array_mut().unwrap().pop();
        return Err(error);
    }
    save_json(&run.join("manifest.json"), manifest)
}

pub(crate) fn recover(run: &Path, number: u64, current: &mut Value) -> Result<(), String> {
    let snapshot = run.join(format!("revisions/{number:06}/manifest.json"));
    if snapshot
        .try_exists()
        .map_err(|e| format!("inspect revision snapshot: {e}"))?
    {
        let retained = read_json(&snapshot)?;
        if retained["revision"] != number
            || !terminal(&retained["status"])
            || retained["run_id"] != run.file_name().unwrap().to_str().unwrap()
            || retained["parent_run_id"] != current["parent_run_id"]
            || retained["creator_main_session_id"] != current["creator_main_session_id"]
            || retained["thread_id"] != current["thread_id"]
        {
            return Err("invalid crashed revision snapshot; retained for inspection".into());
        }
        *current = retained;
    } else {
        context::restore_unsent(current)?;
        let history = current["revisions"]
            .as_array_mut()
            .ok_or("invalid crashed revision history")?;
        if history.iter().any(|entry| entry["revision"] == number) {
            return Err(
                "crashed revision history has no matching snapshot; retained for inspection".into(),
            );
        }
        let record = json!({"revision":number,"status":"interrupted","usage":current["revision_usage"],"manifest":format!("revisions/{number:06}/manifest.json"),"recovered":true});
        current["revisions"].as_array_mut().unwrap().push(record);
        current["status"] = json!("interrupted");
        current["active_turn"] = Value::Null;
        current["usage_complete"] = json!(false);
        current["error"] = json!(
            "crashed owner reconciled by explicit interruption after launcher and backend exit"
        );
    }
    if current.get("goal_control_pending").is_some() {
        // Goal reconciliation can persist latest while processing a retained ACK.
        save_snapshot(run, &snapshot, current)?;
    }
    crate::runtime::recover_goal(run, current)?;
    save_snapshot(run, &snapshot, current)?;
    save_json(&run.join("manifest.json"), current)
}

fn save_snapshot(run: &Path, snapshot: &Path, manifest: &Value) -> Result<(), String> {
    save_json(snapshot, manifest)?;
    // The file and its numbered directory must survive before latest can name them.
    let dir = snapshot.parent().ok_or("missing revision directory")?;
    for path in [dir, dir.parent().ok_or("missing revisions directory")?, run] {
        storage::sync_directory(path).map_err(|e| format!("sync revision publication: {e}"))?;
    }
    Ok(())
}
