//! Turn admission and readiness between native turns. Only a gap has probes or deadlines.
use super::goal::RPC_TIMEOUT;
use serde_json::Value;
use std::{
    collections::HashSet,
    ops::ControlFlow,
    time::{Duration, Instant},
};

type Outcome = (String, Option<String>);
// PIRA: readiness threshold, not proof of permanent suppression.
const GRACE: Duration = Duration::from_secs(5);

pub(super) fn settlement_deadline(now: Instant) -> Instant {
    now + GRACE + RPC_TIMEOUT
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ThreadStatus {
    Active,
    Idle,
    NotLoaded,
    SystemError,
}

impl ThreadStatus {
    pub(super) fn parse(kind: Option<&str>) -> Option<Self> {
        match kind? {
            "active" => Some(Self::Active),
            "idle" => Some(Self::Idle),
            "notLoaded" => Some(Self::NotLoaded),
            "systemError" => Some(Self::SystemError),
            _ => None,
        }
    }
}

pub(super) struct Turns {
    phase: Phase,
    admitted: HashSet<String>,
    saw_successor: bool,
}

enum Phase {
    Running(String),
    Between(Gap),
}

impl Turns {
    pub(super) fn new(initial: String, goal_engaged: bool, now: Instant) -> Self {
        let mut admitted = HashSet::new();
        let phase = if initial.is_empty() {
            let mut gap = Gap::default();
            if goal_engaged {
                gap.start_grace(now);
            }
            Phase::Between(gap)
        } else {
            admitted.insert(initial.clone());
            Phase::Running(initial)
        };
        Self {
            phase,
            admitted,
            saw_successor: false,
        }
    }

    pub(super) fn active(&self) -> Option<&str> {
        match &self.phase {
            Phase::Running(id) => Some(id),
            Phase::Between(_) => None,
        }
    }

    pub(super) fn gap(&mut self) -> Option<&mut Gap> {
        match &mut self.phase {
            Phase::Between(gap) => Some(gap),
            Phase::Running(_) => None,
        }
    }

    pub(super) fn successor_started(&mut self, id: &str, expected: bool) -> Result<bool, String> {
        if self.active().unwrap_or("") == id || self.admitted.contains(id) {
            return Ok(false);
        }
        if !expected || self.active().is_some() {
            return Err("unexpected native turn admission outside goal continuation".into());
        }
        self.saw_successor = true;
        self.admitted.insert(id.to_owned());
        // Discard all observations of the old gap, including a tentative terminal result.
        self.phase = Phase::Running(id.to_owned());
        Ok(true)
    }

    pub(super) fn completed(
        &mut self,
        outcome: Outcome,
        control_pending: bool,
        watch_goal: bool,
        now: Instant,
    ) -> ControlFlow<Outcome, &mut Gap> {
        if outcome.0 != "completed" || outcome.1.is_some() || (!control_pending && !watch_goal) {
            return ControlFlow::Break(outcome);
        }
        self.phase = Phase::Between(Gap {
            saw_successor: self.saw_successor,
            deferred: control_pending.then_some(outcome),
            control_deadline: control_pending.then(|| settlement_deadline(now)),
            ..Gap::default()
        });
        ControlFlow::Continue(self.gap().unwrap())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Read {
    Goal,
    Status,
}

#[derive(Default)]
enum Observation {
    #[default]
    Unread,
    Awaiting {
        read: Read,
        id: u64,
        deadline: Instant,
    },
    Expired,
    Idle(Outcome),
}

#[derive(Default)]
pub(super) struct Gap {
    status_after: Option<Instant>,
    observation: Observation,
    active: bool,
    inactive_during_read: Option<ThreadStatus>,
    deferred: Option<Outcome>,
    control_deadline: Option<Instant>,
    saw_successor: bool,
}

impl Gap {
    pub(super) fn start_grace(&mut self, now: Instant) {
        self.status_after = Some(now + GRACE);
    }

    pub(super) fn expired(&mut self, now: impl Fn() -> Instant) -> Option<Result<Outcome, String>> {
        if matches!(self.observation, Observation::Awaiting { deadline, .. } if now() >= deadline) {
            self.observation = if self.active {
                Observation::Unread
            } else {
                Observation::Expired
            };
        }
        if matches!(self.observation, Observation::Expired) {
            return Some(Ok(("incomplete".into(), Some("native between-turn metadata acknowledgement deadline expired; no client kickoff; inspect native state and explicitly resume the same thread".into()))));
        }
        if !self.active
            && self
                .control_deadline
                .is_some_and(|deadline| now() >= deadline)
        {
            return Some(Err("native goal control/continuation acknowledgement unavailable at bounded settlement; outcome unknown; no client kickoff".into()));
        }
        None
    }

    pub(super) fn mutation_sent(&mut self, now: impl Fn() -> Instant) {
        self.observation = Observation::Unread;
        self.start_grace(now());
        self.control_deadline = (!self.active).then(|| settlement_deadline(now()));
    }

    pub(super) fn control_replied(&mut self) {
        self.control_deadline = None;
    }

    pub(super) fn goal_changed(&mut self) {
        // Goal metadata does not contradict a positive thread status.
        self.observation = Observation::Unread;
    }

    pub(super) fn after_control(&mut self, watch_goal: bool) -> Option<Outcome> {
        if self.active {
            return None;
        }
        self.deferred.take().filter(|_| !watch_goal)
    }

    pub(super) fn status_due(&self, now: Instant) -> bool {
        !self.active
            && matches!(self.observation, Observation::Unread)
            && self.status_after.is_some_and(|deadline| now >= deadline)
    }

    pub(super) fn read_sent(&mut self, read: Read, id: u64, deadline: Instant) {
        self.inactive_during_read = None;
        self.observation = Observation::Awaiting { read, id, deadline };
    }

    pub(super) fn take_reply(&mut self, id: u64) -> Option<Read> {
        if let Observation::Awaiting {
            read, id: expected, ..
        } = self.observation
            && id == expected
        {
            self.observation = Observation::Unread;
            Some(read)
        } else {
            None
        }
    }

    pub(super) fn status_changed(&mut self, status: ThreadStatus, now: Instant) {
        if status == ThreadStatus::Active {
            self.active = true;
            self.control_deadline = None;
            // Retire a now-stale status read even if its reply never arrives.
            if !matches!(
                self.observation,
                Observation::Awaiting {
                    read: Read::Goal,
                    ..
                }
            ) {
                self.observation = Observation::Unread;
            }
        } else if std::mem::take(&mut self.active) {
            self.status_after = Some(now);
        } else if matches!(
            self.observation,
            Observation::Awaiting {
                read: Read::Status,
                ..
            }
        ) {
            // An equivalent idle ACK can still settle; a contradicting snapshot
            // cannot supersede the later notification.
            self.inactive_during_read = Some(status);
        }
    }

    pub(super) fn thread_status(&mut self, status: Option<&str>, goal: &Value, text: Option<&str>) {
        if self
            .inactive_during_read
            .take()
            .is_some_and(|latest| Some(latest) != ThreadStatus::parse(status))
        {
            return;
        }
        match status {
            Some("active") => {
                // Positive native work has no lifetime bound, even after an unknown ACK.
                self.active = true;
                self.status_after = None;
                self.control_deadline = None;
            }
            Some("idle") if goal["status"] != "active" => {
                if let Some(outcome) = stopped_goal(goal, text) {
                    self.observation = Observation::Idle(outcome);
                }
            }
            Some("idle") => self.observation = Observation::Idle(("incomplete".into(), Some(
                "native goal continuation not observed within the five-second between-turn admission grace; backend status read is idle; readiness threshold only, not proof of permanent suppression; goal unchanged; resume the same thread to continue".into()))),
            status => self.observation = Observation::Idle(("incomplete".into(), Some(format!(
                "native goal continuation unavailable: backend thread status {status:?}; goal unchanged; same-thread resume available")))),
        }
    }

    // Only called after replay and the ready queue have both been drained.
    pub(super) fn drained_idle(&mut self, uncertain_control: bool) -> Option<Outcome> {
        if self.active || !matches!(self.observation, Observation::Idle(_)) {
            return None;
        }
        let Observation::Idle(outcome) = std::mem::take(&mut self.observation) else {
            unreachable!()
        };
        if uncertain_control && !self.saw_successor && outcome.0 == "completed" {
            return Some(("incomplete".into(), Some("native mutation remains unknown without an observed successor; ordinary completion and idle do not certify goal work; no replay".into())));
        }
        Some(outcome)
    }
}

fn stopped_goal(goal: &Value, candidate: Option<&str>) -> Option<(String, Option<String>)> {
    match goal["status"].as_str() {
        Some("active") => None,
        Some("complete") => Some(("completed".into(), None)),
        // Preserve the worker's blocker/incomplete handoff semantics. Lifecycle
        // still validates its file/format; a stopped goal cannot certify success.
        _ if candidate
            .and_then(|text| crate::artifact::Contract::control(text).ok())
            .is_some_and(|(status, _)| status != "completed") =>
        {
            Some(("completed".into(), None))
        }
        status => Some((
            "incomplete".into(),
            Some(format!(
                "native goal {}; current turn ended without goal completion",
                status.unwrap_or("cleared")
            )),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn grace_and_metadata_deadline_are_inclusive() {
        let start = Instant::now();
        let mut turns = Turns::new(String::new(), true, start);
        let gap = turns.gap().unwrap();
        let ready = start + GRACE;
        assert!(!gap.status_due(ready - Duration::from_nanos(1)));
        assert!(gap.status_due(ready));
        let deadline = ready + RPC_TIMEOUT;
        gap.read_sent(Read::Status, 1, deadline);
        assert!(!gap.status_due(deadline));
        assert!(gap.expired(|| deadline - Duration::from_nanos(1)).is_none());
        let (status, error) = gap.expired(|| deadline).unwrap().unwrap();
        assert_eq!(status, "incomplete");
        assert!(gap.take_reply(1).is_none());
        assert!(
            error
                .unwrap()
                .contains("metadata acknowledgement deadline expired")
        );
    }

    #[test]
    fn active_notification_retires_stale_reads_without_scheduling_more() {
        let now = Instant::now();
        let deadline = now + RPC_TIMEOUT;
        let mut gap = Gap::default();
        gap.read_sent(Read::Status, 7, deadline);
        gap.status_changed(ThreadStatus::Active, now);
        assert!(gap.take_reply(7).is_none());
        gap.mutation_sent(|| now);
        gap.read_sent(Read::Goal, 8, deadline);
        assert!(gap.expired(|| deadline).is_none());
        assert!(gap.take_reply(8).is_none());
        assert!(!gap.status_due(deadline + GRACE));
        gap.status_changed(ThreadStatus::Idle, deadline + GRACE);
        assert!(gap.expired(|| deadline + GRACE).is_none());
        assert!(gap.status_due(deadline + GRACE));
    }

    #[test]
    fn successor_discards_previous_gap_but_duplicate_start_preserves_new_probe() {
        let now = Instant::now();
        let mut turns = Turns::new(String::new(), true, now);
        turns
            .gap()
            .unwrap()
            .read_sent(Read::Status, 1, now + RPC_TIMEOUT);
        assert!(turns.successor_started("next", true).unwrap());
        assert!(turns.gap().is_none());
        let gap = turns
            .completed(("completed".into(), None), false, true, now)
            .continue_value()
            .unwrap();
        gap.read_sent(Read::Goal, 2, now + RPC_TIMEOUT);
        assert!(!turns.successor_started("next", true).unwrap());
        let gap = turns.gap().unwrap();
        assert!(gap.take_reply(1).is_none());
        assert!(matches!(gap.take_reply(2), Some(Read::Goal)));
    }

    #[test]
    fn mutation_invalidates_idle_and_active_work_outlives_the_control_deadline() {
        let now = Instant::now();
        let mut turns = Turns::new(String::new(), true, now);
        let gap = turns.gap().unwrap();
        gap.thread_status(Some("idle"), &json!({"status":"complete"}), None);
        gap.mutation_sent(|| now);
        assert!(gap.drained_idle(true).is_none());
        let deadline = settlement_deadline(now);
        assert!(gap.expired(|| deadline - Duration::from_nanos(1)).is_none());
        assert!(gap.expired(|| deadline).unwrap().is_err());
        let mut active = Turns::new(String::new(), true, now);
        let gap = active.gap().unwrap();
        gap.mutation_sent(|| now);
        gap.thread_status(Some("active"), &Value::Null, None);
        assert!(gap.expired(|| deadline).is_none());
        assert!(!gap.status_due(deadline));
    }

    #[test]
    fn uncertain_control_does_not_certify_ordinary_work_or_discredit_a_successor() {
        let now = Instant::now();
        for (successor, expected) in [(false, "incomplete"), (true, "completed")] {
            let mut turns = Turns::new("first".into(), false, now);
            let outcome = || ("completed".to_owned(), None);
            let _ = turns
                .completed(outcome(), true, false, now)
                .continue_value()
                .unwrap();
            if successor {
                assert!(turns.successor_started("second", true).unwrap());
                let _ = turns
                    .completed(outcome(), true, true, now)
                    .continue_value()
                    .unwrap();
            }
            let gap = turns.gap().unwrap();
            gap.thread_status(Some("idle"), &json!({"status":"complete"}), None);
            assert_eq!(gap.drained_idle(true).unwrap().0, expected);
        }
    }
}
