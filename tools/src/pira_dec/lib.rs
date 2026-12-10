mod cli;
mod export;
mod model;
mod selection;
mod storage;
mod util;
#[cfg(windows)]
mod windows;

use cli::Command;
use model::{DecisionRecord, DecisionView};
use selection::{RankedRecord, SearchHit, SearchMode, select_newest, select_recent};
use serde::Serialize;
use std::path::Path;

pub fn run() -> i32 {
    match real_main() {
        Ok(code) => code,
        Err(error) if error == util::BROKEN_PIPE => 0,
        Err(error) => {
            util::stderr_line(format_args!(
                "pira_dec: {}",
                util::escape_diagnostic(&error)
            ));
            2
        }
    }
}

fn real_main() -> Result<i32, String> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|argument| {
            argument
                .into_string()
                .map_err(|_| "command-line arguments must be valid UTF-8".to_string())
        })
        .collect::<Result<_, _>>()?;
    let config = cli::parse_args(&args)?;
    let store = config.store_dir.as_deref();
    match config.command {
        Command::Help(topic) => {
            util::stdout_text(topic.text())?;
            Ok(0)
        }
        Command::Version => {
            util::stdout_line(&format!("pira_dec {}", env!("CARGO_PKG_VERSION")))?;
            Ok(0)
        }
        Command::Add(draft) => run_add(store, draft),
        Command::Show { id, json } => run_show(store, &id, json),
        Command::List {
            since,
            until,
            limit,
            json,
        } => run_list(store, since.as_deref(), until.as_deref(), limit, json),
        Command::Export {
            output,
            since,
            until,
            limit,
        } => run_export(store, &output, since.as_deref(), until.as_deref(), limit),
        Command::Search {
            mode,
            since,
            until,
            limit,
            json,
        } => run_search(store, mode, since.as_deref(), until.as_deref(), limit, json),
        Command::Forget { id, confirmed } => run_forget(store, &id, confirmed),
    }
}

fn run_export(
    store: Option<&Path>,
    output: &Path,
    since: Option<&str>,
    until: Option<&str>,
    limit: Option<usize>,
) -> Result<i32, String> {
    let (since_ms, until_ms) = parse_time_window("export", since, until)?;
    let ((records, _), skipped) = with_records(store, |records| {
        select_recent(records, since_ms, until_ms, limit)
    })?;
    let html = export::render(&records, skipped.len())?;
    util::write_private_new(output, html.as_bytes())?;
    util::stdout_line(&format!(
        "{} | {} {}",
        util::single_line_clip(&output.display().to_string(), 300),
        records.len(),
        if records.len() == 1 {
            "decision"
        } else {
            "decisions"
        }
    ))?;
    Ok(0)
}

fn run_add(store: Option<&Path>, draft: model::DecisionDraft) -> Result<i32, String> {
    let record = storage::add(store, draft)?;
    util::stdout_line(&format!(
        "{} | {}",
        record.id,
        util::single_line_clip(record.selected_text()?, 200)
    ))?;
    Ok(0)
}

fn run_show(store: Option<&Path>, id: &str, json: bool) -> Result<i32, String> {
    let layout = storage::Layout::current(store)?;
    let path = match storage::resolve(&layout, id, false)? {
        storage::Resolution::Missing => {
            util::stderr_line(format_args!("pira_dec: no decision matches {id:?}"));
            return Ok(1);
        }
        storage::Resolution::Ambiguous => {
            util::stderr_line(format_args!(
                "pira_dec: decision prefix is ambiguous: {id:?}; use a complete ID from pira_dec list --limit 20"
            ));
            return Ok(1);
        }
        storage::Resolution::Found(path) => path,
    };
    let record = match storage::read_record(&path) {
        Ok(record) => record,
        Err(storage::ReadFailure::Vanished) => {
            util::stderr_line(format_args!(
                "pira_dec: decision vanished before it could be read"
            ));
            return Ok(1);
        }
        Err(storage::ReadFailure::Invalid(error)) => return Err(error),
    };
    if json {
        print_json(&record.view()?)?;
    } else {
        print_human_record(&record)?;
    }
    Ok(0)
}

#[derive(Serialize)]
struct SkippedRecord {
    filename: String,
    error: String,
}

#[derive(Serialize)]
struct SearchOutput {
    matches: Vec<DecisionView>,
    has_more: bool,
    skipped_count: usize,
    skipped: Vec<SkippedRecord>,
}

#[derive(Debug, Serialize)]
struct ListDecision {
    id: String,
    timestamp: String,
    decision: String,
}

#[derive(Serialize)]
struct ListOutput {
    decisions: Vec<ListDecision>,
    has_more: bool,
    skipped_count: usize,
    skipped: Vec<SkippedRecord>,
}

fn run_list(
    store: Option<&Path>,
    since: Option<&str>,
    until: Option<&str>,
    limit: usize,
    json: bool,
) -> Result<i32, String> {
    let (since_ms, until_ms) = parse_time_window("list", since, until)?;
    let ((records, has_more), skipped) = with_records(store, |records| {
        select_recent(records, since_ms, until_ms, Some(limit))
    })?;
    let decisions = list_decisions(records.into_iter())?;
    if json {
        let output = ListOutput {
            decisions,
            has_more,
            skipped_count: skipped.len(),
            skipped,
        };
        print_json(&output)?;
    } else {
        if decisions.is_empty() {
            util::stdout_line("decisions=0")?;
        }
        for decision in decisions {
            util::stdout_line(&format_list_row(&decision))?;
        }
        print_limit_notice(limit, has_more)?;
    }
    Ok(0)
}

fn list_decisions(
    selected: impl Iterator<Item = DecisionRecord>,
) -> Result<Vec<ListDecision>, String> {
    selected
        .map(|record| {
            let timestamp = util::format_rfc3339(record.timestamp_ms)?;
            let decision = record.selected_text()?.to_string();
            Ok(ListDecision {
                id: record.id,
                timestamp,
                decision,
            })
        })
        .collect()
}

fn format_list_row(decision: &ListDecision) -> String {
    format!(
        "{} | {}",
        decision.id,
        util::single_line_clip(&decision.decision, 200)
    )
}

fn run_search(
    store: Option<&Path>,
    mode: SearchMode<String>,
    since: Option<&str>,
    until: Option<&str>,
    limit: usize,
    json: bool,
) -> Result<i32, String> {
    let query = mode.compile()?;
    let (since_ms, until_ms) = parse_time_window("search", since, until)?;
    let ((records, has_more), skipped) = with_records(store, |records| {
        select_newest(records, since_ms, until_ms, limit, |record| {
            query.find(record)
        })
    })?;
    let found = !records.is_empty();
    if json {
        let matches = records
            .into_iter()
            .map(|r| r.0.view())
            .collect::<Result<_, _>>()?;
        let output = SearchOutput {
            matches,
            has_more,
            skipped_count: skipped.len(),
            skipped,
        };
        print_json(&output)?;
    } else {
        if !found {
            util::stdout_line(&format!(
                "decisions_matched=0 complete={}{}",
                usize::from(skipped.is_empty()),
                if skipped.is_empty() {
                    String::new()
                } else {
                    format!(" skipped={}", skipped.len())
                }
            ))?;
        }
        for RankedRecord(record, hit) in records {
            let mut row = format!(
                "{} | {} | {}",
                record.id,
                record.maker.as_str(),
                util::single_line_clip(record.selected_text()?, 200)
            );
            if let Some(excerpt) = hit.excerpt(&record) {
                row.push_str(&format!(" | match={excerpt}"));
            }
            util::stdout_line(&row)?;
        }
        print_limit_notice(limit, has_more)?;
    }
    Ok(if found { 0 } else { 1 })
}

fn parse_time_window(
    command: &str,
    since: Option<&str>,
    until: Option<&str>,
) -> Result<(Option<u64>, Option<u64>), String> {
    let (since_time, until_time) = if since.is_some() || until.is_some() {
        let now_ms = util::now_ms()?;
        (
            since
                .map(|value| util::parse_time_bound(value, now_ms))
                .transpose()?,
            until
                .map(|value| util::parse_time_bound(value, now_ms))
                .transpose()?,
        )
    } else {
        (None, None)
    };
    if since_time
        .zip(until_time)
        .is_some_and(|(since, until)| since >= until)
    {
        return Err(format!("{command} --since must be earlier than --until"));
    }
    // Records have millisecond precision. Ceiling both bounds preserves >= and <
    // membership, but window validity must be checked before rounding.
    let ceil_ms = |time: jiff::SignedDuration| ((time.as_nanos() + 999_999) / 1_000_000) as u64;
    Ok((since_time.map(ceil_ms), until_time.map(ceil_ms)))
}

impl SearchHit {
    fn excerpt(&self, record: &DecisionRecord) -> Option<String> {
        match *self {
            Self::Plain => None,
            Self::Context(offset) => Some(match_excerpt(&record.context, offset)),
            Self::Choice { index, offset } => Some(match_excerpt(&record.choices[index], offset)),
        }
    }
}

fn match_excerpt(text: &str, offset: usize) -> String {
    let mut start = offset.saturating_sub(60);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let mut end = (offset + 140).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        util::single_line_clip(&text[start..end], 200),
        if end < text.len() { "…" } else { "" }
    )
}

fn print_limit_notice(limit: usize, has_more: bool) -> Result<(), String> {
    if has_more {
        util::stdout_line(&format!(
            "shown={limit} has_more=1 limit={limit}; narrow filters or raise --limit (max 1000)"
        ))?;
    }
    Ok(())
}

fn with_records<T>(
    store: Option<&Path>,
    select: impl FnOnce(&mut dyn Iterator<Item = DecisionRecord>) -> Result<T, String>,
) -> Result<(T, Vec<SkippedRecord>), String> {
    let layout = storage::Layout::current(store)?;
    let mut skipped = Vec::new();
    let paths = storage::record_paths(&layout)?;
    let mut records = paths
        .into_iter()
        .filter_map(|path| match storage::read_record(&path) {
            Ok(record) => Some(record),
            Err(storage::ReadFailure::Vanished) => None,
            Err(storage::ReadFailure::Invalid(error)) => {
                let filename = filename_only(&path);
                let error = util::single_line_clip(&error, 300);
                if skipped.len() < 8 {
                    util::stderr_line(format_args!("pira_dec: skipped {filename}: {error}"));
                }
                skipped.push(SkippedRecord { filename, error });
                None
            }
        });
    let selected = select(&mut records)?;
    if skipped.len() > 8 {
        util::stderr_line(format_args!(
            "pira_dec: skipped={} warnings_omitted={}; use search --json for record details",
            skipped.len(),
            skipped.len() - 8
        ));
    }
    Ok((selected, skipped))
}

fn run_forget(store: Option<&Path>, id: &str, confirmed: bool) -> Result<i32, String> {
    if !confirmed {
        return Err("forget requires explicit --yes".into());
    }
    model::validate_id_syntax(id)?;
    let layout = storage::Layout::current(store)?;
    match storage::delete_exact(&layout, id)? {
        Some(record) => {
            util::stdout_line(&format!(
                "{} | {}",
                record.id,
                util::single_line_clip(record.selected_text()?, 200)
            ))?;
            Ok(0)
        }
        None => {
            util::stderr_line(format_args!("pira_dec: no exact decision {id:?}"));
            Ok(1)
        }
    }
}

fn print_human_record(record: &DecisionRecord) -> Result<(), String> {
    let mut output = String::new();
    output.push_str(&format!("ID: {}\n", record.id));
    output.push_str(&format!(
        "Timestamp: {} ({})\n",
        util::format_rfc3339(record.timestamp_ms)?,
        record.timestamp_ms
    ));
    output.push_str(&format!("Maker: {}\n", record.maker.as_str()));
    if let Some(id) = &record.supersedes {
        output.push_str(&format!("Supersedes: {id}\n"));
    }
    if !record.related.is_empty() {
        output.push_str(&format!("Related: {}\n", record.related.join(", ")));
    }
    output.push_str("Context:\n");
    output.push_str(&record.context);
    output.push_str("\nChoices:\n");
    for (index, choice) in record.choices.iter().enumerate() {
        let selected = if index + 1 == record.decision as usize {
            " [selected]"
        } else {
            ""
        };
        output.push_str(&format!("  {}. {}{}\n", index + 1, choice, selected));
    }
    output.push_str(&format!("Decision: {}\n", record.decision));
    let mut safe = String::with_capacity(output.len());
    for character in output.chars() {
        if (character.is_control() && !matches!(character, '\n' | '\t'))
            || util::is_bidi_control(character)
        {
            safe.extend(character.escape_default());
        } else {
            safe.push(character);
        }
    }
    util::stdout_text(&safe)
}

fn print_json<T: Serialize>(value: &T) -> Result<(), String> {
    let json = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    util::stdout_text(&json)
}

fn filename_only(path: &Path) -> String {
    path.file_name()
        .and_then(|value| value.to_str())
        .map(|value| util::single_line_clip(value, 200))
        .unwrap_or_else(|| "<invalid-filename>".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Maker;
    use crate::selection::time_matches;

    fn record(timestamp_ms: u64) -> DecisionRecord {
        DecisionRecord {
            id: format!(
                "D-{}-{timestamp_ms:016x}",
                util::format_id_timestamp(timestamp_ms).unwrap()
            ),
            timestamp_ms,
            context: "Choose cache format".into(),
            choices: vec!["SQLite".into(), "JSON".into()],
            decision: 1,
            maker: Maker::Agent,
            supersedes: None,
            related: Vec::new(),
        }
    }

    #[test]
    fn bounded_selection_retains_only_limit_payloads() {
        for limit in [1, 3] {
            let mut heap = std::collections::BinaryHeap::new();
            // Generate payloads lazily: this fixture itself never holds the history.
            for index in 0..128 {
                let mut record = record((index * 13) % 128);
                record.context = "x".repeat(4_096);
                selection::retain_newest(&mut heap, RankedRecord(record, ()), limit);
                assert!(heap.len() <= limit);
                assert!(heap.iter().map(|r| r.0.0.context.len()).sum::<usize>() <= limit * 4_096);
            }
            assert_eq!(heap.len(), limit);
            assert_eq!(heap.peek().unwrap().0.0.timestamp_ms, 128 - limit as u64);
        }
    }

    #[test]
    fn bounded_selector_discards_evicted_matches_before_reading_more() {
        use std::cell::Cell;

        struct Hit<'a>(&'a Cell<usize>);
        impl Drop for Hit<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }

        let limit = 3;
        let discarded = Cell::new(0);
        let records = (0..32).map(|produced| {
            // Every record matches: produced minus discarded includes both
            // unread-by-the-predicate records and matches still retained.
            assert!(produced - discarded.get() <= limit);
            record(produced as u64)
        });
        let (rows, more) =
            select_newest(records, None, None, limit, |_| Ok(Some(Hit(&discarded)))).unwrap();
        assert!(more);
        assert_eq!(
            rows.iter().map(|r| r.0.timestamp_ms).collect::<Vec<_>>(),
            [31, 30, 29]
        );
    }

    #[test]
    fn time_window_is_since_inclusive_and_until_exclusive() {
        let record = record(2_000);
        assert!(time_matches(&record, Some(2_000), Some(2_001)));
        assert!(!time_matches(&record, Some(2_001), None));
        assert!(!time_matches(&record, None, Some(2_000)));
    }

    #[test]
    fn fractional_bounds_preserve_membership_and_window_order() {
        let lower = "1970-01-01T00:00:02.000000001Z";
        let upper = "1970-01-01T00:00:02.000999999Z";
        let (since, _) = parse_time_window("list", Some(lower), None).unwrap();
        let (_, until) = parse_time_window("list", None, Some(lower)).unwrap();
        assert!(!time_matches(&record(2_000), since, None));
        assert!(time_matches(&record(2_000), None, until));
        assert!(!time_matches(&record(2_001), None, until));
        let (since, until) = parse_time_window("list", Some(lower), Some(upper)).unwrap();
        assert_eq!((since, until), (Some(2_001), Some(2_001)));
        assert!(!time_matches(&record(2_001), since, until));
        assert!(parse_time_window("list", Some(upper), Some(lower)).is_err());
        assert!(parse_time_window("list", Some(lower), Some(lower)).is_err());
    }

    #[test]
    fn list_is_newest_first_bounded_and_concise() {
        let records = [record(1_000), record(3_000), record(2_000)];
        let (selected, _) =
            select_recent(records.into_iter(), Some(2_000), Some(4_000), Some(1)).unwrap();
        let decisions = list_decisions(selected.into_iter()).unwrap();
        assert_eq!(decisions.len(), 1);
        assert!(decisions[0].id.ends_with("0000000000000bb8"));

        let row = format_list_row(&decisions[0]);
        assert!(row.contains("SQLite"));
        assert_eq!(row.matches(" | ").count(), 1);
        assert!(!row.contains("Choose cache format"));
        assert!(!row.contains("agent"));
        let json = serde_json::to_value(&decisions[0]).unwrap();
        let keys = json.as_object().unwrap();
        assert_eq!(keys.len(), 3);
        assert!(keys.contains_key("id"));
        assert!(keys.contains_key("timestamp"));
        assert!(keys.contains_key("decision"));
    }
}
