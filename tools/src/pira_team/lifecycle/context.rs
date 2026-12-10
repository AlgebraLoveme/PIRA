//! Durable execution context shared by initial launch and retained revisions.
use super::*;

fn context(options: &Options) -> Value {
    json!({"model":options.model,"effort":options.effort,"task":options.task,
        "profile_sources":options.profile_sources,"service_tier":options.service_tier.name(),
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

pub(super) fn stage(options: &Options, manifest: &mut Value, replacement: bool) {
    if manifest["transport"] == "app-server" {
        // Retain the last admitted context until execution-capable resume succeeds.
        // A refused replacement must not become the next taskless resume's defaults.
        manifest["goal_resume_context"] = Value::Object(
            context(options)
                .as_object()
                .unwrap()
                .keys()
                .map(|key| (key.clone(), manifest[key].clone()))
                .collect(),
        );
        // Active goals may execute inside thread/resume. Replacement work must never
        // race that admission. The runtime checks this before execution-capable RPCs.
        manifest["goal_resume_safe"] = json!(
            !replacement
                && options.model == manifest["model"]
                && options.effort == manifest["effort"]
                && options.completion_gate == manifest["completion_gate"]
                && options.execution.sandbox == manifest["execution_permissions"]["sandbox_policy"]
                && options.service_tier.name() == manifest["service_tier"]
                && options.allow_subteam == (manifest["allow_subteam"] == true)
                && manifest["worker_policy_version"] == crate::WORKER_POLICY_VERSION
                && (!options.inject_review || manifest["inject_review"] == true)
                && (!options.inject_implement || manifest["inject_implement"] == true)
                && (!options.inject_fig || manifest["inject_fig"] == true)
                && (!options.inject_write || manifest["inject_write"] == true)
        );
    }
}

pub(crate) fn accepted(manifest: &mut Value) {
    manifest
        .as_object_mut()
        .unwrap()
        .remove("goal_resume_context");
}

pub(crate) fn refused(run: &Path, manifest: &mut Value) -> Result<(), String> {
    if let Some(context) = manifest
        .as_object_mut()
        .unwrap()
        .remove("goal_resume_context")
    {
        for (key, value) in context
            .as_object()
            .ok_or("invalid retained resume context")?
        {
            manifest[key] = value.clone();
        }
        super::save_json(&run.join("manifest.json"), manifest)?;
    }
    Ok(())
}
