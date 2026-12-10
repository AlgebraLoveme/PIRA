//! Codex native app-server turn protocol.
use super::*;
use std::collections::HashSet;

// PIRA: readiness threshold, not proof that native continuation is permanently
// suppressed. Only between turns; a running turn has no lifetime deadline.
const CONTINUATION_GRACE: Duration = Duration::from_secs(5);

pub(crate) fn turn(request: TurnRequest<'_>) -> Result<Turn, String> {
    let TurnRequest {
        options,
        run,
        dir,
        task,
        manifest,
        handoff,
        guidance,
        continuation,
    } = request;
    let build_roots = crate::profile::build_roots::configured(&options.execution)?;
    options.execution.require_writable(handoff)?;
    manifest["build_roots"] = json!(build_roots);
    let repair = manifest["repairs"].as_u64().ok_or("missing repair state")? > 0;
    let (mut controls, endpoint, mut server) = start_attempt(options, run, dir, manifest, handoff)?;
    let mut stopping: Option<(&str, Instant)> = None;
    let mut pending_goal: Option<super::goal::Pending> = None;
    let mut observation = 0u64;
    manifest["goal_observation"] = json!(0);
    let outcome = (|| -> Result<(String, Option<String>), String> {
        server.request_until("initialize", json!({"clientInfo":{"name":"pira_team","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}), continuation.native_only().then(|| Instant::now() + super::goal::RPC_TIMEOUT))
        .map_err(|e| if crate::CANCELLED.load(Ordering::SeqCst) { e } else { format!("native Codex strict-config stdio initialization failed: {e}; inspect stderr.log and update Codex/Team to compatible builds. This is separate from the interactive shared daemon") })?;
        server.send(json!({"method":"initialized"}))?;
        let capability = crate::harness::codex::goal_capability(dir);
        let mutation_capability = crate::harness::codex::goal_mutation_capability(dir);
        let mut goal = Value::Null;
        let mut goal_engaged = false;
        let phase = fs::read_to_string(dir.join("phase.md")).map_err(|e| e.to_string())?;
        let policy = fs::read_to_string(dir.join("policy.md")).map_err(|e| e.to_string())?;
        let mut params = json!({"model":options.model,"cwd":options.cwd,"sandbox":options.execution.mode,"config":crate::harness::codex::execution_config(&options.execution),
        "approvalPolicy":"never","baseInstructions":policy,"developerInstructions":""});
        let retained_thread = manifest["thread_id"].as_str().map(str::to_owned);
        let thread = if let Some(id) = retained_thread.as_deref() {
            // Query the unloaded persisted thread before resume: resume itself can
            // start an active goal. Never send both resume-owned and client kickoff.
            let probe = json!({"id":1,"method":"thread/goal/get","params":{"threadId":id}});
            if server
                .request_schema
                .as_ref()
                .is_some_and(|schema| schema.is_valid(&probe))
            {
                goal = match server.request_until("thread/goal/get", json!({"threadId":id}),
                    continuation.native_only().then(|| Instant::now() + super::goal::RPC_TIMEOUT))
                    .and_then(|snapshot| {
                        // A notification received during the read makes its
                        // snapshot ambiguous. Do not admit from that stale view.
                        let mut pending = server.pending.clone();
                        while let Some(Event::Protocol(event, _)) =
                            logged_event(&mut server.event_log, &mut pending)?
                        {
                            if event["params"]["threadId"] == id
                                && matches!(event["method"].as_str(),
                                    Some("thread/goal/updated" | "thread/goal/cleared"))
                            {
                                return Err("native Goal changed during pre-resume state read; no model work started; retry taskless resume".into());
                            }
                        }
                        goal_snapshot(&snapshot, id)
                    })
                {
                    Ok(goal) => goal,
                    Err(error) => {
                        restore_resume_context(run, manifest)?;
                        return Err(if continuation.native_only() {
                            format!("native goal mutation not sent: state read failed before activation: {error}")
                        } else { error });
                    }
                };
            } else if manifest["native_goal"]["status"] == "active"
                || manifest["goal_control_receipt"]["status"] == "unknown"
            {
                restore_resume_context(run, manifest)?;
                return Err("unsupported Codex Goal resume: thread/goal/get unavailable; no model work started".into());
            }
            if let lifecycle::goal::Continuation::Goal(control) = continuation {
                mutation_capability.as_ref().map_err(|e| {
                    format!("unsupported native goal control: {e}; no mutation sent")
                })?;
                if manifest["goal_resume_safe"] != true {
                    return Err("native-only goal continuation requires unchanged retained context; no mutation sent".into());
                }
                server.start_pending = Some(server.received_end);
                let receipt = super::goal::apply(
                    &mut server,
                    control.action,
                    &goal,
                    id,
                    run,
                    manifest,
                    Instant::now() + super::goal::RPC_TIMEOUT,
                )?;
                let receipt = super::goal::retain(run, manifest, receipt);
                let error = (receipt["status"] != "accepted").then(|| {
                    receipt["error"]
                        .as_str()
                        .unwrap_or("native goal mutation not applied")
                        .to_owned()
                });
                control.acknowledge(receipt);
                if let Some(error) = error {
                    return Err(error);
                }
                // Recheck the actual persisted goal after mutation, never infer a
                // native kickoff from our request or fall back to ordinary work.
                goal = fresh_goal(
                    &mut server,
                    id,
                    Some(Instant::now() + super::goal::RPC_TIMEOUT),
                )?;
                control.observe(&goal);
                manifest["native_goal"] = goal.clone();
                if manifest["goal_control_receipt"]["goal"] != goal {
                    manifest["goal_control_receipt"]["observed_goal"] = goal.clone();
                }
                lifecycle::save_json(&run.join("manifest.json"), manifest)?;
            }
            if continuation.native_only() && goal["status"] != "active" {
                return Err("native-only goal continuation has no active native goal; no thread/resume, injection, client kickoff or repair admitted".into());
            }
            if goal["status"] == "active" {
                if manifest["goal_resume_safe"] != true || repair || capability.is_err() {
                    restore_resume_context(run, manifest)?;
                    capability.as_ref().map_err(|e| {
                        format!("unsupported Codex Goal supervision: {e}; no model work started")
                    })?;
                    return Err("active native goal cannot resume with replacement task, changed policy/profile/permissions, or another phase; native resume can execute before task injection; no model work started".into());
                }
                // Cold resume reuses retained input context, so developerInstructions
                // alone need not reach the model. Native baseInstructions is the
                // model-facing base-instruction channel (currently serialized as
                // the first developer message). Keep history and policy intact;
                // serialization order must not revive a historical contract.
                params["baseInstructions"] = json!(format!(
                    "{policy}\n\nCurrent resumed invocation: the following assignment contract supersedes retained phase/output contracts, regardless of their position in serialized history. Earlier handoff paths are historical; use the handoff_path below. Later explicit main-agent steering may still replace this contract.\n\n{phase}"
                ));
                goal_engaged = true;
                server.thread_id = Some(id.to_owned());
                server.start_pending = Some(server.received_end);
            }
            params["threadId"] = json!(id);
            params = crate::harness::codex::resume_params(
                server
                    .request_schema
                    .as_ref()
                    .ok_or("missing Codex request schema")?,
                params,
            );
            if params.get("excludeTurns").is_none() {
                crate::notice(format_args!(
                    "pira_team warning: Codex schema lacks metadata-only resume; using bounded legacy resume; update Codex to avoid full-history hydration and its 16 MiB event limit"
                ));
            }
            let result = server.request("thread/resume", params)?;
            if result["thread"]["id"].as_str() != Some(id) {
                return Err("Codex resumed a different thread".into());
            }
            result
        } else {
            if continuation.native_only() {
                return Err(
                    "native-only continuation lacks retained thread; no client kickoff".into(),
                );
            }
            params["ephemeral"] = json!(false);
            server.request("thread/start", params)?
        };
        manifest
            .as_object_mut()
            .unwrap()
            .remove("goal_resume_context");
        if thread["sandbox"] != options.execution.sandbox || thread["approvalPolicy"] != "never" {
            return Err(format!(
                "Codex did not confirm {}/approval-never exact caller permissions",
                options.execution.mode
            ));
        }
        let thread_id = thread["thread"]["id"]
            .as_str()
            .ok_or("missing Codex thread ID")?
            .to_owned();
        server.thread_id = Some(thread_id.clone());
        manifest["thread_id"] = json!(thread_id);
        lifecycle::save_json(&run.join("manifest.json"), manifest)?;
        if !continuation.native_only()
            && !goal_engaged
            && manifest["phase_instructions"].as_str() != Some(phase.as_str())
        {
            server.request(
            "thread/inject_items",
            json!({"threadId":thread_id,"items":[{
                "type":"message","role":"developer","content":[{"type":"input_text","text":phase}]
            }]}),
        )?;
            manifest["phase_instructions"] = json!(phase);
            lifecycle::save_json(&run.join("manifest.json"), manifest)?;
        }
        manifest["phase_instructions"] = json!(phase);
        manifest["native_goal"] = goal.clone();
        // Persist acknowledged guidance even if the subsequent turn is interrupted or fails.
        acknowledge_guidance(options, manifest, guidance);
        lifecycle::save_json(&run.join("manifest.json"), manifest)?;
        let mut turn_id = if goal_engaged {
            String::new()
        } else {
            let tier = crate::profile::service_tier::Tier::retained(manifest)?;
            let started = server.request(
                "turn/start",
                json!({"threadId":thread_id,"input":[{"type":"text","text":task}],
                    "model":options.model,"effort":options.effort,"cwd":options.cwd,"approvalPolicy":"never",
                    "sandboxPolicy":options.execution.sandbox,"serviceTierForTurn":tier.backend()}),
            )?;
            started["turn"]["id"]
                .as_str()
                .ok_or("missing Codex turn ID")?
                .to_owned()
        };
        let mut between = goal_engaged.then(|| Instant::now() + CONTINUATION_GRACE);
        let mut status_read = None;
        let mut idle_outcome: Option<(String, Option<String>)> = None;
        let mut goal_read = None;
        let mut metadata_deadline: Option<Instant> = None;
        let mut admitted_turns = HashSet::new();
        if !turn_id.is_empty() {
            admitted_turns.insert(turn_id.clone());
            server.turn_id = Some(turn_id.clone());
            manifest["active_turn"] = json!(turn_id);
            lifecycle::save_json(&run.join("manifest.json"), manifest)?;
            endpoint.activate(&turn_id)?;
        }
        endpoint
            .goal_ready
            .store(mutation_capability.is_ok(), Ordering::SeqCst);
        endpoint.publish((!turn_id.is_empty()).then_some(turn_id.as_str()))?;
        crate::notice(format_args!(
            "pira_team active: {} (revision {}; repair={repair})",
            manifest["run_id"].as_str().unwrap_or("?"),
            manifest["revision"]
        ));

        let mut pending_controls: HashMap<
            u64,
            (String, String, Option<String>, String, mpsc::Sender<Value>),
        > = HashMap::new();
        let mut pending_tier: Option<(
            u64,
            crate::profile::service_tier::Tier,
            String,
            mpsc::Sender<Value>,
        )> = None;
        // A bound native successor is independent evidence of work; an ordinary
        // turn's completion cannot certify an unacknowledged goal operation.
        let mut native_successor_observed = false;
        let mut deferred_terminal: Option<(String, Option<String>)> = None;
        let mut final_control_deadline: Option<Instant> = None;
        loop {
            if turn_id.is_empty()
                && (status_read.is_some() || goal_read.is_some())
                && metadata_deadline.is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Ok(("incomplete".into(), Some("native between-turn metadata acknowledgement deadline expired; no client kickoff; inspect native state and explicitly resume the same thread".into())));
            }
            if turn_id.is_empty()
                && final_control_deadline.is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err("native goal control/continuation acknowledgement unavailable at bounded settlement; outcome unknown; no client kickoff".into());
            }
            if let Some(pending) = pending_goal.as_mut() {
                if pending.awaiting_reply() && Instant::now() >= pending.deadline {
                    let outcome = pending.failure(if pending.sent() {
                        "native goal mutation acknowledgement deadline expired; outcome unknown; no replay".into()
                    } else { "native goal read deadline expired; no mutation sent".into() });
                    let outcome = super::goal::retain(run, manifest, outcome);
                    pending.notify(outcome);
                    if !pending.sent() {
                        pending_goal = None;
                    }
                }
            }
            if pending_goal.is_none()
                && let Some(outcome) = deferred_terminal.take()
            {
                if outcome.0 != "completed" || outcome.1.is_some() {
                    return Ok(outcome);
                }
                if !goal_engaged && manifest.get("goal_control_pending").is_none() {
                    return Ok(outcome);
                }
            }
            if stopping.is_none() && crate::CANCELLED.load(Ordering::SeqCst) {
                let status = "interrupted";
                if turn_id.is_empty() {
                    return Ok((status.into(), None));
                }
                let _ = server.send_request(
                    "turn/interrupt",
                    json!({"threadId":thread_id,"turnId":turn_id}),
                );
                stopping = Some((status, Instant::now() + Duration::from_secs(5)));
            }
            if let Some((status, deadline)) = stopping
                && Instant::now() >= deadline
            {
                server.scope.terminate();
                return Ok((status.into(), Some("cancellation did not settle; owned backend process scope terminated; detached/breakaway descendants excluded".into())));
            }
            let event = if let Ok(control) = server.controls.try_recv() {
                control
            } else if let Some(event) = logged_event(&mut server.event_log, &mut server.pending)? {
                event
            } else {
                match server.events.recv_timeout(Duration::from_millis(100)) {
                    Ok(event) => event,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(error) = server.fault.lock().unwrap().clone() {
                            Event::Closed(error)
                        } else {
                            // recv_timeout only expires after replay and the ready
                            // queue are drained. Read native status at the threshold;
                            // silence alone never classifies permanent suppression.
                            if pending_goal
                                .as_ref()
                                .is_none_or(|pending| !pending.awaiting_reply())
                                && let Some(outcome) = idle_outcome.take()
                            {
                                if manifest.get("goal_control_pending").is_some()
                                    && !native_successor_observed
                                    && outcome.0 == "completed"
                                {
                                    return Ok(("incomplete".into(), Some("native mutation remains unknown without an observed successor; ordinary completion and idle do not certify goal work; no replay".into())));
                                }
                                // Receipt uncertainty does not invalidate a bound
                                // successor's final handoff and confirmed idle.
                                return Ok(outcome);
                            }
                            // A sent control retained after reporting unknown no
                            // longer blocks readiness; it still owns any late ACK.
                            if pending_goal
                                .as_ref()
                                .is_none_or(|pending| !pending.awaiting_reply())
                                && between.is_some_and(|deadline| Instant::now() >= deadline)
                                && status_read.is_none()
                                && goal_read.is_none()
                            {
                                status_read = Some(server.send_request(
                                    "thread/read",
                                    json!({"threadId":thread_id,"includeTurns":false}),
                                )?);
                                metadata_deadline = Some(Instant::now() + super::goal::RPC_TIMEOUT);
                            }
                            continue;
                        }
                    }
                    Err(_) => return Err("app-server event channel closed".into()),
                }
            };
            match event {
                Event::Closed(error) => {
                    if let Some((status, _)) = stopping {
                        return Ok((status.into(), Some(error)));
                    }
                    return Ok(("failed".into(), Some(error)));
                }
                Event::ControlWriteFailed(id, error) => {
                    // No more writes are safe, but the reader/watchdog still
                    // distinguish surviving work from a true backend/output fault.
                    server.writer.take();
                    if let Some(pending) = pending_goal.take() {
                        if pending.id == id {
                            let outcome = pending.failure(format!("native goal delivery outcome unknown; stdin closed: {error}; do not blindly retry"));
                            let outcome = super::goal::retain(run, manifest, outcome);
                            pending.finish(outcome);
                        } else {
                            pending_goal = Some(pending);
                        }
                    }
                    if pending_tier.as_ref().is_some_and(|pending| pending.0 == id) {
                        let (_, _, _, reply) = pending_tier.take().unwrap();
                        let mut response = json!({"status":"unknown","publication":"unknown",
                            "error":format!("tier delivery outcome unknown; stdin closed: {error}; backend output remains monitored; do not blindly retry"),
                            "actual_service_tier":null});
                        if let Err(error) = writeln!(
                            controls,
                            "{}",
                            json!({"request_id":id,"operation":"tier","response":response})
                        ) {
                            response["diagnostic_warning"] =
                                json!(format!("tier acknowledgement log failed: {error}"));
                        }
                        let _ = reply.send(response);
                    }
                }
                Event::Control(request, reply) => {
                    let op = request["operation"].as_str().unwrap_or("");
                    if op.starts_with("goal/") {
                        let target_matches = if turn_id.is_empty() {
                            request["turn_id"].is_null()
                        } else {
                            request["turn_id"] == turn_id
                        };
                        if !target_matches
                            || request["control_generation"].as_u64()
                                != Some(endpoint.generation.load(Ordering::SeqCst))
                            || stopping.is_some()
                            || pending_goal.is_some()
                            || mutation_capability.is_err()
                        {
                            let _ = reply.send(json!({"status":"rejected","error":"stale/stopping goal target, goal control pending, or unsupported native goal API; no mutation sent"}));
                        } else {
                            match super::goal::Pending::start(
                                &mut server,
                                &request,
                                reply.clone(),
                                &thread_id,
                                observation,
                            ) {
                                Ok(pending) => pending_goal = Some(pending),
                                Err(error) => {
                                    let _ = reply.send(json!({"status":"rejected","error":error}));
                                }
                            }
                        }
                        continue;
                    }
                    if op == "tier" {
                        let update = crate::profile::service_tier::active_update(
                            &request,
                            &thread_id,
                            &turn_id,
                            stopping.is_some(),
                            pending_tier.is_some(),
                        );
                        match update {
                            Err(error) => {
                                let _ = reply.send(json!({"status":"rejected","error":error}));
                            }
                            Ok((tier, params)) => match server
                                .send_request("turn/settings/update", params)
                            {
                                Ok(id) => {
                                    pending_tier = Some((id, tier, turn_id.clone(), reply));
                                }
                                Err(error) => {
                                    let _ = reply.send(json!({"status":"rejected","error":error}));
                                }
                            },
                        }
                        continue;
                    }
                    let task = request["task"].as_str().unwrap_or("");
                    let gate = request["completion_gate"].as_str();
                    if request["turn_id"] != turn_id
                        || stopping.is_some()
                        || !["steer", "interrupt"].contains(&op)
                        || (op == "steer"
                            && (repair
                                || task.trim().is_empty()
                                || crate::notifications::validate_text(task).is_err()
                                    && gate.is_none()
                                || gate.is_some_and(|gate| {
                                    gate.trim().is_empty() || gate.contains('\0')
                                })))
                    {
                        let _ = reply.send(json!({"status":"rejected","error":"stale/inactive turn, or steering unavailable during repair"}));
                        continue;
                    }
                    let (method, params) = if op == "steer" {
                        (
                            "turn/steer",
                            json!({"threadId":thread_id,"expectedTurnId":turn_id,"input":[{"type":"text","text":gate.map_or_else(|| task.to_owned(), |gate| format!("{task}\n\nReplacement completion gate: {gate}"))}]}),
                        )
                    } else {
                        (
                            "turn/interrupt",
                            json!({"threadId":thread_id,"turnId":turn_id}),
                        )
                    };
                    if op == "interrupt" {
                        stopping = Some(("interrupted", Instant::now() + Duration::from_secs(5)));
                    }
                    let id = match server.send_request(method, params) {
                        Ok(id) => id,
                        Err(error) => {
                            let _ = reply.send(json!({"status":"rejected","error":error}));
                            return Ok((stopping.map_or("failed", |s| s.0).into(), Some(error)));
                        }
                    };
                    writeln!(controls,"{}",json!({"request_id":id,"operation":op,"task":task,"turn_id":turn_id,"status":"sent"})).map_err(|e|e.to_string())?;
                    pending_controls.insert(
                        id,
                        (
                            op.into(),
                            task.into(),
                            gate.map(str::to_owned),
                            turn_id.clone(),
                            reply,
                        ),
                    );
                }
                Event::Protocol(value, frame) => {
                    server.received_end = frame.end;
                    if value.get("method").is_some() && value.get("id").is_some() {
                        server.send(json!({"id":value["id"],"error":{"code":-32601,"message":"unexpected request refused by coding-worker launcher"}}))?;
                        return Err("unexpected approval/tool request refused".into());
                    }
                    if let Some(id) = value["id"].as_u64() {
                        if pending_goal
                            .as_ref()
                            .is_some_and(|pending| pending.id == id)
                        {
                            let mut pending = pending_goal.take().unwrap();
                            let outcome = match pending.receive(
                                &mut server,
                                &value,
                                &thread_id,
                                &turn_id,
                                endpoint.generation.load(Ordering::SeqCst),
                                observation,
                                stopping.is_some(),
                                run,
                                manifest,
                            ) {
                                Ok(None) => {
                                    // A sent upsert provisionally permits a successor,
                                    // but only observed native activity engages the run.
                                    goal_engaged |= pending.observed_active();
                                    // Earlier reads predate the mutation. They cannot
                                    // settle a successor admitted before its ACK.
                                    status_read = None;
                                    goal_read = None;
                                    idle_outcome = None;
                                    metadata_deadline = None;
                                    if turn_id.is_empty() {
                                        between = Some(Instant::now() + CONTINUATION_GRACE);
                                        final_control_deadline = Some(
                                            Instant::now()
                                                + CONTINUATION_GRACE
                                                + super::goal::RPC_TIMEOUT,
                                        );
                                    }
                                    pending_goal = Some(pending);
                                    continue;
                                }
                                Ok(Some(outcome)) => outcome,
                                Err(error) => pending.failure(error),
                            };
                            final_control_deadline = None;
                            let mut outcome = super::goal::retain(run, manifest, outcome);
                            if outcome.get("goal").is_some() {
                                goal = manifest["native_goal"].clone();
                                if goal["status"] == "active" {
                                    goal_engaged = true;
                                }
                                goal_read = None;
                                status_read = None;
                                idle_outcome = None;
                            }
                            if let Err(error) = writeln!(
                                controls,
                                "{}",
                                json!({"request_id":id,"operation":"goal","response":outcome})
                            ) {
                                outcome["diagnostic_warning"] =
                                    json!(format!("goal acknowledgement log failed: {error}"));
                            }
                            pending.finish(outcome);
                            continue;
                        }
                        if goal_read == Some(id) {
                            goal_read = None;
                            if value.get("error").is_some() {
                                return Err(format!(
                                    "Codex Goal state read failed: {}",
                                    value["error"]
                                ));
                            }
                            goal = goal_snapshot(&value["result"], &thread_id)?;
                            manifest["native_goal"] = goal.clone();
                            lifecycle::save_json(&run.join("manifest.json"), manifest)?;
                            // Goal snapshots do not prove scheduler quiescence:
                            // a native successor's public started event can lag.
                            continue;
                        }
                        if status_read == Some(id) {
                            status_read = None;
                            if value.get("error").is_some()
                                || value["result"]["thread"]["id"] != thread_id
                            {
                                return Err(format!(
                                    "Codex continuation status read failed: {value}"
                                ));
                            }
                            // A successor may have started while this RPC was in
                            // flight. Never apply an idle read to an observed turn.
                            if !turn_id.is_empty() {
                                continue;
                            }
                            match value["result"]["thread"]["status"]["type"].as_str() {
                                Some("active") => {
                                    between = None;
                                    // ACK uncertainty cannot impose a lifetime
                                    // deadline on positively observed native work.
                                    final_control_deadline = None;
                                }
                                Some("idle") if goal["status"] != "active" => {
                                    idle_outcome = stopped_goal(&goal, server.text.as_deref());
                                }
                                Some("idle") => idle_outcome = Some(("incomplete".into(), Some(
                                    "native goal continuation not observed within the five-second between-turn admission grace; backend status read is idle; readiness threshold only, not proof of permanent suppression; goal unchanged; resume the same thread to continue".into()))),
                                status => idle_outcome = Some(("incomplete".into(), Some(format!(
                                    "native goal continuation unavailable: backend thread status {status:?}; goal unchanged; same-thread resume available")))),
                            }
                            continue;
                        }
                        if pending_tier.as_ref().is_some_and(|pending| pending.0 == id) {
                            let (_, tier, target, reply) = pending_tier.take().unwrap();
                            let mut response = crate::profile::service_tier::publication(
                                tier,
                                &target,
                                &value,
                                manifest,
                                |state| lifecycle::save_json(&run.join("manifest.json"), state),
                            );
                            // A tier-control diagnostic failure must not terminate model work.
                            if let Err(error) = writeln!(
                                controls,
                                "{}",
                                json!({"request_id":id,"operation":"tier","response":response})
                            ) {
                                response["diagnostic_warning"] =
                                    json!(format!("tier acknowledgement log failed: {error}"));
                            }
                            let _ = reply.send(response);
                            continue;
                        }
                        if let Some((op, task, gate, target, reply)) = pending_controls.remove(&id)
                        {
                            let response = if target != turn_id {
                                json!({"status":"unknown","error":"target turn ended before acknowledgement; control not replayed into successor"})
                            } else if let Some(error) = value.get("error") {
                                json!({"status":"rejected","error":error.to_string()})
                            } else if value.get("result").is_none() {
                                json!({"status":"rejected","error":"missing control acknowledgement"})
                            } else if op == "steer" && value["result"]["turnId"] != turn_id {
                                json!({"status":"rejected","error":"steer acknowledgement has wrong turn ID"})
                            } else {
                                if op == "steer" && gate.is_some() {
                                    manifest["task"] = json!(task);
                                    manifest["completion_gate"] = json!(gate);
                                    lifecycle::save_json(&run.join("manifest.json"), manifest)?;
                                }
                                if op == "interrupt" {
                                    stopping = Some((
                                        "interrupted",
                                        Instant::now() + Duration::from_secs(5),
                                    ));
                                }
                                json!({"status":"accepted","operation":op,"turn_id":turn_id,"revision":manifest["revision"]})
                            };
                            writeln!(controls, "{}", json!({"request_id":id,"response":response}))
                                .map_err(|e| e.to_string())?;
                            let _ = reply.send(response);
                        }
                        continue;
                    }
                    let p = &value["params"];
                    if p["threadId"] != thread_id {
                        continue;
                    }
                    match value["method"].as_str() {
                        Some("thread/goal/updated") => {
                            observation = observation
                                .checked_add(1)
                                .ok_or("goal observation sequence exhausted")?;
                            manifest["goal_observation"] = json!(observation);
                            // Goal snapshots are thread state. A stopped update can
                            // precede turn/completed; never end the running turn here.
                            goal = goal_snapshot(p, &thread_id)?;
                            if goal.is_null() {
                                return Err("native Goal update requires a non-null goal; use goal/cleared for clear".into());
                            }
                            // A later notification supersedes pending reads and
                            // any tentative idle settlement based on earlier state.
                            goal_read = None;
                            status_read = None;
                            idle_outcome = None;
                            if goal["status"] == "active" {
                                capability.as_ref().map_err(|e| {
                                    format!("unsupported Codex Goal supervision: {e}")
                                })?;
                                goal_engaged = true;
                            }
                            manifest["native_goal"] = goal.clone();
                            lifecycle::save_json(&run.join("manifest.json"), manifest)?;
                        }
                        Some("thread/goal/cleared") => {
                            observation = observation
                                .checked_add(1)
                                .ok_or("goal observation sequence exhausted")?;
                            manifest["goal_observation"] = json!(observation);
                            goal_read = None;
                            status_read = None;
                            idle_outcome = None;
                            goal = Value::Null;
                            manifest["native_goal"] = Value::Null;
                            lifecycle::save_json(&run.join("manifest.json"), manifest)?;
                        }
                        Some("turn/started") => {
                            let id = p["turn"]["id"]
                                .as_str()
                                .ok_or("missing native continuation turn ID")?;
                            // Clearing the active target does not make an ended turn new.
                            if id == turn_id || admitted_turns.contains(id) {
                                continue;
                            }
                            if (!goal_engaged
                                && manifest.get("goal_control_pending").is_none()
                                && !pending_goal
                                    .as_ref()
                                    .is_some_and(super::goal::Pending::may_activate))
                                || !turn_id.is_empty()
                            {
                                return Err(
                                    "unexpected native turn admission outside goal continuation"
                                        .into(),
                                );
                            }
                            // Positive admission is observed before any text; no
                            // duration limit applies to this running turn.
                            goal_engaged = true;
                            native_successor_observed = true;
                            deferred_terminal = None;
                            final_control_deadline = None;
                            turn_id = id.to_owned();
                            admitted_turns.insert(turn_id.clone());
                            between = None;
                            idle_outcome = None;
                            // Outstanding metadata replies describe the previous
                            // gap, not this turn or its eventual successor gap.
                            status_read = None;
                            goal_read = None;
                            server.turn_id = Some(turn_id.clone());
                            server.text = None;
                            manifest["active_turn"] = json!(turn_id);
                            lifecycle::save_json(&run.join("manifest.json"), manifest)?;
                            endpoint.activate(&turn_id)?;
                            crate::notice(format_args!("pira_team native continuation: {turn_id}"));
                        }
                        Some("turn/completed")
                            if !turn_id.is_empty() && p["turn"]["id"] == turn_id =>
                        {
                            let native = p["turn"]["status"].as_str().unwrap_or("failed");
                            let status = stopping.map(|s| s.0).unwrap_or(native).to_owned();
                            let error = (!p["turn"]["error"].is_null())
                                .then(|| p["turn"]["error"].to_string());
                            if status != "completed" || error.is_some() {
                                return Ok((status, error));
                            }
                            if pending_goal.is_some() {
                                deferred_terminal = Some((status.clone(), error.clone()));
                                final_control_deadline = Some(
                                    Instant::now() + CONTINUATION_GRACE + super::goal::RPC_TIMEOUT,
                                );
                            } else if !goal_engaged
                                && manifest.get("goal_control_pending").is_none()
                            {
                                return Ok((status, error));
                            }
                            // Goal stop/clear ACKs do not retract an already-admitted
                            // successor. Drain ordered events and query readiness below.
                            turn_id.clear();
                            // Empty target rejects late evidence/controls from the
                            // ended turn, while the endpoint still accepts interrupt.
                            server.turn_id = Some(String::new());
                            manifest["active_turn"] = Value::Null;
                            lifecycle::save_json(&run.join("manifest.json"), manifest)?;
                            endpoint.between_turns()?;
                            metadata_deadline = Some(
                                Instant::now() + CONTINUATION_GRACE + super::goal::RPC_TIMEOUT,
                            );
                            crate::notice(format_args!("pira_team awaiting native continuation"));
                            between = Some(Instant::now() + CONTINUATION_GRACE);
                            // Defer optional reads only while the caller still awaits
                            // the control result. Once a sent request reports unknown,
                            // bounded readiness must find already-admitted native work;
                            // the pending request remains available for a late ACK.
                            if pending_goal
                                .as_ref()
                                .is_none_or(|pending| !pending.awaiting_reply())
                            {
                                goal_read = Some(server.send_request(
                                    "thread/goal/get",
                                    json!({"threadId":thread_id}),
                                )?);
                            }
                        }
                        Some("thread/tokenUsage/updated") => server.observe(&value),
                        _ if !turn_id.is_empty() => server.observe(&value),
                        _ => {}
                    }
                }
            }
        }
    })();
    endpoint.goal_ready.store(false, Ordering::SeqCst);
    let _ = endpoint.publish(None);
    if let Some(mut pending) = pending_goal.take() {
        if !pending.sent() {
            let receipt = pending.failure(
                "goal mutation not sent: owner settled/stopping before state read completed".into(),
            );
            let receipt = super::goal::retain(run, manifest, receipt);
            pending.finish(receipt);
        } else {
            let receipt = finish_goal_control(
                &mut server,
                &mut pending,
                run,
                manifest,
                endpoint.generation.load(Ordering::SeqCst),
                observation,
            );
            pending.finish(receipt);
        }
    }
    drop(endpoint);
    // Quiesce the transport before harvesting failure evidence: a startup
    // interruption can race notifications already emitted before the start ACK.
    server.shutdown();
    // A late native ACK may have reached the durable event log during shutdown.
    // Reconcile it, including a partial-writer failure, without resending anything.
    if manifest.get("goal_control_pending").is_some() {
        super::goal::recover(run, manifest)?;
        if let lifecycle::goal::Continuation::Goal(control) = continuation {
            control.recover(&manifest["goal_control_receipt"]);
        }
    }
    let (status, mut error) = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            let status = stopping.map(|s| s.0).unwrap_or_else(|| {
                if crate::CANCELLED.load(Ordering::SeqCst) {
                    "interrupted"
                } else {
                    "failed"
                }
            });
            (status.to_owned(), Some(error))
        }
    };
    if status == "failed" {
        // Preserve native error JSON for capacity/control consumers; auth repair
        // is setup-only, including revocation that offline status cannot detect.
        crate::notice(format_args!(
            "pira_team: for authentication failures, {}",
            crate::authentication::selection::REPAIR
        ));
    }
    if error.is_some()
        && let Err(retain_error) = server.retain_pending_evidence()
    {
        error = Some(format!(
            "{}; retain evidence: {retain_error}",
            error.unwrap()
        ));
    }
    Ok(Turn {
        status,
        text: server.text.take(),
        usage: server.usage.take(),
        error,
    })
}

fn restore_resume_context(run: &Path, manifest: &mut Value) -> Result<(), String> {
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
        lifecycle::save_json(&run.join("manifest.json"), manifest)?;
    }
    Ok(())
}

fn goal_snapshot(result: &Value, thread: &str) -> Result<Value, String> {
    crate::harness::codex::goal::snapshot(result, thread)
}

fn stopped_goal(goal: &Value, candidate: Option<&str>) -> Option<(String, Option<String>)> {
    match goal["status"].as_str() {
        Some("active") => None,
        Some("complete") => Some(("completed".into(), None)),
        // Preserve the worker's blocker/incomplete handoff semantics. Lifecycle
        // still validates its file/format; a stopped goal cannot certify success.
        _ if candidate
            .and_then(|text| crate::artifact::Contract::control(text).ok())
            .is_some_and(|(status, _)| status != "completed") =>
        {
            Some(("completed".into(), None))
        }
        status => Some((
            "incomplete".into(),
            Some(format!(
                "native goal {}; current turn ended without goal completion",
                status.unwrap_or("cleared")
            )),
        )),
    }
}

/// Read/mutate an unloaded retained thread; never resume or start a model turn.
pub(crate) fn settled_goal(
    options: &Options,
    run: &Path,
    dir: &Path,
    manifest: &mut Value,
    action: &lifecycle::goal::Action,
    operation: lifecycle::goal::ColdOperation,
    node: Option<&Path>,
) -> Result<Value, String> {
    super::prepare_processes(dir)?;
    let launcher = crate::native::current()?;
    lifecycle::save_json(
        &run.join("goal-metadata.json"),
        &json!({
        "revision":manifest["revision"],"logs":dir,"processes_prepared":true,"launcher_pid":launcher.pid,
        "launcher_birth":launcher.birth}),
    )?;
    let outcome = (|| -> Result<Value, String> {
        let (sender, events) = mpsc::sync_channel(64);
        let (_controls, control_events) = mpsc::sync_channel(1);
        let gate = crate::subteam::AttemptGate::new(run, manifest)?;
        let mut server = Server::metadata(
            options,
            run,
            dir,
            &dir.join("unused-handoff.md"),
            node,
            gate,
            (sender, events),
            control_events,
        )?;
        crate::harness::codex::goal_mutation_capability(dir).map_err(|e| {
            format!("unsupported native goal control: {e}; no mutation sent; update Codex/Team")
        })?;
        let deadline = Instant::now() + super::goal::RPC_TIMEOUT;
        server.request_until("initialize", json!({"clientInfo":{"name":"pira_team","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}), Some(deadline))?;
        server.send(json!({"method":"initialized"}))?;
        let thread = manifest["thread_id"]
            .as_str()
            .ok_or("missing native thread")?
            .to_owned();
        let before = fresh_goal(&mut server, &thread, Some(deadline))?;
        if let Err(error) = crate::harness::codex::goal::request(action, &before, &thread) {
            // This branch follows authenticated owner selection and a validated
            // native snapshot, but precedes every mutation/delivery ledger write.
            return Ok(
                json!({"status":"rejected", "operation":"goal", "action":action.name(),
                "effect_sent":false, "error":error, "goal":before,
                "run_id":manifest["run_id"], "revision":manifest["revision"]}),
            );
        }
        match operation {
            lifecycle::goal::ColdOperation::Inspect => Ok(json!({"goal":before})),
            lifecycle::goal::ColdOperation::Mutate => {
                let receipt = super::goal::apply(
                    &mut server,
                    action,
                    &before,
                    &thread,
                    run,
                    manifest,
                    deadline,
                )?;
                let receipt = super::goal::retain(run, manifest, receipt);
                server.shutdown();
                if manifest.get("goal_control_pending").is_some() {
                    super::goal::recover(run, manifest)?;
                    return Ok(manifest["goal_control_receipt"].clone());
                }
                Ok(receipt)
            }
        }
    })();
    // Drop/shutdown has completed even on preflight/RPC failure. Do not retire
    // unknown deliveries, nor admit another operation, while any scope survives.
    super::settle_metadata(run, &manifest["revision"])?;
    if manifest.get("goal_control_pending").is_some() {
        super::goal::recover(run, manifest)?;
        return Ok(manifest["goal_control_receipt"].clone());
    }
    outcome
}

fn fresh_goal(
    server: &mut Server,
    thread: &str,
    deadline: Option<Instant>,
) -> Result<Value, String> {
    let start = server.received_end;
    let result = server.request_until("thread/goal/get", json!({"threadId":thread}), deadline)?;
    let goal = goal_snapshot(&result, thread)?;
    let mut pending = server.pending.clone();
    while let Some(Event::Protocol(event, frame)) =
        logged_event(&mut server.event_log, &mut pending)?
    {
        if frame.start >= start
            && event["params"]["threadId"] == thread
            && matches!(
                event["method"].as_str(),
                Some("thread/goal/updated" | "thread/goal/cleared")
            )
        {
            let observed = if event["method"] == "thread/goal/cleared" {
                Value::Null
            } else {
                goal_snapshot(&event["params"], thread)?
            };
            // The native ACK may precede its own confirming notification. A
            // matching read is current evidence, not a stale pre-mutation view.
            if observed != goal {
                return Err("native goal changed during state read; stale snapshot discarded; no admission/mutation from this read".into());
            }
        }
    }
    Ok(goal)
}

fn finish_goal_control(
    server: &mut Server,
    pending: &mut super::goal::Pending,
    run: &Path,
    manifest: &mut Value,
    generation: u64,
    observation: u64,
) -> Value {
    loop {
        let event = match server.events.try_recv() {
            Ok(event) => Some(event),
            Err(_) if Instant::now() < pending.deadline => server
                .events
                .recv_timeout(
                    pending
                        .deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(100)),
                )
                .ok(),
            Err(_) => None,
        };
        match event {
            Some(Event::Protocol(value, _)) if value["id"].as_u64() == Some(pending.id) => {
                let receipt = match pending.receive(
                    server,
                    &value,
                    manifest["thread_id"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned()
                        .as_str(),
                    "",
                    generation,
                    observation,
                    true,
                    run,
                    manifest,
                ) {
                    Ok(Some(receipt)) => receipt,
                    Ok(None) => {
                        pending.failure("goal mutation not sent during final control drain".into())
                    }
                    Err(error) => pending.failure(error),
                };
                return super::goal::retain(run, manifest, receipt);
            }
            Some(Event::Closed(_)) => break,
            _ if Instant::now() >= pending.deadline => break,
            _ => {}
        }
    }
    let receipt = pending.failure("sent native goal acknowledgement unavailable at bounded owner settlement; outcome unknown; do not replay".into());
    super::goal::retain(run, manifest, receipt)
}
