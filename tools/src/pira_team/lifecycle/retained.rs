//! Checked selection and ownership of an existing native conversation.
use super::*;

#[derive(Default)]
pub(super) struct Overrides {
    pub(super) allow_subteam: Option<bool>,
    pub(super) inject_review: Option<bool>,
    pub(super) inject_implement: Option<bool>,
    pub(super) inject_fig: Option<bool>,
    pub(super) inject_write: Option<bool>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) service_tier: Option<profile::service_tier::Tier>,
    pub(super) output: Option<String>,
    pub(super) gate: Option<String>,
}

struct Retained {
    owner: Owner,
    options: Options,
    manifest: Value,
}

impl Retained {
    fn select(
        root: PathBuf,
        reference: &str,
        target: Option<&Value>,
        overrides: Overrides,
        task: Option<String>,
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

        let mut manifest = read_json(&run.join("manifest.json"))?;
        // Backfill only after original creator evidence passed the ownership gate.
        manifest["creator_main_session_id"] = json!(session);
        if crate::harness::Harness::from_transport(manifest["transport"].as_str().unwrap_or(""))
            .is_none()
            || manifest["thread_id"].as_str().is_none()
        {
            return Err(
                "run has no retained native conversation; legacy ephemeral runs cannot resume"
                    .into(),
            );
        }
        if manifest["status"] == "running" {
            return Err("run retains unsettled running state; refusing automatic replay; use interrupt -r RUN_ID for guarded settlement, inspect retained diagnostics and external side effects, then explicitly resume".into());
        }
        if !settlement::terminal(&manifest["status"]) {
            return Err("run is not in a resumable terminal state".into());
        }
        runtime::recover_goal(&run, &mut manifest)?;
        if manifest["transport"] == "app-server" {
            private_path(&run.join("codex-home"), true)?;
        }
        let options = restore_options(root, &run, &manifest, parent, overrides, task)?;
        Ok(Self {
            owner,
            options,
            manifest,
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
        context::stage(&self.options, &mut self.manifest, replacement);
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
        inject_fig,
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
    let (model, effort, _, execution) = profile::resolve(
        Some(model.unwrap_or(text("model")?)),
        Some(effort.unwrap_or(text("effort")?)),
        parent,
    )?;
    if manifest["transport"] != crate::harness::Harness::for_model(&model).transport() {
        return Err(
            "cannot resume a native conversation with a different backend family; start a new run"
                .into(),
        );
    }
    let output = output.unwrap_or(text("output")?);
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
        service_tier: service_tier
            .map(Ok)
            .unwrap_or_else(|| crate::profile::service_tier::Tier::retained(manifest))?,
        execution,
        task,
        label: None,
        output,
        navigation: text("navigation")?,
        completion_gate,
        inject_review: inject_review.unwrap_or(false),
        inject_implement: inject_implement.unwrap_or(false),
        inject_fig: inject_fig.unwrap_or(false),
        inject_write: inject_write.unwrap_or(false),
        allow_subteam: allow_subteam.unwrap_or(false) || manifest["allow_subteam"] == true,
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
    replacement: bool,
    deliver: Deliver,
) -> Result<(), String> {
    let mut selected = Retained::select(root, reference, None, overrides, Some(task))?;
    selected.checkpoint()?;
    selected.advance(replacement)?;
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
    let mut selected = Retained::select(root, reference, target, Overrides::default(), None)?;
    if selected.manifest["transport"] != "app-server" {
        return Err("goal control requires a retained Codex App Server thread".into());
    }
    if selected.manifest["execution_permissions"]["sandbox_policy"]
        != selected.options.execution.sandbox
        || selected.manifest["execution_permissions"]["approval_policy"] != "never"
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
