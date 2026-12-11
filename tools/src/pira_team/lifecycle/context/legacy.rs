//! Read-only evidence from writers predating explicit admission markers.
use super::*;

fn admitted_attempt(attempt: &Value) -> bool {
    let Some(logs) = attempt["logs"].as_str().map(Path::new) else {
        return false;
    };
    attempt.get("error").is_none()
        && attempt["candidate"].as_str().map(Path::new) == Some(&logs.join("candidate.txt"))
        && matches!(
            attempt["status"].as_str(),
            Some("validated" | "invalid" | "checkpoint_validated")
        )
}

// The old writer limited each wire frame, not the lifetime of a conversation.
// A missing or torn optional outgoing tail cannot prove non-delivery.
fn scan(
    path: &Path,
    optional: bool,
    through: Option<u64>,
    mut visit: impl FnMut(std::ops::Range<u64>, Value) -> Option<()>,
) -> Option<bool> {
    use std::io::{BufRead, BufReader};
    if optional
        && matches!(fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        return Some(false);
    }
    private_path(path, false).ok()?;
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut line = Vec::new();
    let mut offset = 0;
    loop {
        if through == Some(offset) {
            return Some(true);
        }
        line.clear();
        let n = (&mut reader)
            .take(MAX_METADATA_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .ok()?;
        if n == 0 {
            return through.is_none().then_some(true);
        }
        if n > MAX_METADATA_BYTES {
            return None;
        }
        if !line.ends_with(b"\n") {
            return optional.then_some(false);
        }
        let end = offset.checked_add(n as u64)?;
        if through.is_some_and(|limit| end > limit) {
            return None;
        }
        visit(offset..end, serde_json::from_slice(&line).ok()?)?;
        offset = end;
    }
}
fn input_matches(run: &Path, dir: &Path, file: &str, text: &str) -> Option<bool> {
    let file = File::open(storage::managed_path(run, &dir.join(file)).ok()?).ok()?;
    let mut bytes = Vec::new();
    file.take(text.len() as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes == text.as_bytes())
}

pub(super) fn revision(run: &Path, manifest: &Value) -> Disposition {
    use Disposition::*;
    let Some(list) = manifest["attempts"].as_array().filter(|a| !a.is_empty()) else {
        return Unknown;
    };
    let mut suffix = PathBuf::new();
    let mut children = std::collections::BTreeSet::new();
    for (i, entry) in list.iter().enumerate() {
        if i > 0 {
            match list[i - 1]["status"].as_str() {
                Some("checkpoint_validated") => suffix.push("implementation"),
                Some("invalid") => suffix.push("repair"),
                _ => return Unknown,
            }
        }
        let last = i + 1 == list.len();
        let decision =
            attempt(run, manifest, entry, &suffix, last, &mut children).unwrap_or(Unknown);
        if last {
            return match (decision, i > 0) {
                (Unknown, true) => UnknownAfterAdmission,
                (Unsent, true) => Admitted,
                _ => decision,
            };
        }
        // An internal successor requires a genuinely admitted predecessor.
        // Do not use a contradictory earlier record to supply even defaults.
        if decision != Admitted {
            return Unknown;
        }
    }
    Unknown
}

#[derive(PartialEq)]
enum Boundary {
    BeforeBackend,
    SpawnFailed,
    Rpc,
}

fn process_boundary(
    run: &Path,
    dir: &Path,
    manifest: &Value,
    entry: &Value,
    last: bool,
    children: &mut std::collections::BTreeSet<(u32, u64)>,
) -> Option<Boundary> {
    let startup = &manifest["startup"];
    if startup["revision"] != manifest["revision"]
        || startup["logs"] != manifest["logs"]
        || startup["processes_prepared"] != true
        || entry["processes_prepared"] != true
    {
        return None;
    }
    let identity = |v: &Value, role| crate::subteam::recorded_identity(v, role).ok();
    let launcher = identity(startup, "launcher")?;
    let record = |name| read_json(&run.join(dir).join(name)).ok();
    let schema = record("schema-process.json")?;
    let backend = record("backend-process.json")?;
    if identity(&schema, "launcher") != Some(launcher)
        || identity(&backend, "launcher") != Some(launcher)
        || schema["state"] != "bound"
        || schema.get("rpc_ready").is_some()
    {
        return None;
    }
    let child = identity(&schema, "backend")?;
    if child == launcher || child.1 < launcher.1 || !children.insert(child) {
        return None;
    }
    let boundary = match backend["state"].as_str()? {
        "bound" => {
            let peer = identity(&backend, "backend")?;
            if backend["rpc_ready"] != true
                || !children.insert(peer)
                || peer == child
                || peer == launcher
                || peer.1 < child.1
            {
                return None;
            }
            Boundary::Rpc
        }
        state @ ("not_started" | "not_spawned") => {
            if [
                "backend_pid",
                "backend_birth",
                "rpc_ready",
                "backend_job",
                "backend_job_session",
            ]
            .iter()
            .any(|k| backend.get(*k).is_some())
            {
                return None;
            }
            if state == "not_started" {
                Boundary::BeforeBackend
            } else {
                Boundary::SpawnFailed
            }
        }
        _ => return None,
    };
    // runtime.json describes only the most recent binding, never an earlier
    // attempt. When it names this attempt, it must agree in both roles.
    let runtime = run.join("runtime.json");
    if !matches!(fs::symlink_metadata(&runtime), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        let binding = read_json(&runtime).ok()?;
        let revision = binding["revision"].as_u64()?;
        if last
            && (revision < manifest["revision"].as_u64()?
                || (binding["revision"] == manifest["revision"]
                    && binding["attempt_logs"] != entry["logs"]))
        {
            return None;
        }
        if binding["revision"] == manifest["revision"]
            && binding["attempt_logs"] == entry["logs"]
            && (boundary != Boundary::Rpc
                || [
                    "launcher_pid",
                    "launcher_birth",
                    "backend_pid",
                    "backend_birth",
                    "backend_job",
                    "backend_job_session",
                ]
                .iter()
                .any(|k| binding[*k] != backend[*k]))
        {
            return None;
        }
    }
    Some(boundary)
}

// Collect compatible facts first. A positive witness never short-circuits a
// contradictory process binding, RPC frame, or terminal outcome.
fn attempt(
    run: &Path,
    m: &Value,
    a: &Value,
    suffix: &Path,
    last: bool,
    children: &mut std::collections::BTreeSet<(u32, u64)>,
) -> Option<Disposition> {
    use Disposition::*;
    let n = m["revision"].as_u64()?;
    let revision_dir = if n == 1 {
        PathBuf::new()
    } else {
        PathBuf::from(format!("revisions/{n:06}"))
    };
    let base = Path::new(m["logs"].as_str()?);
    let run_id = m["run_id"].as_str()?;
    if run.file_name()?.to_str()? != run_id
        || !base.ends_with(Path::new(run_id).join(&revision_dir))
    {
        return None;
    }
    let expected = base.join(suffix);
    if Path::new(a["logs"].as_str()?) != expected {
        return None;
    }
    let dir = revision_dir.join(suffix);
    let mut parent = run.to_owned();
    for c in &dir {
        parent.push(c);
        private_path(&parent, true).ok()?;
    }
    let repair = suffix.ends_with("repair");
    if last && (m["stage"] != a["stage"] || m["repairs"] != u64::from(repair)) {
        return None;
    }
    let phase_path = storage::managed_path(run, &dir.join("phase.md")).ok()?;
    let mut phase_text = String::new();
    File::open(phase_path)
        .ok()?
        .take(MAX_METADATA_BYTES as u64 + 1)
        .read_to_string(&mut phase_text)
        .ok()?;
    if phase_text.len() > MAX_METADATA_BYTES {
        return None;
    }
    let disk_contract = phase_contract(&phase_text, m, &expected, a, repair);
    let phase = m["phase_instructions"].as_str() == Some(&phase_text);
    let candidate = admitted_attempt(a);
    if let Some(path) = a.get("candidate") {
        if path.as_str().map(Path::new) != Some(&expected.join("candidate.txt")) {
            return None;
        }
        private_path(&run.join(&dir).join("candidate.txt"), false).ok()?;
    }
    if matches!(
        a["status"].as_str(),
        Some("checkpoint_validated" | "invalid" | "validated")
    ) && !candidate
    {
        return None;
    }
    let failure = a["error"].as_str().filter(|_| {
        last && m["status"] == "failed" && a["status"] == "failed" && a["error"] == m["error"]
    });
    let boundary = process_boundary(run, &dir, m, a, last, children)?;
    if boundary != Boundary::Rpc {
        let files = ["stderr.log", "requests.jsonl", "events.jsonl"]
            .map(|k| fs::symlink_metadata(run.join(&dir).join(k)));
        let error = failure?;
        let physical = match boundary {
            Boundary::BeforeBackend => {
                ((error.starts_with("native schema generation failed (")
                    && error.ends_with("); see backend-check.log"))
                    || (error.starts_with("unsupported Codex backend: ")
                        && error.ends_with("No model call was started by this preflight.")))
                    && files
                        .iter()
                        .all(|v| matches!(v, Err(e) if e.kind()==std::io::ErrorKind::NotFound))
            }
            Boundary::SpawnFailed => {
                error.starts_with("launch codex: ")
                    && files
                        .iter()
                        .all(|v| v.as_ref().is_ok_and(|f| f.is_file() && f.len() == 0))
            }
            _ => false,
        };
        let no_turn = a.get("candidate").is_none()
            && a.get("usage").is_none()
            && matches!(fs::symlink_metadata(run.join(&dir).join("candidate.txt")), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
        return (physical && disk_contract.is_some() && !phase && no_turn).then_some(Unsent);
    }
    private_path(&run.join(&dir).join("stderr.log"), false).ok()?;
    let thread = m["thread_id"].as_str().filter(|s| !s.is_empty())?;
    let method = if n == 1 && suffix.as_os_str().is_empty() {
        "thread/start"
    } else {
        "thread/resume"
    };
    let requests = Requests::read(&run.join(&dir), m, a, method, thread, &phase_text)?;
    let saved = m["phase_instructions"].as_str();
    let saved_contract = saved.and_then(|text| phase_contract(text, m, &expected, a, repair));
    let injected = requests.phase.as_deref();
    // Bind assignments by their embedded handoff. Two sources naming this
    // attempt must agree. A misplaced file cannot authorize anything: use
    // the independently identical sent and published assignment, if present.
    let (phase_text, contract) = match (disk_contract, saved_contract) {
        (Some(_), Some(_)) if !phase => return None,
        (Some(contract), _) => (phase_text.as_str(), contract),
        (None, Some(contract)) if injected.is_some() && injected == saved => (saved?, contract),
        _ => return None,
    };
    let phase = saved == Some(phase_text);
    if injected.is_some_and(|v| v != phase_text) {
        return None;
    }
    let (wire, read) = requests.exchange(&run.join(&dir), m, method, thread, repair, failure)?;
    let stopped = failure.is_some_and(|e| {
        legacy_preflight_refused(
            run,
            &dir,
            m,
            thread,
            e,
            n > 1 && suffix.as_os_str().is_empty(),
            &read,
        )
    });
    let rejected = [a.get("error"), last.then(|| m.get("error")).flatten()]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|e| {
            e == format!(
                "Codex did not confirm {}/approval-never exact caller permissions",
                m["sandbox"].as_str().unwrap_or("")
            ) || matches!(
                e,
                "Codex resumed a different thread" | "missing Codex thread ID"
            ) || e.starts_with(&format!("Codex {method}: "))
        });
    match (stopped, wire) {
        (true, Wire::NoExecution)
            if !phase
                && a["usage"].is_null()
                && a["candidate"].is_string()
                && input_matches(run, &dir, "candidate.txt", "")?
                && input_matches(run, &dir, "controls.jsonl", "")? =>
        {
            Some(Unsent)
        }
        (
            false,
            Wire::Confirmed {
                progressed,
                completed,
            },
        ) if !rejected
            && (candidate || phase || progressed)
            && contract["execution_permissions"] == m["execution_permissions"]
            && (!candidate || completed) =>
        {
            Some(Admitted)
        }
        _ => None,
    }
}

enum Wire {
    NoExecution,
    Unconfirmed,
    Confirmed { progressed: bool, completed: bool },
}

fn initialize(req: &Value) -> bool {
    req["method"] == "initialize"
        && req["id"] == 1
        && req.get("error").is_none()
        && req.get("result").is_none()
        && req["params"]["clientInfo"]["name"] == "pira_team"
        && req["params"]["clientInfo"]["version"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        && req["params"]["capabilities"]["experimentalApi"] == true
}

#[derive(Default)]
struct Requests {
    controls: std::collections::BTreeMap<u64, Mutation>,
    reads: std::collections::BTreeMap<u64, u64>,
    refusal: Option<Value>,
    last_id: u64,
    frames: usize,
    complete: bool,
    execution: Option<u64>,
    kickoff: Option<u64>,
    native_phase: bool,
    phase: Option<String>,
    // Only pre-admission reads can establish an already engaged native goal.
    last_read: Option<u64>,
    first_read: bool,
}

#[derive(Default)]
struct Preflight {
    init: bool,
    changed: bool,
    reply: Option<Value>,
    other: bool,
    frames: usize,
}

// The frozen writer retained the mutation's request ID and incoming byte
// boundary before enqueue. Its accepted receipt adds an independent copy of
// the native reply. Neither a bare turn notification nor an outgoing intention
// establishes which goal was pending.
#[derive(PartialEq)]
enum MutationPhase {
    AwaitRead,
    Read,
    Pending,
    Accepted,
    Fresh,
}

struct Mutation {
    phase: MutationPhase,
    record: Value,
    id: u64,
    offset: u64,
    cold: bool,
    accepted: bool,
    may_activate: bool,
}
impl Mutation {
    fn archive(dir: &Path, m: &Value, a: &Value) -> Option<std::collections::BTreeMap<u64, Self>> {
        let mut records = std::collections::BTreeMap::new();
        let scoped = |r: &Value| r["logs"] == a["logs"] && r["revision"] == m["revision"];
        // controls.jsonl contains live outcomes. Latest can replace that receipt
        // with a subsequent action; it cannot retarget an archived request ID.
        scan(&dir.join("controls.jsonl"), true, None, |_, row| {
            let r = &row["response"];
            if row["operation"] == "goal" && r["status"] == "accepted" {
                if !scoped(r)
                    || r["operation"] != "goal"
                    || r["run_id"] != m["run_id"]
                    || row["request_id"] != r["request_id"]
                {
                    return None;
                }
                let mutation = Self::new(r, false, true)?;
                if records.insert(mutation.id, mutation).is_some() {
                    return None;
                }
            }
            Some(())
        })?;
        for (r, accepted) in [
            (&m["goal_control_receipt"], true),
            (&m["goal_control_pending"], false),
        ] {
            if !scoped(r) || accepted && r["status"] != "accepted" {
                continue;
            }
            if accepted && (r["operation"] != "goal" || r["run_id"] != m["run_id"]) {
                return None;
            }
            if !accepted && r["native_live"] != true {
                continue;
            }
            let id = r["request_id"].as_u64()?;
            if let Some(audit) = records.get(&id) {
                if audit.record != *r {
                    return None;
                }
            } else {
                records.insert(
                    id,
                    Self::new(r, accepted && m["native_goal_only"] == true, accepted)?,
                );
            }
        }
        Some(records)
    }

    // The live loop records the end of the reply it handled. Another control
    // can allocate an ID before that reply; only cold startup is synchronous.
    // Index just the needed IDs before comparing the optional outgoing stream.
    fn read_ids(
        dir: &Path,
        controls: &std::collections::BTreeMap<u64, Self>,
    ) -> Option<std::collections::BTreeMap<u64, u64>> {
        let mut reads = std::collections::BTreeMap::new();
        let mut ends = std::collections::BTreeMap::new();
        for c in controls.values() {
            if c.cold {
                reads.insert(c.id - 1, c.id);
            } else if ends.insert(c.offset, c.id).is_some() {
                return None;
            }
        }
        if let Some((&last, _)) = ends.last_key_value() {
            scan(&dir.join("events.jsonl"), false, Some(last), |frame, v| {
                if let Some(control) = ends.remove(&frame.end) {
                    let read = v["id"].as_u64()?;
                    // Live goal controls are serialized, unlike tier/steer.
                    if read >= control
                        || controls
                            .range(..control)
                            .next_back()
                            .is_some_and(|(prior, _)| read <= *prior)
                        || reads.insert(read, control).is_some()
                    {
                        return None;
                    }
                }
                Some(())
            })?;
        }
        ends.is_empty().then_some(reads)
    }

    fn new(record: &Value, cold: bool, accepted: bool) -> Option<Self> {
        if !matches!(
            record["action"].as_str(),
            Some("set" | "edit" | "resume" | "clear" | "pause")
        ) {
            return None;
        }
        let id = record["request_id"]
            .as_u64()
            .filter(|id| (2..=u64::MAX - 2).contains(id))?;
        Some(Self {
            may_activate: matches!(record["action"].as_str(), Some("set" | "edit" | "resume")),
            phase: MutationPhase::AwaitRead,
            record: record.clone(),
            id,
            offset: record["events_offset"].as_u64()?,
            accepted,
            cold,
        })
    }

    fn validate_send(&self, name: &str, params: &Value, thread: &str) -> Option<()> {
        let objective = if self.accepted {
            &self.record["goal"]["objective"]
        } else {
            &self.record["objective"]
        };
        let mut expected = json!({"threadId": thread, "origin":"automatic"});
        let method = match self.record["action"].as_str()? {
            "clear" => "thread/goal/clear",
            "set" | "edit" => {
                let sent = params["objective"].as_str()?;
                if Some(sent.trim()) != objective.as_str() {
                    return None;
                }
                expected["objective"] = json!(sent);
                if self.cold && self.record["action"] == "set" {
                    expected["status"] = json!("active");
                }
                "thread/goal/set"
            }
            action => {
                expected["status"] = json!(if action == "resume" {
                    "active"
                } else {
                    "paused"
                });
                "thread/goal/set"
            }
        };
        (name == method && params == &expected).then_some(())
    }

    fn reply(&mut self, id: u64, result: &Value, thread: &str) -> Option<()> {
        use MutationPhase::*;
        if id == self.id {
            if self.phase != Pending
                || !self.accepted
                || result != &self.record["native"]
                || if self.record["action"] == "clear" {
                    result["cleared"] != true || !self.record["goal"].is_null()
                } else {
                    crate::harness::codex::goal::snapshot(result, thread).ok()?
                        != self.record["goal"]
                }
            {
                return None;
            }
            self.phase = Accepted;
        } else if self.cold && id == self.id + 1 {
            if self.phase != Accepted
                || crate::harness::codex::goal::snapshot(result, thread).ok()?["status"] != "active"
            {
                return None;
            }
            self.phase = Fresh;
        }
        Some(())
    }
}

// There is exactly one supervised turn. Retired ids are the sole exception
// to the exclusive-owner check: the old peer can repeat their notifications.
#[derive(Default)]
struct Turns {
    active: Option<String>,
    retired: std::collections::BTreeSet<String>,
    completed: bool,
}
impl Turns {
    fn start(&mut self, id: &str, native: bool) -> Option<()> {
        if self.retired.contains(id) {
            return None;
        }
        if self.active.is_some() || !self.retired.is_empty() && !(native && self.completed) {
            return None;
        }
        self.active = Some(id.into());
        self.completed = false;
        Some(())
    }

    fn finish(&mut self, turn: &Value) -> Option<()> {
        let id = turn["id"].as_str()?;
        if self.retired.contains(id) {
            return Some(());
        }
        if self.active.as_deref() != Some(id) {
            return None;
        }
        self.retired.insert(self.active.take()?);
        self.completed = turn["status"] == "completed" && turn["error"].is_null();
        Some(())
    }
}

// Startup is synchronous. Once admitted, ordinary control ACKs don't establish
// admission or own a turn. Only the kickoff and scoped mutation remain relevant;
// a permanently unanswered control therefore consumes no accumulating space.
#[derive(Default)]
struct ReplyIds {
    startup: u64,
    kickoff: Option<u64>,
}
impl ReplyIds {
    fn observe(&mut self, id: u64, admitted: bool) -> Option<()> {
        if id <= self.startup || self.kickoff == Some(id) {
            return None;
        }
        if !admitted {
            if Some(id) != self.startup.checked_add(1) {
                return None;
            }
            self.startup = id;
        }
        Some(())
    }
}

impl Requests {
    fn read(
        dir: &Path,
        m: &Value,
        a: &Value,
        method: &str,
        thread: &str,
        disk_phase: &str,
    ) -> Option<Self> {
        let controls = Mutation::archive(dir, m, a)?;
        let mut out = Self {
            reads: Mutation::read_ids(dir, &controls)?,
            controls,
            ..Self::default()
        };
        out.complete = scan(&dir.join("requests.jsonl"), true, None, |_, v| {
            if out.refusal.is_some() {
                return None;
            }
            if v.get("method").is_none() {
                let id = v.get("id")?;
                if !(id.is_string() || id.is_number())
                    || v != json!({"id":id, "error":{
                    "code":-32601, "message":"unexpected request refused by coding-worker launcher"}})
                {
                    return None;
                }
                out.refusal = Some(id.clone());
                return Some(());
            }
            let name = v["method"].as_str()?;
            out.frames += 1;
            if out.frames == 1 && !initialize(&v) || out.frames == 2 && name != "initialized" {
                return None;
            }
            if name == "initialized" {
                return (out.frames == 2 && v == json!({"method":"initialized"})).then_some(());
            }
            let id = v["id"].as_u64()?;
            if id != out.last_id + 1 {
                return None;
            }
            out.last_id = id;
            let p = &v["params"];
            if out.reads.contains_key(&id)
                && v != json!({"id":id,"method":"thread/goal/get","params":{"threadId":thread}})
            {
                return None;
            }
            for (_, control) in out
                .controls
                .range(id.saturating_sub(1)..=id.saturating_add(1))
            {
                if id == control.id {
                    control.validate_send(name, p, thread)?;
                } else if control.cold && id == control.id + 1 {
                    if name != "thread/goal/get" || p != &json!({"threadId":thread}) {
                        return None;
                    }
                }
            }
            match name {
                "thread/start" | "thread/resume" => {
                    out.native_phase = !disk_phase.is_empty()
                        && p["baseInstructions"].as_str()?.ends_with(disk_phase);
                    if out.execution.replace(id).is_some()
                        || name != method
                        || p["model"] != m["model"]
                        || p["approvalPolicy"] != "never"
                        || p["sandbox"] != m["sandbox"]
                        || method == "thread/resume" && p["threadId"] != thread
                    {
                        return None;
                    }
                }
                "thread/goal/get" if out.execution.is_none() => {
                    if p != &json!({"threadId":thread}) {
                        return None;
                    }
                    out.first_read |= id == 2;
                    out.last_read = Some(id);
                }
                "thread/inject_items" | "turn/start" => {
                    if out.execution.is_none() || p["threadId"] != thread || out.kickoff.is_some() {
                        return None;
                    }
                    if name == "thread/inject_items" {
                        if out
                            .phase
                            .replace(p["items"][0]["content"][0]["text"].as_str()?.into())
                            .is_some()
                        {
                            return None;
                        }
                    } else {
                        if p["sandboxPolicy"] != m["execution_permissions"]["sandbox_policy"]
                            || p["approvalPolicy"] != "never"
                            || p["model"] != m["model"]
                            || p["effort"] != m["effort"]
                        {
                            return None;
                        }
                        out.kickoff = Some(id);
                    }
                }
                _ => {}
            }
            Some(())
        })?;
        Some(out)
    }

    fn exchange(
        mut self,
        dir: &Path,
        m: &Value,
        method: &str,
        thread: &str,
        repair: bool,
        failure: Option<&str>,
    ) -> Option<(Wire, Preflight)> {
        let mut read = Preflight::default();
        let mut ack = None;
        let mut refused = false;
        let mut prior_error = false;
        let mut ids = ReplyIds::default();
        let mut turn = Turns::default();
        let mut native_goal = false;
        let mut successor_expected = false;
        let mut provisional = None;
        let mut terminal_refusal = false;
        let mut live_pending = None;
        let mut cold_fresh = None;
        let offsets: std::collections::BTreeMap<_, _> =
            self.controls.values().map(|c| (c.offset, c.id)).collect();
        if offsets.len() != self.controls.len() {
            return None;
        }
        scan(&dir.join("events.jsonl"), false, None, |frame, v| {
            if terminal_refusal {
                return None;
            }
            if let Some(c) = offsets
                .get(&frame.start)
                .and_then(|id| self.controls.get_mut(id))
                && c.phase == MutationPhase::Read
                && (c.accepted || c.id <= self.last_id)
            {
                c.phase = MutationPhase::Pending;
                if !c.cold && c.may_activate {
                    if live_pending.replace(c.id).is_some() {
                        return None;
                    }
                }
            }
            read.frames += 1;
            if let Some(name) = v.get("method") {
                if let Some(id) = v.get("id") {
                    terminal_refusal = name.is_string()
                        && self.complete
                        && self.refusal.as_ref() == Some(id)
                        && turn.active.is_some()
                        && failure == Some("unexpected approval/tool request refused")
                        && v.get("error").is_none()
                        && v.get("result").is_none();
                    return terminal_refusal.then_some(());
                }
                let p = &v["params"];
                if p["threadId"] == thread {
                    match name.as_str()? {
                        "turn/started" => {
                            let id = p["turn"]["id"].as_str()?;
                            if turn.retired.contains(id) || turn.active.as_deref() == Some(id) {
                                return Some(());
                            }
                            if !native_goal
                                && turn.retired.is_empty()
                                && turn.active.is_none()
                                && ack.is_some()
                                && ids.kickoff.is_none()
                            {
                                // A queued notification does not own an ordinary turn.
                                if provisional.as_deref().is_some_and(|prior| prior != id) {
                                    return None;
                                }
                                provisional = Some(id.to_owned());
                                return Some(());
                            }
                            if !(native_goal
                                || !turn.retired.is_empty()
                                    && (successor_expected || live_pending.is_some()))
                            {
                                return None;
                            }
                            turn.start(id, true)?;
                            successor_expected = true;
                        }
                        "turn/completed" => turn.finish(&p["turn"])?,
                        "thread/goal/updated" if ack.is_some() => {
                            successor_expected |= crate::harness::codex::goal::snapshot(p, thread)
                                .ok()?["status"]
                                == "active";
                        }
                        "thread/goal/updated" | "thread/goal/cleared"
                            if read.init && read.reply.is_none() =>
                        {
                            read.changed = true;
                            return Some(());
                        }
                        _ => {}
                    }
                }
                read.other = true;
                return Some(());
            }
            let id = v["id"].as_u64()?;
            ids.observe(id, ack.is_some())?;
            if v.get("result").is_some() == v.get("error").is_some()
                || self.complete && id > self.last_id
            {
                return None;
            }
            let result = &v["result"];
            if let Some(owner) = self.reads.get(&id) {
                let c = self.controls.get(owner)?;
                if c.phase != MutationPhase::AwaitRead {
                    return None;
                }
                if !c.cold {
                    let admission = if native_goal { ack? } else { ids.kickoff? };
                    if frame.end != c.offset
                        || id <= admission
                        || self
                            .controls
                            .range(..owner)
                            .next_back()
                            .is_some_and(|(_, prior)| {
                                !matches!(
                                    prior.phase,
                                    MutationPhase::Accepted | MutationPhase::Fresh
                                )
                            })
                    {
                        return None;
                    }
                }
                let c = self.controls.get_mut(owner)?;
                c.may_activate |= crate::harness::codex::goal::snapshot(result, thread).ok()?["status"]
                    == "active";
                c.phase = MutationPhase::Read;
            }
            for (_, c) in self
                .controls
                .range_mut(id.saturating_sub(1)..=id.saturating_add(1))
            {
                c.reply(id, result, thread)?;
                if !c.cold && id == c.id {
                    if live_pending == Some(id) {
                        live_pending = None;
                    }
                    successor_expected |= c.record["goal"]["status"] == "active";
                }
                if c.phase == MutationPhase::Fresh {
                    cold_fresh = Some(c.id + 1);
                }
            }
            if id == 1 {
                read.init = result.is_object() && !read.other && !read.changed;
            }
            if ack.is_none()
                && (Some(id) == self.last_read
                    || cold_fresh == Some(id)
                    || id == 2
                        && (self.first_read
                            || !self.complete && id > self.last_id && result.get("goal").is_some()))
            {
                let goal = crate::harness::codex::goal::snapshot(result, thread);
                native_goal = goal.as_ref().is_ok_and(|g| g["status"] == "active");
                refused |= goal.is_err()
                    || id == 2 && read.changed
                    || native_goal && (m["goal_resume_safe"] != true || repair);
                if id == 2 {
                    read.reply = Some(v.clone());
                }
            } else if id != 1 {
                read.other = true;
            }
            let native_shape = result.get("thread").is_some()
                && (result.get("approvalPolicy").is_some() || result.get("sandbox").is_some());
            if self.execution == Some(id) || !self.complete && id > self.last_id && native_shape {
                // A missing outgoing tail has no request ID to trust. Infer the
                // synchronous next reply only from the complete startup exchange.
                let dispatch = match self.execution {
                    Some(sent) => sent,
                    None if m["native_goal_only"] == true => cold_fresh? + 1,
                    None => 2 + u64::from(read.reply.is_some()),
                };
                if id != dispatch
                    || ack.replace(id).is_some()
                    || self.execution.is_some()
                        && (native_goal != self.native_phase
                            || native_goal && (self.phase.is_some() || self.kickoff.is_some()))
                    || refused
                    || prior_error
                    || !read.init
                    || id < 2
                    || method == "thread/start" && id != 2
                    || method == "thread/resume" && id > 2 && read.reply.is_none()
                    || result["thread"]["id"] != thread
                    || result["approvalPolicy"] != "never"
                    || m["execution_permissions"]["approval_policy"] != "never"
                    || !m["execution_permissions"]["sandbox_policy"].is_object()
                    || result["sandbox"] != m["execution_permissions"]["sandbox_policy"]
                {
                    return None;
                }
            } else if ack.is_some()
                && (self.kickoff == Some(id)
                    || !self.complete && id > self.last_id && result["turn"]["id"].is_string())
            {
                if native_goal || ids.kickoff.replace(id).is_some() {
                    return None;
                }
                if let Some(turn_id) = result["turn"]["id"].as_str() {
                    if provisional.take().is_some_and(|p| p != turn_id) {
                        return None;
                    }
                    turn.start(turn_id, false)?;
                }
            } else if self.execution.is_some_and(|n| id > n) && ack.is_none() {
                return None;
            }
            prior_error |= v.get("error").is_some();
            Some(())
        })?;
        if provisional.is_some()
            || self.refusal.is_some() != terminal_refusal
            || (failure == Some("unexpected approval/tool request refused")) != terminal_refusal
        {
            return None;
        }
        if self.controls.values().any(|c| {
            c.accepted && !matches!(c.phase, MutationPhase::Accepted | MutationPhase::Fresh)
        }) {
            return None;
        }
        read.other |= !self.complete
            || !matches!(
                (self.frames, self.first_read, read.init),
                (1, false, false) | (3, true, true)
            );
        let wire = if ack.is_some() {
            Wire::Confirmed {
                progressed: self.kickoff.is_some() || self.phase.is_some(),
                completed: turn.completed,
            }
        } else if self.execution.is_some() || !self.complete {
            Wire::Unconfirmed
        } else {
            Wire::NoExecution
        };
        Some((wire, read))
    }
}

// Each phase contains the old writer's assignment. Unlike its published
// copy in latest, this file is scoped to one attempt, including past stages.
fn phase_contract(
    text: &str,
    manifest: &Value,
    expected: &Path,
    entry: &Value,
    repair: bool,
) -> Option<Value> {
    let stage = if repair { expected.parent()? } else { expected };
    let contract = artifact::Contract::restore(&manifest["contract"]).ok()?;
    let draft = if entry["stage"] == "review" {
        REVIEW_CHECKPOINT_NAME
    } else {
        contract.handoff_name()
    };
    let handoff = stage.join("artifacts").join(format!(
        ".{}-{draft}",
        if repair { "repair" } else { "draft" }
    ));
    let mut rows = text
        .lines()
        .filter(|line| line.starts_with('{'))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|v| {
            v["handoff_path"].as_str().map(Path::new) == Some(&handoff)
                && v["stage"] == entry["stage"]
        });
    let row = rows.next()?;
    rows.next().is_none().then_some(row)
}

// Match only the short startup exchange that 1742dc1 could have stopped in.
// Consume both complete journals: a matching prefix with later RPC activity
// is not a refusal. Other historical shapes require explicit recovery.
fn legacy_preflight_refused(
    run: &Path,
    dir: &Path,
    manifest: &Value,
    thread: &str,
    error: &str,
    first_resume: bool,
    read: &Preflight,
) -> bool {
    if read.other {
        return false;
    }
    if !read.init {
        return read.frames == 0
            && error
                == "native Codex strict-config stdio initialization failed: app-server closed stdout; inspect stderr.log and update Codex/Team to compatible builds. This is separate from the interactive shared daemon";
    }
    let changed = read.changed;
    let read_error = if manifest["native_goal_only"] == true {
        error.strip_prefix("native goal mutation not sent: state read failed before activation: ")
    } else {
        Some(error)
    };
    let Some(v) = &read.reply else {
        if first_resume
            && !changed
            && manifest["native_goal_only"] == true
            && manifest["goal_resume_safe"] == true
            && read_error
                == Some(
                    "native RPC acknowledgement deadline exceeded; delivery outcome unknown; do not blindly retry",
                )
        {
            // Only the scoped read timed out: complete journals and empty
            // candidate were checked by the caller. No mutation receipt may
            // contradict that exact first-read outcome.
            return ["goal_control_pending", "goal_control_receipt"]
                .iter()
                .all(|k| manifest[*k]["revision"] != manifest["revision"]);
        }
        // The cleared proposal, EOF and restored task before phase publication
        // corroborate the old ordinary preflight's rollback.
        return first_resume
            && !changed
            && read_error == Some("app-server closed stdout")
            && manifest["stage"].is_null()
            && manifest["repairs"] == 0
            && manifest["native_goal_only"] == false
            && manifest["goal_resume_safe"].is_boolean()
            && manifest["task"]
                .as_str()
                .is_some_and(|t| input_matches(run, dir, "task.txt", t) == Some(false))
            && manifest["phase_instructions"].is_string();
    };
    if let Some(err) = v.get("error") {
        return v.get("result").is_none()
            && err["code"].is_i64()
            && err["message"].is_string()
            && read_error.is_some_and(|e| e == format!("Codex thread/goal/get: {err}"));
    }
    let Some(goal) = v["result"].get("goal") else {
        return false;
    };
    if !(goal.is_null() || goal.is_object()) {
        return false;
    }
    if changed {
        return read_error
            == Some(
                "native Goal changed during pre-resume state read; no model work started; retry taskless resume",
            );
    }
    match crate::harness::codex::goal::snapshot(&v["result"], thread) {
        Err(reason) => read_error == Some(reason.as_str()),
        Ok(g) => {
            g["status"] == "active"
                && (manifest["goal_resume_safe"] == false || manifest["repairs"] == 1)
                && error
                    == "active native goal cannot resume with replacement task, changed policy/profile/permissions, or another phase; native resume can execute before task injection; no model work started"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ReplyIds;

    #[test]
    fn control_ack_hole_does_not_accumulate_post_admission_ids() {
        let mut ids = ReplyIds::default();
        for id in 1..=3 {
            assert!(ids.observe(id, false).is_some());
        }
        ids.kickoff = Some(4);
        // Control 5 never answered. These replies have no admission meaning.
        for id in 6..100_006 {
            assert!(ids.observe(id, true).is_some());
        }
        assert_eq!((ids.startup, ids.kickoff), (3, Some(4)));
        assert!(ids.observe(3, true).is_none());
        assert!(ids.observe(4, true).is_none());
    }
}
