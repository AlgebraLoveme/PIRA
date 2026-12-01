use super::*;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).unwrap();
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("team-metadata-{:032x}", u128::from_ne_bytes(nonce)));
        private_dir(&root).unwrap();
        for name in ["cold", "codex-home", "worker-tmp"] {
            private_dir(&root.join(name)).unwrap();
        }
        fs::write(root.join("cold/policy.md"), "Synthetic metadata policy").unwrap();
        Self(root)
    }

    fn options(&self, program: PathBuf) -> Options {
        let mut options = crate::tests::options(&["metadata"]).unwrap();
        options.cwd = self.0.clone();
        options.temp_workspace = Some(self.0.join("worker-tmp"));
        options.authentication = authentication::Authentication::SelectedCaller(
            program,
            authentication::provider::Config::default(),
            None,
        );
        options
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
#[test]
fn metadata_environment_is_positive_in_both_subprocesses() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::{PermissionsExt, symlink};

    // Set synthetic inherited values in a private test process, not the parallel test runner.
    let test = "harness::codex::metadata_environment_tests::metadata_environment_is_positive_in_both_subprocesses";
    const SENTINEL: &str = "/synthetic/parent-profile";
    let sentinels = [
        "HOME",
        "CODEX_HOME",
        "XDG_CONFIG_HOME",
        "TMPDIR",
        "PATH",
        "PYTHONPATH",
        "NODE_OPTIONS",
        "NODE_PATH",
        "NODE_EXTRA_CA_CERTS",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "AWS_SHARED_CREDENTIALS_FILE",
        "AWS_PROFILE",
        "HTTPS_PROXY",
        "UNRELATED_SETTING",
    ];
    if std::env::var("UNRELATED_SETTING").as_deref() != Ok(SENTINEL) {
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env_clear()
            .envs(sentinels.map(|key| (key, SENTINEL)))
            .env("TMPDIR", std::env::temp_dir())
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr),
        );
        return;
    }

    let fixture = Fixture::new();
    let root = &fixture.0;
    let dir = root.join("cold");
    let handoff = dir.join("unused-handoff");
    let program = root.join("probe");
    fs::write(&program, "#!/bin/sh\nexec /usr/bin/env\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(resolve_metadata_node(&program).unwrap(), None);
    let options = fixture.options(program.clone());

    let source = root.join("synthetic-source");
    fs::write(&source, "synthetic").unwrap();
    for name in ["auth.json", "config.toml"] {
        symlink(&source, root.join("codex-home").join(name)).unwrap();
    }
    prepare_metadata_home(root).unwrap();
    assert_eq!(fs::read_to_string(source).unwrap(), "synthetic");
    for name in ["auth.json", "config.toml"] {
        assert!(
            root.join("codex-home")
                .join(name)
                .symlink_metadata()
                .is_err()
        );
    }

    let npm = root.join("codex.js");
    fs::write(&npm, "#!/usr/bin/env node\n").unwrap();
    assert!(
        resolve_metadata_node(&npm)
            .unwrap_err()
            .contains("absolute PATH")
    );
    let npm_dir = root.join("npm");
    private_dir(&npm_dir).unwrap();
    let npm_options = fixture.options(npm.clone());
    assert!(
        metadata_commands(&npm_options, root, &npm_dir, &handoff, None)
            .unwrap_err()
            .contains("missing pinned Node")
    );
    assert!(
        metadata_commands(
            &npm_options,
            root,
            &npm_dir,
            &handoff,
            Some(Path::new("node"))
        )
        .unwrap_err()
        .contains("absolute canonical")
    );
    let capture = |mut command: Command| {
        let output = command.output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            // /bin/sh can set bookkeeping entries of its own.
            .filter_map(|line| line.split_once('='))
            .filter(|(name, _)| !matches!(*name, "PWD" | "SHLVL" | "_"))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect::<BTreeMap<_, _>>()
    };
    // Both command paths run with the hostile parent PATH. In the npm case
    // the absolute-interpreter probe stands in for the already resolved Node.
    for (attempt, entry, node, options) in [
        (&dir, &program, None, &options),
        (&npm_dir, &npm, Some(program.as_path()), &npm_options),
    ] {
        let scratch = attempt.join("metadata-environment");
        let (schema, stdio) = metadata_commands(options, root, attempt, &handoff, node).unwrap();
        for command in [&schema, &stdio] {
            assert_eq!(command.get_program(), node.unwrap_or(entry).as_os_str());
            if node.is_some() {
                assert_eq!(command.get_args().next().unwrap(), entry.as_os_str());
            }
        }
        let mut expected = BTreeMap::new();
        for (key, path) in [
            ("HOME", "home"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_RUNTIME_DIR", "runtime"),
            ("TMPDIR", "tmp"),
            ("TMP", "tmp"),
            ("TEMP", "tmp"),
            ("CODEX_HOME", "schema-codex-home"),
        ] {
            let path = scratch.join(path);
            assert!(path.is_dir());
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            expected.insert(key.to_owned(), path.to_str().unwrap().to_owned());
        }
        expected.insert("PATH".into(), "/usr/bin:/bin".into());
        assert_eq!(capture(schema), expected);
        expected.insert(
            "CODEX_HOME".into(),
            root.join("codex-home").to_str().unwrap().to_owned(),
        );
        expected.insert("PIRA_TEAM_GOAL_METADATA".into(), "1".into());
        assert_eq!(capture(stdio), expected);
    }

    let ordinary = capture(command(&options, root, &dir, &handoff));
    for key in [
        "HOME",
        "PATH",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "AWS_SHARED_CREDENTIALS_FILE",
    ] {
        assert_eq!(ordinary[key], SENTINEL);
    }
    assert_eq!(
        ordinary["TMPDIR"],
        root.join("worker-tmp").to_str().unwrap()
    );
    assert_eq!(ordinary["PIRA_TEAM_CHILD"], "1");
}

#[cfg(unix)]
#[test]
fn metadata_node_skips_execute_bit_unusable_to_caller() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    // A privileged launcher may execute a regular file with only other+X.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    const PROBE: &str = "PIRA_TEST_METADATA_NODE_RESOLVER";
    if let Some(root) = std::env::var_os(PROBE) {
        let root = PathBuf::from(root);
        let denied = Command::new(root.join("first/node")).status().unwrap_err();
        assert_eq!(denied.kind(), std::io::ErrorKind::PermissionDenied);
        let expected = root.join("usable-node").canonicalize().unwrap();
        assert!(Command::new(&expected).status().unwrap().success());
        let pin = resolve_metadata_node(&root.join("codex.js")).unwrap();
        assert_eq!(pin.as_deref(), Some(expected.as_path()));
        return;
    }

    let fixture = Fixture::new();
    let root = &fixture.0;
    let first = root.join("first");
    let later = root.join("later");
    for directory in [&first, &later] {
        private_dir(directory).unwrap();
    }
    fs::write(root.join("codex.js"), "#!/usr/bin/env node\n").unwrap();
    for (path, mode) in [
        (first.join("node"), 0o601),
        (root.join("usable-node"), 0o700),
    ] {
        fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    symlink(root.join("usable-node"), later.join("node")).unwrap();

    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "harness::codex::metadata_environment_tests::metadata_node_skips_execute_bit_unusable_to_caller"])
        .env_clear()
        .env(PROBE, root)
        .env("PATH", std::env::join_paths([first, later]).unwrap())
        .output()
        .unwrap();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr),
    );
}

#[test]
#[ignore = "requires PIRA_TEST_NATIVE_CODEX naming the direct native executable; no model calls"]
fn native_metadata_reads_an_unloaded_thread_without_a_model_turn() {
    installed_metadata_reads_unloaded_thread("PIRA_TEST_NATIVE_CODEX", false);
}

#[cfg(unix)]
#[test]
#[ignore = "requires PIRA_TEST_NPM_CODEX naming the configured npm launcher and Node on the caller PATH; no model calls"]
fn npm_metadata_reads_an_unloaded_thread_without_a_model_turn() {
    installed_metadata_reads_unloaded_thread("PIRA_TEST_NPM_CODEX", true);
}

fn installed_metadata_reads_unloaded_thread(program: &str, npm: bool) {
    use std::io::{BufRead, BufReader, Write};
    use std::time::Duration;

    fn exchange(mut command: Command, run: impl FnOnce(&mut dyn FnMut(&str, Value) -> Value)) {
        let (mut child, scope) =
            crate::native::process::spawn(command.stdout(Stdio::piped())).unwrap();
        struct Peer(std::process::Child, crate::native::process::Scope);
        impl Drop for Peer {
            fn drop(&mut self) {
                self.1.terminate();
                let _ = self.1.wait(&mut self.0);
            }
        }
        let mut input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let _peer = Peer(child, scope);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut id = 0;
        let mut call = |method: &str, params: Value| {
            if method == "initialized" {
                writeln!(input, "{}", json!({"method":method})).unwrap();
                return Value::Null;
            }
            id += 1;
            writeln!(
                input,
                "{}",
                json!({"id":id,"method":method,"params":params})
            )
            .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                let line = receiver
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                    .unwrap()
                    .unwrap();
                let reply: Value = serde_json::from_str(&line).unwrap();
                assert_ne!(reply["method"], "turn/started");
                if reply["id"] == id {
                    assert!(reply.get("error").is_none(), "{method}: {reply}");
                    return reply["result"].clone();
                }
            }
        };
        call(
            "initialize",
            json!({"clientInfo":{"name":"metadata-test","version":"0"},"capabilities":{"experimentalApi":true}}),
        );
        call("initialized", Value::Null);
        run(&mut call);
    }

    let fixture = Fixture::new();
    let root = &fixture.0;
    let program = PathBuf::from(std::env::var_os(program).unwrap())
        .canonicalize()
        .unwrap();
    let node = resolve_metadata_node(&program).unwrap();
    assert_eq!(node.is_some(), npm);
    let options = fixture.options(program);
    let seed = root.join("seed");
    private_dir(&seed).unwrap();
    fs::write(seed.join("policy.md"), "Synthetic metadata policy").unwrap();
    let (_, seed_command) =
        metadata_commands(&options, root, &seed, &seed.join("unused"), node.as_deref()).unwrap();
    let mut thread = Value::Null;
    exchange(seed_command, |call| {
        let started = call("thread/start", json!({"cwd":seed,"ephemeral":false}));
        thread = started["thread"]["id"].clone();
        assert!(thread.is_string());
        call(
            "thread/inject_items",
            json!({"threadId":thread,"items":[
                {"type":"message","role":"developer","content":[{"type":"input_text","text":"Synthetic metadata fixture"}]}
            ]}),
        );
    });

    let cold = root.join("cold");
    prepare_metadata_home(root).unwrap();
    let launch =
        metadata_launch(&options, root, &cold, &cold.join("unused"), node.as_deref()).unwrap();
    schema::goal_mutation_capability(&cold).unwrap();
    exchange(launch.command, |call| {
        assert_eq!(
            call("thread/goal/get", json!({"threadId":thread})),
            json!({"goal":null})
        );
    });
}
