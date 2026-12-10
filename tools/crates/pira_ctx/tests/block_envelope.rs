use std::process::Command;

#[test]
fn independent_block_envelopes() {
    let python = if cfg!(windows) { "python" } else { "python3" };
    let status = Command::new(python)
        .args([
            "-B",
            "-c",
            include_str!("block_envelope_probe.py"),
            env!("CARGO_BIN_EXE_pira_ctx"),
        ])
        .status()
        .unwrap();
    assert!(status.success());
}
