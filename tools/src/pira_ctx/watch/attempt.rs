//! Watch helpers share stop/timeout precedence and one post-exit deadline for all I/O.
use std::process::ExitStatus;
use std::thread;
use std::time::{Duration, Instant};

use crate::process::{ProcessTree, StartError};

#[derive(Debug)]
pub(super) enum AttemptError {
    Stopped(&'static str),
    Failed(String),
}

impl From<String> for AttemptError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for AttemptError {
    fn from(message: &str) -> Self {
        Self::Failed(message.into())
    }
}

impl std::fmt::Display for AttemptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped(reason) => f.write_str(reason),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

pub(super) enum Helper {
    Probe,
    Analyzer,
}

enum Outcome {
    Exited(ExitStatus),
    Stopped,
    TimedOut,
}

pub(super) struct Attempt {
    helper: Helper,
    outcome: Outcome,
    pub(super) drain_deadline: Instant,
}

impl Helper {
    pub(super) fn spawn(
        &self,
        command: &mut std::process::Command,
    ) -> Result<ProcessTree, AttemptError> {
        let label = match self {
            Self::Probe => "probe",
            Self::Analyzer => "analyzer",
        };
        ProcessTree::spawn(command, label).map_err(|error| match error {
            StartError::Interrupted => AttemptError::Stopped(crate::shutdown::INTERRUPTED),
            StartError::Spawn(error) => AttemptError::Failed(format!("start {label}: {error}")),
            StartError::Supervisor(message) => AttemptError::Failed(message),
        })
    }

    pub(super) fn wait(
        self,
        tree: &mut ProcessTree,
        timeout_ms: u64,
        stop: &impl Fn() -> bool,
    ) -> Result<Attempt, String> {
        let started = Instant::now();
        let outcome = loop {
            if stop() {
                tree.terminate_and_wait()?;
                break Outcome::Stopped;
            }
            if started.elapsed() >= Duration::from_millis(timeout_ms) {
                tree.terminate_and_wait()?;
                break Outcome::TimedOut;
            }
            if let Some(status) = tree.try_wait().map_err(|error| match self {
                Self::Probe => error.to_string(),
                Self::Analyzer => format!("wait analyzer: {error}"),
            })? {
                tree.terminate_tree();
                break Outcome::Exited(status);
            }
            thread::sleep(Duration::from_millis(50));
        };
        Ok(Attempt {
            helper: self,
            outcome,
            drain_deadline: Instant::now() + Duration::from_secs(1),
        })
    }
}

impl Attempt {
    /// Call after receiving all started I/O: an accepted stop overrides timeout and pipe errors.
    pub(super) fn status_after_drain(
        self,
        stop: impl Fn() -> bool,
    ) -> Result<ExitStatus, AttemptError> {
        if matches!(self.outcome, Outcome::Stopped) || stop() {
            return Err(AttemptError::Stopped("watch stop requested"));
        }
        match self.outcome {
            Outcome::Exited(status) => Ok(status),
            Outcome::TimedOut => Err(match self.helper {
                Helper::Probe => "probe attempt timed out",
                Helper::Analyzer => "analyzer attempt timed out",
            }
            .into()),
            Outcome::Stopped => unreachable!(),
        }
    }
}
