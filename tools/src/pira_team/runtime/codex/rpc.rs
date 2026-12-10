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

pub(super) struct Rpc {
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
        self.send(json!({"method":"initialized"}))
    }

    pub(super) fn refuse_server_request(&mut self, id: &Value) -> Result<(), String> {
        self.send(json!({"id":id,"error":{"code":-32601,"message":"unexpected request refused by coding-worker launcher"}}))
    }

    fn send(&mut self, value: Value) -> Result<(), String> {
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
        self.transport.enqueue(value, control_id, || {
            if mutation && crate::CANCELLED.load(Ordering::SeqCst) {
                return Err("goal mutation not sent: owner cancelled before writer enqueue".into());
            }
            Ok(())
        })
    }
    fn enqueue_validated(&mut self, method: &str, params: Value) -> Result<u64, String> {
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
        self.send(request)?;
        Ok(id)
    }
    pub(super) fn enqueue_under_gate(
        &mut self,
        method: &str,
        params: Value,
        prepare: impl FnOnce(&Self) -> Result<(), String>,
    ) -> Result<u64, String> {
        self.transport.attempt_gate.clone().with_open(|| {
            prepare(self)?;
            self.enqueue_validated(method, params)
        })
    }

    pub(super) fn send_request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        let mutation = goal_mutation(method);
        if self.access == Access::MetadataOnly && mutation {
            let gate = self.transport.attempt_gate.clone();
            let _lock = gate.lock()?;
            lifecycle::goal::metadata_authority()?;
            self.enqueue_validated(method, params)
        } else if method == "turn/start"
            || method == "thread/resume"
            || method.starts_with("thread/goal/")
                && method != "thread/goal/get"
                && self.start_pending.is_some()
        {
            // Admission is enqueueing the start request, not waiting for its ACK.
            // Never hold tree.lock across backend I/O or control-thread joins.
            self.enqueue_under_gate(method, params, |_| Ok(()))
        } else {
            self.enqueue_validated(method, params)
        }
    }

    pub(super) fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request_until(method, params, None)
    }

    pub(super) fn request_until(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<Value, String> {
        let mutation = goal_mutation(method);
        if crate::CANCELLED.load(Ordering::SeqCst) {
            return Err("interrupted during worker startup".into());
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err("goal mutation not sent: metadata request deadline expired".into());
        }
        let sent = self.send_request(method, params);
        let id = sent.map_err(|error| {
            if mutation {
                format!("goal mutation not sent: {error}")
            } else {
                error
            }
        })?;
        if method == "turn/start" {
            self.start_pending = Some(self.received_end);
        }
        loop {
            // Once a mutation is sent, cancellation does not erase its native ACK.
            if !mutation && crate::CANCELLED.load(Ordering::SeqCst) {
                return Err("interrupted during worker startup".into());
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err("native RPC acknowledgement deadline exceeded; delivery outcome unknown; do not blindly retry".into());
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
                    if value["id"].as_u64() == Some(id) {
                        if let Some(error) = value.get("error") {
                            return Err(format!("Codex {method}: {error}"));
                        }
                        return value
                            .get("result")
                            .cloned()
                            .ok_or("missing RPC result".into());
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
