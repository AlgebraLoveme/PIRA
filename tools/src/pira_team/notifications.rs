//! Worker data, retained independently of task/goal/final-receipt state.
use crate::{lifecycle, native::FileLock};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

const MAX_TEXT: usize = 8 * 1024;
// PIRA: bounded per-run history, not an unbounded message broker. A larger
// workload needs paginated retention/transport, not silent deletion of records.
const MAX_HISTORY: usize = 1024 * 1024;

pub(crate) fn validate_text(text: &str) -> Result<(), String> {
    if text.trim().is_empty() || text.contains('\0') || text.len() > MAX_TEXT {
        return Err("message must be nonblank, NUL-free UTF-8 and at most 8192 bytes".into());
    }
    Ok(())
}

pub(crate) fn command(args: &[String]) -> Result<(), String> {
    let text = match &args[1..] {
        [text] => text,
        [end, text] if end == "--" => text,
        _ => return Err("expected notify TEXT (no sender, recipient, or store options)".into()),
    };
    validate_text(text)?;
    let run = crate::subteam::notification_caller()?;
    let runtime = crate::subteam::caller_runtime()?.ok_or("missing worker runtime")?;
    let target = crate::runtime::control_target(&run)?;
    if target["revision"] != runtime["revision"]
        || lifecycle::read_json(&run.join("runtime.json"))? != runtime
    {
        return Err("stale notification attempt; no message sent".into());
    }
    crate::runtime::control_bound(&run, "notify", text, None, &target)?;
    Ok(())
}

fn lock(path: &Path) -> Result<FileLock, String> {
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            lifecycle::private_path(path, false)?;
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .map_err(|e| e.to_string())?
        }
        Err(error) => return Err(error.to_string()),
    };
    file.lock().map_err(|e| e.to_string())?;
    Ok(FileLock(file))
}

pub(crate) fn history(run: &Path) -> Result<Value, String> {
    let path = run.join("notifications.json");
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(json!([]));
    }
    lifecycle::private_path(&path, false)?;
    let value = lifecycle::read_json(&path)?;
    if !value.is_array() {
        return Err("invalid retained notifications".into());
    }
    Ok(value)
}

pub(crate) fn retain(run: &Path, manifest: &Value, text: &str) -> Result<(), String> {
    validate_text(text)?;
    let _lock = lock(&run.join("notifications.lock"))?;
    let mut records = history(run)?;
    let sequence = records.as_array().unwrap().len() + 1;
    records.as_array_mut().unwrap().push(json!({
        "sequence":sequence,"run_id":manifest["run_id"],"revision":manifest["revision"],
        "manager_session_id":manifest["creator_main_session_id"],
        "parent_run_id":manifest["parent_run_id"],"worker_supplied":true,"text":text
    }));
    if records.to_string().len() > MAX_HISTORY {
        return Err("notification history is full (1 MiB per run); message not accepted".into());
    }
    lifecycle::save_json(&run.join("notifications.json"), &records)?;
    crate::storage::sync_directory(run).map_err(|e| {
        format!(
            "notification durability outcome unknown; record retained, do not blindly retry: {e}"
        )
    })
}

pub(crate) enum Acknowledgement {
    Durable,
    // Invocation-local position; read-only observers may replay on reattach.
    Observer(u64),
}

/// Acknowledgement follows output, never precedes it. A crash between output
/// and cursor publication may replay data; transport observation is not an ack.
fn deliver(
    records: &Value,
    cursor: &Path,
    run: &str,
    manager: &str,
    acknowledgement: &mut Acknowledgement,
) -> Result<(), String> {
    let records = records
        .as_array()
        .ok_or("unsupported peer: missing worker notifications; update remote Team")?;
    if records.is_empty() {
        return Ok(());
    }
    let _lock = match acknowledgement {
        Acknowledgement::Durable => Some(lock(&cursor.with_extension("lock"))?),
        Acknowledgement::Observer(_) => None,
    };
    let after = if cursor.try_exists().map_err(|e| e.to_string())? {
        lifecycle::private_path(cursor, false)?;
        lifecycle::read_json(cursor)?
            .as_u64()
            .ok_or("invalid notification delivery cursor")?
    } else {
        0
    };
    let after = match acknowledgement {
        Acknowledgement::Durable => after,
        Acknowledgement::Observer(delivered) => after.max(*delivered),
    };
    let mut last = after;
    for (index, record) in records.iter().enumerate() {
        let sequence = (index + 1) as u64;
        if record["sequence"] != sequence
            || record["run_id"] != run
            || record["manager_session_id"] != manager
            || record["worker_supplied"] != true
            || !record["revision"].is_u64()
        {
            return Err("notification identity/sequence differs from owned run".into());
        }
        validate_text(record["text"].as_str().ok_or("invalid notification text")?)?;
        if sequence <= after {
            continue;
        }
        let mut output = std::io::stderr().lock();
        // JSON escaping keeps worker content from spoofing launcher/control lines.
        writeln!(
            output,
            "pira_team notification (worker-supplied data): {record}"
        )
        .and_then(|_| output.flush())
        .map_err(|e| format!("notification output unavailable; retained for reconnect: {e}"))?;
        last = sequence;
    }
    if last != after {
        match acknowledgement {
            Acknowledgement::Durable => {
                lifecycle::save_json(cursor, &json!(last))?;
                crate::storage::sync_directory(cursor.parent().ok_or("missing cursor parent")?)
                    .map_err(|e| {
                        format!("notification acknowledgement uncertain; replay possible: {e}")
                    })?;
            }
            Acknowledgement::Observer(delivered) => *delivered = last,
        }
    }
    Ok(())
}

pub(crate) fn remote(
    state: &Path,
    view: &Value,
    acknowledgement: &mut Acknowledgement,
) -> Result<(), String> {
    // The caller validates its signed route/view before dispatching worker data.
    let Some(run) = view["manifest"]["run_id"].as_str() else {
        return Ok(());
    };
    crate::storage::validate_run_id(run)?;
    let manager = view["manifest"]["creator_main_session_id"]
        .as_str()
        .ok_or("missing notification manager")?;
    deliver(
        &view["notifications"],
        &state.join(format!("notifications-{run}.json")),
        run,
        manager,
        acknowledgement,
    )
}

fn local(run: &Path) -> Result<(), String> {
    let records = history(run)?;
    if records.as_array().is_some_and(Vec::is_empty) {
        return Ok(());
    }
    let manifest = lifecycle::read_json(&run.join("manifest.json"))?;
    deliver(
        &records,
        &run.join("notifications-delivered.json"),
        manifest["run_id"]
            .as_str()
            .ok_or("missing notification run")?,
        manifest["creator_main_session_id"]
            .as_str()
            .ok_or("missing notification manager")?,
        &mut Acknowledgement::Durable,
    )
}

/// Invocation-owned receiver, not a daemon; drop drains before the final receipt.
pub(crate) struct Delivery {
    done: mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Delivery {
    pub(crate) fn start(run: &Path) -> Self {
        let run: PathBuf = run.to_owned();
        let (done, receiver) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            loop {
                if let Err(error) = local(&run) {
                    crate::notice(format_args!(
                        "pira_team: notification delivery deferred: {error}"
                    ));
                    break; // Preserve work/final status and all unacknowledged records.
                }
                if receiver.recv_timeout(Duration::from_millis(100)).is_ok() {
                    if let Err(error) = local(&run) {
                        crate::notice(format_args!(
                            "pira_team: notification delivery deferred: {error}"
                        ));
                    }
                    break;
                }
            }
        });
        Self {
            done,
            thread: Some(thread),
        }
    }
}
impl Drop for Delivery {
    fn drop(&mut self) {
        let _ = self.done.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
