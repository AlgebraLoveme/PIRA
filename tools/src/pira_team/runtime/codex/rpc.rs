//! Codex RPC admission, response matching and turn-bound evidence.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Worker,
    MetadataOnly,
}

fn goal_mutation(method: &str) -> bool {
    matches!(method, "thread/goal/set" | "thread/goal/clear")
}

pub(super) enum StartupEvidence<'a> {
    Reply(&'a Value),
    NativeWork,
}

#[derive(Default)]
struct ResumeActivity {
    thread: String,
    after: u64,
    reply_after: u64,
    reply_status: Option<(std::ops::Range<u64>, ThreadStatus)>,
    // Remember ended turns: duplicate starts cannot resurrect terminal work.
    running: std::collections::HashSet<String>,
    ended: std::collections::HashSet<String>,
    thread_active: bool,
    saw_start: bool,
    last: Option<&'static str>,
    unrelated: bool,
}

impl ResumeActivity {
    fn active(&self) -> bool {
        self.thread_active || !self.running.is_empty()
    }

    fn observe(&mut self, value: &Value) {
        let p = &value["params"];
        if value.get("id").is_some() || p["threadId"].as_str() != Some(&self.thread) {
            self.unrelated = true;
            return;
        }
        let turn = p["turn"]["id"].as_str().filter(|id| {
            !id.is_empty()
                && p.get("turnId")
                    .is_none_or(|target| target.as_str() == Some(*id))
        });
        match (value["method"].as_str(), turn, p["turn"]["status"].as_str()) {
            (Some("turn/started"), Some(id), Some("inProgress")) => {
                if !self.ended.contains(id) {
                    self.saw_start = true;
                    self.running.insert(id.to_owned());
                    self.last = Some("matching turn started");
                }
            }
            (Some("turn/completed"), Some(id), Some("completed" | "interrupted" | "failed")) => {
                self.running.remove(id);
                self.ended.insert(id.to_owned());
                self.last = Some("matching turn terminal");
            }
            (Some("thread/status/changed"), _, _) => {
                if let Some(status) = ThreadStatus::parse(p["status"]["type"].as_str()) {
                    self.observe_status(status);
                }
            }
            (Some("item/completed"), _, _) => self.last = Some("matching item completion"),
            (Some("thread/tokenUsage/updated"), _, _) => self.last = Some("matching usage update"),
            (Some("thread/goal/updated" | "thread/goal/cleared"), _, _) => {
                self.last = Some("matching goal update")
            }
            _ => self.last = Some("unrecognized matching notification"),
        }
    }

    fn observe_status(&mut self, status: ThreadStatus) {
        self.thread_active = status == ThreadStatus::Active;
        self.last = Some(if self.thread_active {
            "matching thread active"
        } else {
            "matching thread inactive"
        });
    }

    fn last(&self) -> &'static str {
        self.last.unwrap_or(if self.unrelated {
            "unrelated activity only"
        } else {
            "silence"
        })
    }
}

pub(super) struct Rpc {
    resume: Option<ResumeActivity>,
    transport: Server,
    pending: std::ops::Range<u64>,
    pub(super) received_end: u64,
    pub(super) next_id: u64,
    pub(super) request_schema: Option<jsonschema::Validator>,
    pub(super) thread_id: Option<String>,
    pub(super) turn_id: Option<String>,
    pub(super) start_pending: Option<u64>,
    pub(super) text: Option<String>,
    pub(super) usage: Option<Value>,
    pub(super) dir: PathBuf,
    access: Access,
}

impl Rpc {
    fn new(
        transport: Server,
        request_schema: Option<jsonschema::Validator>,
        dir: &Path,
        access: Access,
    ) -> Self {
        Self {
            resume: None,
            transport,
            request_schema,
            dir: dir.to_owned(),
            access,
            pending: 0..0,
            received_end: 0,
            next_id: 1,
            thread_id: None,
            turn_id: None,
            start_pending: None,
            text: None,
            usage: None,
        }
    }
    pub(super) fn worker(attempt: Attempt, dir: &Path) -> (File, Endpoint, Self) {
        let rpc = Self::new(
            attempt.transport,
            attempt.request_schema,
            dir,
            Access::Worker,
        );
        (attempt.controls, attempt.endpoint, rpc)
    }

    pub(super) fn metadata(
        options: &Options,
        run: &Path,
        dir: &Path,
        handoff: &Path,
        node: Option<&Path>,
        attempt_gate: crate::subteam::AttemptGate,
        events: (mpsc::SyncSender<Event>, mpsc::Receiver<Event>),
        controls: mpsc::Receiver<Event>,
    ) -> Result<Self, String> {
        let launch = crate::harness::codex::metadata_launch(options, run, dir, handoff, node)?;
        let transport = Server::spawn(
            dir,
            attempt_gate,
            events,
            controls,
            crate::harness::Harness::Codex,
            launch.command,
        )?;
        Ok(Self::new(
            transport,
            launch.request_schema,
            dir,
            Access::MetadataOnly,
        ))
    }
    pub(super) fn terminate(&self) {
        self.transport.scope.terminate();
    }

    pub(super) fn close_input(&mut self) {
        self.transport.writer.take();
    }

    pub(super) fn shutdown(&mut self) {
        self.transport.shutdown();
    }

    pub(super) fn ingress_end(&self) -> u64 {
        self.transport.ingress.lock().unwrap().end
    }

    // Only a successfully confirmed resume survives into admitted supervision.
    // Use its on-pipe status at the original frame, not a status decoded from disk.
    pub(super) fn replayed_resume_status(
        &self,
        frame: &std::ops::Range<u64>,
    ) -> Option<ThreadStatus> {
        let (bound, status) = self.resume.as_ref()?.reply_status.as_ref()?;
        (bound == frame).then_some(*status)
    }

    pub(super) fn pending_range(&self) -> std::ops::Range<u64> {
        self.pending.clone()
    }

    pub(super) fn replay(
        &mut self,
        cursor: &mut std::ops::Range<u64>,
    ) -> Result<Option<Event>, String> {
        logged_event(&mut self.transport.event_log, cursor)
    }

    // Authenticated controls take priority over startup replay, then live events.
    // None means the queues drained without a transport fault.
    pub(super) fn next_event(&mut self) -> Result<Option<Event>, String> {
        if let Ok(control) = self.transport.controls.try_recv() {
            return Ok(Some(control));
        }
        if let Some(event) = logged_event(&mut self.transport.event_log, &mut self.pending)? {
            return Ok(Some(event));
        }
        match self
            .transport
            .events
            .recv_timeout(Duration::from_millis(100))
        {
            Ok(event) => Ok(Some(event)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(self
                .transport
                .fault
                .lock()
                .unwrap()
                .clone()
                .map(Event::Closed)),
            Err(_) => Err("app-server event channel closed".into()),
        }
    }

    // Even at the deadline, consume an acknowledgement already in the queue.
    pub(super) fn event_before(&self, deadline: Instant) -> Option<Event> {
        match self.transport.events.try_recv() {
            Ok(event) => Some(event),
            Err(_) if Instant::now() < deadline => self
                .transport
                .events
                .recv_timeout(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(100)),
                )
                .ok(),
            Err(_) => None,
        }
    }

    pub(super) fn initialized(&mut self) -> Result<(), String> {
        self.send(json!({"method":"initialized"}), None)
    }

    pub(super) fn refuse_server_request(&mut self, id: &Value) -> Result<(), String> {
        self.send(json!({"id":id,"error":{"code":-32601,"message":"unexpected request refused by coding-worker launcher"}}), None)
    }

    fn send(&mut self, value: Value, deadline: Option<Instant>) -> Result<(), String> {
        if self.access == Access::MetadataOnly
            && value["method"].as_str().is_some_and(|method| {
                !matches!(
                    method,
                    "initialize"
                        | "initialized"
                        | "thread/goal/get"
                        | "thread/goal/set"
                        | "thread/goal/clear"
                )
            })
        {
            return Err("credentialless metadata connection refuses execution RPC".into());
        }
        let control_id = if value["method"] == "turn/settings/update"
            || value["method"]
                .as_str()
                .is_some_and(|method| method.starts_with("thread/goal/"))
        {
            value["id"].as_u64()
        } else {
            None
        };
        let method = value["method"].as_str();
        let mutation = method.is_some_and(goal_mutation);
        let resume = method == Some("thread/resume");
        let resume_target = if resume {
            Some(
                value["params"]["threadId"]
                    .as_str()
                    .ok_or("missing resume thread")?
                    .to_owned(),
            )
        } else {
            None
        };
        let injection = method == Some("thread/inject_items");
        let ingress = self.transport.ingress.clone();
        let mut dispatch_guard = None;
        self.transport.enqueue(value, control_id, || {
            // Order registration with actual writer enqueue, not schema validation
            // or return from the post-enqueue callback.
            if let Some(thread) = resume_target {
                let mut ordered = ingress.lock().unwrap();
                let after = ordered.end;
                ordered.cutoff = deadline.map(|d| (d, after));
                self.resume = Some(ResumeActivity {
                    thread,
                    after,
                    reply_after: after,
                    ..Default::default()
                });
                dispatch_guard = Some(ordered);
            } else if injection && let Some(activity) = self.resume.as_mut() {
                let ordered = ingress.lock().unwrap();
                activity.reply_after = ordered.end;
                dispatch_guard = Some(ordered);
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(if resume {
                    "thread/resume deadline expired before writer enqueue"
                } else {
                    "goal mutation not sent: deadline expired before writer enqueue"
                }
                .into());
            }
            if mutation && crate::CANCELLED.load(Ordering::SeqCst) {
                return Err("goal mutation not sent: owner cancelled before writer enqueue".into());
            }
            Ok(())
        })
    }
    fn enqueue_validated(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<u64, String> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"id":id,"method":method,"params":params});
        let schema = self
            .request_schema
            .as_ref()
            .ok_or("native harness does not support Codex RPC")?;
        crate::harness::codex::validate_request(schema, &request)?;
        if goal_mutation(method) && crate::CANCELLED.load(Ordering::SeqCst) {
            return Err("goal mutation not sent: owner cancelled before enqueue".into());
        }
        self.send(request, deadline)?;
        Ok(id)
    }
    pub(super) fn enqueue_goal(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
        prepare: impl FnOnce(&Self) -> Result<(), String>,
    ) -> Result<u64, String> {
        let gate = self.transport.attempt_gate.clone();
        let metadata = self.access == Access::MetadataOnly;
        let enqueue = || {
            if metadata {
                lifecycle::goal::metadata_authority()?;
            }
            if Instant::now() >= deadline || crate::CANCELLED.load(Ordering::SeqCst) {
                return Err("goal mutation not sent: expired or cancelled before enqueue".into());
            }
            prepare(self)?;
            self.enqueue_validated(method, params, Some(deadline))
        };
        if metadata {
            let _lock = gate.lock()?;
            enqueue()
        } else {
            gate.with_open(enqueue)
        }
    }
    pub(super) fn send_request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.send_request_before(method, params, None)
    }

    fn send_request_before(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<u64, String> {
        if goal_mutation(method) {
            return Err("goal mutation requires bounded writer admission".into());
        }
        if method == "turn/start" || method == "thread/resume" {
            self.transport
                .attempt_gate
                .clone()
                .with_open(|| self.enqueue_validated(method, params, deadline))
        } else {
            self.enqueue_validated(method, params, None)
        }
    }

    pub(super) fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request_until(method, params, None)
    }

    /// Runs outside the admission lock after successful writer enqueue, before waiting
    /// for the reply. Callback failure cannot retract or replay the queued request.
    pub(super) fn request_after_enqueue(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
        enqueued: impl FnOnce() -> Result<(), String>,
        confirm: impl FnMut(StartupEvidence<'_>) -> Result<(), String>,
    ) -> Result<Value, String> {
        let id = self.begin_request(method, params, deadline)?;
        enqueued()?;
        self.response_checking(method, id, deadline, confirm)
    }

    pub(super) fn request_until(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<Value, String> {
        let id = self.begin_request(method, params, deadline)?;
        self.response_until(method, id, deadline)
    }

    fn begin_request(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<u64, String> {
        if crate::CANCELLED.load(Ordering::SeqCst) {
            return Err("interrupted during worker startup".into());
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(if method == "thread/resume" {
                "thread/resume deadline expired before send"
            } else {
                "metadata request deadline expired before send"
            }
            .into());
        }
        let id = self.send_request_before(method, params, deadline)?;
        if method == "turn/start" {
            self.start_pending = Some(self.received_end);
        }
        Ok(id)
    }

    pub(super) fn response_until(
        &mut self,
        method: &str,
        id: u64,
        deadline: Option<Instant>,
    ) -> Result<Value, String> {
        self.response_checking(method, id, deadline, |_| Ok(()))
    }

    fn response_checking(
        &mut self,
        method: &str,
        id: u64,
        deadline: Option<Instant>,
        mut confirm: impl FnMut(StartupEvidence<'_>) -> Result<(), String>,
    ) -> Result<Value, String> {
        let mut refused: Option<String> = None;
        let mutation = goal_mutation(method);
        let is_resume = method == "thread/resume";
        let mut resume = self
            .resume
            .take()
            .filter(|_| is_resume || method == "thread/inject_items");
        let mut reply: Option<(Result<Value, String>, u64)> = None;
        let mut drain_end = None;
        let mut passive = false;
        loop {
            // Once a mutation is sent, cancellation does not erase its native ACK.
            if !mutation && crate::CANCELLED.load(Ordering::SeqCst) {
                return Err("interrupted during worker startup".into());
            }
            if let Some((result, _)) = reply.take_if(|(_, end)| self.received_end >= *end) {
                let activity = resume.as_ref().unwrap();
                let result = result.and_then(|result| {
                    confirm(StartupEvidence::Reply(&result))?;
                    if activity.active() || activity.saw_start {
                        confirm(StartupEvidence::NativeWork)?;
                    }
                    Ok(result)
                });
                match result {
                    Err(error) if activity.active() => {
                        refused = Some(error);
                        drain_end = None;
                    }
                    outcome => {
                        if is_resume && outcome.is_ok() {
                            self.resume = resume;
                        }
                        return outcome;
                    }
                }
            }
            if refused.is_some()
                || reply.is_none() && deadline.is_some_and(|deadline| Instant::now() >= deadline)
            {
                if let Some(activity) = &resume {
                    // Drain one finite reader-published prefix, including a frame
                    // still waiting for queue space. Never chase unrelated traffic.
                    let end = *drain_end.get_or_insert_with(|| self.ingress_end());
                    if self.received_end >= end {
                        // Observe the owned process, not a backend RPC. Scope::try_wait
                        // preserves Unix process-group identity during exit cleanup.
                        let backend = match self.transport.scope.try_wait(&mut self.transport.child)
                        {
                            Ok(None) => "running",
                            Ok(Some(_)) => "exited",
                            Err(_) => "unobserved",
                        };
                        let diagnostic = || match &refused {
                            Some(error) => format!(
                                "{error}; launcher running, backend {backend}; last relevant event: {}",
                                activity.last()
                            ),
                            None => resume_timeout(id, activity.last(), backend),
                        };
                        if !activity.active() || backend == "exited" {
                            return Err(diagnostic());
                        }
                        if !passive {
                            crate::notice(format_args!(
                                "{}; retaining passive ownership until quiescence or interrupt",
                                diagnostic()
                            ));
                            passive = true;
                        }
                    }
                } else {
                    let error = if mutation {
                        "native RPC acknowledgement deadline exceeded; delivery outcome unknown; do not blindly retry"
                    } else {
                        "native metadata read deadline expired; no mutation sent"
                    };
                    return Err(error.into());
                }
            }
            match self
                .transport
                .events
                .recv_timeout(Duration::from_millis(100))
            {
                Ok(Event::Protocol(value, frame)) => {
                    self.received_end = frame.end;
                    if value.get("method").is_some() && value.get("id").is_some() {
                        self.refuse_server_request(&value["id"])?;
                        return Err("unexpected app-server request refused".into());
                    }
                    let matching = value["id"].as_u64() == Some(id);
                    if let Some(activity) = &mut resume {
                        // Pre-dispatch protocol cannot confirm or protect this resume.
                        if matching && frame.end > activity.reply_after {
                            let ingress = self.transport.ingress.lock().unwrap();
                            let timely = !is_resume
                                || ingress.cutoff.is_some_and(|(_, end)| frame.end <= end);
                            if refused.is_none() && reply.is_none() && timely {
                                // Include activity already received by the reader but
                                // behind this ACK in the delivery queue. Never chase
                                // a moving frontier, or trust writable log contents.
                                let result = rpc_result(method, &value);
                                if is_resume
                                    && let Ok(result) = &result
                                    && result["thread"]["id"].as_str() == Some(&activity.thread)
                                    && let Some(status) = ThreadStatus::parse(
                                        result["thread"]["status"]["type"].as_str(),
                                    )
                                {
                                    // Apply at this frame, not after draining later status changes.
                                    activity.observe_status(status);
                                    activity.reply_status = Some((frame.clone(), status));
                                }
                                reply = Some((result, ingress.end));
                                if !is_resume || activity.reply_status.is_none() {
                                    continue;
                                }
                                // Include this ACK in ordinary ordered startup replay.
                            } else if !timely {
                                activity.last = Some("late resume reply");
                            }
                        } else if frame.end > activity.after {
                            let running = activity.active();
                            activity.observe(&value);
                            if !is_resume
                                && refused.is_none()
                                && (activity.active() || activity.saw_start)
                                && let Err(error) = confirm(StartupEvidence::NativeWork)
                            {
                                // The phase request was already queued. Its reply (or
                                // silence) must not control the lifetime of native work.
                                refused = Some(error);
                                reply = None;
                                drain_end = None;
                            }
                            if running && !activity.active() {
                                // Include successors already registered at quiescence.
                                drain_end = None;
                            }
                        }
                    } else if matching {
                        return rpc_result(method, &value);
                    }
                    if self.pending.is_empty() {
                        self.pending.start = frame.start;
                    }
                    self.pending.end = frame.end;
                }
                Ok(Event::Closed(error) | Event::ControlWriteFailed(_, error)) => {
                    return Err(error);
                }
                Ok(Event::Control(_, reply)) => {
                    let _ = reply
                        .send(json!({"status":"rejected","error":"worker has no active turn"}));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(error) = self.transport.fault.lock().unwrap().clone() {
                        return Err(error);
                    }
                }
                Err(_) => return Err("app-server disconnected".into()),
            }
        }
    }
    pub(super) fn observe(&mut self, value: &Value) {
        let Some(thread_id) = self.thread_id.as_deref() else {
            return;
        };
        let p = &value["params"];
        if value.get("id").is_some()
            || p["threadId"].as_str() != Some(thread_id)
            || self
                .turn_id
                .as_deref()
                .is_some_and(|id| p["turnId"].as_str().is_some_and(|reported| reported != id))
        {
            return;
        }
        match value["method"].as_str() {
            Some("item/completed")
                // Thread-scoped usage is valid, but a handoff must name a turn.
                if p["turnId"].as_str().is_some_and(|id| !id.is_empty())
                    && p["item"]["type"] == "agentMessage"
                    && (p["item"]["phase"].is_null() || p["item"]["phase"] == "final_answer") =>
            {
                self.text = p["item"]["text"].as_str().map(str::to_owned);
            }
            Some("thread/tokenUsage/updated") => {
                self.usage = Some(normalize_usage(&p["tokenUsage"]["total"]));
            }
            _ => {}
        }
    }

    pub(super) fn retain_pending_evidence(&mut self) -> Result<(), String> {
        let Some(offset) = self.start_pending else {
            return Ok(());
        };
        // Before the start ACK, only evidence received after our own turn/start
        // request is attributable. After the ACK, enforce its exact turn ID too.
        // Shutdown has joined the writer of this file, including any event that
        // was logged while waiting for queue space. Never lose that failure evidence.
        let end = self
            .transport
            .event_log
            .get_ref()
            .metadata()
            .map_err(|e| e.to_string())?
            .len();
        let mut range = offset..end;
        while let Some(Event::Protocol(value, _)) =
            logged_event(&mut self.transport.event_log, &mut range)?
        {
            self.observe(&value);
        }
        Ok(())
    }
}

fn resume_timeout(id: u64, last: &str, backend: &str) -> String {
    format!(
        "thread/resume reply deadline exceeded (id={id}); queued, delivery outcome unknown; launcher running, backend {backend}; last relevant event: {last}; do not blindly retry"
    )
}

fn rpc_result(method: &str, value: &Value) -> Result<Value, String> {
    if let Some(error) = value.get("error") {
        return Err(format!("Codex {method}: {error}"));
    }
    value
        .get("result")
        .cloned()
        .ok_or("missing RPC result".into())
}

fn normalize_usage(value: &Value) -> Value {
    let mut out = json!({});
    if let Some(fields) = value.as_object() {
        for (key, value) in fields {
            let mut snake = String::new();
            for c in key.chars() {
                if c.is_ascii_uppercase() {
                    snake.push('_');
                }
                snake.push(c.to_ascii_lowercase());
            }
            out[snake] = value.clone();
        }
    }
    out
}

// Startup can receive notifications before an RPC reply. Replay their existing
// log range instead of retaining an unbounded queue or imposing a burst ceiling.
fn logged_event(
    log: &mut BufReader<File>,
    range: &mut std::ops::Range<u64>,
) -> Result<Option<Event>, String> {
    while range.start < range.end {
        log.seek(SeekFrom::Start(range.start))
            .map_err(|e| format!("seek app-server events: {e}"))?;
        let mut line = Vec::new();
        let size = log
            .by_ref()
            .take((range.end - range.start).min(RPC_LIMIT + 1))
            .read_until(b'\n', &mut line)
            .map_err(|e| format!("read app-server events: {e}"))?;
        if size == 0 || size as u64 > RPC_LIMIT || line.last() != Some(&b'\n') {
            return Err("invalid retained app-server frame".into());
        }
        let frame = range.start..range.start + size as u64;
        range.start = frame.end;
        let value: Value =
            serde_json::from_slice(&line).map_err(|_| "invalid retained app-server event")?;
        if crate::harness::Harness::Codex.relevant_event(&value) {
            return Ok(Some(Event::Protocol(value, frame)));
        }
    }
    Ok(None)
}

#[cfg(all(test, unix))]
#[path = "goal_journal_tests.rs"]
mod journal_tests;

#[cfg(all(test, unix))]
#[path = "resume_tests.rs"]
mod resume_tests;
