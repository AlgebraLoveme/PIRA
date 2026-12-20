//! Cancellable I/O for one owned local SSH process, never a remote-work signal.
use super::ExchangeError;
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, ExitStatus},
    time::{Duration, Instant},
};

/// One logical command's successful SSH diagnostics, never persisted or shared between invocations.
#[derive(Default)]
pub(super) struct Diagnostics {
    previous: Vec<u8>,
}

// PIRA: coalesce only complete diagnostics up to 64 KiB. Larger streams pass
// through unchanged instead of truncating output or growing the cache.
const DIAGNOSTIC_CACHE: usize = 64 * 1024;

/// Keep the latest diagnostic bytes without writing to the caller while SSH is running.
#[derive(Default)]
pub(super) struct DeferredDiagnostics {
    tail: VecDeque<u8>,
    truncated: bool,
}

impl DeferredDiagnostics {
    pub(super) fn emit(mut self) {
        if self.tail.is_empty() {
            return;
        }
        let mut output = io::stderr().lock();
        if self.truncated {
            let _ = writeln!(output, "[SSH diagnostics truncated; showing last 64 KiB]");
        }
        let _ = output.write_all(self.tail.make_contiguous());
    }
}

impl Write for DeferredDiagnostics {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let skip = bytes.len().saturating_sub(DIAGNOSTIC_CACHE);
        let remove = (self.tail.len() + (bytes.len() - skip)).saturating_sub(DIAGNOSTIC_CACHE);
        self.truncated |= skip != 0 || remove != 0;
        self.tail.drain(..remove);
        self.tail.extend(&bytes[skip..]);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) enum ExchangeMode<'a> {
    Streaming(&'a mut dyn Write),
    CheckedStreaming(&'a mut dyn Write, &'a mut dyn FnMut(&[u8]) -> bool),
    BufferedWait(&'a mut DeferredDiagnostics),
    ReconnectEligible(&'a mut DeferredDiagnostics),
}

struct DiagnosticOutput<'a, W> {
    previous: &'a [u8],
    current: Option<Vec<u8>>,
    forwarded: bool,
    output: W,
}

impl<'a, W: Write> DiagnosticOutput<'a, W> {
    fn new(previous: &'a [u8], output: W) -> Self {
        Self {
            previous,
            current: Some(Vec::new()),
            forwarded: false,
            output,
        }
    }

    fn accept(&mut self, bytes: &[u8]) {
        let Some(current) = self.current.as_mut() else {
            let _ = self.output.write_all(bytes);
            return;
        };
        if current.len() + bytes.len() > DIAGNOSTIC_CACHE {
            if !self.forwarded {
                let _ = self.output.write_all(current);
            }
            let _ = self.output.write_all(bytes);
            self.current = None;
            self.forwarded = true;
            return;
        }
        current.extend_from_slice(bytes);
        if self.forwarded {
            let _ = self.output.write_all(bytes);
        } else if !self.previous.starts_with(current) {
            let _ = self.output.write_all(current);
            self.forwarded = true;
        }
    }

    fn finish(mut self, success: bool) -> Vec<u8> {
        if !self.forwarded && (!success || self.current.as_deref() != Some(self.previous)) {
            let _ = self
                .output
                .write_all(self.current.as_deref().unwrap_or_default());
        }
        // As with crate::notice, a closed diagnostic pipe must not bypass cleanup.
        let _ = self.output.flush();
        if success {
            self.current.unwrap_or_default()
        } else {
            Vec::new()
        }
    }
}

pub(super) fn check(
    cancelled: &impl Fn() -> bool,
    deadline: Option<Instant>,
    stage: &str,
) -> io::Result<()> {
    if cancelled() {
        Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            format!("SSH exchange cancelled during {stage}"),
        ))
    } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("SSH reconnect deadline exceeded during {stage}"),
        ))
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn nonblocking(pipe: &impl std::os::fd::AsRawFd) -> io::Result<()> {
    let fd = pipe.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn configure(input: &ChildStdin, output: &ChildStdout, stderr: &ChildStderr) -> io::Result<()> {
    nonblocking(input)?;
    nonblocking(output)?;
    nonblocking(stderr)
}

#[cfg(unix)]
fn available(pipe: &ChildStderr) -> io::Result<usize> {
    use std::os::fd::AsRawFd;
    let mut bytes: libc::c_int = 0;
    if unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut bytes) } == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(bytes.max(0) as usize)
    }
}
#[cfg(windows)]
mod windows {
    use super::*;
    use std::{ffi::c_void, os::windows::io::AsRawHandle, ptr};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetNamedPipeHandleState(
            pipe: *mut c_void,
            mode: *const u32,
            count: *const u32,
            timeout: *const u32,
        ) -> i32;
        fn PeekNamedPipe(
            pipe: *mut c_void,
            buffer: *mut c_void,
            size: u32,
            read: *mut u32,
            available: *mut u32,
            left: *mut u32,
        ) -> i32;
    }
    pub(super) fn configure(
        input: &ChildStdin,
        _: &ChildStdout,
        _: &ChildStderr,
    ) -> io::Result<()> {
        // PIRA: anonymous stdio is synchronous. PIPE_NOWAIT bounds writes;
        // PeekNamedPipe bounds the sole reader without requiring read-handle write access.
        if unsafe { SetNamedPipeHandleState(input.as_raw_handle(), &1, ptr::null(), ptr::null()) }
            == 0
        {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
    pub(super) fn available(output: &impl AsRawHandle) -> io::Result<Option<usize>> {
        let mut available = 0;
        if unsafe {
            PeekNamedPipe(
                output.as_raw_handle(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                &mut available,
                ptr::null_mut(),
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(109) | Some(233) => Ok(None), // all writers closed
                _ => Err(error),
            };
        }
        Ok(Some(available as usize))
    }
    pub(super) fn read(
        output: &mut (impl Read + AsRawHandle),
        buffer: &mut [u8],
    ) -> io::Result<usize> {
        let available = match available(output)? {
            None => return Ok(0),
            Some(0) => return Err(io::ErrorKind::WouldBlock.into()),
            Some(size) => size,
        };
        let size = buffer.len().min(available);
        output.read(&mut buffer[..size])
    }
}
#[cfg(windows)]
use windows::{configure, read};
#[cfg(windows)]
fn available(pipe: &ChildStderr) -> io::Result<usize> {
    windows::available(pipe).map(Option::unwrap_or_default)
}
#[cfg(not(any(unix, windows)))]
fn configure(_: &ChildStdin, _: &ChildStdout, _: &ChildStderr) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "cancellable SSH pipes unavailable on this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
fn available(_: &ChildStderr) -> io::Result<usize> {
    Err(io::ErrorKind::Unsupported.into())
}

fn drain(
    stderr: &mut ChildStderr,
    output: &mut DiagnosticOutput<impl Write>,
    budget: usize,
) -> io::Result<()> {
    // Snapshot queued bytes: no waiting for EOF from a proxy descendant that
    // retained stderr after our owned SSH process exited.
    let mut remaining = available(stderr)?.min(budget);
    let mut buffer = [0; 16384];
    while remaining > 0 {
        let size = remaining.min(buffer.len());
        match read(stderr, &mut buffer[..size]) {
            Ok(0) => break,
            Ok(count) => {
                output.accept(&buffer[..count]);
                remaining -= count;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn read(output: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    output.read(buffer)
}

fn write_request(
    input: &mut ChildStdin,
    mut request: &[u8],
    progress: &mut impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Option<io::Error>> {
    while !request.is_empty() {
        progress("write")?;
        match input.write(request) {
            Ok(0) => {
                #[cfg(not(windows))]
                return Err(io::ErrorKind::WriteZero.into());
                #[cfg(windows)]
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(size) => request = &request[size..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Ok(Some(error)),
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

fn wait(
    child: &mut Child,
    progress: &mut impl FnMut(&str) -> io::Result<()>,
) -> io::Result<ExitStatus> {
    loop {
        progress("wait")?;
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_after_broken_pipe(
    child: &mut Child,
    progress: &mut impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Option<ExitStatus>> {
    // SSH may close stdin just before exiting. Give it a bounded chance to exit
    // by itself; a child killed by our cleanup never corroborates a link failure.
    let deadline = Instant::now() + Duration::from_millis(100);
    while Instant::now() < deadline {
        progress("early exit")?;
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(None)
}

fn transient_diagnostic(stderr: &[u8]) -> bool {
    // PIRA: only an isolated, complete OpenSSH diagnostic is evidence.
    // Localized, mixed, proxy-specific, and otherwise unknown failures stay hard.
    let Ok(line) = std::str::from_utf8(stderr) else {
        return false;
    };
    let Some(line) = line.strip_suffix('\n') else {
        return false;
    };
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.bytes().any(|byte| byte.is_ascii_control()) {
        return false;
    }
    let timeout = |reason| matches!(reason, "Connection timed out" | "Operation timed out");
    let link_error = |reason| reason == "Connection reset by peer" || timeout(reason);
    let host = |host: &str| !host.is_empty() && !host.contains(char::is_whitespace);
    let host_port = |target: &str| {
        target
            .rsplit_once(" port ")
            .is_some_and(|(name, port)| host(name) && port.parse::<u16>().is_ok())
    };
    if let Some(reason) = line.strip_prefix("client_loop: send disconnect: ") {
        link_error(reason)
    } else if let Some((name, reason)) = line
        .strip_prefix("Read from remote host ")
        .and_then(|tail| tail.rsplit_once(": "))
    {
        host(name) && link_error(reason)
    } else if let Some((target, reason)) = line
        .strip_prefix("ssh: connect to host ")
        .and_then(|tail| tail.rsplit_once(": "))
    {
        host_port(target) && timeout(reason)
    } else if let Some(name) = line
        .strip_prefix("Connection to ")
        .and_then(|tail| tail.strip_suffix(" closed by remote host."))
        .or_else(|| {
            line.strip_prefix("Timeout, server ")
                .and_then(|tail| tail.strip_suffix(" not responding."))
        })
    {
        host(name)
    } else {
        // OpenSSH's bare closure reports loss of its transport, not why it closed.
        line.strip_prefix("Connection reset by ")
            .or_else(|| line.strip_prefix("Connection closed by "))
            .is_some_and(host_port)
    }
}

pub(super) fn exchange(
    child: &mut Child,
    request: &[u8],
    cancelled: impl Fn() -> bool,
    diagnostics: &mut Diagnostics,
) -> Result<Vec<u8>, String> {
    exchange_until(
        child,
        request,
        cancelled,
        None,
        diagnostics,
        ExchangeMode::Streaming(&mut io::stderr()),
    )
    .map_err(|error| error.message)
}

pub(super) fn exchange_until(
    child: &mut Child,
    request: &[u8],
    cancelled: impl Fn() -> bool,
    deadline: Option<Instant>,
    diagnostics: &mut Diagnostics,
    mode: ExchangeMode<'_>,
) -> Result<Vec<u8>, ExchangeError> {
    let corroborate_broken_pipe = matches!(&mode, ExchangeMode::ReconnectEligible(_));
    let (output, check_reply) = match mode {
        ExchangeMode::Streaming(output) => (output, None),
        ExchangeMode::CheckedStreaming(output, check) => (output, Some(check)),
        ExchangeMode::BufferedWait(output) | ExchangeMode::ReconnectEligible(output) => {
            (output as &mut dyn Write, None)
        }
    };
    let mut stderr = child.stderr.take();
    let mut diagnostic_output = DiagnosticOutput::new(&diagnostics.previous, output);
    let mut configured = false;
    let mut early_write_error = None;
    let outcome = (|| -> io::Result<(Vec<u8>, ExitStatus)> {
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("SSH stdin unavailable"))?;
        let mut output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("SSH stdout unavailable"))?;
        let stderr = stderr
            .as_mut()
            .ok_or_else(|| io::Error::other("SSH stderr unavailable"))?;
        configure(&input, &output, stderr)?;
        configured = true;
        let mut progress = |stage: &str| {
            check(&cancelled, deadline, stage)?;
            drain(stderr, &mut diagnostic_output, DIAGNOSTIC_CACHE)
        };
        let broken_pipe = write_request(&mut input, request, &mut progress)?;
        drop(input);
        if let Some(error) = broken_pipe {
            // Streaming progress can block forwarding diagnostics. Preserve
            // immediate cleanup unless this buffered poll can use the evidence.
            if corroborate_broken_pipe
                && let Some(status) = wait_after_broken_pipe(child, &mut progress)?
                && status.code() == Some(255)
                && matches!(read(&mut output, &mut [0]), Ok(0))
            {
                early_write_error = Some(error);
                return Ok((Vec::new(), status));
            }
            return Err(error);
        }
        let mut bytes = Vec::new();
        let mut buffer = [0; 16384];
        loop {
            progress("read")?;
            let size = buffer.len().min(super::LIMIT as usize + 1 - bytes.len());
            match read(&mut output, &mut buffer[..size]) {
                Ok(0) => break,
                Ok(count) => {
                    bytes.extend_from_slice(&buffer[..count]);
                    if bytes.len() as u64 > super::LIMIT {
                        return Err(io::Error::other("remote reply exceeds protocol limit"));
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        }
        let status = wait(child, &mut progress)?;
        progress("completion")?;
        Ok((bytes, status))
    })();
    let mut empty_ssh_failure = false;
    let mut result: Result<Vec<u8>, ExchangeError> = match outcome {
        Ok((bytes, status)) if status.success() => Ok(bytes),
        Ok((bytes, status)) => {
            empty_ssh_failure = bytes.is_empty() && status.code() == Some(255);
            Err(early_write_error
                .map_or_else(|| "SSH process failed".into(), |error| error.to_string())
                .into())
        }
        Err(error) => {
            // This handle is the spawned local SSH, not a retained PID/group or remote job.
            let _ = child.kill();
            match child.wait() {
                Ok(_) => Err(error.to_string().into()),
                Err(reap) => Err(format!("{error}; reap owned local SSH: {reap}").into()),
            }
        }
    };
    if configured
        && let Err(error) = drain(stderr.as_mut().unwrap(), &mut diagnostic_output, usize::MAX)
    {
        result = Err(match result {
            Ok(_) => format!("read SSH diagnostics: {error}"),
            Err(original) => format!("{}; read SSH diagnostics: {error}", original.message),
        }
        .into());
    } else if empty_ssh_failure
        && let Err(error) = &mut result
        && diagnostic_output
            .current
            .as_deref()
            .is_some_and(transient_diagnostic)
    {
        // A proxy can still hold this pipe. Retry only at EOF, never on a prefix.
        let mut extra = [0];
        match read(stderr.as_mut().unwrap(), &mut extra) {
            Ok(0) => error.transient = true,
            Ok(_) => diagnostic_output.accept(&extra),
            Err(_) => {}
        }
    }
    let success = result
        .as_ref()
        .is_ok_and(|bytes| check_reply.is_none_or(|check| check(bytes)));
    diagnostics.previous = diagnostic_output.finish(success);
    result
}

#[cfg(test)]
#[path = "tests/transport.rs"]
mod tests;
