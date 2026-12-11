#[cfg(unix)]
#[test]
fn run_lock_releases_while_duplicate_is_still_open() {
    let dir = TestDir::new();
    let run = dir.0.join("run");
    private_dir(&run).unwrap();
    let first = owner(&run).unwrap();
    // Like a child paused before exec, this holds a reference to the same open file.
    let inherited = first._lock.0.try_clone().unwrap();
    let contender = OpenOptions::new()
        .read(true)
        .write(true)
        .open(run.join("run.lock"))
        .unwrap();
    assert!(matches!(
        contender.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));

    drop(first);
    let _next = owner(&run).expect("a retained descriptor must not delay the next owner");
    drop(inherited);
    assert!(matches!(
        contender.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
}

fn resume_fixture() -> (TestDir, PathBuf, Value, Value) {
    let dir = TestDir::new();
    let run = dir.0.join("run");
    private_dir(&run).unwrap();
    private_dir(&run.join("revisions")).unwrap();
    private_dir(&run.join("revisions/000001")).unwrap();
    let manifest = json!({"run_id":"run","revision":1,"status":"completed",
        "creator_main_session_id":"fixture-root","parent_run_id":null,"subtree_epoch":7,
        "thread_id":"fixture-thread","usage":{},"revisions":[{"revision":1,"status":"completed"}]});
    let tree = json!({"version":1,"epoch":7,"blocked":false,
        "members":{"run":{"active":false,"revision":1,"blocked":false,
            "launcher_pid":123,"launcher_birth":456,"credential_claimed":true}}});
    save_json(&run.join("manifest.json"), &manifest).unwrap();
    save_json(&run.join("revisions/000001/manifest.json"), &manifest).unwrap();
    save_json(&run.join("tree.json"), &tree).unwrap();
    (dir, run, manifest, tree)
}

#[test]
fn failed_resume_publication_undoes_admission_and_allows_guarded_recovery() {
    let (_dir, run, original, tree) = resume_fixture();
    let original_bytes = fs::read(run.join("manifest.json")).unwrap();
    let owner = super::owner(&run).unwrap();
    let obstacle = run.join(format!("manifest.{}.tmp", std::process::id()));
    fs::write(&obstacle, b"not owned by this revision").unwrap();
    let mut next = original.clone();
    next["revision"] = json!(2);
    let mut options = crate::tests::options(&[
        "fixture",
        "--store",
        run.parent().unwrap().to_str().unwrap(),
    ])
    .unwrap();
    let error = admitted_revision(&mut options, &run, &mut next, &owner).unwrap_err();
    assert!(error.contains("manifest."));
    assert!(!error.contains("admission retained"), "{error}");
    assert_eq!(fs::read(run.join("manifest.json")).unwrap(), original_bytes);
    assert_eq!(
        fs::read(run.join("revisions/000001/manifest.json")).unwrap(),
        original_bytes
    );
    assert_eq!(read_json(&run.join("tree.json")).unwrap(), tree);
    assert!(!run.join("revisions/000002").exists());
    assert_eq!(fs::read(&obstacle).unwrap(), b"not owned by this revision");
    fs::remove_file(obstacle).unwrap();
    drop(owner);
    assert_eq!(
        crate::subteam::interrupt(&run, true).unwrap()["status"],
        "stopped"
    );
    // Exercise supported admission/publication after explicit interruption, without a backend.
    let owner = super::owner(&run).unwrap();
    next = original;
    next["revision"] = json!(2);
    let admission = crate::subteam::admit(&run, &mut next, true, &owner).unwrap();
    next["status"] = json!("running");
    begin_revision(&run.join("revisions/000002"), || {
        save_json(&run.join("manifest.json"), &next)
    })
    .unwrap();
    admission.undo_unpublished().unwrap();
    let current = read_json(&run.join("tree.json")).unwrap();
    assert_eq!(current["blocked"], false);
    assert_eq!(current["epoch"], 8);
    assert_eq!(current["members"]["run"]["active"], true);
    assert_eq!(current["members"]["run"]["revision"], 2);
    assert_eq!(read_json(&run.join("manifest.json")).unwrap(), next);
}

#[test]
fn failed_resume_allocation_preserves_payload_and_restores_only_admission() {
    let (_dir, run, mut next, tree) = resume_fixture();
    let owner = owner(&run).unwrap();
    let snapshot = run.join("revisions/000002");
    private_dir(&snapshot).unwrap();
    fs::write(snapshot.join("keep"), b"unrelated payload").unwrap();
    next["revision"] = json!(2);
    let mut options = crate::tests::options(&[
        "fixture",
        "--store",
        run.parent().unwrap().to_str().unwrap(),
    ])
    .unwrap();
    assert!(admitted_revision(&mut options, &run, &mut next, &owner).is_err());
    assert_eq!(read_json(&run.join("tree.json")).unwrap(), tree);
    assert_eq!(
        fs::read(snapshot.join("keep")).unwrap(),
        b"unrelated payload"
    );
    assert_eq!(
        read_json(&run.join("manifest.json")).unwrap()["revision"],
        1
    );
}

#[test]
fn admission_undo_waits_for_tree_lock_and_preserves_concurrent_gates() {
    let (_dir, run, mut next, original_tree) = resume_fixture();
    let owner = owner(&run).unwrap();
    next["revision"] = json!(2);
    let admission = crate::subteam::admit(&run, &mut next, true, &owner).unwrap();
    let other_run = run.clone();
    let (ready, acquired) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let concurrent = std::thread::spawn(move || {
        let _lock = crate::subteam::lock(&other_run).unwrap();
        ready.send(()).unwrap();
        wait.recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        let mut tree = read_json(&other_run.join("tree.json")).unwrap();
        tree["blocked"] = json!(true);
        tree["members"]["run"]["blocked"] = json!(true);
        tree["members"]["other"] = json!({"active":false,"revision":4,"blocked":true});
        save_json(&other_run.join("tree.json"), &tree).unwrap();
    });
    acquired
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    crate::subteam::on_lock_contention(move || release.send(()).unwrap());
    admission.undo_unpublished().unwrap();
    concurrent.join().unwrap();
    let current = read_json(&run.join("tree.json")).unwrap();
    assert_eq!(current["blocked"], true);
    assert_eq!(current["epoch"], 7);
    let mut previous = original_tree["members"]["run"].clone();
    previous["blocked"] = json!(true);
    assert_eq!(current["members"]["run"], previous);
    assert_eq!(
        current["members"]["other"],
        json!({"active":false,"revision":4,"blocked":true})
    );
}

#[test]
fn admission_undo_refuses_changed_epoch_identity_or_claim() {
    for (field, value) in [
        ("epoch", json!(8)),
        ("revision", json!(3)),
        ("launcher_pid", json!(1)),
        ("launcher_birth", json!(0)),
        ("credential_claimed", json!(true)),
        ("active", json!(false)),
        ("unknown", json!(true)),
    ] {
        let (_dir, run, mut next, _) = resume_fixture();
        let owner = owner(&run).unwrap();
        next["revision"] = json!(2);
        let admission = crate::subteam::admit(&run, &mut next, true, &owner).unwrap();
        let mut changed = read_json(&run.join("tree.json")).unwrap();
        if field == "epoch" {
            changed["epoch"] = value;
        } else {
            changed["members"]["run"][field] = value;
        }
        save_json(&run.join("tree.json"), &changed).unwrap();
        assert!(admission.undo_unpublished().is_err(), "{field}");
        assert_eq!(
            read_json(&run.join("tree.json")).unwrap(),
            changed,
            "{field}"
        );
    }
}

#[test]
fn admission_undo_never_reverts_published_or_changed_manifest() {
    for status in ["running", "completed", "incomplete"] {
        let (_dir, run, mut next, _) = resume_fixture();
        let owner = owner(&run).unwrap();
        next["revision"] = json!(2);
        let admission = crate::subteam::admit(&run, &mut next, true, &owner).unwrap();
        next["status"] = json!(status);
        save_json(&run.join("manifest.json"), &next).unwrap();
        let admitted = read_json(&run.join("tree.json")).unwrap();
        admission.undo_unpublished().unwrap();
        assert_eq!(read_json(&run.join("manifest.json")).unwrap(), next);
        assert_eq!(read_json(&run.join("tree.json")).unwrap(), admitted);
    }
}

#[test]
fn admission_undo_is_disarmed_once_publication_is_acknowledged() {
    let (_dir, run, mut next, _) = resume_fixture();
    let owner = owner(&run).unwrap();
    next["revision"] = json!(2);
    let mut admission = crate::subteam::admit(&run, &mut next, true, &owner).unwrap();
    next["status"] = json!("running");
    save_json(&run.join("manifest.json"), &next).unwrap();
    admission.published();
    // Later loss of metadata must not re-arm setup rollback or rewrite the tree.
    fs::write(run.join("manifest.json"), b"unreadable later state").unwrap();
    let admitted = read_json(&run.join("tree.json")).unwrap();
    admission.undo_unpublished().unwrap();
    assert_eq!(read_json(&run.join("tree.json")).unwrap(), admitted);
}

#[test]
fn failed_admission_save_keeps_prior_tree_and_unowned_temporary_file() {
    let (_dir, run, mut next, tree) = resume_fixture();
    let owner = owner(&run).unwrap();
    next["revision"] = json!(2);
    let obstacle = run.join(format!("tree.{}.tmp", std::process::id()));
    fs::write(&obstacle, b"unrelated atomic-write temporary file").unwrap();
    assert!(crate::subteam::admit(&run, &mut next, true, &owner).is_err());
    assert_eq!(read_json(&run.join("tree.json")).unwrap(), tree);
    assert_eq!(
        fs::read(&obstacle).unwrap(),
        b"unrelated atomic-write temporary file"
    );
    fs::remove_file(obstacle).unwrap();
    crate::subteam::admit(&run, &mut next, true, &owner)
        .unwrap()
        .undo_unpublished()
        .unwrap();
    assert_eq!(read_json(&run.join("tree.json")).unwrap(), tree);
}

#[test]
fn admission_undo_does_not_repair_unknown_prior_member_or_manifest() {
    for unknown in ["member", "manifest"] {
        let (_dir, run, mut next, _) = resume_fixture();
        let owner = owner(&run).unwrap();
        next["revision"] = json!(2);
        let mut admission = crate::subteam::admit(&run, &mut next, true, &owner).unwrap();
        if unknown == "member" {
            admission
                .set_prior_member_for_test(json!({"revision":1,"active":true,"blocked":false}));
        }
        if unknown == "manifest" {
            fs::write(run.join("manifest.json"), b"invalid metadata").unwrap();
        }
        let admitted = read_json(&run.join("tree.json")).unwrap();
        assert!(admission.undo_unpublished().is_err(), "{unknown}");
        assert_eq!(read_json(&run.join("tree.json")).unwrap(), admitted);
    }
}

#[test]
fn unrestorable_member_is_refused_before_tree_or_revision_changes() {
    for fault in ["active", "wrong_revision", "reservation", "missing"] {
        let (_dir, run, mut next, mut tree) = resume_fixture();
        match fault {
            "active" => tree["members"]["run"]["active"] = json!(true),
            "wrong_revision" => tree["members"]["run"]["revision"] = json!(9),
            "reservation" => tree["members"]["run"]["prepublication"] = json!({}),
            _ => {
                tree["members"].as_object_mut().unwrap().remove("run");
            }
        }
        save_json(&run.join("tree.json"), &tree).unwrap();
        let owner = owner(&run).unwrap();
        let before = fs::read(run.join("manifest.json")).unwrap();
        next["revision"] = json!(2);
        assert!(
            crate::subteam::admit(&run, &mut next, true, &owner).is_err(),
            "{fault}"
        );
        assert_eq!(read_json(&run.join("tree.json")).unwrap(), tree, "{fault}");
        assert_eq!(fs::read(run.join("manifest.json")).unwrap(), before);
        assert!(!run.join("revisions/000002").exists());
    }
}

#[test]
fn metadata_backfilled_creator_must_match_original_legacy_evidence() {
    let (_dir, run, mut latest, _) = resume_fixture();
    let mut legacy = latest.clone();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("creator_main_session_id");
    legacy["execution_permissions"] =
        json!({"source":"verified-caller-turn-context","caller_thread_id":"fixture-root"});
    save_json(&run.join("revisions/000001/manifest.json"), &legacy).unwrap();
    let owner = owner(&run).unwrap();
    crate::subteam::require_settled(&run, &latest, &owner).unwrap();
    latest["creator_main_session_id"] = json!("wrong-session");
    assert!(crate::subteam::require_settled(&run, &latest, &owner).is_err());
}

#[test]
fn admission_requires_the_matching_run_owner() {
    let (dir, run, mut next, tree) = resume_fixture();
    let other = dir.0.join("other");
    private_dir(&other).unwrap();
    let owner = owner(&other).unwrap();
    next["revision"] = json!(2);
    assert!(crate::subteam::admit(&run, &mut next, true, &owner).is_err());
    assert_eq!(read_json(&run.join("tree.json")).unwrap(), tree);
}

#[test]
fn initial_setup_failure_removes_only_own_unpublished_admission() {
    for failure in ["manifest", "allocation"] {
        let dir = TestDir::new();
        let run = dir.0.join("new-run");
        private_dir(&run).unwrap();
        fs::write(run.join("keep"), b"unrelated payload").unwrap();
        let obstacle = run.join(format!("manifest.{}.tmp", std::process::id()));
        if failure == "manifest" {
            fs::write(&obstacle, b"not our atomic write").unwrap();
        } else {
            private_dir(&run.join("revisions")).unwrap();
        }
        let owner = owner(&run).unwrap();
        let mut manifest = json!({"run_id":"new-run","parent_run_id":null,"revision":1,
            "usage":{},"revisions":[],"creator_main_session_id":"fixture-root"});
        let mut options =
            crate::tests::options(&["fixture", "--store", dir.0.to_str().unwrap()]).unwrap();
        let error = admitted_revision(&mut options, &run, &mut manifest, &owner).unwrap_err();
        assert!(!error.contains("admission retained"), "{error}");
        assert!(!run.join("manifest.json").exists());
        let tree = read_json(&run.join("tree.json")).unwrap();
        assert!(tree["members"].get("new-run").is_none());
        assert_eq!(fs::read(run.join("keep")).unwrap(), b"unrelated payload");
        if failure == "manifest" {
            assert_eq!(fs::read(obstacle).unwrap(), b"not our atomic write");
        }
    }
}

#[test]
fn initial_admission_never_undoes_unknown_or_acknowledged_publication() {
    for acknowledged in [false, true] {
        let dir = TestDir::new();
        let run = dir.0.join("new-run");
        private_dir(&run).unwrap();
        let owner = owner(&run).unwrap();
        let mut manifest = json!({"run_id":"new-run","parent_run_id":null,"revision":1});
        let mut admission = crate::subteam::admit(&run, &mut manifest, false, &owner).unwrap();
        fs::write(run.join("manifest.json"), b"unknown publication").unwrap();
        if acknowledged {
            admission.published();
            fs::remove_file(run.join("manifest.json")).unwrap();
        }
        let tree = read_json(&run.join("tree.json")).unwrap();
        admission.undo_unpublished().unwrap();
        assert_eq!(read_json(&run.join("tree.json")).unwrap(), tree);
    }
}

#[cfg(unix)]
#[test]
fn published_pre_process_goal_recovery_requires_explicit_unambiguous_evidence() {
    const FIXTURE: &str = "PIRA_TEST_INITIAL_GOAL_PHASE";
    if let Some(input) = std::env::var_os(FIXTURE) {
        let (run, state): (PathBuf, String) =
            serde_json::from_str(&input.to_string_lossy()).unwrap();
        let mut next = read_json(&run.join("manifest.json")).unwrap();
        next["revision"] = json!(2);
        let owner = owner(&run).unwrap();
        let mut admission = crate::subteam::admit_goal(&run, &mut next, &owner).unwrap();
        let logs = run.join("revisions/000002");
        let launcher = crate::native::current().unwrap();
        next["startup"] = json!({"revision":2,"state":"preparing", "logs":logs,
            "processes_prepared":true,"launcher_pid":launcher.pid,"launcher_birth":launcher.birth});
        next["status"] = json!("running");
        next["attempts"] = json!([{"logs":logs,"status":"running","processes_prepared":true}]);
        begin_revision(&logs, || {
            crate::runtime::prepare_processes(&logs)?;
            save_json(&run.join("manifest.json"), &next)
        })
        .unwrap();
        admission.published();
        if state != "not_started" {
            let path = logs.join("schema-process.json");
            let mut evidence = read_json(&path).unwrap();
            evidence["state"] = json!(if state == "spawning" {
                "spawning"
            } else {
                "bound"
            });
            if state == "wrong_launcher" {
                evidence["state"] = json!("not_started");
                evidence["launcher_pid"] = json!(1);
            }
            if state == "uncertain_birth" {
                evidence["backend_pid"] = json!(launcher.pid);
                evidence["backend_birth"] = json!(0);
            }
            save_json(&path, &evidence).unwrap();
        }
        // Simulate owner death after durable publication without running any backend.
        std::process::exit(0);
    }
    for (state, pending) in [
        ("not_started", "none"),
        ("spawning", "none"),
        ("uncertain_birth", "none"),
        ("not_started", "older"),
        ("spawning", "older"),
        ("wrong_launcher", "older"),
        ("not_started", "current"),
        ("not_started", "future"),
        ("not_started", "missing_revision"),
        ("not_started", "missing_request"),
    ] {
        let (_dir, run, original, _) = resume_fixture();
        let artifact = run.join("old-handoff.txt");
        fs::write(&artifact, b"retained work").unwrap();
        let mut original = original;
        original["artifact"] = json!(artifact);
        if pending != "none" {
            original["goal_control_pending"] =
                json!({"revision":1,"request_id":11,"action":"clear","logs":run,"events_offset":0});
            original["goal_control_receipt"] =
                json!({"revision":1,"status":"unknown","action":"clear","logs":run});
            original["goal_control_unresolved"] =
                json!([{"pending":{"revision":1,"request_id":8},"receipt":{"status":"unknown"}}]);
            let identity = original["goal_control_pending"].as_object_mut().unwrap();
            match pending {
                "current" => {
                    identity.insert("revision".into(), json!(2));
                }
                "future" => {
                    identity.insert("revision".into(), json!(3));
                }
                "missing_revision" => {
                    identity.remove("revision");
                }
                "missing_request" => {
                    identity.remove("request_id");
                }
                _ => {}
            }
        }
        let snapshot = run.join("revisions/000001/manifest.json");
        let snapshot_before = fs::read(&snapshot).unwrap();
        save_json(&run.join("manifest.json"), &original).unwrap();
        let test = std::thread::current().name().unwrap().to_owned();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--test-threads=1"])
            .env(FIXTURE, json!([run, state]).to_string())
            .status()
            .unwrap();
        assert!(status.success());
        let outcome = crate::subteam::interrupt(&run, true);
        let retained = read_json(&run.join("manifest.json")).unwrap();
        let tree = read_json(&run.join("tree.json")).unwrap();
        if state == "not_started" && matches!(pending, "none" | "older") {
            assert_eq!(outcome.unwrap()["status"], "stopped");
            assert_eq!(retained["status"], "interrupted");
            assert_eq!(tree["members"]["run"]["active"], false);
        } else {
            assert!(outcome.is_err(), "{state}");
            assert_eq!(retained["status"], "running");
            assert_eq!(tree["members"]["run"]["active"], true);
        }
        assert_eq!(fs::read(snapshot).unwrap(), snapshot_before);
        for key in [
            "goal_control_pending",
            "goal_control_receipt",
            "goal_control_unresolved",
        ] {
            assert_eq!(
                retained.get(key),
                original.get(key),
                "{state}/{pending}: {key}"
            );
        }
        assert_eq!(retained["artifact"], original["artifact"]);
        assert_eq!(fs::read(artifact).unwrap(), b"retained work");
    }
}

#[test]
fn metadata_schema_directory_refusal_retires_only_unstarted_operation() {
    let (_dir, run, mut manifest, tree) = resume_fixture();
    let before = manifest.clone();
    let owner = owner(&run).unwrap();
    let logs = run.join("goal-control-fixture");
    private_dir(&logs).unwrap();
    private_dir(&logs.join("backend-schema")).unwrap();
    let mut options = crate::tests::options(&[
        "fixture",
        "--store",
        run.parent().unwrap().to_str().unwrap(),
    ])
    .unwrap();
    options.authentication = crate::authentication::Authentication::SelectedCaller(
        std::env::current_exe().unwrap(),
        crate::authentication::provider::Config::default(),
        None,
    );
    options.execution = crate::profile::Execution::from_context(&json!({
        "cwd":run,"approval_policy":"never", "sandbox_policy":{"type":"danger-full-access"}
    }))
    .unwrap();
    options.temp_workspace = Some(temp::prepare(&options, &run).unwrap());
    let error = runtime::codex::settled_goal(
        &options,
        &run,
        &logs,
        &mut manifest,
        &goal::Action::Clear,
        goal::ColdOperation::Mutate,
        None,
    )
    .unwrap_err();
    assert!(error.contains("create backend schema directory"), "{error}");
    assert!(!run.join("goal-metadata.json").exists());
    assert_eq!(manifest, before);
    assert_eq!(read_json(&run.join("manifest.json")).unwrap(), before);
    assert_eq!(read_json(&run.join("tree.json")).unwrap(), tree);
    for name in ["schema-process.json", "backend-process.json"] {
        assert_eq!(read_json(&logs.join(name)).unwrap()["state"], "not_started");
    }
    drop(owner);
}

#[test]
fn visible_initial_manifest_error_keeps_its_recovery_evidence() {
    for revision in [1, 2] {
        let (_dir, run, mut manifest, _) = resume_fixture();
        let snapshot = run.join(format!("revisions/{revision:06}"));
        let logs = if revision == 1 {
            fs::remove_file(run.join("manifest.json")).unwrap();
            fs::remove_file(run.join("tree.json")).unwrap();
            fs::remove_file(snapshot.join("manifest.json")).unwrap();
            fs::remove_dir(&snapshot).unwrap();
            run.clone()
        } else {
            snapshot.clone()
        };
        let owner = owner(&run).unwrap();
        manifest["revision"] = json!(revision);
        let mut admission =
            crate::subteam::admit(&run, &mut manifest, revision == 2, &owner).unwrap();
        manifest["status"] = json!("running");
        let error = publish_initial(&snapshot, &logs, &mut admission, || {
            save_json(&run.join("manifest.json"), &manifest)?;
            Err("post-rename sync failed".into())
        })
        .unwrap_err();
        assert_eq!(error, "post-rename sync failed");
        admission.undo_unpublished().unwrap();
        assert!(snapshot.is_dir());
        assert_eq!(read_json(&run.join("manifest.json")).unwrap(), manifest);
        assert_eq!(
            read_json(&run.join("tree.json")).unwrap()["members"]["run"]["active"],
            true
        );
        for name in ["schema-process.json", "backend-process.json"] {
            assert_eq!(read_json(&logs.join(name)).unwrap()["state"], "not_started");
        }
    }
}

#[test]
fn terminal_history_gap_cannot_reopen_admission() {
    for fault in ["missing snapshot", "missing history", "different history"] {
        let (_dir, run, mut latest, tree) = resume_fixture();
        let owner = owner(&run).unwrap();
        let snapshot = run.join("revisions/000001/manifest.json");
        match fault {
            "missing snapshot" => fs::remove_file(snapshot).unwrap(),
            "missing history" => {
                latest["revisions"] = json!([]);
                save_json(&run.join("manifest.json"), &latest).unwrap();
                save_json(&snapshot, &latest).unwrap();
            }
            _ => {
                let mut different = latest.clone();
                different["revisions"][0]["status"] = json!("failed");
                save_json(&snapshot, &different).unwrap();
            }
        }
        latest["revision"] = json!(2);
        assert!(
            crate::subteam::admit(&run, &mut latest, true, &owner).is_err(),
            "{fault}"
        );
        assert_eq!(read_json(&run.join("tree.json")).unwrap(), tree);
    }
}

#[test]
fn committed_legacy_root_can_admit_without_prior_tree() {
    for policy in [None, Some(6), Some(12), Some(13), Some(16), Some(17)] {
        let (_dir, run, mut prior, _) = resume_fixture();
        prior.as_object_mut().unwrap().remove("parent_run_id");
        prior.as_object_mut().unwrap().remove("subtree_epoch");
        // This tests tree admission under an already held owner, not CLI authorization.
        // Earlier writers did not record a creator ID (and schema 3 provided no
        // verified permission evidence from which current CLI could recover it).
        if policy.is_none_or(|version| version < 16) {
            prior
                .as_object_mut()
                .unwrap()
                .remove("creator_main_session_id");
        }
        prior["transport"] = json!("app-server");
        prior["schema_version"] = json!(if policy.is_some() { 4 } else { 3 });
        if let Some(v) = policy {
            prior["worker_policy_version"] = json!(v);
        }
        save_json(&run.join("manifest.json"), &prior).unwrap();
        save_json(&run.join("revisions/000001/manifest.json"), &prior).unwrap();
        fs::remove_file(run.join("tree.json")).unwrap();
        assert!(
            crate::subteam::interrupt(&run, true)
                .unwrap_err()
                .contains("no gate created")
        );
        assert!(!run.join("tree.json").exists());
        assert_eq!(read_json(&run.join("manifest.json")).unwrap(), prior);
        let owner = owner(&run).unwrap();
        let mut next = prior;
        next["revision"] = json!(2);
        let _admission = crate::subteam::admit(&run, &mut next, true, &owner).unwrap();
        assert_eq!(
            read_json(&run.join("tree.json")).unwrap()["members"]["run"]["revision"],
            2
        );
    }
}

#[test]
fn missing_modern_tree_cannot_be_reconstructed_from_latest_or_used_for_gate_control() {
    for fault in [
        "epoch",
        "null_parent",
        "coordinator",
        "policy",
        "modern_snapshot",
        "missing_policy",
    ] {
        let (_dir, run, mut latest, _) = resume_fixture();
        latest.as_object_mut().unwrap().remove("subtree_epoch");
        latest.as_object_mut().unwrap().remove("parent_run_id");
        latest["transport"] = json!("app-server");
        latest["schema_version"] = json!(4);
        latest["worker_policy_version"] = json!(17);
        match fault {
            "epoch" => latest["subtree_epoch"] = json!(0),
            "null_parent" => latest["parent_run_id"] = Value::Null,
            "coordinator" => latest["allow_subteam"] = json!(true),
            "policy" => latest["worker_policy_version"] = json!(19),
            "missing_policy" => {
                latest
                    .as_object_mut()
                    .unwrap()
                    .remove("worker_policy_version");
            }
            _ => {}
        }
        let mut snapshot = latest.clone();
        if fault == "modern_snapshot" {
            snapshot["subtree_epoch"] = json!(7);
        }
        save_json(&run.join("manifest.json"), &latest).unwrap();
        save_json(&run.join("revisions/000001/manifest.json"), &snapshot).unwrap();
        fs::remove_file(run.join("tree.json")).unwrap();
        let owner = owner(&run).unwrap();
        let mut next = latest.clone();
        next["revision"] = json!(2);
        assert!(
            crate::subteam::admit(&run, &mut next, true, &owner).is_err(),
            "{fault}"
        );
        drop(owner);
        assert!(crate::subteam::interrupt(&run, true).is_err(), "{fault}");
        assert!(!run.join("tree.json").exists(), "{fault}");
        assert!(!run.join("revisions/000002").exists());
        assert_eq!(read_json(&run.join("manifest.json")).unwrap(), latest);
        assert_eq!(
            read_json(&run.join("revisions/000001/manifest.json")).unwrap(),
            snapshot
        );
    }
}

#[test]
fn failed_parent_sync_precedes_latest_and_permits_durable_undo() {
    let (_dir, run, prior, tree) = resume_fixture();
    let owner = owner(&run).unwrap();
    let mut next = prior.clone();
    next["revision"] = json!(2);
    let admission = crate::subteam::admit(&run, &mut next, true, &owner).unwrap();
    let revisions = run.join("revisions");
    let snapshot = revisions.join("000002");
    let error = begin_revision_with_sync(
        &snapshot,
        |path| {
            assert_eq!(path, revisions);
            assert!(snapshot.is_dir());
            assert_eq!(read_json(&run.join("manifest.json")).unwrap(), prior);
            assert!(
                read_json(&run.join("tree.json")).unwrap()["members"]["run"]["prepublication"]
                    .is_object()
            );
            Err(std::io::Error::other("injected parent sync failure"))
        },
        || panic!("must not publish running latest"),
    )
    .unwrap_err();
    assert!(error.contains("injected parent sync failure"));
    assert!(!snapshot.exists());
    admission.undo_unpublished().unwrap();
    assert_eq!(read_json(&run.join("manifest.json")).unwrap(), prior);
    assert_eq!(read_json(&run.join("tree.json")).unwrap(), tree);
}

#[test]
fn dead_prepublication_owner_recovery_requires_exact_unstarted_allocation() {
    const FIXTURE: &str = "PIRA_TEST_PREPUBLICATION_OWNER_EXIT";
    if let Some(input) = std::env::var_os(FIXTURE) {
        let (run, phase): (PathBuf, String) =
            serde_json::from_str(&input.to_string_lossy()).unwrap();
        let owner = owner(&run).unwrap();
        let mut next = read_json(&run.join("manifest.json")).unwrap();
        next["revision"] = json!(2);
        let mut admission = crate::subteam::admit(&run, &mut next, true, &owner).unwrap();
        let dir = run.join("revisions/000002");
        if phase == "published" {
            next["status"] = json!("running");
            publish_initial(&dir, &dir, &mut admission, || {
                save_json(&run.join("manifest.json"), &next)
            })
            .unwrap();
        } else if phase == "prepared" {
            publish_initial(&dir, &dir, &mut admission, || std::process::exit(0)).unwrap();
        } else if phase != "reserved" {
            private_dir(&dir).unwrap();
            if phase != "empty" {
                crate::runtime::prepare_processes(&dir).unwrap();
                if phase == "partial" {
                    fs::remove_file(dir.join("backend-process.json")).unwrap();
                }
            }
        }
        std::process::exit(0);
    }
    for (phase, fault) in [
        ("reserved", ""),
        ("empty", ""),
        ("partial", ""),
        ("prepared", ""),
        ("prepared", "missing_snapshot"),
        ("prepared", "changed_latest"),
        ("prepared", "changed_snapshot"),
        ("prepared", "epoch"),
        ("prepared", "unexpected_file"),
        ("prepared", "spawning"),
        ("prepared", "runtime"),
        ("prepared", "wrong_launcher"),
        ("published", "rewound_latest"),
    ] {
        let (_dir, run, prior, original_tree) = resume_fixture();
        let test = std::thread::current().name().unwrap().to_owned();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--test-threads=1"])
            .env(FIXTURE, json!([run, phase]).to_string())
            .status()
            .unwrap();
        assert!(status.success());
        let snapshot = run.join("revisions/000001/manifest.json");
        let dir = run.join("revisions/000002");
        let latest = run.join("manifest.json");
        let tree_path = run.join("tree.json");
        let mut tree = read_json(&tree_path).unwrap();
        match fault {
            "missing_snapshot" => fs::remove_file(&snapshot).unwrap(),
            "changed_latest" | "changed_snapshot" => {
                let mut changed = prior.clone();
                changed["task"] = json!("different");
                save_json(
                    if fault == "changed_latest" {
                        &latest
                    } else {
                        &snapshot
                    },
                    &changed,
                )
                .unwrap();
            }
            "epoch" => tree["epoch"] = json!(111),
            "unexpected_file" => fs::write(dir.join("keep"), b"unowned").unwrap(),
            "spawning" | "wrong_launcher" => {
                let path = dir.join("backend-process.json");
                let mut evidence = read_json(&path).unwrap();
                if fault == "spawning" {
                    evidence["state"] = json!("spawning");
                } else {
                    evidence["launcher_pid"] = json!(0);
                }
                save_json(&path, &evidence).unwrap();
            }
            "runtime" => save_json(&run.join("runtime.json"), &json!({"revision":2})).unwrap(),
            "rewound_latest" => save_json(&latest, &prior).unwrap(),
            "" => {}
            _ => unreachable!(),
        }
        save_json(&tree_path, &tree).unwrap();
        let before = fs::read(&latest).unwrap();
        if fault.is_empty() {
            let owner = owner(&run).unwrap();
            let refusal = crate::subteam::require_settled(&run, &prior, &owner).unwrap_err();
            assert!(refusal.contains("guarded recovery"), "{refusal}");
            assert_eq!(read_json(&tree_path).unwrap(), tree);
            assert_eq!(fs::read(&latest).unwrap(), before);
        }
        let outcome = crate::subteam::interrupt(&run, true);
        let receipt = if fault.is_empty() {
            outcome.unwrap()
        } else {
            serde_json::from_str(&outcome.unwrap_err()).unwrap()
        };
        let stopped = &receipt["results"][0];
        let after = read_json(&tree_path).unwrap();
        assert_eq!(after["blocked"], true);
        assert_eq!(fs::read(&latest).unwrap(), before);
        if fault.is_empty() {
            assert_eq!(stopped["unpublished_revision"], 2, "{phase}: {stopped}");
            assert_eq!(after["members"]["run"], original_tree["members"]["run"]);
            assert_eq!(read_json(&snapshot).unwrap(), prior);
            assert!(!dir.exists());
            let owner = owner(&run).unwrap();
            let mut next = prior;
            next["revision"] = json!(2);
            crate::subteam::admit(&run, &mut next, true, &owner).unwrap();
        } else {
            assert_eq!(stopped["stopped"], false, "{fault}");
            assert_eq!(after["members"]["run"], tree["members"]["run"], "{fault}");
            assert!(dir.join("schema-process.json").exists(), "{fault}");
            assert!(dir.join("backend-process.json").exists(), "{fault}");
        }
    }
}

#[test]
fn unexpectedly_free_owner_lock_does_not_undo_a_live_reservation() {
    let (_dir, run, mut prior, _) = resume_fixture();
    let owner = owner(&run).unwrap();
    prior["revision"] = json!(2);
    let admission = crate::subteam::admit(&run, &mut prior, true, &owner).unwrap();
    drop(admission);
    drop(owner);
    let before = read_json(&run.join("tree.json")).unwrap();
    let error = crate::subteam::interrupt(&run, true).unwrap_err();
    assert!(error.contains("launcher is still alive"), "{error}");
    assert_eq!(
        read_json(&run.join("tree.json")).unwrap()["members"],
        before["members"]
    );
}

#[test]
fn captured_prepublication_stop_cannot_settle_another_owner_of_same_revision() {
    let (_dir, run, mut latest, _) = resume_fixture();
    let owner = owner(&run).unwrap();
    latest["revision"] = json!(2);
    let _reservation = crate::subteam::admit(&run, &mut latest, true, &owner).unwrap();
    let (captured, wait) = std::sync::mpsc::channel();
    let stop_run = run.clone();
    let stop = std::thread::spawn(move || {
        crate::subteam::after_bound_check(move || captured.send(()).unwrap());
        crate::subteam::interrupt(&stop_run, true)
    });
    wait.recv_timeout(std::time::Duration::from_secs(8))
        .unwrap();
    let tree_path = run.join("tree.json");
    // Under the real owner -> tree locks, model successful rollback and a
    // different launcher publishing N+1 before the old interrupt gets its owner.
    let tree = {
        let _lock = crate::subteam::lock(&run).unwrap();
        let mut tree = read_json(&tree_path).unwrap();
        let member = &mut tree["members"]["run"];
        member.as_object_mut().unwrap().remove("prepublication");
        member["launcher_birth"] = json!(member["launcher_birth"].as_u64().unwrap() + 1);
        save_json(&tree_path, &tree).unwrap();
        latest["revisions"]
            .as_array_mut()
            .unwrap()
            .push(json!({"revision":2,"status":"completed"}));
        let snapshot = run.join("revisions/000002");
        private_dir(&snapshot).unwrap();
        save_json(&snapshot.join("manifest.json"), &latest).unwrap();
        save_json(&run.join("manifest.json"), &latest).unwrap();
        tree
    };
    drop(_reservation);
    drop(owner);
    let error = stop.join().unwrap().unwrap_err();
    assert!(error.contains("interruption target changed"), "{error}");
    assert_eq!(read_json(&tree_path).unwrap(), tree);
    assert_eq!(read_json(&run.join("manifest.json")).unwrap(), latest);
}
