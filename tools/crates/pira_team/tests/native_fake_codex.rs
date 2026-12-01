//! Test-only executable adapter: preserve native backend identity around Python.
use std::process::Command;
fn main() {
    let executable = std::env::current_exe().expect("fixture executable");
    // Metadata deliberately inherits no test environment: stage its interpreter
    // beside the pinned native adapter instead of adding production exceptions.
    let python_pin = executable.with_extension("python");
    let (python, script) = if python_pin.is_file() {
        let python = std::fs::read_to_string(python_pin).expect("pinned fixture Python");
        let python = std::path::PathBuf::from(python);
        assert!(python.is_absolute(), "absolute fixture Python required");
        (
            python.into_os_string(),
            executable.with_extension("").into_os_string(),
        )
    } else {
        (
            std::env::var_os("TEAM_FIXTURE_PYTHON").expect("fixture Python"),
            std::env::var_os("TEAM_FIXTURE_CODEX").expect("fixture protocol peer"),
        )
    };
    let mut command = Command::new(python);
    command.arg("-B").arg(script);
    for arg in std::env::args_os().skip(1) {
        // Windows retains the executable wrapper as backend owner. Its Python
        // child must not also advertise that owner's app-server marker.
        if cfg!(windows) && arg == "app-server" {
            command.arg("native-fixture-app-server");
        } else {
            command.arg(arg);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        panic!("fixture exec failed: {}", command.exec());
    }
    #[cfg(windows)]
    std::process::exit(
        command
            .status()
            .expect("fixture backend")
            .code()
            .unwrap_or(1),
    );
}
