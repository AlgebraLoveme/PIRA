//! Checked selection and ownership of an existing native conversation.
use super::*;

#[derive(Default)]
pub(super) struct Overrides {
    pub(super) allow_subteam: Option<bool>,
    pub(super) inject_review: Option<bool>,
    pub(super) inject_implement: Option<bool>,
    pub(super) inject_design: Option<bool>,
    pub(super) inject_write: Option<bool>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) service_tier: Option<profile::service_tier::Tier>,
    pub(super) output: Option<String>,
    pub(super) gate: Option<String>,
}

pub(super) enum ResumeTask {
    Continue,
    LegacyFix,
    Supplied,
}

enum Selection {
    Continue,
    Replace,
    Metadata,
}

struct Retained {
    owner: Owner,
    options: Options,
    manifest: Value,
    confirmed: Option<Value>,
}

impl Retained {
    fn select(
        root: PathBuf,
        reference: &str,
        target: Option<&Value>,
        overrides: Overrides,
        task: Option<String>,
        selection: Selection,
    ) -> Result<Self, String> {
        let session = profile::caller_session()?;
        let run = storage::locate_for(&root, reference, &session)?;
        private_path(&run, true)?;
        let parent = profile::load()
            .map_err(|e| format!("cannot inherit verified caller execution: {e}"))?;
        profile::Execution::from_context(&parent)?.require_writable(&run)?;
        let owner = owner(&run)?;
        if let Some(target) = target {
            runtime::require_goal_target(&run, target)?;
        }

        let latest = read_json(&run.join("manifest.json"))?;
        if crate::harness::Harness::from_transport(latest["transport"].as_str().unwrap_or(""))
            .is_none()
            || latest["thread_id"].as_str().is_none()
        {
            return Err(
                "run has no retained native conversation; legacy ephemeral runs cannot resume"
                    .into(),
            );
        }
        if latest["status"] == "running" {
            return Err("run retains unsettled running state; refusing automatic replay; use interrupt -r RUN_ID for guarded settlement, inspect retained diagnostics and external side effects, then explicitly resume".into());
        }
        if !settlement::terminal(&latest["status"]) {
            return Err("run is not in a resumable terminal state".into());
        }
        // Recovery and even metadata-only goal commands can write latest.
        // Holding run.lock prevents a new reservation after this tree check.
        let mut settled = crate::subteam::require_settled(&run, &latest, &owner)?;
        settlement::check_execution_snapshot(&run, &latest, &settled)?;
        settled["creator_main_session_id"] = json!(session);
        let confirmed = if context::uncertain(&run, &settled) {
            if matches!(selection, Selection::Continue) {
                return Err(context::EXPLICIT_RECOVERY.into());
            }
            Some(context::confirmed_before(&run, &settled)?)
        } else {
            None
        };
        if settled["transport"] == "app-server" {
            private_path(&run.join("codex-home"), true)?;
        }
        let defaults = if matches!(selection, Selection::Replace) {
            confirmed.as_ref()
        } else {
            None
        };
        let options = restore_options(
            root,
            &run,
            &settled,
            defaults.unwrap_or(&settled),
            parent,
            overrides,
            task,
        )?;
        let mut manifest = settlement::with_current_goal(settled, &latest);
        runtime::recover_goal(&run, &mut manifest)?;
        Ok(Self {
            owner,
            options,
            manifest,
            confirmed,
        })
    }

    fn metadata(
        &mut self,
        action: &goal::Action,
        operation: goal::ColdOperation,
    ) -> Result<Value, String> {
        goal::settled_metadata(
            &mut self.options,
            &self.owner.run,
            &mut self.manifest,
            action,
            operation,
        )
    }

    fn checkpoint(&self) -> Result<(), String> {
        if self.manifest["stage"] == "implementation" {
            require_retained_review_checkpoint(&self.owner.run, &self.manifest)
                .map_err(|error| format!("cannot resume implementation without a valid retained review checkpoint: {error}"))?;
        }
        Ok(())
    }

    fn advance(&mut self, replacement: bool) -> Result<(), String> {
        context::stage(
            &self.options,
            &mut self.manifest,
            replacement,
            self.confirmed.as_ref(),
        );
        self.manifest["allow_subteam"] = json!(self.options.allow_subteam);
        self.manifest["schema_version"] = json!(4);
        let next = self.manifest["revision"]
            .as_u64()
            .filter(|n| *n < 999999)
            .ok_or("invalid or exhausted revision number")?
            + 1;
        self.manifest["revision"] = json!(next);
        Ok(())
    }

    // Only revisions that reached admission trigger retention. In particular, a
    // metadata-only goal or rejected preflight leaves without starting cleanup.
    fn finish<T>(self, outcome: Result<T, String>) -> Result<T, String> {
        let run = self.owner.run.clone();
        drop(self.owner);
        crate::retention::trigger(run.parent().ok_or("missing store")?);
        outcome
    }
}

fn restore_options(
    root: PathBuf,
    run: &Path,
    manifest: &Value,
    defaults: &Value,
    parent: Value,
    overrides: Overrides,
    task: Option<String>,
) -> Result<Options, String> {
    let Overrides {
        model,
        effort,
        output,
        service_tier,
        gate,
        inject_review,
        inject_implement,
        inject_design,
        inject_write,
        allow_subteam,
    } = overrides;
    let text = |key: &str| {
        manifest[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("missing persisted {key}"))
    };
    let sources = json!({"model":if model.is_some() {"explicit"} else {"run"},
        "effort":if effort.is_some() {"explicit"} else {"run"}});
    let setting = |key: &str, explicit: Option<String>| {
        explicit
            .or_else(|| defaults[key].as_str().map(str::to_owned))
            .ok_or_else(|| format!("no confirmed --{key}; specify --{key} on the replacement"))
    };
    let (model, effort, _, execution) = profile::resolve(
        Some(setting("model", model)?),
        Some(setting("effort", effort)?),
        parent,
    )?;
    if manifest["transport"] != crate::harness::Harness::for_model(&model).transport() {
        return Err(
            "cannot resume a native conversation with a different backend family; start a new run"
                .into(),
        );
    }
    let output = setting("output", output)?;
    if !["artifact", "answer"].contains(&output.as_str()) {
        return Err("invalid output".into());
    }
    let cwd = PathBuf::from(text("cwd")?)
        .canonicalize()
        .map_err(|e| format!("working directory: {e}"))?;
    if !cwd.is_dir() {
        return Err("working directory is not a directory".into());
    }
    let completion_gate = crate::completion_gate(
        gate.or_else(|| manifest["completion_gate"].as_str().map(str::to_owned)),
    )?;
    let ctx_store = manifest["ctx_store"]
        .as_str()
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(|| crate::tool_store("ctx"))?;
    let dec_store = manifest["dec_store"]
        .as_str()
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(|| crate::tool_store("dec"))?;
    let dec_workspace = retained_dec_workspace(manifest)?;
    for path in [run, &cwd, &ctx_store, &dec_store] {
        execution.require_writable(path)?;
    }
    let task = match task {
        Some(task) => task,
        None => text("task")?,
    };
    let options = Options {
        temp_workspace: None,
        cwd,
        store: root,
        model,
        effort,
        profile_sources: sources,
        service_tier: match service_tier {
            Some(tier) => tier,
            None if defaults.get("revision").is_none() => {
                return Err(
                    "no confirmed --service-tier; specify --service-tier on the replacement".into(),
                );
            }
            // A confirmed revision from before service tiers used standard.
            None => profile::service_tier::Tier::retained(defaults)?,
        },
        execution,
        task,
        label: None,
        output,
        navigation: text("navigation")?,
        completion_gate,
        inject_review: inject_review.unwrap_or(false),
        inject_implement: inject_implement.unwrap_or(false),
        inject_design: inject_design.unwrap_or(false),
        inject_write: inject_write.unwrap_or(false),
        allow_subteam: allow_subteam.unwrap_or(false) || defaults["allow_subteam"] == true,
        authentication: crate::authentication::Authentication::Caller,
        ctx_store,
        dec_store,
        dec_workspace,
        contract: artifact::Contract::restore(&manifest["contract"])?,
    };
    if options.allow_subteam && !manifest["parent_run_id"].is_null() {
        return Err("ordinary children cannot be granted --allow-subteam".into());
    }
    Ok(options)
}

pub(super) fn resume(
    root: PathBuf,
    reference: &str,
    overrides: Overrides,
    task: String,
    resume_task: ResumeTask,
    deliver: Deliver,
) -> Result<(), String> {
    let mut selected = Retained::select(
        root,
        reference,
        None,
        overrides,
        Some(task),
        if matches!(resume_task, ResumeTask::Supplied) {
            Selection::Replace
        } else {
            Selection::Continue
        },
    )?;
    selected.checkpoint()?;
    selected.advance(!matches!(resume_task, ResumeTask::Continue))?;
    let outcome = admitted_revision(
        &mut selected.options,
        &selected.owner.run,
        &mut selected.manifest,
        &selected.owner,
    )
    .and_then(deliver);
    selected.finish(outcome)
}

pub(super) fn goal(
    root: PathBuf,
    reference: &str,
    target: Option<&Value>,
    action: &goal::Action,
    publish: Option<&goal::ReceiptPublisher<'_>>,
) -> Result<Value, String> {
    let mut selected = Retained::select(
        root,
        reference,
        target,
        Overrides::default(),
        None,
        if action.starts_work() {
            Selection::Continue
        } else {
            Selection::Metadata
        },
    )?;
    if selected.manifest["transport"] != "app-server" {
        return Err("goal control requires a retained Codex App Server thread".into());
    }
    if selected.manifest["execution_permissions"]["sandbox_policy"]
        != selected.options.execution.sandbox
        || selected.manifest["execution_permissions"]["approval_policy"] != "never"
        || selected.confirmed.as_ref().is_some_and(|prior| {
            prior["execution_permissions"]["sandbox_policy"] != selected.options.execution.sandbox
                || prior["execution_permissions"]["approval_policy"] != "never"
        })
    {
        return Err("current caller permissions differ from retained worker policy; goal rejected without mutation".into());
    }
    if !action.starts_work() {
        let receipt = selected.metadata(action, goal::ColdOperation::Mutate)?;
        if receipt["effect_sent"] == false {
            return Ok(receipt);
        }
        return Ok(runtime::retain_goal(
            &selected.owner.run,
            &mut selected.manifest,
            receipt,
        ));
    }
    if selected.manifest["worker_policy_version"] != crate::WORKER_POLICY_VERSION {
        return Err("goal continuation requires the retained current worker policy; run ordinary taskless resume first; no goal mutation sent".into());
    }

    selected.checkpoint()?;
    // Preflight never admits/reopens a subtree and never mutates the goal.
    // Activation itself happens only in the published, bound runtime below.
    crate::subteam::require_goal_open(&selected.owner.run, &selected.manifest)?;
    let preflight = selected.metadata(action, goal::ColdOperation::Inspect)?;
    if preflight["status"] == "rejected" {
        return Ok(preflight);
    }

    if preflight["status"] != "inspected" || preflight.get("goal").is_none() {
        return Err(
            "native goal inspection did not establish a current snapshot; no revision allocated"
                .into(),
        );
    }
    selected.advance(false)?;
    let outcome = goal::continue_goal(
        &mut selected.options,
        &selected.owner.run,
        &mut selected.manifest,
        &selected.owner,
        action,
        publish,
    );
    selected.finish(outcome)
}

#[cfg(test)]
mod tier_tests {
    use super::*;
    use crate::profile::service_tier::Tier;

    #[test]
    fn resume_tier_uses_retained_intent_or_explicit_override_not_current_caller() {
        let root = crate::tests::temp_path("team-retained-tier");
        private_dir(&root).unwrap();
        let mut manifest = json!({"revision":1,"transport":"app-server","cwd":root,
            "model":"fixture-model","effort":"high","output":"artifact","navigation":"nav",
            "task":"fixture","completion_gate":"fixture complete","ctx_store":root,"dec_store":root,
            "contract":{"format":"auto","columns":null,"schema":null}});
        for retained in [None, Some("standard"), Some("fast")] {
            manifest.as_object_mut().unwrap().remove("service_tier");
            if let Some(tier) = retained {
                manifest["service_tier"] = json!(tier);
            }
            for caller in ["standard", "fast"] {
                for explicit in [None, Some(Tier::Standard), Some(Tier::Fast)] {
                    let parent = json!({"caller_thread_id":"fixture-caller","service_tier":caller,
                        "approval_policy":"never","sandbox_policy":{"type":"danger-full-access"}});
                    let options = restore_options(
                        root.clone(),
                        &root,
                        &manifest,
                        &manifest,
                        parent,
                        Overrides {
                            service_tier: explicit,
                            ..Default::default()
                        },
                        None,
                    )
                    .unwrap();
                    let expected = explicit.unwrap_or(if retained == Some("fast") {
                        Tier::Fast
                    } else {
                        Tier::Standard
                    });
                    assert_eq!(
                        options.service_tier, expected,
                        "retained={retained:?} caller={caller} explicit={explicit:?}"
                    );
                    assert_eq!(options.execution.caller_thread_id, "fixture-caller");
                }
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
}
