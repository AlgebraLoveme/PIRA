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

pub(super) fn finish(
    run: &Path,
    snapshot: &Path,
    number: u64,
    manifest: &mut Value,
) -> Result<(), String> {
    let summary = json!({"revision":number,"status":manifest["status"],"artifact":manifest["artifact"],
        "usage":manifest["revision_usage"],"manifest":format!("revisions/{number:06}/manifest.json")});
    manifest["revisions"]
        .as_array_mut()
        .ok_or("invalid revisions")?
        .push(summary);
    publish(run, &snapshot.join("manifest.json"), manifest)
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
        save_json(&snapshot, current)?;
    }
    crate::runtime::recover_goal(run, current)?;
    publish(run, &snapshot, current)
}

fn publish(run: &Path, snapshot: &Path, manifest: &Value) -> Result<(), String> {
    save_json(snapshot, manifest)?;
    save_json(&run.join("manifest.json"), manifest)
}
