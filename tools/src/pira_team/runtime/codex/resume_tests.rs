//! Exercise the real pipe reader with an ACK logged behind a full delivery queue.
use super::*;
use std::process::Command;

#[test]
fn expired_resume_distinguishes_local_refusal_from_retained_peer_ack() {
    check_retained_reply(true, false);
}

#[test]
fn late_retained_reply_cannot_authorize_when_consumer_wakes_after_ingress() {
    check_retained_reply(false, false);
}

#[test]
fn newer_buffered_idle_supersedes_active_resume_snapshot_before_selection() {
    check_retained_reply(true, true);
}

fn check_retained_reply(timely: bool, buffered_idle: bool) {
    let run = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "resume-handshake-{:016x}",
        getrandom::u64().unwrap()
    ));
    crate::private_dir(&run).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(run.clone());
    let name = run.file_name().unwrap().to_str().unwrap();
    let manifest = json!({"run_id":name,"revision":1,"subtree_epoch":0,"parent_run_id":null});
    lifecycle::save_json(&run.join("manifest.json"), &manifest).unwrap();
    lifecycle::save_json(
        &run.join("tree.json"),
        &json!({"version":1,"epoch":0,"blocked":false,
        "members":{name:{"active":true,"revision":1}}}),
    )
    .unwrap();
    let gate = crate::subteam::AttemptGate::new(&run, &manifest).unwrap();
    let mut ack =
        json!({"thread":{"id":"retained"},"sandbox":{"type":"readOnly"},"approvalPolicy":"never"});
    if buffered_idle {
        ack["thread"]["status"] = json!({"type":"active"});
    }
    let mut frames = format!(
        "{}\n{}\n",
        json!({"id":999,"result":"not the ACK"}),
        json!({"id":1,"result":ack})
    );
    if buffered_idle {
        frames.push_str(&format!(
            "{}\n",
            json!({"method":"thread/status/changed","params":{"threadId":"retained","status":{"type":"idle"}}})
        ));
    }
    let before = format!(
        "{}\n",
        json!({"id":1, "result":"pre-dispatch, not the ACK"})
    );
    let mut peer = Command::new("/bin/sh");
    peer.env_clear().current_dir(&run).stdin(Stdio::piped()).args([
        "-c",
        r#"printf '%s' "$2"; read -r request || exit; while [ ! -f release ]; do sleep .01; done; printf '%s' "$1"; cat >/dev/null"#,
        "peer",
        &frames,
        &before,
    ]);
    let transport = Server::spawn(
        &run,
        gate,
        mpsc::sync_channel(if buffered_idle { 3 } else { 2 }),
        mpsc::channel().1,
        crate::harness::Harness::Codex,
        peer,
    )
    .unwrap();
    let mut rpc = Rpc::new(
        transport,
        Some(jsonschema::validator_for(&json!({})).unwrap()),
        &run,
        Access::Worker,
    );
    let params = json!({"threadId":"retained"});
    let error = rpc
        .request_after_enqueue(
            "thread/resume",
            params.clone(),
            Some(Instant::now()),
            || panic!("expired request enqueued"),
            |_| panic!("expired request confirmed"),
        )
        .unwrap_err();
    assert!(error.contains("deadline expired before send"), "{error}");
    assert!(fs::read(run.join("requests.jsonl")).unwrap().is_empty());

    let wait_log = |rpc: &Rpc, bytes: usize| {
        let ready = Instant::now() + Duration::from_secs(5);
        while rpc.transport.event_log.get_ref().metadata().unwrap().len() < bytes as u64 {
            assert!(
                Instant::now() < ready,
                "fake peer did not produce its frames"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_log(&rpc, before.len());
    let deadline = Instant::now() + Duration::from_secs(1);
    let id = rpc
        .begin_request("thread/resume", params, Some(deadline))
        .unwrap();
    // Two unmatched replies occupy both delivery slots; the valid ACK is
    // already retained when the consumer begins after its deadline.
    if !timely {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
    }
    fs::write(run.join("release"), []).unwrap();
    wait_log(&rpc, before.len() + frames.len());
    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
    let result = rpc.response_checking("thread/resume", id, Some(deadline), |evidence| {
        assert!(!matches!(evidence, StartupEvidence::NativeWork));
        Ok(())
    });
    if timely {
        assert_eq!(result.unwrap(), ack);
    } else {
        assert!(result.unwrap_err().contains("late resume reply"));
    }
    assert_eq!(
        fs::read_to_string(run.join("requests.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    rpc.shutdown();
}

#[test]
fn reader_owns_exact_cutoff_even_when_consumer_is_delayed() {
    let d = Instant::now();
    let mut ingress = ProtocolIngress {
        end: 0,
        cutoff: Some((d, 0)),
    };
    ingress.record(1, d - Duration::from_nanos(1));
    ingress.record(2, d);
    ingress.record(3, d + Duration::from_nanos(1));
    assert_eq!(ingress.end, 3);
    assert_eq!(ingress.cutoff.unwrap().1, 2);
}

#[test]
fn only_matching_ordered_native_activity_protects_work() {
    let mut state = ResumeActivity {
        thread: "t".into(),
        ..Default::default()
    };
    let event = |method, thread, id, status| json!({"method":method,"params":{"threadId":thread,"turn":{"id":id,"status":status}}});
    assert_eq!(state.last(), "silence");
    state.observe(&event("turn/started", "other", "a", "inProgress"));
    assert_eq!(state.last(), "unrelated activity only");
    assert!(!state.active());
    state.observe(&event("turn/completed", "t", "old", "completed"));
    state.observe(&event("turn/started", "t", "old", "inProgress"));
    assert!(!state.active());
    state.observe(&event("turn/started", "t", "a", "inProgress"));
    state.observe(&event("turn/completed", "other", "a", "completed"));
    state.observe(&event("turn/completed", "t", "b", "completed"));
    assert!(state.active());
    state.observe(&event("turn/completed", "t", "a", "completed"));
    assert!(!state.active());
    let status =
        |s| json!({"method":"thread/status/changed","params":{"threadId":"t","status":{"type":s}}});
    state.observe(&status("active"));
    assert!(state.active());
    state.observe(&status("idle"));
    assert!(!state.active());
}
