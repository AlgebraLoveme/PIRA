use crate::util::{PathExpectation, display_path, missing_path_message, sanitize_metadata};
use std::io::{self, Write};
use std::path::Path;

use crate::language::Language;

pub type CommandError = (i32, String);
pub type CommandResult = Result<(), CommandError>;

pub fn input_error<T: Into<String>>(message: T) -> CommandError {
    (2, message.into())
}

pub fn lsp_error<T: Into<String>>(message: T) -> CommandError {
    (3, message.into())
}

pub fn output_error(error: io::Error) -> CommandError {
    if error.kind() == io::ErrorKind::BrokenPipe {
        (0, String::new())
    } else {
        (1, format!("cannot write output: {error}"))
    }
}

pub fn language_for(path: &Path, explicit: Option<Language>) -> Result<Language, CommandError> {
    let detected = Language::infer(path);
    match (explicit, detected) {
        (Some(explicit), Ok(detected)) if explicit != detected => Err((
            2,
            format!(
                "language mismatch: explicit {} but `{}` is {}",
                explicit.name(),
                path.display(),
                detected.name()
            ),
        )),
        (Some(explicit), _) => Ok(explicit),
        (None, Ok(detected)) => Ok(detected),
        (None, Err(error)) => Err((2, error)),
    }
}

pub fn positive_usize(value: &str, option: &str) -> Result<usize, CommandError> {
    value
        .parse::<usize>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| (2, format!("{option} requires a positive integer")))
}

pub fn parse_location(value: &str) -> Option<(&str, usize, Option<usize>)> {
    let (prefix, last) = value.rsplit_once(':')?;
    if prefix.ends_with(':') {
        return None;
    }
    let last_number = last.parse::<usize>().ok()?;
    if let Some((path, line)) = prefix.rsplit_once(':')
        && let Ok(line) = line.parse::<usize>()
    {
        return Some((path, line, Some(last_number)));
    }
    Some((prefix, last_number, None))
}

const MAX_REPORTED_FAILURES: usize = 20;
const MAX_FAILURE_SUBJECT_BYTES: usize = 512;
const MAX_FAILURE_MESSAGE_BYTES: usize = 2 * 1024;

pub(crate) struct CommandFailure {
    pub subject: String,
    pub code: i32,
    pub message: String,
}

#[derive(Default)]
pub(crate) struct FailureCollector {
    pub total: usize,
    first_code: Option<i32>,
    pub shown: Vec<CommandFailure>,
}

impl FailureCollector {
    pub(crate) fn record(&mut self, subject: String, code: i32, message: String) {
        debug_assert!(code >= 2, "output errors must not become target failures");
        self.total += 1;
        self.first_code.get_or_insert(code);
        if self.shown.len() < MAX_REPORTED_FAILURES {
            self.shown.push(CommandFailure {
                subject: bounded_metadata(&subject, MAX_FAILURE_SUBJECT_BYTES),
                code,
                message: bounded_metadata(&message, MAX_FAILURE_MESSAGE_BYTES),
            });
        }
    }

    pub(crate) fn omitted(&self) -> usize {
        self.total.saturating_sub(self.shown.len())
    }

    pub(crate) fn record_omitted(&mut self, count: usize, code: i32) {
        if count == 0 {
            return;
        }
        self.total = self.total.saturating_add(count);
        self.first_code.get_or_insert(code);
    }

    pub(crate) fn first_code(&self) -> i32 {
        self.first_code
            .expect("a non-empty failure collector has a first code")
    }
}

pub(crate) fn bounded_metadata(value: &str, max_bytes: usize) -> String {
    let mut value = sanitize_metadata(value);
    if value.len() > max_bytes {
        let mut end = max_bytes.saturating_sub('…'.len_utf8());
        while !value.is_char_boundary(end) {
            end = end.saturating_sub(1);
        }
        value.truncate(end);
        value.push('…');
    }
    value
}

pub(crate) fn finish_partial_result(
    attempted: usize,
    successful: usize,
    failures: &FailureCollector,
    all_failed_message: &str,
    output: &mut dyn Write,
) -> CommandResult {
    if attempted > 0 && successful == 0 && failures.total > 0 {
        output.flush().map_err(output_error)?;
        return Err((failures.first_code(), all_failed_message.into()));
    }
    Ok(())
}

pub(crate) fn validate_regular_file(path: &Path, cwd: &Path, command: &str) -> CommandResult {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err((
            2,
            format!(
                "{command} target is not a regular file: {}",
                display_path(path, cwd)
            ),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err((
            2,
            missing_path_message(command, "file", path, cwd, PathExpectation::File),
        )),
        Err(error) => Err((
            2,
            format!(
                "cannot inspect {command} file {}: {error}",
                display_path(path, cwd)
            ),
        )),
    }
}

pub(crate) fn usage<T: Into<String>>(message: T) -> CommandResult {
    Err((2, message.into()))
}
