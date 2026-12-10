use crate::{model::DecisionRecord, util};
use regex::Regex;

#[derive(Clone, Copy, Debug)]
pub enum SearchField {
    Id,
    Context,
    Choice,
    Decision,
    Maker,
    Relation,
    Timestamp,
}

#[derive(Debug)]
pub(crate) enum SearchMode<P> {
    TimeOnly,
    Literal(P),
    Field(SearchField, P),
}

pub(crate) enum SearchHit {
    Plain,
    Context(usize),
    Choice { index: usize, offset: usize },
}

impl SearchMode<String> {
    pub(crate) fn compile(self) -> Result<SearchMode<Regex>, String> {
        match self {
            Self::TimeOnly => Ok(SearchMode::TimeOnly),
            Self::Literal(text) => regex::RegexBuilder::new(&regex::escape(&text))
                .case_insensitive(true)
                .build()
                .map(SearchMode::Literal)
                .map_err(|error| format!("invalid query: {error}")),
            Self::Field(field, pattern) => Regex::new(&pattern)
                .map(|regex| SearchMode::Field(field, regex))
                .map_err(|error| format!("invalid regex: {error}")),
        }
    }
}

impl SearchMode<Regex> {
    pub(crate) fn find(&self, record: &DecisionRecord) -> Result<Option<SearchHit>, String> {
        let context = |regex: &Regex| {
            regex
                .find(&record.context)
                .map(|m| SearchHit::Context(m.start()))
        };
        let choice = |regex: &Regex| {
            record.choices.iter().enumerate().find_map(|(index, text)| {
                regex.find(text).map(|m| SearchHit::Choice {
                    index,
                    offset: m.start(),
                })
            })
        };
        Ok(match self {
            Self::TimeOnly => Some(SearchHit::Plain),
            Self::Literal(regex) => context(regex).or_else(|| choice(regex)),
            Self::Field(field, regex) => match field {
                SearchField::Context => context(regex),
                SearchField::Choice => choice(regex),
                SearchField::Id => regex.is_match(&record.id).then_some(SearchHit::Plain),
                SearchField::Decision => regex
                    .is_match(record.selected_text()?)
                    .then_some(SearchHit::Plain),
                SearchField::Maker => regex
                    .is_match(record.maker.as_str())
                    .then_some(SearchHit::Plain),
                SearchField::Relation => record
                    .supersedes
                    .iter()
                    .chain(&record.related)
                    .any(|id| regex.is_match(id))
                    .then_some(SearchHit::Plain),
                SearchField::Timestamp => regex
                    .is_match(&util::format_rfc3339(record.timestamp_ms)?)
                    .then_some(SearchHit::Plain),
            },
        })
    }
}

pub(crate) struct RankedRecord<T>(pub DecisionRecord, pub T);

fn rank(record: &DecisionRecord) -> (u64, &str) {
    (record.timestamp_ms, &record.id)
}

impl<T> PartialEq for RankedRecord<T> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl<T> Eq for RankedRecord<T> {}
impl<T> PartialOrd for RankedRecord<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl<T> Ord for RankedRecord<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        rank(&self.0).cmp(&rank(&other.0))
    }
}

pub(crate) fn select_newest<T>(
    records: impl Iterator<Item = DecisionRecord>,
    since_ms: Option<u64>,
    until_ms: Option<u64>,
    limit: usize,
    mut select: impl FnMut(&DecisionRecord) -> Result<Option<T>, String>,
) -> Result<(Vec<RankedRecord<T>>, bool), String> {
    let mut heap = std::collections::BinaryHeap::new();
    let mut total = 0;
    for record in records.filter(|r| time_matches(r, since_ms, until_ms)) {
        if let Some(hit) = select(&record)? {
            total += 1;
            retain_newest(&mut heap, RankedRecord(record, hit), limit);
        }
    }
    let records = heap.into_sorted_vec().into_iter().map(|r| r.0).collect();
    Ok((records, total > limit))
}

pub(crate) fn select_recent(
    records: impl Iterator<Item = DecisionRecord>,
    since_ms: Option<u64>,
    until_ms: Option<u64>,
    limit: Option<usize>,
) -> Result<(Vec<DecisionRecord>, bool), String> {
    let Some(limit) = limit else {
        let mut records: Vec<_> = records
            .filter(|r| time_matches(r, since_ms, until_ms))
            .collect();
        records.sort_by(|left, right| rank(right).cmp(&rank(left)));
        return Ok((records, false));
    };
    let (records, more) = select_newest(records, since_ms, until_ms, limit, |_| Ok(Some(())))?;
    Ok((records.into_iter().map(|r| r.0).collect(), more))
}

pub(crate) fn retain_newest<T>(
    heap: &mut std::collections::BinaryHeap<std::cmp::Reverse<RankedRecord<T>>>,
    record: RankedRecord<T>,
    limit: usize,
) {
    heap.push(std::cmp::Reverse(record));
    if heap.len() > limit {
        heap.pop();
    }
}

pub(crate) fn time_matches(
    record: &DecisionRecord,
    since_ms: Option<u64>,
    until_ms: Option<u64>,
) -> bool {
    since_ms.is_none_or(|since| record.timestamp_ms >= since)
        && until_ms.is_none_or(|until| record.timestamp_ms < until)
}
