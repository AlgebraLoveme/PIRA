//! Bootstrap only after verified root authorization; SSH enrolls public data,
//! while all subsequent work still requires the existing bounded signed grants.
use super::*;

const SETUP_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const SETUP_LOCK_POLL: Duration = Duration::from_millis(25);

fn setup_cancelled() -> bool {
    crate::CANCELLED.load(std::sync::atomic::Ordering::SeqCst)
}

fn setup_lock(
    path: &Path,
    location: &str,
    cancelled: impl Fn() -> bool,
) -> Result<crate::native::FileLock, String> {
    let context = |error| format!("{location} lock at {}: {error}", path.display());
    let file = open_lock(path).map_err(context)?;
    wait_for_setup_lock(SETUP_LOCK_TIMEOUT, &cancelled, || file.try_lock())
        .map_err(|error| context(error.to_string()))?;
    let guard = crate::native::FileLock(file);
    if cancelled() {
        return Err(context("cancelled before using acquired lock".into()));
    }
    Ok(guard)
}

fn wait_for_setup_lock(
    timeout: Duration,
    cancelled: impl Fn() -> bool,
    mut try_lock: impl FnMut() -> Result<(), fs::TryLockError>,
) -> std::io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancelled() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "cancelled before acquiring lock",
            ));
        }
        if Instant::now() >= deadline {
            break;
        }
        match try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::Error(error)) => return Err(error),
            Err(fs::TryLockError::WouldBlock) => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(SETUP_LOCK_POLL));
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "timed out waiting for another setup process",
    ))
}

fn option(args: &[String], name: &str) -> Result<Option<String>, String> {
    let mut value = None;
    for token in cli::tokens(args.get(1..).unwrap_or_default()) {
        if token.raw == "--" {
            break;
        }
        if token.name == name {
            let next = token
                .value
                .ok_or_else(|| format!("missing {name}"))?
                .to_owned();
            crate::set_once(&mut value, next, name)?;
        }
    }
    Ok(value)
}

fn exchange(
    host: &str,
    command: &str,
    request: &Value,
    diagnostics: &SharedDiagnostics,
) -> Result<Value, String> {
    let mut child = ssh_command(host, None, command)
        .spawn()
        .map_err(|e| format!("start SSH discovery: {e}"))?;
    let bytes = transport::exchange(
        &mut child,
        &serde_json::to_vec(request).map_err(|e| e.to_string())?,
        || crate::CANCELLED.load(std::sync::atomic::Ordering::SeqCst),
        &mut diagnostics.borrow_mut(),
    )
        .map_err(|e|format!("installed remote Team unavailable/incompatible: {e}; run PIRA setup/update on the server; no worker submitted"))?;
    let reply:Value=serde_json::from_slice(&bytes).map_err(|_|"installed Team lacks structured remote setup; update PIRA Team on the server; no worker submitted")?;
    if let Some(error) = reply["error"].as_str() {
        return Err(format!("remote setup: {error}; no worker submitted"));
    }
    Ok(reply)
}

const DISCOVER: &str = r#"p=$(command -v pira_team 2>/dev/null) || p="$HOME/.local/bin/pira_team"; if [ ! -x "$p" ]; then printf '%s\n' 'PIRA Team not found; run PIRA setup on the server' >&2; exit 127; fi; exec "$p" __remote-info"#;

pub(super) fn prepare(
    args: &mut Vec<String>,
    root: &Path,
    context: &Value,
    diagnostics: &SharedDiagnostics,
) -> Result<(), String> {
    // The complete explicit endpoint interface is unchanged, including its independent enrollment.
    if has_option(args, "--remote-endpoint-id") {
        return Ok(());
    }
    let host_name = option(args, "--host")?.ok_or("missing --host")?;
    host(&host_name)?;
    let issuer = text(context, "caller_thread_id")?;
    execute_policy(context, issuer)?;
    let command = option(args, "--remote-exe")?
        .map(|p| format!("exec {} __remote-info", quote(&p)))
        .unwrap_or_else(|| DISCOVER.into());
    let info = exchange(&host_name, &command, &Value::Null, diagnostics)?;
    if info["protocol"] != VERSION
        || info["setup"] != 1
        || info["version"] != env!("CARGO_PKG_VERSION")
    {
        return Err("incompatible installed Team; update PIRA Team on the server to the local version; no automatic binary installation is performed".into());
    }
    let user = text(&info, "user")?;
    account_name(user)?;
    if let Some(expected) = option(args, "--remote-user")?
        && expected != user
    {
        return Err("--remote-user differs from authenticated SSH account".into());
    }
    signing_support()?;
    let selected = option(args, "--authority-key")?;
    let authority = if let Some(path) = selected {
        PathBuf::from(path)
    } else {
        let base = root.join(".remote-bootstrap");
        directory(&base)?;
        let owned = base.join(issuer);
        directory(&owned)?;
        let _lock = setup_lock(
            &owned.join("bootstrap.lock"),
            "local bootstrap",
            setup_cancelled,
        )
        .map_err(|error| format!("{error}; no worker submitted"))?;
        let authority = owned.join("key/authority");
        if !authority.exists() {
            // Generate in a disposable directory, then publish the complete key bundle.
            // A killed keygen leaves only an unused staging directory, not a broken active key.
            let stage = owned.join(random()?);
            directory(&stage)?;
            let temporary = stage.join("authority");
            let status = Command::new(ssh_keygen()?)
                .args(["-q", "-t", "ed25519", "-N", "", "-C", issuer, "-f"])
                .arg(&temporary)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|_| "OpenSSH ssh-keygen is required")?;
            if !status.success() {
                return Err("automatic remote authority generation failed".into());
            }
            let public = public_key(&temporary)?;
            write_new(
                &appended(&temporary, ".owner.json"),
                &json!({"version":VERSION,"issuer":issuer,"public":public}),
            )?;
            // The directory rename is the atomic publication boundary.
            fs::rename(&stage, owned.join("key"))
                .map_err(|e| format!("publish bootstrap authority: {e}"))?;
            sync_dir(&owned)?;
        }
        owned.join("key/authority")
    };
    existing(&authority, false)?;
    let owner = read(&appended(&authority, ".owner.json"))?;
    let public = public_key(&authority)?;
    if owner != json!({"version":VERSION,"issuer":issuer,"public":public}) {
        return Err("bootstrap authority is not bound to this verified main".into());
    }
    let endpoint = exchange(
        &host_name,
        &format!("exec {} __remote-setup", quote(text(&info, "exe")?)),
        &json!({"issuer":issuer,"public":public,"version":env!("CARGO_PKG_VERSION"),"protocol":VERSION,
        "backend":option(args,"--remote-backend")?,"store":option(args,"--remote-store")?}),
        diagnostics,
    )?;
    let defaults = [
        ("--remote-user", endpoint["user"].clone()),
        ("--remote-endpoint-id", endpoint["endpoint_id"].clone()),
        ("--remote-exe", endpoint["exe"].clone()),
        ("--remote-backend", endpoint["backend"].clone()),
        ("--remote-store", endpoint["store"].clone()),
        ("--authority-key", json!(authority)),
        ("--remote-cwd", info["home"].clone()),
    ];
    // Discovery canonicalizes a selected installed executable; it never copies/updates it.
    let mut result = Vec::new();
    {
        let mut rest = cli::tokens(args);
        while let Some(token) = rest.next() {
            if token.raw == "--" {
                result.extend(token.words.iter().cloned());
                result.extend(rest.flat_map(|token| token.words.iter().cloned()));
                break;
            }
            if token.name != "--remote-exe" {
                result.extend(token.words.iter().cloned());
            }
        }
    }
    for (name, value) in defaults {
        if !has_option(&result, name) {
            result.splice(
                1..1,
                [
                    name.into(),
                    value
                        .as_str()
                        .ok_or("invalid bootstrap endpoint response")?
                        .into(),
                ],
            );
        }
    }
    *args = result;
    Ok(())
}

fn state_root() -> Result<PathBuf, String> {
    if let Some(store) = std::env::var_os("PIRA_TEAM_DIR").filter(|s| !s.is_empty()) {
        let store = PathBuf::from(store);
        absolute(store.to_str().ok_or("PIRA_TEAM_DIR requires UTF-8")?)?;
        return Ok(store.join(".remote-control-v2"));
    }
    if let Some(base) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        let base = PathBuf::from(base);
        absolute(base.to_str().ok_or("XDG_DATA_HOME requires UTF-8")?)?;
        return Ok(base.join("pira-team-control-v2"));
    }
    Ok(current_account()?
        .1
        .join(".local/share/pira-team-control-v2"))
}
fn create_state() -> Result<PathBuf, String> {
    let root = state_root()?;
    let parent = root
        .ancestors()
        .find(|path| path.exists())
        .ok_or("missing control-root ancestor")?;
    ancestors(parent)?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&root)
        .map_err(|e| format!("create private remote control root: {e}"))?;
    existing(&root, true)?;
    root.canonicalize().map_err(|e| e.to_string())
}
pub(super) fn trust_paths(exe: &Path, id: &str) -> Result<(PathBuf, PathBuf), String> {
    endpoint_id(id)?;
    let preferred = state_root()?;
    let legacy = current_account()?
        .1
        .join(".local/share/pira-team-control-v2");
    for root in [preferred, legacy] {
        let managed = root.join(id);
        if managed.exists() {
            existing(&root, true)?;
            existing(&managed, true)?;
            return Ok((
                managed.join("allowed-signers"),
                managed.join("endpoint.json"),
            ));
        }
    }
    Ok((
        appended(exe, ".allowed-signers"),
        appended(exe, ".remote-endpoint.json"),
    ))
}
fn backend(selected: Option<&str>) -> Result<PathBuf, String> {
    backend_at(
        selected,
        &current_account()?.1,
        std::env::var_os("PATH").as_deref(),
    )
}
fn backend_at(
    selected: Option<&str>,
    home: &Path,
    search: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    let managed = home.join(".local/bin/.pira-codex/bin/codex");
    let marker = home.join(".local/bin/.pira-codex/selected");
    let candidate = if let Some(selected) = selected {
        PathBuf::from(selected)
    } else {
        let mut candidates = Vec::new();
        if marker.exists() {
            trusted_public(&marker)?;
            let mut selection = Vec::new();
            File::open(&marker)
                .and_then(|file| file.take(12).read_to_end(&mut selection))
                .map_err(|e| e.to_string())?;
            if selection != b"managed-v1\n" {
                return Err(
                    "invalid setup-managed Codex selection; rerun PIRA setup on server".into(),
                );
            }
            let selected = managed.canonicalize().map_err(
                |_| "selected setup-managed Codex is missing; rerun PIRA setup on server",
            )?;
            executable(&selected)?;
            return Ok(selected);
        }
        candidates.extend(search.into_iter().flat_map(|p| {
            std::env::split_paths(&p)
                .map(|dir| dir.join("codex"))
                .collect::<Vec<_>>()
        }));
        candidates.extend([home.join(".local/bin/codex"), managed]);
        candidates
            .into_iter()
            .find(|p| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    p.metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                }
                #[cfg(not(unix))]
                {
                    p.is_file()
                }
            })
            .ok_or("Codex CLI not found; rerun PIRA setup on the server")?
    };
    let path = candidate
        .canonicalize()
        .map_err(|_| "Codex CLI not found; rerun PIRA setup on the server")?;
    executable(&path)?;
    Ok(path)
}
fn setup(request: Value) -> Result<Value, String> {
    if !cfg!(target_os = "linux") {
        return Err("installed remote Team requires Linux".into());
    }
    if request["version"] != env!("CARGO_PKG_VERSION") || request["protocol"] != VERSION {
        return Err("incompatible installed Team; update PIRA Team on the server".into());
    }
    let issuer = text(&request, "issuer")?;
    profile::validate_session_id(issuer)?;
    let public = text(&request, "public")?;
    if public.len() > 100
        || !public.starts_with("ssh-ed25519 ")
        || public.split_whitespace().count() != 2
        || public[12..]
            .bytes()
            .any(|b| !b.is_ascii_alphanumeric() && !b"+/=".contains(&b))
    {
        return Err("invalid public launcher enrollment".into());
    }
    let (exe, _, user) = endpoint_identity()?;
    signing_support()?;
    let backend = backend(request["backend"].as_str())?;
    let root = create_state()?;
    let _lock = setup_lock(&root.join("setup.lock"), "server setup", setup_cancelled)?;
    // This hash is an index only, never authority: exact binding and signatures
    // are checked independently; even a collision fails closed.
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    (issuer, public, &exe).hash(&mut hash);
    let index = root.join(format!("key-{:016x}.json", hash.finish()));
    let id = if index.exists() {
        existing(&index, false)?;
        let retained = read(&index)?;
        if retained["issuer"] != issuer
            || retained["public"] != public
            || retained["exe"] != json!(exe)
        {
            return Err("enrollment index binding mismatch; refusing replacement".into());
        }
        text(&retained, "endpoint_id")?.to_owned()
    } else {
        random()?
    };
    endpoint_id(&id)?;
    let dir = root.join(&id);
    let descriptor = json!({"version":VERSION,"endpoint_id":id,"exe":exe,"user":user});
    let line = format!("{issuer} namespaces=\"{NAMESPACE}\" {public}\n");
    if dir.exists() {
        existing(&dir, true)?;
        if public_record(&dir.join("endpoint.json"))? != descriptor {
            return Err("existing endpoint binding changed; refusing overwrite".into());
        }
        trusted_public(&dir.join("allowed-signers"))?;
        if fs::read_to_string(dir.join("allowed-signers")).map_err(|e| e.to_string())? != line {
            return Err("existing enrollment changed; refusing overwrite".into());
        }
    } else {
        let stage = root.join(format!("stage-{}", random()?));
        directory(&stage)?;
        write_new(&stage.join("endpoint.json"), &descriptor)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options
            .open(stage.join("allowed-signers"))
            .map_err(|e| e.to_string())?;
        file.write_all(line.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        sync_dir(&stage)?;
        fs::rename(&stage, &dir).map_err(|e| e.to_string())?;
        sync_dir(&root)?;
    }
    if !index.exists() {
        write_new(
            &index,
            &json!({"issuer":issuer,"public":public,"exe":exe,"endpoint_id":id}),
        )?;
    }
    let store = setup_store(&dir, request["store"].as_str(), || {
        storage::configured_root("PIRA_TEAM_DIR", "team")
    })?;
    Ok(json!({"endpoint_id":id,"exe":exe,"user":user,"backend":backend,"store":store}))
}

fn setup_store(
    dir: &Path,
    selected: Option<&str>,
    default_store: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    let store = selected
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("runs"));
    absolute(store.to_str().ok_or("remote store requires UTF-8")?)?;
    canonical_path(&store, false)?;
    ancestors(if store.exists() {
        &store
    } else {
        store.parent().ok_or("missing store parent")?
    })?;
    if selected.is_none() {
        crate::retention::policy::bind_remote_default(&store, &default_store()?)?;
    }
    Ok(store)
}
pub(super) fn serve_setup() -> Result<(), String> {
    let result = match input().and_then(setup) {
        Ok(value) => value,
        Err(error) => json!({"error":error}),
    };
    println!("{result}");
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn setup_lock_checks_cancellation_before_attempting_or_retrying() {
        for initially_cancelled in [false, true] {
            let cancelled = Cell::new(initially_cancelled);
            let mut attempts = 0;
            let error = wait_for_setup_lock(
                SETUP_LOCK_TIMEOUT,
                || cancelled.get(),
                || {
                    attempts += 1;
                    // Cancel as the in-flight acquisition reports contention.
                    cancelled.set(true);
                    Err(fs::TryLockError::WouldBlock)
                },
            )
            .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
            assert_eq!(error.to_string(), "cancelled before acquiring lock");
            assert_eq!(attempts, usize::from(!initially_cancelled));
        }
    }

    #[test]
    fn setup_lock_releases_acquired_guard_on_cancellation_before_handover() {
        let root = crate::tests::temp_path("remote-setup-cancel");
        crate::private_dir(&root).unwrap();
        let path = root.join("bootstrap.lock");
        let probe = open_lock(&path).unwrap();
        let checked_before_attempt = Cell::new(false);
        let error = setup_lock(&path, "local bootstrap", || {
            if !checked_before_attempt.replace(true) {
                return false;
            }
            assert!(matches!(
                probe.try_lock(),
                Err(fs::TryLockError::WouldBlock)
            ));
            true
        })
        .err()
        .expect("cancelled setup must not receive an acquired guard");
        assert_eq!(
            error,
            format!(
                "local bootstrap lock at {}: cancelled before using acquired lock",
                path.display()
            )
        );
        assert!(lock(&path).is_ok(), "cancelled setup left the lock held");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn setup_lock_retries_after_observed_contention_and_release() {
        use std::sync::mpsc;
        let root = crate::tests::temp_path("remote-setup-release");
        crate::private_dir(&root).unwrap();
        let path = root.join("setup.lock");
        let owner = lock(&path).unwrap();
        let file = open_lock(&path).unwrap();
        let (contended, seen) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let watchdog = Duration::from_secs(2);
        let guard = std::thread::scope(|scope| {
            let waiter = scope.spawn(move || {
                let mut first = true;
                wait_for_setup_lock(
                    SETUP_LOCK_TIMEOUT,
                    || false,
                    || {
                        let result = file.try_lock();
                        if first {
                            first = false;
                            assert!(matches!(result, Err(fs::TryLockError::WouldBlock)));
                            contended.send(()).unwrap();
                            released.recv_timeout(watchdog).unwrap();
                        }
                        result
                    },
                )
                .unwrap();
                crate::native::FileLock(file)
            });
            let observed = seen.recv_timeout(watchdog);
            drop(owner);
            let _ = release.send(());
            observed.expect("waiter never observed the held lock");
            waiter.join().unwrap()
        });
        drop(guard);
        assert!(lock(&path).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn setup_lock_times_out_while_still_held() {
        let root = crate::tests::temp_path("remote-setup-timeout");
        crate::private_dir(&root).unwrap();
        let path = root.join("setup.lock");
        let owner = lock(&path).unwrap();
        let file = open_lock(&path).unwrap();
        let timeout = Duration::from_millis(60);
        let start = Instant::now();
        let error = wait_for_setup_lock(timeout, || false, || file.try_lock()).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(start.elapsed() >= timeout);
        assert!(matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock)));
        drop(owner);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn setup_lock_does_not_retry_other_lock_errors() {
        for kind in [
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::Interrupted,
        ] {
            let mut attempts = 0;
            let error = wait_for_setup_lock(
                SETUP_LOCK_TIMEOUT,
                || false,
                || {
                    attempts += 1;
                    Err(fs::TryLockError::Error(kind.into()))
                },
            )
            .unwrap_err();
            assert_eq!(error.kind(), kind);
            assert_eq!(attempts, 1);
        }
    }

    #[test]
    fn only_the_generated_store_is_provisioned_for_retention() {
        let root = crate::tests::temp_path("remote-retention");
        crate::private_dir(&root).unwrap();
        let endpoint = root.join("endpoint");
        directory(&endpoint).unwrap();
        let runs = endpoint.join("runs");

        // Even a path with the generated layout isn't evidence of automatic selection.
        let explicit = setup_store(&endpoint, runs.to_str(), || panic!("explicit store")).unwrap();
        assert_eq!(explicit, runs);
        assert!(!runs.exists());

        let default = root.join("default");
        for _ in 0..2 {
            assert_eq!(
                setup_store(&endpoint, None, || Ok(default.clone())).unwrap(),
                runs
            );
            assert!(runs.is_dir());
            assert!(!default.exists());
        }
        crate::private_dir(&default).unwrap();
        fs::write(
            default.join("retention_policy.json"),
            br#"{"max_age_days":365,"target_gb":500}"#,
        )
        .unwrap();
        assert_eq!(
            crate::retention::background(&[
                "__cleanup".into(),
                "--store".into(),
                runs.to_str().unwrap().into(),
            ]),
            0
        );
        let report = read(&runs.join(".cleanup-report.json")).unwrap();
        assert_eq!(report["effective_policy"]["max_age_days"], 365);
        assert_eq!(report["effective_policy"]["target_gb"], 500);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn managed_codex_is_found_without_shell_activation_and_selection_beats_path() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("managed-codex-{}", random().unwrap()));
        let managed = root.join(".local/bin/.pira-codex/bin/codex");
        fs::create_dir_all(managed.parent().unwrap()).unwrap();
        fs::write(&managed, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&managed, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            backend_at(None, &root, Some(std::ffi::OsStr::new("/nonexistent"))).unwrap(),
            managed
        );
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("codex"), b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(other.join("codex"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            root.join(".local/bin/.pira-codex/selected"),
            b"managed-v1\n",
        )
        .unwrap();
        assert_eq!(
            backend_at(None, &root, Some(other.as_os_str())).unwrap(),
            managed
        );
        fs::remove_file(&managed).unwrap();
        assert!(
            backend_at(None, &root, Some(other.as_os_str()))
                .unwrap_err()
                .contains("selected setup-managed Codex is missing")
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
