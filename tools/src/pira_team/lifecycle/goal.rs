//! Canonical goal command parsing and retained-run selection.
use super::*;
use std::cell::RefCell;

#[derive(Clone, Debug)]
pub(crate) enum Action {
    Set(String),
    Edit(String),
    Pause,
    Resume,
    Clear,
}

/// Native-only invocations never admit client kickoff, phase injection or repair.
#[derive(Clone, Copy)]
pub(crate) enum Continuation<'a> {
    Ordinary,
    Goal(&'a GoalContinuation<'a>),
}
impl Continuation<'_> {
    pub(crate) fn native_only(self) -> bool {
        matches!(self, Self::Goal(_))
    }
}

pub(crate) type ReceiptPublisher<'a> = dyn Fn(&Value) + 'a;

/// Receipt for this invocation only; the manifest's last receipt is shared with live controls.
pub(crate) struct GoalContinuation<'a> {
    pub action: &'a Action,
    receipt: RefCell<Option<Value>>,
    publish: Option<&'a ReceiptPublisher<'a>>,
}

impl GoalContinuation<'_> {
    pub(crate) fn acknowledge(&self, receipt: Value) {
        if receipt["status"] == "accepted"
            && let Some(publish) = self.publish
        {
            publish(&receipt);
        }
        self.receipt.replace(Some(receipt));
    }

    pub(crate) fn observe(&self, goal: &Value) {
        if let Some(receipt) = self.receipt.borrow_mut().as_mut()
            && receipt["goal"] != *goal
        {
            receipt["observed_goal"] = goal.clone();
        }
    }

    /// Shutdown recovery can refine an unknown ACK only for this exact RPC.
    pub(crate) fn recover(&self, recovered: &Value) {
        let exact = self.receipt.borrow().as_ref().is_some_and(|receipt| {
            receipt["status"] == "unknown"
                && receipt["request_id"].is_u64()
                && recovered["recovered"] == true
                && [
                    "action",
                    "run_id",
                    "revision",
                    "request_id",
                    "logs",
                    "events_offset",
                ]
                .into_iter()
                .all(|key| receipt[key] == recovered[key])
        });
        if exact {
            self.acknowledge(recovered.clone());
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ColdOperation {
    Inspect,
    Mutate,
}

impl Action {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Set(_) => "set",
            Self::Edit(_) => "edit",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Clear => "clear",
        }
    }

    pub(crate) fn starts_work(&self) -> bool {
        matches!(self, Self::Set(_) | Self::Resume)
    }

    pub(crate) fn parse(name: &str, objective: Option<&str>) -> Result<Self, String> {
        let action = match name {
            "set" | "edit" => {
                let objective = objective
                    .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                    .ok_or("set/edit requires one non-empty OBJECTIVE without NUL")?
                    .to_owned();
                if name == "set" {
                    Self::Set(objective)
                } else {
                    Self::Edit(objective)
                }
            }
            "pause" => Self::Pause,
            "resume" => Self::Resume,
            "clear" => Self::Clear,
            _ => {
                return Err(format!(
                    "unknown goal action {name}; expected set, edit, pause, resume or clear"
                ));
            }
        };
        if objective.is_some() && !matches!(action, Self::Set(_) | Self::Edit(_)) {
            return Err("pause/resume/clear does not accept an OBJECTIVE".into());
        }
        Ok(action)
    }
}

fn parse(args: &[String]) -> Result<(String, Action, PathBuf), String> {
    let parsed = crate::cli::goal(args)?;
    Ok((
        parsed.run.to_owned(),
        Action::parse(parsed.action, parsed.objective)?,
        parsed
            .store
            .map(PathBuf::from)
            .map(Ok)
            .unwrap_or_else(storage::default_root)?,
    ))
}

/// Apply a canonical goal command and return its native acknowledgement without printing.
pub(crate) fn goal_result(args: &[String]) -> Result<Value, String> {
    goal_result_using(args, None, None)
}

/// Apply a signed retained target without crossing a revision/endpoint/turn epoch.
pub(crate) fn goal_result_bound(
    args: &[String],
    expected: &Value,
    publish: &ReceiptPublisher<'_>,
) -> Result<Value, String> {
    goal_result_using(args, Some(expected), Some(publish))
}

fn goal_result_using(
    args: &[String],
    expected: Option<&Value>,
    publish: Option<&ReceiptPublisher<'_>>,
) -> Result<Value, String> {
    let (handle, action, root) = parse(args)?;
    crate::subteam::authorize(args)?;
    let session = profile::caller_session()?;
    let run = storage::locate_for(&root, &handle, &session)?;
    private_path(&run, true)?;
    let manifest = read_json(&run.join("manifest.json"))?;
    if manifest["transport"] != "app-server" || manifest["thread_id"].as_str().is_none() {
        return Err("native goal control requires a retained Codex App Server thread; this backend/run is unsupported".into());
    }
    if manifest["status"] == "running" {
        let operation = format!("goal/{}", action.name());
        let objective = match &action {
            Action::Set(s) | Action::Edit(s) => s.as_str(),
            _ => "",
        };
        let mut receipt = if let Some(expected) = expected {
            runtime::control_bound(&run, &operation, objective, None, expected)?
        } else {
            runtime::control(&run, &operation, objective, None)?
        };
        receipt["run_id"] = manifest["run_id"].clone();
        return Ok(receipt);
    }
    // Reuse resume's selection, permission restoration and exclusive owner. The
    // action is in memory only: a crashed control is never replayed by resume.
    let selected = run
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid selected run ID")?;
    let store = run
        .parent()
        .and_then(Path::to_str)
        .ok_or("selected store path must be UTF-8")?;
    super::existing_inner(
        &[
            "resume".into(),
            selected.into(),
            "--store".into(),
            store.into(),
        ],
        Some(&action),
        expected,
        publish,
    )?
    .ok_or_else(|| "missing goal outcome".into())
}

/// Print the native goal outcome; unsuccessful or unknown application is an error.
pub(crate) fn goal(args: &[String]) -> Result<(), String> {
    let outcome = super::goal_result(args)?;
    println!("{outcome}");
    if outcome["status"] == "accepted" {
        Ok(())
    } else {
        Err(outcome["error"].as_str().unwrap_or("native goal action not acknowledged as applied; inspect the structured outcome; do not blindly retry").to_owned())
    }
}

pub(crate) fn metadata_authority() -> Result<(), String> {
    crate::subteam::authorize(&["goal".into()])?;
    if let Some(parent) = crate::subteam::caller_run()? {
        let runtime = crate::subteam::caller_runtime()?.ok_or("missing coordinator runtime")?;
        let endpoint = read_json(&parent.join("control.json"))?;
        if endpoint["revision"] != runtime["revision"] {
            return Err("stale coordinator metadata endpoint revision".into());
        }
        for subject in ["launcher", "backend"] {
            let pid = runtime[format!("{subject}_pid")]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or("invalid coordinator identity")?;
            let identity = crate::native::identity(pid)
                .map_err(|_| "coordinator metadata owner is unavailable")?;
            if !identity.alive
                || runtime[format!("{subject}_birth")].as_u64() != Some(identity.birth)
            {
                return Err("stale/stopped coordinator metadata owner".into());
            }
        }
    }
    Ok(())
}

pub(super) fn settled_metadata(
    options: &mut Options,
    run: &Path,
    manifest: &mut Value,
    action: &Action,
    operation: ColdOperation,
) -> Result<Value, String> {
    metadata_authority()?;
    // Pin the native executable without requesting any credential handoff.
    // Managed execution inherits authentication only after real admission/publication.
    let (program, node) = if let Some(parent) = crate::subteam::caller_run()? {
        let endpoint = read_json(&parent.join("control.json"))?;
        let program = PathBuf::from(endpoint["goal_metadata_program"].as_str().ok_or_else(|| endpoint["goal_metadata_error"].as_str().unwrap_or("coordinator endpoint has no pinned metadata backend; explicitly resume the coordinator with current Team").to_owned())?);
        if !program.is_absolute() {
            return Err("coordinator metadata backend must be an absolute pinned path".into());
        }
        let node = match endpoint.get("goal_metadata_node") {
            Some(Value::Null) => None,
            Some(Value::String(path)) if Path::new(path).is_absolute() => Some(PathBuf::from(path)),
            _ => return Err("coordinator endpoint lacks a valid metadata Node pin; explicitly resume the coordinator with current Team; worker PATH is not a fallback".into()),
        };
        (program, node)
    } else {
        let program = crate::authentication::resolve_program_for(crate::harness::Harness::Codex)?;
        let node = crate::harness::codex::resolve_metadata_node(&program)?;
        (program, node)
    };
    options.authentication = crate::authentication::Authentication::SelectedCaller(
        program,
        crate::authentication::provider::Config::default(),
        None,
    );
    options.temp_workspace = Some(temp::prepare(options, run)?);
    crate::harness::codex::prepare_metadata_home(run)?;
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let dir = run.join(format!("goal-control-{suffix}"));
    private_dir(&dir).map_err(|e| e.to_string())?;
    let policy =
        fs::read(run.join("policy.md")).map_err(|e| format!("read retained policy: {e}"))?;
    create(&dir.join("policy.md"))?
        .write_all(&policy)
        .map_err(|e| e.to_string())?;
    runtime::codex::settled_goal(
        options,
        run,
        &dir,
        manifest,
        action,
        operation,
        node.as_deref(),
    )
}

pub(super) fn continue_goal(
    options: &mut Options,
    run: &Path,
    manifest: &mut Value,
    owner: &Owner,
    action: &Action,
    publish: Option<&ReceiptPublisher<'_>>,
) -> Result<Value, String> {
    let mut admission = crate::subteam::admit_goal(run, manifest, owner)?;
    let goal = GoalContinuation {
        action,
        receipt: RefCell::new(None),
        publish,
    };
    let execution = revision(
        options,
        run,
        manifest,
        &mut admission,
        Continuation::Goal(&goal),
    );
    let cleanup = admission.undo_unpublished();
    let mut receipt = match goal.receipt.into_inner() {
        Some(receipt) => receipt,
        None => {
            let error = execution
                .err()
                .unwrap_or_else(|| "native goal mutation was not acknowledged".into());
            return match cleanup {
                Ok(()) => Err(error),
                Err(cleanup) => Err(format!("{error}; admission retained: {cleanup}")),
            };
        }
    };
    match read_json(&run.join("manifest.json")) {
        Ok(retained) if retained["revision"] == receipt["revision"] => {
            receipt["continuation_status"] = retained["status"].clone();
        }
        Ok(_) => {
            receipt["continuation_status"] = json!("not_started");
        }
        Err(error) => {
            receipt["continuation_status"] = json!("unknown");
            receipt["diagnostic_warning"] = json!(format!(
                "cannot read persisted continuation outcome: {error}"
            ));
        }
    }
    if let Err(error) = execution {
        receipt["continuation_error"] = json!(error);
    }
    if let Err(error) = cleanup {
        receipt["admission_warning"] = json!(error);
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_goal_shape_is_strict() {
        let input = |words: &[&str]| words.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for words in [
            vec!["goal", "run", "pause", "extra"],
            vec!["goal", "run", "set", "  "],
            vec!["goal", "run", "edit"],
            vec!["goal", "run", "other"],
            vec!["goal", "run", "clear", "--model", "x"],
            vec!["goal", "run", "clear", "--store", "/tmp", "--store", "/tmp"],
        ] {
            assert!(parse(&input(&words)).is_err(), "{words:?}");
        }
        for name in ["set", "edit", "pause", "resume", "clear"] {
            let mut words = input(&["goal", "bookmark", name]);
            if matches!(name, "set" | "edit") {
                words.push("objective".into());
            }
            words.extend(input(&["--store", "/tmp"]));
            let (handle, action, root) = parse(&words).unwrap();
            assert_eq!(handle, "bookmark");
            assert_eq!(action.name(), name);
            assert_eq!(root, PathBuf::from("/tmp"));
        }
    }
}
