use sha2::{Digest, Sha256};
use std::fs;
#[cfg(not(windows))]
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const BROKEN_PIPE: &str = "__PIRA_DEC_BROKEN_PIPE__";
pub const MAX_TIMESTAMP_MS: u64 = 253_402_300_799_999;

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn now_ms() -> Result<u64, String> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is before the Unix epoch".to_string())?
        .as_millis();
    let millis = u64::try_from(millis).map_err(|_| "system clock is out of range".to_string())?;
    validate_timestamp(millis)?;
    Ok(millis)
}

pub fn parse_time_bound(value: &str, now_ms: u64) -> Result<jiff::SignedDuration, String> {
    if value == "now" {
        return Ok(jiff::SignedDuration::from_millis(now_ms as i64));
    }
    if let Some((amount, multiplier)) = parse_age(value)? {
        let age_ms = amount
            .checked_mul(multiplier)
            .ok_or_else(|| format!("search time {value:?} is too large"))?;
        return Ok(jiff::SignedDuration::from_millis(
            now_ms.saturating_sub(age_ms) as i64,
        ));
    }
    // Jiff reserves the last day of 9999 for zone-offset conversions. Parse
    // that year as the preceding (also non-leap) year, then restore the exact
    // UTC duration. The same parser still validates the time, offset and suffix.
    let shifted = value
        .strip_prefix("9999")
        .map(|rest| format!("9998{rest}"))
        .or_else(|| {
            value
                .strip_prefix("+009999")
                .map(|rest| format!("+009998{rest}"))
        });
    let parsed = shifted.as_deref().unwrap_or(value).parse::<jiff::Timestamp>().map_err(|_| {
        format!(
            "search time {value:?} must be RFC 3339, `now`, or a relative age such as 30m, 24h, or 7d"
        )
    })?;
    let mut timestamp = parsed.duration_since(jiff::Timestamp::UNIX_EPOCH);
    if shifted.is_some() {
        timestamp += jiff::SignedDuration::from_hours(365 * 24);
    }
    if timestamp.as_nanos() < 0 {
        return Err("search timestamps before 1970 are unsupported".into());
    }
    let millis = timestamp.as_millis() as u64;
    validate_timestamp(millis)?;
    Ok(timestamp)
}

fn parse_age(value: &str) -> Result<Option<(u64, u64)>, String> {
    let Some((amount, unit)) = value.split_at_checked(value.len().saturating_sub(1)) else {
        return Ok(None);
    };
    let multiplier = match unit {
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        "w" => 604_800_000,
        _ => return Ok(None),
    };
    if amount.is_empty() || !amount.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(None);
    }
    let amount = amount
        .parse()
        .map_err(|_| format!("search time {value:?} is too large"))?;
    Ok(Some((amount, multiplier)))
}

pub fn validate_timestamp(timestamp_ms: u64) -> Result<(), String> {
    if timestamp_ms > MAX_TIMESTAMP_MS {
        return Err("timestamp is outside the supported UTC range".into());
    }
    Ok(())
}

pub fn decision_id(timestamp_ms: u64) -> Result<String, String> {
    Ok(format!(
        "D-{}-{}",
        format_id_timestamp(timestamp_ms)?,
        nonce_hex()
    ))
}

pub fn nonce_hex() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let counter = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = Sha256::new();
    hasher.update(b"pira-decision-nonce-v1\0");
    hasher.update(now.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(counter.to_le_bytes());
    let digest = hasher.finalize();
    hex(&digest[..8])
}

pub fn format_id_timestamp(timestamp_ms: u64) -> Result<String, String> {
    let parts = utc_parts(timestamp_ms)?;
    Ok(format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        parts.year(),
        parts.month(),
        parts.day(),
        parts.hour(),
        parts.minute(),
        parts.second()
    ))
}

pub fn format_rfc3339(timestamp_ms: u64) -> Result<String, String> {
    let parts = utc_parts(timestamp_ms)?;
    Ok(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        parts.year(),
        parts.month(),
        parts.day(),
        parts.hour(),
        parts.minute(),
        parts.second(),
        parts.millisecond()
    ))
}

fn utc_parts(timestamp_ms: u64) -> Result<jiff::civil::DateTime, String> {
    validate_timestamp(timestamp_ms)?;
    // UTC civil arithmetic covers our full persisted range, including the
    // final day of year 9999 which jiff::Timestamp reserves for zone offsets.
    jiff::civil::date(1970, 1, 1)
        .at(0, 0, 0, 0)
        .checked_add(jiff::SignedDuration::from_millis(timestamp_ms as i64))
        .map_err(|error| error.to_string())
}

pub fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

pub fn is_bidi_control(character: char) -> bool {
    matches!(character, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub fn escape_diagnostic(value: &str) -> String {
    let mut output = String::new();
    for character in value.chars() {
        if character.is_control() || is_bidi_control(character) {
            output.extend(character.escape_default());
        } else {
            output.push(character);
        }
    }
    output
}

pub fn single_line_clip(value: &str, maximum: usize) -> String {
    let mut normalized = String::new();
    let mut pending_space = false;
    for character in value.chars() {
        if character.is_whitespace() || character.is_control() {
            pending_space = !normalized.is_empty();
            continue;
        }
        if pending_space {
            normalized.push(' ');
            pending_space = false;
        }
        if is_bidi_control(character) {
            normalized.extend(character.escape_default());
        } else {
            normalized.push(character);
        }
    }
    let mut characters = normalized.chars();
    let mut output: String = characters.by_ref().take(maximum).collect();
    if characters.next().is_some() {
        output.push('…');
    }
    output
}

pub fn stdout_line(value: &str) -> Result<(), String> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    writeln!(lock, "{value}").map_err(output_error)
}

// Diagnostic failures must not interrupt publication, cleanup, or exit handling.
pub fn stderr_line(message: std::fmt::Arguments<'_>) {
    stderr_line_to(&mut io::stderr().lock(), message);
}

pub(crate) fn stderr_line_to(writer: &mut impl Write, message: std::fmt::Arguments<'_>) {
    let _ = writeln!(writer, "{message}");
}

pub fn stdout_text(value: &str) -> Result<(), String> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    lock.write_all(value.as_bytes()).map_err(output_error)?;
    if !value.ends_with('\n') {
        lock.write_all(b"\n").map_err(output_error)?;
    }
    Ok(())
}

/// Fail before mutation when the platform lacks the implemented storage contract.
pub fn require_write_support() -> Result<(), String> {
    if cfg!(any(target_os = "macos", target_os = "linux", windows)) {
        Ok(())
    } else {
        Err("private writes are supported only on macOS, Linux and Windows; this platform lacks implemented privacy guarantees".into())
    }
}

/// macOS ACL grants are independent of mode bits; preserve non-granting ACLs.
#[cfg(target_os = "macos")]
pub fn check_private_file(file: &std::fs::File) -> Result<(), String> {
    use std::ffi::{c_int, c_void};
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn acl_get_fd(fd: c_int) -> *mut c_void;
        fn acl_get_entry(acl: *mut c_void, entry_id: c_int, entry: *mut *mut c_void) -> c_int;
        fn acl_get_tag_type(entry: *mut c_void, tag: *mut c_int) -> c_int;
        fn acl_get_permset_mask_np(entry: *mut c_void, mask: *mut u64) -> c_int;
        fn acl_free(acl: *mut c_void) -> c_int;
    }
    // Darwin sys/acl.h: ACL_FIRST_ENTRY = 0. Darwin returns 0 for an entry,
    // and -1/EINVAL when the ACL contains no further entries (unlike Linux).
    let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        // Darwin reports ENOENT for no extended ACL. This is an open descriptor,
        // not a pathname lookup; all other retrieval failures remain errors.
        return if error.raw_os_error() == Some(2) {
            Ok(())
        } else {
            Err(format!("inspect private-file ACL: {error}"))
        };
    }
    let result = (|| {
        let mut selector = 0; // ACL_FIRST_ENTRY; subsequent entries use ACL_NEXT_ENTRY (-1).
        loop {
            let mut entry = std::ptr::null_mut();
            if unsafe { acl_get_entry(acl, selector, &mut entry) } != 0 {
                let error = io::Error::last_os_error();
                return if error.raw_os_error() == Some(22) {
                    Ok(())
                } else {
                    Err(format!("inspect private-file ACL entry: {error}"))
                };
            }
            selector = -1;
            let mut tag = 0;
            if unsafe { acl_get_tag_type(entry, &mut tag) } != 0 {
                return Err(format!(
                    "inspect private-file ACL tag: {}",
                    io::Error::last_os_error()
                ));
            }
            match tag {
                2 => continue, // ACL_EXTENDED_DENY can only restrict access.
                1 => {
                    // ACL_EXTENDED_ALLOW with no permissions grants nothing.
                    let mut permissions = 0;
                    if unsafe { acl_get_permset_mask_np(entry, &mut permissions) } != 0 {
                        return Err(format!(
                            "inspect private-file ACL permissions: {}",
                            io::Error::last_os_error()
                        ));
                    }
                    if permissions == 0 {
                        continue;
                    }
                    // PIRA: do not approximate principal/group membership or
                    // ordered deny/allow evaluation. Preserve the ACL and fail.
                    return Err("refusing permission-granting extended ACL on private decision storage/output; use a location without ACL grants (deny-only ACLs are supported; ACLs are never removed automatically)".into());
                }
                _ => {
                    return Err(
                        "unsupported extended ACL entry type on private decision storage/output"
                            .into(),
                    );
                }
            }
        }
    })();
    unsafe { acl_free(acl) };
    result
}

#[cfg(windows)]
pub use crate::windows::check_private_file;

#[cfg(not(any(target_os = "macos", windows)))]
pub fn check_private_file(_file: &std::fs::File) -> Result<(), String> {
    // Linux POSIX ACL grants are bounded by the 0700/0600 group-class mask.
    require_write_support()
}

pub fn write_private_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_private_new_with(
        path,
        |file| {
            check_private_file(file)?;
            file.write_all(bytes)
                .and_then(|()| file.sync_all())
                .map_err(|error| error.to_string())
        },
        |path| fs::remove_file(path),
        stderr_line,
    )
}

fn write_private_new_with(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> Result<(), String>,
    remove: impl FnOnce(&Path) -> io::Result<()>,
    warn: impl FnOnce(std::fmt::Arguments<'_>),
) -> Result<(), String> {
    require_write_support()?;
    #[cfg(windows)]
    let opened = crate::windows::create_new_file(path);
    #[cfg(not(windows))]
    let opened = {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path)
    };
    let mut file = opened.map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            format!("output already exists: {}", path.display())
        } else {
            format!("create output {}: {error}", path.display())
        }
    })?;
    let result = write(&mut file);
    drop(file);
    if let Err(error) = result {
        report_discard(path, remove(path), warn);
        return Err(format!("write output {}: {error}", path.display()));
    }
    Ok(())
}

pub(crate) fn discard_file(path: &Path) {
    report_discard(path, fs::remove_file(path), stderr_line);
}

fn report_discard(path: &Path, result: io::Result<()>, warn: impl FnOnce(std::fmt::Arguments<'_>)) {
    if let Err(error) = result
        && error.kind() != io::ErrorKind::NotFound
    {
        warn(format_args!(
            "pira_dec: warning: cannot discard {}: {error}",
            escape_diagnostic(&path.display().to_string())
        ));
    }
}

fn output_error(error: io::Error) -> String {
    if error.kind() == io::ErrorKind::BrokenPipe {
        BROKEN_PIPE.into()
    } else {
        error.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_diagnostics_preserve_line_format() {
        let mut output = Vec::new();
        stderr_line_to(&mut output, format_args!("pira_dec: skipped={}", 9));
        assert_eq!(output, b"pira_dec: skipped=9\n");
    }

    #[test]
    fn stderr_write_failures_are_best_effort() {
        struct FailingWriter {
            remaining: usize,
            error: io::ErrorKind,
            attempts: usize,
        }
        impl Write for FailingWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.attempts += 1;
                if self.remaining == 0 {
                    return Err(self.error.into());
                }
                let written = bytes.len().min(self.remaining);
                self.remaining -= written;
                Ok(written)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        for error in [
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::Other,
        ] {
            for remaining in [0, 5] {
                let mut writer = FailingWriter {
                    remaining,
                    error,
                    attempts: 0,
                };
                stderr_line_to(&mut writer, format_args!("pira_dec: warning {}", 1));
                assert_eq!(writer.remaining, 0);
                assert!(writer.attempts > 0);
            }
        }
        // A writer that makes no progress produces WriteZero, not a panic.
        stderr_line_to(&mut &mut [0u8; 0][..], format_args!("warning"));
    }

    #[test]
    fn formats_fixed_utc_timestamps() {
        assert_eq!(
            format_id_timestamp(1_784_269_812_000).unwrap(),
            "20260717-063012"
        );
        assert_eq!(
            format_rfc3339(1_784_269_812_345).unwrap(),
            "2026-07-17T06:30:12.345Z"
        );
    }

    #[test]
    fn formats_persisted_leap_day_and_last_supported_millisecond() {
        for (millis, id_time, timestamp) in [
            (
                951_782_400_000,
                "20000229-000000",
                "2000-02-29T00:00:00.000Z",
            ),
            (
                253_402_300_799_999,
                "99991231-235959",
                "9999-12-31T23:59:59.999Z",
            ),
        ] {
            assert_eq!(format_id_timestamp(millis).unwrap(), id_time);
            assert_eq!(format_rfc3339(millis).unwrap(), timestamp);
        }
        assert!(format_id_timestamp(253_402_300_800_000).is_err());
        assert!(format_rfc3339(253_402_300_800_000).is_err());
    }

    #[test]
    fn clips_multiline_output() {
        assert_eq!(
            single_line_clip("alpha\n beta\t gamma", 100),
            "alpha beta gamma"
        );
    }

    #[test]
    fn clipping_counts_rendered_scalars_and_only_marks_omissions() {
        for (input, maximum, expected) in [
            ("abc", 3, "abc"),
            ("abc \n", 3, "abc"),
            ("a b c", 3, "a b…"),
            ("前後", 2, "前後"),
            ("前後次", 2, "前後…"),
            ("", 0, ""),
            ("a", 0, "…"),
            (" \t", 0, ""),
            ("\u{202e}", 8, "\\u{202e}"),
            ("\u{202e}x", 8, "\\u{202e}…"),
        ] {
            assert_eq!(single_line_clip(input, maximum), expected);
        }
        assert_eq!(
            single_line_clip(&"\u{202e}".repeat(200), 200)
                .chars()
                .count(),
            201
        );
    }

    #[test]
    fn concise_rows_escape_all_bidi_controls() {
        for character in [
            '\u{061c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}',
            '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            assert_eq!(
                single_line_clip(&character.to_string(), 100),
                character.escape_default().to_string()
            );
        }
        assert_eq!(single_line_clip("مرحبا 前", 100), "مرحبا 前");
    }

    #[test]
    fn parses_absolute_and_relative_search_times() {
        let now = 14 * 86_400_000;
        for (age, milliseconds) in [
            ("30s", 30_000),
            ("30m", 1_800_000),
            ("2h", 7_200_000),
            ("7d", 604_800_000),
            ("1w", 604_800_000),
        ] {
            assert_eq!(
                parse_time_bound(age, now).unwrap().as_millis(),
                (now - milliseconds) as i128,
                "{age}"
            );
        }
        assert_eq!(
            parse_time_bound("now", now).unwrap().as_millis(),
            now as i128
        );

        let timestamp = parse_time_bound("2026-07-21T10:00:00+08:00", now).unwrap();
        assert_eq!(
            format_rfc3339(timestamp.as_millis() as u64).unwrap(),
            "2026-07-21T02:00:00.000Z"
        );
    }

    #[test]
    fn parses_final_persisted_date_without_relaxing_timestamp_grammar() {
        let last = i128::from(MAX_TIMESTAMP_MS) * 1_000_000;
        for (bound, nanos) in [
            ("9999-12-31T23:59:59.999Z", last),
            ("9999-12-31T22:59:59.999000001-01:00", last + 1),
            ("9999-12-31T00:00:00+01:00", last - 89_999_999_000_000),
            ("now", last),
        ] {
            assert_eq!(
                parse_time_bound(bound, MAX_TIMESTAMP_MS)
                    .unwrap()
                    .as_nanos(),
                nanos
            );
        }
        for invalid in [
            "9999-12-31",
            "9999-12-31T00:00:00",
            "9999-02-29T00:00:00Z",
            "9999-12-31T23:59:59-00:01",
            "9999-12-31T00:00:00Zjunk",
        ] {
            assert!(parse_time_bound(invalid, 0).is_err(), "{invalid}");
        }
    }

    #[test]
    fn rejects_invalid_search_time() {
        let error = parse_time_bound("yesterday", 1_000).unwrap_err();
        assert!(error.contains("must be RFC 3339"));
    }

    #[test]
    fn rejects_submillisecond_pre_epoch_bound() {
        assert!(parse_time_bound("1969-12-31T23:59:59.999999999Z", 0).is_err());
        assert_eq!(
            parse_time_bound("1970-01-01T00:00:00Z", 0)
                .unwrap()
                .as_nanos(),
            0
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn failed_private_write_preserves_error_and_reports_only_failed_discard() {
        for already_absent in [false, true] {
            let path = std::env::temp_dir().join(format!("pira-dec-output-{}", nonce_hex()));
            let mut warnings = Vec::new();
            let error = write_private_new_with(
                &path,
                |file| {
                    file.write_all(b"partial").unwrap();
                    file.lock().unwrap();
                    Err("injected write error".into())
                },
                |owned| {
                    assert_eq!(owned, path);
                    // A fresh handle can take the original's lock only after release.
                    fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(owned)
                        .unwrap()
                        .try_lock()
                        .expect("private output must close before discard");
                    if already_absent {
                        fs::remove_file(owned).unwrap();
                        fs::remove_file(owned)
                    } else {
                        Err(io::Error::other("injected unlink error"))
                    }
                },
                |message| warnings.push(message.to_string()),
            )
            .unwrap_err();
            assert_eq!(
                error,
                format!("write output {}: injected write error", path.display())
            );
            if already_absent {
                assert!(warnings.is_empty());
                assert!(!path.exists());
            } else {
                assert_eq!(
                    warnings,
                    [format!(
                        "pira_dec: warning: cannot discard {}: injected unlink error",
                        escape_diagnostic(&path.display().to_string())
                    )]
                );
                assert_eq!(fs::read(&path).unwrap(), b"partial");
                fs::remove_file(&path).unwrap();
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn private_output_is_new_and_never_overwritten() {
        let path = std::env::temp_dir().join(format!("pira-dec-output-{}", nonce_hex()));
        write_private_new(&path, b"first").unwrap();
        let error = write_private_new(&path, b"second").unwrap_err();
        assert!(error.contains("already exists"));
        assert_eq!(fs::read(&path).unwrap(), b"first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::remove_file(path).unwrap();
    }
}
