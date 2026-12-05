use super::*;
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    time::Instant,
};

// No copied executable, shell descendant, credential, network peer or model.
struct Peer {
    child: Child,
    root: PathBuf,
}
impl Peer {
    fn start(mode: &str) -> Self {
        let root = crate::tests::temp_path("team-ssh-cancel");
        crate::private_dir(&root).unwrap();
        let script = r#"
import os,sys,time
from pathlib import Path
mode,ready=sys.argv[1:]
if mode == 'interrupt-before': sys.exit(7)
if mode.startswith('early-'):
    os.close(0)
    if mode == 'early-late':
        Path(ready).touch()
        limit = time.monotonic() + 4
        while not Path(ready).with_name('emit').exists() and time.monotonic() < limit:
            time.sleep(0.002)
        print('late SSH diagnostic', file=sys.stderr, flush=True)
        Path(ready).with_name('emitted').touch()
        time.sleep(4)
        sys.exit(255)
    if mode == 'early-partial':
        print('partial reply', flush=True)
    if mode != 'early-unknown':
        print('Connection to 192.0.2.1 closed by remote host.', file=sys.stderr, flush=True)
    Path(ready).touch()
    if mode == 'early-live':
        time.sleep(3) # bounded fail-safe; the fixture expects local cleanup
    sys.exit(255)
if mode == 'diagnostics': sys.stderr.buffer.write(b'd'*(128*1024)); sys.stderr.buffer.flush()
if mode == 'write': sys.stdin.buffer.read(1)
else: sys.stdin.buffer.read()
if mode in ('reply', 'diagnostics'): sys.stdout.buffer.write(b'fixture reply')
elif mode == 'interrupt-after':
    Path(ready).with_name('interrupted').write_text('synthetic effect applied')
    sys.exit(7) # reply lost after fake effect
elif mode == 'limit': sys.stdout.buffer.write(b'x'*(16*1024*1024+1))
elif mode == 'failed': sys.exit(7)
elif mode in ('reset', 'mixed', 'wrong-exit'):
    verb = 'reset' if mode == 'reset' else 'closed'
    print(f'Connection {verb} by 192.0.2.1 port 22', file=sys.stderr)
    if mode == 'mixed': print('Host key verification failed.', file=sys.stderr)
    sys.exit(7 if mode == 'wrong-exit' else 255)
else:
    if mode == 'wait': os.close(1)
    Path(ready).write_text('ready')
    time.sleep(3) # bounded natural-exit fail-safe if cancellation regresses
"#;
        let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
        command
            .args(["-B", "-c", script, mode])
            .arg(root.join("ready"))
            .env_clear();
        for name in ["PATH", "SYSTEMROOT", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let child = command
            .env("HOME", &root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Self { child, root }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn ssh_cancel_during_blocked_write_reaps_only_owned_peer() {
    let mut peer = Peer::start("write");
    let ready = peer.root.join("ready");
    let request = vec![b'x'; 2 * 1024 * 1024];
    let start = Instant::now();
    let result = exchange(
        &mut peer.child,
        &request,
        || ready.exists(),
        &mut Diagnostics::default(),
    )
    .unwrap_err();
    assert!(result.contains("cancelled during write"), "{result}");
    assert!(peer.child.try_wait().unwrap().is_some());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn ssh_cancel_during_blocked_read_reaps_only_owned_peer() {
    let mut peer = Peer::start("read");
    let ready = peer.root.join("ready");
    let start = Instant::now();
    let result = exchange(
        &mut peer.child,
        b"fixture input",
        || ready.exists(),
        &mut Diagnostics::default(),
    )
    .unwrap_err();
    assert!(result.contains("cancelled during read"), "{result}");
    assert!(peer.child.try_wait().unwrap().is_some());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn ssh_cancel_during_child_wait_is_observed() {
    let mut peer = Peer::start("wait");
    peer.child.stdin.take();
    let ready = peer.root.join("ready");
    let start = Instant::now();
    let error = wait(&mut peer.child, &mut |stage| {
        check(&|| ready.exists(), None, stage)
    })
    .unwrap_err();
    assert!(error.to_string().contains("cancelled during wait"));
    peer.child.kill().unwrap();
    peer.child.wait().unwrap();
    assert!(peer.child.try_wait().unwrap().is_some());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn ssh_reply_and_exit_preserve_complete_bounded_output() {
    let mut peer = Peer::start("reply");
    assert_eq!(
        exchange(
            &mut peer.child,
            b"fixture input",
            || false,
            &mut Diagnostics::default()
        )
        .unwrap(),
        b"fixture reply"
    );
    assert!(peer.child.try_wait().unwrap().unwrap().success());
}

#[test]
fn ssh_oversized_reply_is_bounded_and_peer_reaped() {
    let mut peer = Peer::start("limit");
    let error = exchange(
        &mut peer.child,
        b"fixture input",
        || false,
        &mut Diagnostics::default(),
    )
    .unwrap_err();
    assert!(error.contains("exceeds protocol limit"));
    assert!(peer.child.try_wait().unwrap().is_some());
}

#[test]
fn ssh_failed_peer_is_reaped_without_claiming_success() {
    let mut peer = Peer::start("failed");
    let error = exchange(
        &mut peer.child,
        b"fixture input",
        || false,
        &mut Diagnostics::default(),
    )
    .unwrap_err();
    assert!(error.contains("SSH process failed"));
    assert!(peer.child.try_wait().unwrap().is_some());
}

#[test]
fn ssh_transient_requires_both_openssh_failure_status_and_isolated_link_diagnostic() {
    for (mode, transient) in [("reset", true), ("mixed", false), ("wrong-exit", false)] {
        let mut peer = Peer::start(mode);
        let error = exchange_until(
            &mut peer.child,
            b"fixture input",
            || false,
            None,
            &mut Diagnostics::default(),
            ExchangeMode::ReconnectEligible(&mut DeferredDiagnostics::default()),
        )
        .unwrap_err();
        assert_eq!(error.transient, transient, "{mode}: {error:?}");
    }
}

#[cfg(unix)]
#[test]
fn ordinary_broken_pipe_reaps_before_late_diagnostics_can_block_cleanup() {
    use std::{cell::Cell, os::fd::AsRawFd, sync::mpsc};

    let mut peer = Peer::start("early-late");
    let await_marker = |name: &str| {
        let limit = Instant::now() + Duration::from_secs(2);
        while !peer.root.join(name).exists() {
            assert!(Instant::now() < limit, "missing peer marker: {name}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    await_marker("ready");
    let (reader, mut writer) = io::pipe().unwrap();
    nonblocking(&writer).unwrap();
    for bytes in [&[b'x'; 4096][..], &[b'x'][..]] {
        loop {
            match writer.write(bytes) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("fill diagnostic pipe: {error}"),
            }
        }
    }
    let fd = writer.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    assert_ne!(flags, -1);
    assert_ne!(
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) },
        -1
    );

    let (done, completion) = mpsc::channel();
    std::thread::scope(|scope| {
        let root = &peer.root;
        let child = &mut peer.child;
        scope.spawn(move || {
            let checked_write = Cell::new(false);
            let error = exchange_until(
                child,
                b"fixture input",
                || {
                    // Release the late diagnostic only on post-write progress,
                    // never during the initial diagnostic drain before EPIPE.
                    if checked_write.replace(true) && !root.join("emit").exists() {
                        std::fs::File::create(root.join("emit")).unwrap();
                        await_marker("emitted");
                    }
                    false
                },
                None,
                &mut Diagnostics::default(),
                ExchangeMode::Streaming(&mut writer),
            )
            .unwrap_err();
            done.send((error, child.try_wait().unwrap())).unwrap();
        });
        let before_release = completion.recv_timeout(Duration::from_secs(2));
        drop(reader); // Unblock the writer even if the regression is present.
        let (error, exit) = before_release.expect("stderr backpressure prevented SSH cleanup");
        assert_eq!(
            error.message,
            io::Error::from_raw_os_error(libc::EPIPE).to_string()
        );
        assert!(!error.transient);
        assert!(!exit.expect("local SSH child reaped").success());
    });
}

#[cfg(unix)]
#[test]
fn ssh_early_broken_pipe_requires_natural_exit_and_complete_link_evidence() {
    for (mode, transient) in [
        ("early-closed", true),
        ("early-unknown", false),
        ("early-partial", false),
        ("early-live", false),
    ] {
        let mut peer = Peer::start(mode);
        let limit = Instant::now() + Duration::from_secs(2);
        while !peer.root.join("ready").exists() {
            assert!(Instant::now() < limit, "peer did not close stdin: {mode}");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Closing stdin does not mean the peer has exited. Establish the
        // required exit evidence without depending on the SSH grace period.
        if mode != "early-live" {
            let exit = wait(&mut peer.child, &mut |stage| {
                check(&|| false, Some(limit), stage)
            })
            .unwrap_or_else(|error| panic!("{mode}: fixture did not exit: {error}"));
            assert_eq!(exit.code(), Some(255), "{mode}: fixture exit {exit}");
        }
        let error = exchange_until(
            &mut peer.child,
            b"fixture input",
            || false,
            None,
            &mut Diagnostics::default(),
            ExchangeMode::ReconnectEligible(&mut DeferredDiagnostics::default()),
        )
        .unwrap_err();
        assert_eq!(error.transient, transient, "{mode}: {error:?}");
        let exit = peer.child.try_wait().unwrap().expect("SSH child reaped");
        assert_eq!(
            exit.code() == Some(255),
            mode != "early-live",
            "{mode}: {exit}"
        );
    }
}

#[test]
fn ssh_reconnect_deadline_reaps_only_owned_peer() {
    let mut peer = Peer::start("read");
    let unrelated = Peer::start("read");
    let start = Instant::now();
    let error = exchange_until(
        &mut peer.child,
        b"fixture input",
        || false,
        Some(start + Duration::from_millis(250)),
        &mut Diagnostics::default(),
        ExchangeMode::BufferedWait(&mut DeferredDiagnostics::default()),
    )
    .unwrap_err();
    assert!(
        error
            .message
            .contains("SSH reconnect deadline exceeded during read")
    );
    assert!(!error.transient);
    assert!(peer.child.try_wait().unwrap().is_some());
    assert!(start.elapsed() < Duration::from_secs(2));
    let mut unrelated = unrelated;
    assert!(unrelated.child.try_wait().unwrap().is_none());
}

#[test]
fn diagnostics_coalesce_only_complete_identical_successes() {
    for (previous, chunks, success, expected) in [
        (
            b"".as_slice(),
            vec![b"banner".as_slice()],
            true,
            b"banner".as_slice(),
        ),
        (b"banner", vec![b"ban", b"ner"], true, b""),
        (b"banner", vec![b"ban", b"ner"], false, b"banner"),
        (b"banner", vec![b"ban", b"ned"], true, b"banned"),
        (b"banner", vec![b"ban"], true, b"ban"),
        (
            b"banner",
            vec![b"banner", b"\xfferror"],
            true,
            b"banner\xfferror",
        ),
    ] {
        let mut bytes = Vec::new();
        let mut output = DiagnosticOutput::new(previous, &mut bytes);
        for chunk in &chunks {
            output.accept(chunk);
        }
        let cached = output.finish(success);
        assert_eq!(
            bytes, expected,
            "previous={previous:?}, chunks={chunks:?}, success={success}"
        );
        assert_eq!(cached, if success { chunks.concat() } else { Vec::new() });
    }
}

#[test]
fn oversized_diagnostics_stream_without_truncation_or_cache_growth() {
    let previous = vec![b'x'; DIAGNOSTIC_CACHE];
    let mut bytes = Vec::new();
    let mut output = DiagnosticOutput::new(&previous, &mut bytes);
    output.accept(&previous);
    assert!(output.output.is_empty());
    output.accept(b"tail");
    assert_eq!(output.output.len(), DIAGNOSTIC_CACHE + 4);
    assert!(output.finish(true).is_empty());
    assert_eq!(&bytes[..DIAGNOSTIC_CACHE], previous);
    assert_eq!(&bytes[DIAGNOSTIC_CACHE..], b"tail");
}

#[test]
fn ssh_diagnostics_drain_while_request_write_is_blocked() {
    let mut peer = Peer::start("diagnostics");
    let request = vec![b'x'; 2 * 1024 * 1024];
    let start = Instant::now();
    assert_eq!(
        exchange(
            &mut peer.child,
            &request,
            || start.elapsed() > Duration::from_secs(5),
            &mut Diagnostics::default()
        )
        .unwrap(),
        b"fixture reply"
    );
    assert!(peer.child.try_wait().unwrap().unwrap().success());
}

#[test]
fn uncertain_delivery_preserves_request_and_operation_identity() {
    let client = crate::remote::Client {
        diagnostics: Default::default(),
        endpoint: serde_json::Value::Null,
        authority: PathBuf::new(),
        state: PathBuf::new(),
        id: "retained-request".into(),
        operation: Some("retained-operation".into()),
        run_request: None,
        cwd: None,
        detach: false,
        artifact: false,
        file: None,
        args: vec!["interrupt".into()],
    };
    let message = client.delivery_error("cancelled during read", "interrupt");
    for required in [
        "retained-request",
        "retained-operation",
        "unknown",
        "never replay",
        "remote effect/interruption outcome unknown",
    ] {
        assert!(message.contains(required), "{message}");
    }
    assert!(!message.contains("was not interrupted"));
    for mode in ["interrupt-before", "interrupt-after"] {
        let mut peer = Peer::start(mode);
        let error = exchange(
            &mut peer.child,
            b"synthetic signed interrupt frame",
            || false,
            &mut Diagnostics::default(),
        )
        .unwrap_err();
        let diagnostic = client.delivery_error(&error, "interrupt");
        assert!(diagnostic.contains("outcome unknown"));
        assert!(!diagnostic.contains("was not interrupted"));
        assert_eq!(
            peer.root.join("interrupted").exists(),
            mode == "interrupt-after"
        );
    }
}
