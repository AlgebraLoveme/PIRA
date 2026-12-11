//! Attempt-owned, bounded goal read/mutation exchanges; never replay mutations.
use super::*;
use crate::{harness::codex::goal as native, lifecycle::goal::Action};

pub(super) const RPC_TIMEOUT: Duration = Duration::from_secs(3);

enum Phase {
    Read,
    Mutate,
}

pub(super) struct Pending {
    pub id: u64,
    action: Action,
    phase: Phase,
    target: Value,
    generation: u64,
    observation: u64,
    native_admission: bool,
    observed_active: bool,
    pub deadline: Instant,
    reply: Option<mpsc::Sender<Value>>,
}

impl Pending {
    pub fn start(
        server: &mut Rpc,
        request: &Value,
        reply: mpsc::Sender<Value>,
        thread: &str,
        observation: u64,
    ) -> Result<Self, String> {
        let name = request["operation"]
            .as_str()
            .and_then(|s| s.strip_prefix("goal/"))
            .ok_or("invalid goal operation")?;
        let action = Action::parse(
            name,
            matches!(name, "set" | "edit")
                .then(|| request["task"].as_str())
                .flatten(),
        )?;
        let generation = request["control_generation"]
            .as_u64()
            .ok_or("unsupported goal owner: missing control generation")?;
        let id = server.send_request("thread/goal/get", json!({"threadId":thread}))?;
        Ok(Self {
            id,
            action,
            phase: Phase::Read,
            target: request["turn_id"].clone(),
            generation,
            observation,
            native_admission: false,
            observed_active: false,
            deadline: Instant::now() + RPC_TIMEOUT,
            reply: Some(reply),
        })
    }

    pub fn receive(
        &mut self,
        server: &mut Rpc,
        value: &Value,
        thread: &str,
        turn: &str,
        generation: u64,
        observation: u64,
        stopping: bool,
        run: &Path,
        manifest: &mut Value,
    ) -> Result<Option<Value>, String> {
        if let Some(error) = value.get("error") {
            return Ok(Some(
                json!({"status":"rejected","operation":"goal","action":self.action.name(),"effect_sent":self.sent(),"error":error.to_string(),"native_error":error}),
            ));
        }
        let result = value
            .get("result")
            .ok_or("missing native goal RPC result; do not blindly retry")?;
        match self.phase {
            Phase::Read => {
                if stopping
                    || crate::CANCELLED.load(Ordering::SeqCst)
                    || Instant::now() >= self.deadline
                {
                    return Err(
                        "goal mutation not sent: owner stopping/cancelled or read deadline expired"
                            .into(),
                    );
                }
                if generation != self.generation
                    || (if turn.is_empty() {
                        !self.target.is_null()
                    } else {
                        self.target != turn
                    })
                {
                    return Err(
                        "stale goal control generation/turn after read; no mutation sent".into(),
                    );
                }
                if observation != self.observation {
                    return Err("native goal changed during control state read; stale snapshot discarded; no mutation sent".into());
                }
                let before = native::snapshot(result, thread)?;
                let (method, params) = native::live_request(&self.action, &before, thread)?;
                // A stop/clear cannot retract work admitted under the active
                // snapshot, even when no goal notification preceded this read.
                self.observed_active = before["status"] == "active";
                self.native_admission = self.observed_active
                    || matches!(
                        self.action,
                        Action::Set(_) | Action::Edit(_) | Action::Resume
                    );
                self.id = enqueue(
                    server,
                    method,
                    params,
                    run,
                    manifest,
                    &self.action,
                    true,
                    self.deadline,
                    lifecycle::save_json,
                    crate::storage::sync_directory,
                )?;
                self.phase = Phase::Mutate;
                Ok(None)
            }
            Phase::Mutate => {
                let mut receipt =
                    native::live_acknowledgement(&self.action, result.clone(), thread)?;
                if observation != self.observation && manifest["native_goal"] != receipt["goal"] {
                    receipt["observed_goal"] = manifest["native_goal"].clone();
                }
                Ok(Some(receipt))
            }
        }
    }

    pub fn may_activate(&self) -> bool {
        matches!(self.phase, Phase::Mutate) && self.native_admission
    }
    pub fn observed_active(&self) -> bool {
        self.observed_active
    }
    pub fn sent(&self) -> bool {
        matches!(self.phase, Phase::Mutate)
    }
    pub fn awaiting_reply(&self) -> bool {
        self.reply.is_some()
    }
    pub fn notify(&mut self, outcome: Value) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(outcome);
        }
    }
    pub fn finish(mut self, outcome: Value) {
        self.notify(outcome);
    }
    pub fn failure(&self, error: String) -> Value {
        json!({"status":if self.sent() {"unknown"} else {"rejected"},"operation":"goal", "action":self.action.name(),"error":error,"request_id":self.id,"effect_sent":self.sent()})
    }
}

fn stage_pending(
    server: &Rpc,
    manifest: &mut Value,
    action: &Action,
    native_live: bool,
) -> Result<(), String> {
    if let Some(previous) = manifest.get("goal_control_pending").cloned() {
        // A new explicit command may not erase an earlier unresolved delivery.
        // Keep its exact identity and last receipt; never replay it automatically.
        let retained = json!({"pending":previous,"receipt":manifest["goal_control_receipt"]});
        let history = manifest
            .as_object_mut()
            .unwrap()
            .entry("goal_control_unresolved")
            .or_insert_with(|| json!([]));
        history
            .as_array_mut()
            .ok_or("invalid unresolved native control history")?
            .push(retained);
    }
    // Clear the old receipt only when staging its successor, after archival.
    manifest
        .as_object_mut()
        .unwrap()
        .remove("goal_control_receipt");
    manifest["goal_control_pending"] = json!({"action":action.name(),
        "objective":match action { Action::Set(s) | Action::Edit(s) => Some(s), _ => None },
        "request_id":server.next_id,"logs":server.dir,"native_live":native_live,"events_offset":server.received_end,"observation":manifest["goal_observation"],"revision":manifest["revision"]});
    Ok(())
}

// Journal before enqueue for crash recovery. An ordinary admission error is known
// unsent: roll back only this attempted journal update, preserving older delivery.
fn enqueue(
    server: &mut Rpc,
    method: &str,
    params: Value,
    run: &Path,
    manifest: &mut Value,
    action: &Action,
    native_live: bool,
    deadline: Instant,
    mut save: impl FnMut(&Path, &Value) -> Result<(), String>,
    mut sync_parent: impl FnMut(&Path) -> std::io::Result<()>,
) -> Result<u64, String> {
    let path = run.join("manifest.json");
    let mut publish = |next: &Value| {
        save(&path, next)?;
        // Delegated save_json already syncs its parent. Require the same
        // platform sync for local ledger renames, including a rollback.
        if crate::remote::delegated_context().is_none() {
            sync_parent(run).map_err(|e| format!("sync local goal journal directory: {e}"))?;
        }
        Ok(())
    };
    let mut staged = manifest.clone();
    let mut prior = None;
    let sent = server.enqueue_goal(method, params, deadline, |server| {
        stage_pending(server, &mut staged, action, native_live)?;
        // The owner's in-memory manifest may include other unpublished changes.
        prior = Some(lifecycle::read_json(&path)?);
        publish(&staged)
    });
    match sent {
        Ok(id) => {
            *manifest = staged;
            Ok(id)
        }
        Err(error) => {
            if let Some(prior) = prior {
                // A failed directory sync can follow a successful rename. With
                // run ownership still held, distinguish it from a pre-rename error.
                let restored = lifecycle::read_json(&path).and_then(|visible| {
                    if visible == prior {
                        Ok(())
                    } else if visible == staged {
                        publish(&prior)
                    } else {
                        Err(
                            "manifest differs from both prior and staged state; not overwritten"
                                .into(),
                        )
                    }
                });
                if let Err(restore) = restored {
                    return Err(format!(
                        "{error}; unsent goal ledger restoration unresolved: {restore}"
                    ));
                }
            }
            Err(error)
        }
    }
}

pub(super) fn apply(
    server: &mut Rpc,
    action: &Action,
    before: &Value,
    thread: &str,
    run: &Path,
    manifest: &mut Value,
    deadline: Instant,
) -> Result<Value, String> {
    apply_using(
        server,
        action,
        before,
        thread,
        run,
        manifest,
        deadline,
        lifecycle::save_json,
        crate::storage::sync_directory,
    )
}

pub(super) fn apply_using(
    server: &mut Rpc,
    action: &Action,
    before: &Value,
    thread: &str,
    run: &Path,
    manifest: &mut Value,
    deadline: Instant,
    save: impl FnMut(&Path, &Value) -> Result<(), String>,
    sync_parent: impl FnMut(&Path) -> std::io::Result<()>,
) -> Result<Value, String> {
    let (method, params) = native::request(action, before, thread)?;
    let id = match enqueue(
        server,
        method,
        params,
        run,
        manifest,
        action,
        false,
        deadline,
        save,
        sync_parent,
    ) {
        Ok(id) => id,
        Err(error) => {
            return Ok(
                json!({"status":"rejected","operation":"goal","action":action.name(),
            "effect_sent":false,"error":format!("goal mutation not sent: {error}")}),
            );
        }
    };
    let result = match server.response_until(method, id, Some(deadline)) {
        Ok(result) => result,
        Err(error) => {
            return Ok(
                json!({"status":if error.starts_with(&format!("Codex {method}:")) {"rejected"} else {"unknown"},
            "operation":"goal","action":action.name(),"error":format!("{error}; inspect native goal state before retrying")}),
            );
        }
    };
    native::acknowledgement(action, result, thread).or_else(|error| Ok(json!({"status":"unknown","operation":"goal","action":action.name(),"error":format!("{error}; do not blindly retry")})))
}

pub(crate) fn retain(run: &Path, manifest: &mut Value, mut outcome: Value) -> Value {
    outcome["run_id"] = manifest["run_id"].clone();
    outcome["revision"] = manifest["revision"].clone();
    if outcome["effect_sent"] == false {
        return outcome;
    }
    if let Some(pending) = manifest.get("goal_control_pending") {
        for key in ["request_id", "logs", "events_offset"] {
            if let Some(value) = pending.get(key) {
                outcome[key] = value.clone();
            }
        }
    }
    if let Some(goal) = outcome.get("observed_goal").or_else(|| outcome.get("goal")) {
        manifest["native_goal"] = goal.clone();
    }
    if outcome["status"] != "unknown" {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("goal_control_pending");
    }
    manifest["goal_control_receipt"] = outcome.clone();
    if let Err(error) = lifecycle::save_json(&run.join("manifest.json"), manifest) {
        outcome["diagnostic_warning"] = json!(format!(
            "native acknowledgement received but Team metadata publication failed: {error}"
        ));
    }
    outcome
}

// A later revision cannot deliver or replay an earlier pending request.
pub(in crate::runtime) fn current_pending(manifest: &Value) -> Result<Option<&Value>, String> {
    let Some(pending) = manifest.get("goal_control_pending") else {
        return Ok(None);
    };
    let revision = |value: &Value| {
        value
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or("invalid goal delivery revision")
    };
    if !pending["request_id"].is_u64() {
        return Err("retained goal delivery lacks revision/request identity".into());
    }
    match revision(&pending["revision"])?.cmp(&revision(&manifest["revision"])?) {
        std::cmp::Ordering::Less => Ok(None),
        std::cmp::Ordering::Equal => Ok(Some(pending)),
        std::cmp::Ordering::Greater => {
            Err("retained goal delivery belongs to a future revision".into())
        }
    }
}

/// Reconcile only logged official acknowledgements after guarded owner settlement.
/// A missing acknowledgement stays unknown; no native request is replayed.
pub(crate) fn recover(run: &Path, manifest: &mut Value) -> Result<(), String> {
    crate::runtime::settle_metadata(run, &manifest["revision"])?;
    let Some(pending) = current_pending(manifest)? else {
        return Ok(());
    };
    let action = Action::parse(
        pending["action"]
            .as_str()
            .ok_or("invalid retained goal action")?,
        pending["objective"].as_str(),
    )?;
    let logs = PathBuf::from(
        pending["logs"]
            .as_str()
            .ok_or("missing goal delivery log path")?,
    );
    if !logs.starts_with(run) {
        return Err("goal delivery logs outside retained run".into());
    }
    let path = logs.join("events.jsonl");
    lifecycle::private_path(&path, false)?;
    let mut outcome = json!({"status":"unknown","operation":"goal","action":action.name(),"error":"owner stopped without a retained native acknowledgement; mutation not replayed; inspect native state before another action"});
    let mut reader = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    reader
        .seek(SeekFrom::Start(
            pending["events_offset"].as_u64().unwrap_or(0),
        ))
        .map_err(|e| e.to_string())?;
    // PIRA: recovery inspects at most 32 MiB/three seconds after the recorded
    // read offset. Beyond that, retain uncertainty; an indexed RPC-ACK journal
    // is the upgrade path, never an unbounded history scan or mutation replay.
    let mut remaining = 2 * RPC_LIMIT;
    let deadline = Instant::now() + RPC_TIMEOUT;
    while remaining > 0 && Instant::now() < deadline {
        let mut line = Vec::new();
        let size = reader
            .by_ref()
            .take((RPC_LIMIT + 1).min(remaining))
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?;
        if size == 0 {
            break;
        }
        remaining -= size as u64;
        if size as u64 > RPC_LIMIT {
            return Err("retained goal acknowledgement frame exceeds limit".into());
        }
        let Ok(event) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if event.get("id") != pending.get("request_id") {
            continue;
        }
        outcome = if let Some(error) = event.get("error") {
            json!({"status":"rejected","operation":"goal","action":action.name(),"error":error.to_string(),"native_error":error})
        } else {
            (if pending["native_live"] == true { native::live_acknowledgement } else { native::acknowledgement })(&action, event["result"].clone(), manifest["thread_id"].as_str().ok_or("missing native goal thread")?)
                .unwrap_or_else(|error| json!({"status":"unknown","operation":"goal","action":action.name(),"error":error}))
        };
        break;
    }
    if pending["observation"] != manifest["goal_observation"] {
        outcome["observed_goal"] = manifest["native_goal"].clone();
    }
    if outcome["status"] == "unknown" {
        outcome["error"] = json!(format!(
            "{}; do not blindly retry; original mutation was not replayed",
            outcome["error"]
                .as_str()
                .unwrap_or("native acknowledgement outcome unknown")
        ));
    }
    outcome["recovered"] = json!(true);
    retain(run, manifest, outcome);
    // retain removes the identity only for an official definitive result.
    // An exhausted bounded scan must preserve the exact unknown delivery.
    lifecycle::save_json(&run.join("manifest.json"), manifest)
}
