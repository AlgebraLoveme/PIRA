//! Durable execution context shared by initial launch and retained revisions.
use super::*;

fn context(options: &Options) -> Value {
    json!({"model":options.model,"effort":options.effort,"task":options.task,
        "output":options.output,"profile_sources":options.profile_sources,"service_tier":options.service_tier.name(),
        "completion_gate":options.completion_gate,"allow_subteam":options.allow_subteam,
        "sandbox":options.execution.mode,"execution_permissions":{"source":"verified-caller-turn-context","caller_thread_id":options.execution.caller_thread_id,"sandbox_policy":options.execution.sandbox,"approval_policy":"never"}})
}

pub(super) fn publish(options: &Options, manifest: &mut Value) {
    for (key, value) in context(options).as_object().unwrap() {
        manifest[key] = value.clone();
    }
    if crate::remote::delegated_context().is_some() {
        manifest["execution_permissions"]["source"] = json!("launcher-signed-delegation-v2");
    }
}

pub(super) const EXPLICIT_RECOVERY: &str = "Codex resume delivery is uncertain; inspect the prior attempt and external effects, then use resume RUN_ID --task TASK --completion-gate TEXT; no execution started";

// Unsent is not an admission: its position in history inherits the preceding
// delivery. Unknown never authorizes replay, even if an earlier attempt in
// this same revision independently confirmed its settings.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Disposition {
    Admitted,
    Unsent,
    Unknown,
    UnknownAfterAdmission,
}

impl Disposition {
    fn settings_confirmed(self) -> bool {
        matches!(self, Self::Admitted | Self::UnknownAfterAdmission)
    }
}

mod legacy;

// Classify this revision only. Multiple internal attempts use the same
// settings; completing one does not disprove delivery of the following one.
fn disposition(run: &Path, manifest: &Value) -> Disposition {
    use Disposition::*;
    let modern_admission = manifest["revision"].is_u64()
        && manifest["confirmed_context_revision"] == manifest["revision"]
        && manifest.get("unadmitted_context").is_none();
    if manifest.get("resume_delivery_uncertain").is_some() {
        return if modern_admission {
            UnknownAfterAdmission
        } else {
            Unknown
        };
    }
    // 1742dc1 removed its staged proposal on preflight refusal. Its continued
    // presence contradicts rollback, regardless of damage to attempt files.
    if manifest.get("goal_resume_context").is_some() {
        return Unknown;
    }
    if modern_admission {
        return Admitted;
    }
    if manifest.get("unadmitted_context").is_some() {
        return Unknown;
    }
    if manifest.get("refused_context").is_some() {
        return Unsent;
    }
    legacy::revision(run, manifest)
}

pub(super) fn uncertain(run: &Path, latest: &Value) -> bool {
    if latest["transport"] != "app-server" {
        return false;
    }
    match disposition(run, latest) {
        Disposition::Admitted => false,
        Disposition::Unknown | Disposition::UnknownAfterAdmission => true,
        Disposition::Unsent => !historical_context(run, latest, Evidence::Delivery)
            .ok()
            .flatten()
            .is_some_and(|prior| {
                [
                    "model",
                    "effort",
                    "service_tier",
                    "output",
                    "allow_subteam",
                    "execution_permissions",
                    "task",
                    "completion_gate",
                ]
                .iter()
                .all(|k| prior[*k] == latest[*k])
            }),
    }
}

enum Evidence {
    Delivery,
    Settings,
}

// Walk only as far as the requested proof. Refusals never supply defaults.
// A missing snapshot is a gap, not permission to skip to an older record.
fn historical_context(run: &Path, latest: &Value, need: Evidence) -> Result<Option<Value>, String> {
    let history = latest["revisions"]
        .as_array()
        .ok_or("missing revision history")?;
    if latest["revision"] != history.len() {
        return Err("inconsistent prior revision history".into());
    }
    for (i, entry) in history.iter().enumerate().rev() {
        let n = entry["revision"].as_u64().ok_or("invalid prior revision")?;
        if n != (i + 1) as u64 {
            return Err("inconsistent prior revision history".into());
        }
        let dir = run.join(format!("revisions/{n:06}"));
        if matches!(fs::symlink_metadata(&dir), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            break;
        }
        private_path(&dir, true)?;
        let path = dir.join("manifest.json");
        if matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            break;
        }
        let prior = read_json(&path)?;
        if prior["revision"] != n
            || !settlement::terminal(&prior["status"])
            || prior["status"] != entry["status"]
            || prior["revisions"].as_array().map(Vec::as_slice) != Some(&history[..=i])
            || ["run_id", "thread_id", "transport", "parent_run_id"]
                .iter()
                .any(|k| prior[*k] != latest[*k])
            || (prior.get("creator_main_session_id").is_some()
                && prior["creator_main_session_id"] != latest["creator_main_session_id"])
        {
            return Err(
                "prior confirmed context does not match retained conversation/history".into(),
            );
        }
        let decision = disposition(run, &prior);
        if matches!(need, Evidence::Delivery)
            && matches!(
                decision,
                Disposition::Unknown | Disposition::UnknownAfterAdmission
            )
        {
            return Ok(None);
        }
        if decision.settings_confirmed() {
            if prior.get("creator_main_session_id").is_none()
                && storage::original_creator_session(run, latest)?
                    != latest["creator_main_session_id"]
            {
                return Err("cannot confirm original creator of historical defaults".into());
            }
            return Ok(Some(prior));
        }
    }
    Ok(None)
}

pub(super) fn confirmed_before(run: &Path, latest: &Value) -> Result<Value, String> {
    Ok(historical_context(run, latest, Evidence::Settings)?.unwrap_or_else(|| json!({})))
}

pub(super) fn stage(
    options: &Options,
    manifest: &mut Value,
    replacement: bool,
    confirmed: Option<&Value>,
) {
    if manifest["transport"] == "app-server" {
        // Retain the last admitted context until execution-capable resume is admitted.
        // A refused replacement must not become the next taskless resume's defaults.
        // A legacy goal_resume_context alone was not a write-ahead marker.
        manifest
            .as_object_mut()
            .unwrap()
            .remove("goal_resume_context");
        manifest.as_object_mut().unwrap().remove("refused_context");
        if confirmed.is_some() && manifest.get("resume_delivery_uncertain").is_none() {
            manifest["resume_delivery_uncertain"] = manifest["revision"].clone();
        }
        // With no proved defaults, preserve the previous attempt for rollback
        // only. Selection never inherits this backup as proof of admission.
        let prior = confirmed
            .filter(|v| v.get("revision").is_some())
            .unwrap_or(manifest);
        let fields = context(options);
        let fields = fields.as_object().unwrap();
        let absent: Vec<_> = fields.keys().filter(|k| prior.get(*k).is_none()).collect();
        let mut backup: serde_json::Map<_, _> = fields
            .keys()
            .map(|key| (key.clone(), prior[key].clone()))
            .collect();
        if !absent.is_empty() {
            backup.insert("previously_absent".into(), json!(absent));
        }
        manifest["unadmitted_context"] = Value::Object(backup);
        manifest["unadmitted_context"]["resume_delivery_uncertain"] =
            manifest["resume_delivery_uncertain"].clone();
        // Active goals may execute inside thread/resume. Replacement work must never
        // race that admission. The runtime checks this before execution-capable RPCs.
        manifest["goal_resume_safe"] = json!(
            !replacement
                && options.model == manifest["model"]
                && options.effort == manifest["effort"]
                && options.completion_gate == manifest["completion_gate"]
                && options.execution.sandbox == manifest["execution_permissions"]["sandbox_policy"]
                && profile::service_tier::Tier::retained(manifest) == Ok(options.service_tier)
                && options.allow_subteam == (manifest["allow_subteam"] == true)
                && manifest["worker_policy_version"] == crate::WORKER_POLICY_VERSION
                && (!options.inject_review || manifest["inject_review"] == true)
                && (!options.inject_implement || manifest["inject_implement"] == true)
                && (!options.inject_design || manifest["inject_design"] == true)
                && (!options.inject_write || manifest["inject_write"] == true)
        );
    }
}

/// Disarm rollback before the writer may see an execution request. A crash
/// between this publication and enqueue deliberately counts as uncertain.
pub(crate) fn before_dispatch(run: &Path, manifest: &mut Value) -> Result<(), String> {
    manifest["resume_delivery_uncertain"] = manifest["revision"].clone();
    if let Err(error) = super::save_json(&run.join("manifest.json"), manifest).and_then(|()| {
        storage::sync_directory(run).map_err(|e| format!("sync execution admission: {e}"))
    }) {
        not_queued(manifest);
        return Err(error);
    }
    Ok(())
}

pub(crate) fn not_queued(manifest: &mut Value) {
    manifest
        .as_object_mut()
        .unwrap()
        .remove("resume_delivery_uncertain");
}

pub(crate) fn validated(manifest: &mut Value) {
    manifest["confirmed_context_revision"] = manifest["revision"].clone();
    manifest
        .as_object_mut()
        .unwrap()
        .remove("unadmitted_context");
    manifest
        .as_object_mut()
        .unwrap()
        .remove("resume_delivery_uncertain");
}

pub(crate) fn restore_unsent(manifest: &mut Value) -> Result<(), String> {
    if manifest["resume_delivery_uncertain"] == manifest["revision"] {
        return Ok(());
    }
    if let Some(context) = manifest
        .as_object_mut()
        .unwrap()
        .remove("unadmitted_context")
    {
        let mut attempted = serde_json::Map::new();
        for (key, value) in context
            .as_object()
            .ok_or("invalid retained resume context")?
        {
            if key == "previously_absent" {
                continue;
            }
            if key != "resume_delivery_uncertain" {
                attempted.insert(key.clone(), manifest[key].clone());
                if context["previously_absent"]
                    .as_array()
                    .is_some_and(|absent| absent.iter().any(|field| field.as_str() == Some(key)))
                {
                    manifest.as_object_mut().unwrap().remove(key);
                    continue;
                }
            } else if value.is_null() {
                manifest.as_object_mut().unwrap().remove(key);
                continue;
            }
            manifest[key] = value.clone();
        }
        manifest["refused_context"] = Value::Object(attempted);
    }
    Ok(())
}
