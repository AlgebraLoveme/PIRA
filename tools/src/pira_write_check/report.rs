use super::{InputError, LineHit, Occurrence, PROMPT, Warning, quote};
use serde::Serialize;
use std::{
    io::{self, Write},
    rc::Rc,
};

// CLI reports share each matched line and borrow lexicon strings, so input files
// can be dropped after scanning. Public owned structs remain API-compatible.
#[derive(Serialize)]
struct OccurrenceView<'a> {
    column: usize,
    span: String,
    marker: &'a str,
    category: &'a str,
}
#[derive(Serialize)]
pub(super) struct WarningView<'a> {
    #[serde(serialize_with = "serialize_shared_str")]
    path: Rc<str>,
    line: usize,
    column: usize,
    span: String,
    #[serde(serialize_with = "serialize_shared_str")]
    context: Rc<str>,
    matches: Vec<OccurrenceView<'a>>,
    prompt: &'static str,
}
#[derive(Serialize)]
pub(super) struct ReportView<'a> {
    pub(super) advisory: &'static str,
    pub(super) warnings: Vec<WarningView<'a>>,
    pub(super) errors: Vec<InputError>,
}
fn serialize_shared_str<S: serde::Serializer>(
    value: &Rc<str>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(value)
}

impl From<WarningView<'_>> for Warning {
    fn from(view: WarningView<'_>) -> Self {
        Self {
            path: view.path.as_ref().into(),
            line: view.line,
            column: view.column,
            span: view.span,
            context: view.context.as_ref().into(),
            matches: view
                .matches
                .into_iter()
                .map(|hit| Occurrence {
                    column: hit.column,
                    span: hit.span,
                    marker: hit.marker.into(),
                    category: hit.category.into(),
                })
                .collect(),
            prompt: view.prompt,
        }
    }
}

pub(super) fn append_line<'a>(
    warnings: &mut Vec<WarningView<'a>>,
    path: &Rc<str>,
    line_number: usize,
    line: &str,
    hits: Vec<LineHit<'a>>,
) {
    if hits.is_empty() {
        return;
    }
    let context: Rc<str> = line.into();
    let mut group_end = 0;
    let mut previous_start = 0;
    let mut column = 1;
    for LineHit { start, end, cue } in hits {
        // Ordered byte starts let us count each Unicode scalar prefix once.
        column += line[previous_start..start].chars().count();
        previous_start = start;
        let hit = OccurrenceView {
            column,
            span: line[start..end].into(),
            marker: &cue.marker,
            category: &cue.category,
        };
        if start < group_end {
            // A positive group_end belongs to the last group on this line.
            let group = warnings.last_mut().unwrap();
            if end > group_end {
                group.span.push_str(&line[group_end..end]);
                group_end = end;
            }
            group.matches.push(hit);
        } else {
            group_end = end;
            warnings.push(WarningView {
                path: Rc::clone(path),
                line: line_number,
                column,
                span: hit.span.clone(),
                context: Rc::clone(&context),
                matches: vec![hit],
                prompt: PROMPT,
            });
        }
    }
}

pub(super) fn emit(report: &ReportView<'_>, json: bool, output: &mut dyn Write) -> io::Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *output, report).map_err(io::Error::other)?;
        return writeln!(output);
    }
    for warning in &report.warnings {
        writeln!(
            output,
            "{}:{}:{}: {}: {}",
            quote(&warning.path)?,
            warning.line,
            warning.column,
            quote(&warning.span)?,
            warning.prompt
        )?;
        for hit in &warning.matches {
            let category = quote(hit.category)?;
            writeln!(
                output,
                "  column {} [{}] {} (marker: {})",
                hit.column,
                &category[1..category.len() - 1],
                quote(&hit.span)?,
                quote(hit.marker)?
            )?;
        }
        writeln!(output, "  context: {}", quote(&warning.context)?)?;
    }
    for error in &report.errors {
        writeln!(
            output,
            "{}: input error: {}",
            quote(&error.path)?,
            quote(&error.reason)?
        )?;
    }
    let count: usize = report.warnings.iter().map(|w| w.matches.len()).sum();
    writeln!(
        output,
        "{count} marker occurrence(s), {} review group(s), {} input error(s). {}",
        report.warnings.len(),
        report.errors.len(),
        report.advisory
    )
}
