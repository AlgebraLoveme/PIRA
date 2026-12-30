//! Native process identity, owned execution scopes and metadata locks.
//! Birth times distinguish recycled process identifiers.
pub(crate) mod process;
#[cfg(windows)]
pub mod windows;
use std::{io, path::PathBuf};

// Close alone does not release Unix flock while another thread's spawned child
// still holds an inherited descriptor. Release when the logical owner returns.
pub(crate) struct FileLock(pub(crate) std::fs::File);
impl Drop for FileLock {
    fn drop(&mut self) {
        if let Err(error) = self.0.unlock() {
            crate::notice(format_args!(
                "pira_team: release native metadata lock: {error}"
            ));
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub pid: u32,
    pub parent: u32,
    pub birth: u64,
    pub executable: PathBuf,
    pub alive: bool,
}

#[cfg(target_os = "linux")]
pub fn identity(pid: u32) -> io::Result<Identity> {
    metadata(pid)?.identify(executable)
}

// Keep ancestry metadata distinct from executable identity: protected Linux
// ancestors can expose stat/cmdline without permitting ptrace-gated exe access.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub pid: u32,
    pub parent: u32,
    pub birth: u64,
    pub alive: bool,
}

#[cfg(any(target_os = "linux", test))]
impl Metadata {
    pub fn with_executable(self, executable: PathBuf) -> Identity {
        Identity {
            pid: self.pid,
            parent: self.parent,
            birth: self.birth,
            alive: self.alive,
            executable,
        }
    }

    fn identify(self, executable: impl FnOnce(u32) -> io::Result<PathBuf>) -> io::Result<Identity> {
        let path = if self.alive {
            executable(self.pid)?
        } else {
            PathBuf::new()
        };
        Ok(self.with_executable(path))
    }
}

#[cfg(target_os = "linux")]
pub fn metadata(pid: u32) -> io::Result<Metadata> {
    parse_stat(pid, &std::fs::read_to_string(format!("/proc/{pid}/stat"))?)
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat(pid: u32, stat: &str) -> io::Result<Metadata> {
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .ok_or_else(|| io::Error::other("invalid process stat"))?
        .1
        .split_whitespace()
        .collect();
    let number = |index: usize| -> io::Result<u64> {
        fields
            .get(index)
            .ok_or_else(|| io::Error::other("short process stat"))?
            .parse()
            .map_err(|_| io::Error::other("invalid process identity"))
    };
    let alive = fields
        .first()
        .is_some_and(|state| !["Z", "X"].contains(state));
    Ok(Metadata {
        pid,
        parent: u32::try_from(number(1)?).map_err(io::Error::other)?,
        birth: number(19)?,
        alive,
    })
}

#[cfg(target_os = "linux")]
pub fn executable(pid: u32) -> io::Result<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
}

#[cfg(target_os = "macos")]
pub fn identity(pid: u32) -> io::Result<Identity> {
    macos_identity(pid, |pid| {
        #[link(name = "proc")]
        unsafe extern "C" {
            fn proc_pidpath(pid: i32, buffer: *mut std::ffi::c_void, size: u32) -> i32;
        }
        let mut buffer = [0_u8; 4096];
        if unsafe { proc_pidpath(pid as i32, buffer.as_mut_ptr().cast(), buffer.len() as u32) } <= 0
        {
            return Err(io::Error::last_os_error());
        }
        let count = buffer
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(buffer.len());
        use std::os::unix::ffi::OsStrExt;
        Ok(std::ffi::OsStr::from_bytes(&buffer[..count]).into())
    })
}

#[cfg(target_os = "macos")]
fn macos_identity(
    pid: u32,
    executable: impl FnOnce(u32) -> io::Result<PathBuf>,
) -> io::Result<Identity> {
    #[repr(C)]
    struct BsdInfo {
        flags: u32,
        status: u32,
        xstatus: u32,
        pid: u32,
        ppid: u32,
        uid: u32,
        gid: u32,
        ruid: u32,
        rgid: u32,
        svuid: u32,
        svgid: u32,
        reserved: u32,
        comm: [u8; 16],
        name: [u8; 32],
        files: u32,
        pgid: u32,
        jobc: u32,
        tty: u32,
        tty_pgid: u32,
        nice: i32,
        start_sec: u64,
        start_usec: u64,
    }
    #[link(name = "proc")]
    unsafe extern "C" {
        fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut std::ffi::c_void,
            size: i32,
        ) -> i32;
    }
    let inspect = || -> io::Result<Identity> {
        let mut info: BsdInfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<BsdInfo>() as i32;
        // PROC_PIDTBSDINFO needs nonzero arg to include unreaped zombies.
        // Their kernel birth time still reserves identity until scope cleanup.
        let count =
            unsafe { proc_pidinfo(pid as i32, 3, 1, (&mut info as *mut BsdInfo).cast(), size) };
        if count != size {
            return Err(if count <= 0 {
                io::Error::last_os_error()
            } else {
                io::Error::other("short process identity response")
            });
        }
        Ok(Identity {
            pid,
            parent: info.ppid,
            birth: info
                .start_sec
                .checked_mul(1_000_000)
                .and_then(|v| v.checked_add(info.start_usec))
                .ok_or_else(|| io::Error::other("invalid process birth time"))?,
            executable: PathBuf::new(),
            alive: info.status != 5, // SZOMB: no executable remains to stop.
        })
    };
    let mut identity = inspect()?;
    if identity.alive {
        identity.executable = match executable(pid) {
            Ok(path) => path,
            Err(error) => {
                // Exit can occur between metadata and path lookup. Accept only
                // kernel proof of the same birth now being a zombie, not ESRCH
                // alone, a recycled PID, or an uninspectable live executable.
                if let Ok(dead) = inspect()
                    && !dead.alive
                    && dead.birth == identity.birth
                {
                    return Ok(dead);
                }
                return Err(unavailable_executable(pid, error));
            }
        };
    }
    Ok(identity)
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn unavailable_executable(pid: u32, error: io::Error) -> io::Error {
    // Executable inspection failure is not evidence that the live PID exited.
    io::Error::other(format!(
        "cannot identify executable for live process {pid}: {error}"
    ))
}

#[cfg(windows)]
pub fn identity(pid: u32) -> io::Result<Identity> {
    windows::identity(pid)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub fn identity(_: u32) -> io::Result<Identity> {
    Err(io::Error::other(
        "native process identity is unavailable on this platform",
    ))
}

pub fn missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
        || cfg!(windows) && error.raw_os_error() == Some(87)
        || {
            #[cfg(unix)]
            {
                error.raw_os_error() == Some(libc::ESRCH)
            }
            #[cfg(not(unix))]
            {
                false
            }
        }
}

pub fn current() -> Result<Identity, String> {
    identity(std::process::id()).map_err(|_| "cannot verify launcher process identity".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn metadata_lock_owner_release_does_not_wait_for_inherited_handles() {
        use std::fs::{File, OpenOptions, TryLockError};
        let path = std::env::temp_dir().join(format!(
            "team-lock-handle-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let owner = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        owner.lock().unwrap();
        let inherited = owner.try_clone().unwrap();
        drop(owner);
        let next = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(matches!(next.try_lock(), Err(TryLockError::WouldBlock)));
        inherited.unlock().unwrap();
        drop(inherited);
        next.lock().unwrap();
        let inherited = next.try_clone().unwrap();
        drop(FileLock(next));
        let replacement = File::open(&path).unwrap();
        replacement.try_lock().unwrap();
        replacement.unlock().unwrap();
        drop(replacement);
        drop(inherited);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn linux_stat_metadata_does_not_require_executable_access() {
        let stat = |state| {
            format!("12 (name ) with spaces) {state} 8 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 123")
        };
        for state in ["S", "Z", "X"] {
            let metadata = parse_stat(12, &stat(state)).unwrap();
            assert_eq!(
                (metadata.pid, metadata.parent, metadata.birth),
                (12, 8, 123)
            );
            assert_eq!(metadata.alive, state == "S");
        }
        for stat in ["", "12 (short) S 8", "12 (bad) S invalid"] {
            assert!(parse_stat(12, stat).is_err());
        }
    }

    #[test]
    fn strict_identity_never_swallows_executable_denial() {
        let metadata = Metadata {
            pid: 12,
            parent: 8,
            birth: 123,
            alive: true,
        };
        let error = metadata
            .clone()
            .identify(|_| Err(io::ErrorKind::PermissionDenied.into()))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!missing(&error));
        let dead = Metadata {
            alive: false,
            ..metadata
        };
        assert!(
            !dead
                .identify(|_| panic!("dead process has no executable"))
                .unwrap()
                .alive
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn macos_unreaped_child_retains_birth_and_real_exit_status() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let (mut child, scope) = process::spawn(
            Command::new("/bin/sh")
                .args(["-c", "read release; exit 37"])
                .stdin(Stdio::piped()),
        )
        .unwrap();
        let live = identity(child.id()).unwrap();
        child.stdin.take().unwrap().write_all(b"exit\n").unwrap();
        // Observe actual exit without releasing the PID or consuming its status.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe {
                libc::waitid(
                    libc::P_PID,
                    child.id(),
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            },
            0
        );
        let dead = identity(child.id());
        let status = scope.wait(&mut child).unwrap();
        assert_eq!(status.code(), Some(37));
        let dead = dead.expect("unreaped child must retain kernel birth identity");
        assert_eq!(
            (dead.pid, dead.parent, dead.birth),
            (live.pid, live.parent, live.birth)
        );
        assert!(!dead.alive);
        assert!(dead.executable.as_os_str().is_empty());
        assert!(missing(&identity(child.id()).unwrap_err()));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn macos_exit_during_path_lookup_requires_matching_zombie_identity() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let (mut child, scope) = process::spawn(
            Command::new("/bin/sh")
                .args(["-c", "read release; exit 19"])
                .stdin(Stdio::piped()),
        )
        .unwrap();
        let live = identity(child.id()).unwrap();
        for code in [libc::EACCES, libc::ENOENT, libc::ESRCH] {
            let error = macos_identity(child.id(), |_| Err(io::Error::from_raw_os_error(code)))
                .unwrap_err();
            assert!(!missing(&error), "live executable failure must fail closed");
        }
        let dead = macos_identity(child.id(), |_| {
            child.stdin.take().unwrap().write_all(b"exit\n").unwrap();
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            assert_eq!(
                unsafe {
                    libc::waitid(
                        libc::P_PID,
                        child.id(),
                        &mut info,
                        libc::WEXITED | libc::WNOWAIT,
                    )
                },
                0
            );
            Err(io::Error::from_raw_os_error(libc::ESRCH))
        });
        assert_eq!(scope.wait(&mut child).unwrap().code(), Some(19));
        let dead = dead.unwrap();
        assert_eq!(
            (dead.pid, dead.parent, dead.birth),
            (live.pid, live.parent, live.birth)
        );
        assert!(!dead.alive && dead.executable.as_os_str().is_empty());
    }

    #[test]
    fn current_process_identity_is_kernel_stable() {
        let first = super::current().unwrap();
        let second = super::current().unwrap();
        assert_eq!(first.pid, std::process::id());
        assert_eq!(first.birth, second.birth);
        assert!(first.alive && first.birth > 0);
        assert_eq!(
            first.executable.canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
    }
}

// Claude sandboxes individual shell commands, not its main CLI. Check the actual
// invoking process before delegation rather than waiting for a completed tool result.
#[cfg(target_os = "macos")]
pub(crate) fn claude_shell_unsandboxed(_ancestor: u32) -> io::Result<bool> {
    #[link(name = "sandbox")]
    unsafe extern "C" {
        fn sandbox_check(
            pid: libc::pid_t,
            operation: *const libc::c_char,
            filter: libc::c_int,
            ...
        ) -> libc::c_int;
    }
    match unsafe { sandbox_check(libc::getpid(), std::ptr::null(), 0) } {
        0 => Ok(true),
        value if value > 0 => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn claude_shell_unsandboxed(ancestor: u32) -> io::Result<bool> {
    // Bubblewrap changes namespaces. Preserve a containing VM/container's
    // baseline restrictions, but reject extra isolation on this shell.
    for namespace in ["mnt", "net", "user", "pid"] {
        if std::fs::read_link(format!("/proc/self/ns/{namespace}"))?
            != std::fs::read_link(format!("/proc/{ancestor}/ns/{namespace}"))?
        {
            return Ok(false);
        }
    }
    let current = std::fs::read_to_string("/proc/self/status")?;
    let parent = std::fs::read_to_string(format!("/proc/{ancestor}/status"))?;
    same_execution_filters(&current, &parent)
}

#[cfg(any(target_os = "linux", test))]
fn same_execution_filters(current: &str, parent: &str) -> io::Result<bool> {
    for key in ["NoNewPrivs:", "Seccomp:", "Seccomp_filters:"] {
        let field = |text: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key).map(str::trim).map(str::to_owned))
        };
        match (field(current), field(parent)) {
            (Some(a), Some(b)) if a == b => (),
            (None, None) if key == "Seccomp_filters:" => (), // Older kernels omit the count.
            (Some(_), Some(_)) => return Ok(false),
            _ => return Err(io::Error::other("missing process sandbox metadata")),
        }
    }
    Ok(true)
}

#[cfg(windows)]
pub(crate) fn claude_shell_unsandboxed(_ancestor: u32) -> io::Result<bool> {
    // Native Claude does not implement its shell sandbox on Windows. External
    // process/job restrictions are inherited; WSL uses the Linux check above.
    Ok(true)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn claude_shell_unsandboxed(_ancestor: u32) -> io::Result<bool> {
    Err(io::Error::other(
        "Claude sandbox verification unsupported on this platform",
    ))
}

#[cfg(test)]
mod claude_sandbox_tests {
    use super::*;
    #[test]
    fn rejects_extra_or_missing_linux_restrictions() {
        let base = "NoNewPrivs: 0\nSeccomp: 2\nSeccomp_filters: 1\n";
        assert!(same_execution_filters(base, base).unwrap());
        assert!(!same_execution_filters(&base.replace("filters: 1", "filters: 2"), base).unwrap());
        assert!(!same_execution_filters(&base.replace("Privs: 0", "Privs: 1"), base).unwrap());
        assert!(same_execution_filters("", base).is_err());
    }
    #[test]
    fn current_native_sandbox_probe() {
        let actual = claude_shell_unsandboxed(std::process::id()).unwrap();
        let expected = std::env::var_os("PIRA_TEST_EXPECT_SANDBOX").is_none();
        assert_eq!(actual, expected);
    }
}
