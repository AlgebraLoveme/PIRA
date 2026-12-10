use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;

use super::{ShowFileSlice, ShowTarget, target::SourceTarget};
use crate::command::{
    CommandError, CommandResult, FailureCollector, finish_partial_result, output_error,
};
use crate::util::quote_metadata;

#[derive(Hash, Eq, PartialEq)]
pub(super) enum ShowIdentity {
    Entire(PathBuf),
    Lines(PathBuf, i64, i64),
    Head(PathBuf, usize),
    Tail(PathBuf, usize),
    Slice(String, ShowFileSlice),
    Symbol(PathBuf, usize, usize),
}

impl ShowIdentity {
    // Unsliced symbols deduplicate by resolved byte span, not by target spelling.
    pub fn before_resolution(target: &ShowTarget, source: &SourceTarget) -> Option<Self> {
        Some(match (source, target.file_slice) {
            (SourceTarget::File { path, lines: None }, Some(ShowFileSlice::Head(n))) => {
                Self::Head(path.clone(), n)
            }
            (SourceTarget::File { path, lines: None }, Some(ShowFileSlice::Tail(n))) => {
                Self::Tail(path.clone(), n)
            }
            (_, Some(slice)) => Self::Slice(target.value.clone(), slice),
            (SourceTarget::File { path, lines: None }, None) => Self::Entire(path.clone()),
            (
                SourceTarget::File {
                    path,
                    lines: Some((a, b)),
                },
                None,
            ) => Self::Lines(path.clone(), *a, *b),
            (SourceTarget::Symbol, None) => return None,
        })
    }
}

#[derive(Default)]
pub(super) struct BatchOutput {
    identities: HashSet<ShowIdentity>,
    resolved: usize,
    duplicates: usize,
    byte_limited: usize,
    failures: FailureCollector,
    payload_bytes: usize,
    max_bytes: usize,
    rendered: Vec<Vec<u8>>,
}

impl BatchOutput {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            ..Self::default()
        }
    }

    pub fn full(&self, max_items: usize) -> bool {
        self.identities.len() >= max_items
    }

    pub fn fail(&mut self, target: &str, (code, message): CommandError) {
        self.failures.record(target.to_owned(), code, message);
    }

    pub fn reserve_symbol(&mut self, identity: ShowIdentity) -> bool {
        self.resolved += 1;
        if self.identities.insert(identity) {
            true
        } else {
            self.duplicates += 1;
            false
        }
    }

    // File duplicates bypass rendering; failures remain retryable.
    pub fn render_unique(
        &mut self,
        target: &str,
        identity: ShowIdentity,
        render: impl FnOnce(&mut Vec<u8>) -> Result<usize, CommandError>,
    ) {
        if self.identities.contains(&identity) {
            self.duplicates += 1;
            return;
        }
        let mut item = Vec::new();
        match render(&mut item) {
            Ok(bytes) => {
                self.identities.insert(identity);
                self.resolved += 1;
                self.admit(item, bytes);
            }
            Err((code, message)) => self.failures.record(target.to_owned(), code, message),
        }
    }

    pub fn remaining_bytes(&self) -> usize {
        self.max_bytes - self.payload_bytes
    }

    pub fn admit(&mut self, item: Vec<u8>, source_bytes: usize) {
        if source_bytes > self.remaining_bytes() {
            self.byte_limited += 1;
        } else {
            self.payload_bytes += source_bytes;
            self.rendered.push(item);
        }
    }

    pub fn finish(self, total: usize, output: &mut dyn Write) -> CommandResult {
        let Self {
            rendered,
            duplicates,
            failures,
            byte_limited,
            resolved,
            max_bytes,
            ..
        } = self;
        let omitted = total.saturating_sub(rendered.len() + duplicates + failures.total);
        write!(
            output,
            "# pira_nav show targets={} shown={}",
            total,
            rendered.len()
        )
        .map_err(output_error)?;
        if failures.total > 0 {
            write!(output, " failed={} complete=0", failures.total).map_err(output_error)?;
        }
        if duplicates > 0 {
            write!(output, " duplicates={duplicates}").map_err(output_error)?;
        }
        if omitted > 0 {
            write!(output, " omitted={omitted}").map_err(output_error)?;
        }
        if byte_limited > 0 {
            write!(output, " byte_limited={byte_limited} max_bytes={max_bytes}")
                .map_err(output_error)?;
        }
        if failures.omitted() > 0 {
            write!(output, " errors_omitted={}", failures.omitted()).map_err(output_error)?;
        }
        writeln!(output).map_err(output_error)?;
        for failure in &failures.shown {
            writeln!(
                output,
                "error target={} code={} message={}",
                quote_metadata(&failure.subject),
                failure.code,
                quote_metadata(&failure.message)
            )
            .map_err(output_error)?;
        }
        for item in rendered {
            output.write_all(&item).map_err(output_error)?;
        }
        finish_partial_result(
            total,
            resolved,
            &failures,
            "all show targets failed; inspect the reported target errors",
            output,
        )
    }
}
