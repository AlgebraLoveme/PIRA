//! Model-free fault injection at the pending ledger's save boundary.
use super::*;
use crate::lifecycle::goal::Action;
use std::process::Command;

enum Failure {
    BeforeRename,
    AfterRename,
    LocalParentSync,
}

#[test]
fn journal_save_failure_cannot_substitute_or_displace_an_older_unknown() {
    for (failure, restore_failure) in [
        (Failure::BeforeRename, None),
        (Failure::AfterRename, None),
        (Failure::AfterRename, Some("before rename")),
        (Failure::AfterRename, Some("after rename")),
    ] {
        check_failed_admission(failure, restore_failure);
    }
}

#[test]
fn local_parent_sync_failure_prevents_enqueue_and_syncs_rollback() {
    check_failed_admission(Failure::LocalParentSync, None);
}

fn check_failed_admission(failure: Failure, restore_failure: Option<&str>) {
    let published = !matches!(failure, Failure::BeforeRename);
    let fail_local_sync = matches!(failure, Failure::LocalParentSync);
    let run = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "pira-goal-journal-{:016x}",
        getrandom::u64().unwrap()
    ));
    crate::private_dir(&run).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(run.clone());
    let path = run.join("manifest.json");
    let old_pending = json!({"action":"edit","objective":"old","logs":run.join("previous"),
            "events_offset":76,"request_id":1,"revision":1});
    let prior = json!({"run_id":run.file_name().unwrap().to_str(),"revision":2,"subtree_epoch":0,
            "parent_run_id":null,"goal_control_pending":old_pending,
            "goal_control_receipt":{"status":"unknown","action":"edit","revision":1,"request_id":1},
            "goal_control_unresolved":[{"previous":"entry"}]});
    lifecycle::save_json(&path, &prior).unwrap();
    let mut manifest = prior.clone();
    manifest["in_memory_only"] = json!("not previously published");
    let in_memory = manifest.clone();
    let gate = crate::subteam::AttemptGate::new(&run, &manifest).unwrap();
    let mut cmd = Command::new("/bin/cat");
    cmd.env_clear().stdin(Stdio::piped());
    let server = Server::spawn(
        &run,
        gate,
        mpsc::sync_channel(4),
        mpsc::channel().1,
        crate::harness::Harness::Codex,
        cmd,
    )
    .unwrap();
    let mut rpc = Rpc::new(
        server,
        Some(jsonschema::validator_for(&json!({})).unwrap()),
        &run,
        Access::Worker,
    );
    lifecycle::save_json(
        &run.join("tree.json"),
        &json!({"version":1,"epoch":0,"blocked":false,
            "members":{(run.file_name().unwrap().to_str().unwrap()):{"active":true,"revision":2}}}),
    )
    .unwrap();

    let mut attempts = 0;
    let mut syncs = 0;
    let receipt = goal::apply_using(
        &mut rpc,
        &Action::Clear,
        &Value::Null,
        "thread",
        &run,
        &mut manifest,
        Instant::now() + goal::RPC_TIMEOUT,
        |path, value| {
            attempts += 1;
            if attempts == 1 {
                assert_eq!(value["goal_control_pending"]["action"], "clear");
                assert_eq!(value["goal_control_unresolved"][1]["pending"], old_pending);
                assert_eq!(
                    value["goal_control_unresolved"][1]["receipt"],
                    prior["goal_control_receipt"]
                );
                if published {
                    lifecycle::save_json(path, value)?;
                    if fail_local_sync {
                        return Ok(());
                    }
                    return Err("injected directory sync failure after rename".into());
                }
                return Err("injected pre-rename failure".into());
            }
            assert_eq!(value, &prior);
            if restore_failure == Some("before rename") {
                return Err("injected restore failure before rename".into());
            }
            lifecycle::save_json(path, value)?;
            if restore_failure == Some("after rename") {
                return Err("injected restore failure after rename".into());
            }
            Ok(())
        },
        |parent| {
            assert_eq!(parent, run);
            syncs += 1;
            let visible = lifecycle::read_json(&parent.join("manifest.json")).unwrap();
            assert!(
                std::fs::read(parent.join("requests.jsonl"))
                    .unwrap()
                    .is_empty()
            );
            if fail_local_sync && syncs == 1 {
                assert_eq!(visible["goal_control_pending"]["action"], "clear");
                return Err(std::io::Error::other("injected parent sync failure"));
            }
            assert_eq!(visible, prior);
            crate::storage::sync_directory(parent)
        },
    )
    .unwrap();
    let receipt = goal::retain(&run, &mut manifest, receipt);
    let publication = if fail_local_sync {
        "sync local goal journal directory: injected parent sync failure"
    } else if published {
        "injected directory sync failure after rename"
    } else {
        "injected pre-rename failure"
    };
    let recovery = restore_failure
        .map(|phase| {
            format!("; unsent goal ledger restoration unresolved: injected restore failure {phase}")
        })
        .unwrap_or_default();
    assert_eq!(
        receipt,
        json!({"status":"rejected","operation":"goal","action":"clear",
            "effect_sent":false,"run_id":prior["run_id"],"revision":2,
            "error":format!("goal mutation not sent: {publication}{recovery}")})
    );
    assert_eq!(manifest, in_memory);
    rpc.shutdown();
    assert!(
        std::fs::read(run.join("requests.jsonl"))
            .unwrap()
            .is_empty()
    );
    assert!(std::fs::read(run.join("events.jsonl")).unwrap().is_empty());
    let visible = lifecycle::read_json(&path).unwrap();
    if restore_failure == Some("before rename") {
        assert_eq!(visible["goal_control_pending"]["action"], "clear");
        assert_eq!(
            visible["goal_control_unresolved"][1]["pending"],
            old_pending
        );
    } else {
        assert_eq!(visible, prior, "publication before failure: {published}");
    }
    assert_eq!(attempts, if published { 2 } else { 1 });
    if fail_local_sync {
        assert_eq!(
            syncs, 2,
            "admission and restoration must both sync their rename"
        );
    }
}
