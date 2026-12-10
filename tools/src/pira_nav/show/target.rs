use std::path::{Path, PathBuf};

use crate::command::{CommandError, input_error, language_for, parse_location};
use crate::language::Language;
use crate::model::Symbol;
use crate::parse::ParsedFile;
use crate::selector::parse_selector;
use crate::structural::StructuralResolver;
use crate::util::{
    PathExpectation, absolute_lexical, display_path, missing_path_message, quote_metadata,
};

pub(super) enum SourceTarget {
    File {
        path: PathBuf,
        lines: Option<(i64, i64)>,
    },
    Symbol,
}

impl SourceTarget {
    pub fn classify(target: &str, cwd: &Path) -> Self {
        if let Some((path, start, end)) = parse_line_range(target) {
            Self::File {
                path: absolute_lexical(Path::new(path), cwd),
                lines: Some((start, end)),
            }
        } else if !target.starts_with("pira://")
            && !target.contains("::")
            && parse_location(target).is_none()
        {
            Self::File {
                path: absolute_lexical(Path::new(target), cwd),
                lines: None,
            }
        } else {
            Self::Symbol
        }
    }
}

pub(super) fn resolve_symbol<'a>(
    target: &str,
    explicit: Option<Language>,
    cwd: &Path,
    last_file: &'a mut Option<ParsedFile>,
    resolver: &mut StructuralResolver,
) -> Result<(&'a ParsedFile, &'a Symbol), CommandError> {
    let (path, language, selector) = if target.starts_with("pira://") {
        let decoded = parse_selector(target).map_err(input_error)?;
        if explicit.is_some_and(|value| value != decoded.language) {
            return Err((
                2,
                "language mismatch between explicit language and selector".into(),
            ));
        }
        (
            absolute_lexical(Path::new(&decoded.path), cwd),
            decoded.language,
            Some(decoded),
        )
    } else {
        let path = target_path(target, cwd).ok_or_else(|| {
            let missing_path = target
                .split_once("::")
                .map(|(path, _)| absolute_lexical(Path::new(path), cwd));
            if let Some(path) = missing_path
                && !path.exists()
            {
                return (
                    2,
                    missing_path_message("show", "file", &path, cwd, PathExpectation::File),
                );
            }
            (
                2,
                format!(
                    "invalid show target `{target}`; use file:line[:column], file::qualified-name, or an outline selector"
                ),
            )
        })?;
        let language = language_for(&path, explicit)?;
        (path, language, None)
    };
    // Failed lookups do not consume a batch item. Keep only the last successful parse;
    // returning to a file after parsing another one reads it again.
    if !last_file
        .as_ref()
        .is_some_and(|file| file.path == path && file.language == language)
    {
        *last_file = Some(resolver.resolve_path(&path, language)?);
    }
    let parsed = last_file.as_ref().expect("current file was parsed");
    let symbol_index = if let Some(selector) = &selector {
        let mut matches = parsed.symbols.iter().enumerate().filter(|(_, symbol)| {
            selector.matches(
                symbol,
                parsed.source.get(symbol.start_byte..symbol.end_byte),
            )
        });
        let first = matches.next();
        if matches.next().is_some() {
            return Err((
                3,
                format!(
                    "ambiguous selector: multiple matching declarations of {}; use an exact line range (FILE:START-END)",
                    selector.qualified
                ),
            ));
        }
        if parsed.symbols_truncated {
            return Err((
                3,
                format!(
                    "cannot resolve selector for {}: symbol inventory is truncated; use an exact line range (FILE:START-END)",
                    selector.qualified
                ),
            ));
        }
        let (index, _) = first.ok_or_else(|| {
            (
                4,
                format!(
                    "stale selector: symbol or source version no longer exists: {}",
                    selector.qualified
                ),
            )
        })?;
        index
    } else if let Some((_, qualified)) = split_existing_symbol_target(target, cwd) {
        if parsed.symbols_truncated {
            return Err((
                3,
                format!(
                    "cannot establish uniqueness of {qualified}: symbol inventory is truncated; use an exact line range (FILE:START-END)"
                ),
            ));
        }
        let matches = crate::model::target_matches(&parsed.symbols, &qualified);
        match matches.as_slice() {
            [] => {
                if parsed.language == Language::Markdown {
                    let mut candidates = parsed.symbols.iter().filter(|symbol| {
                        symbol.path.unquoted_names().as_deref() == Some(qualified.as_str())
                            || symbol.path.last_name() == Some(qualified.as_str())
                    });
                    if let Some(candidate) = candidates.next()
                        && candidates.next().is_none()
                    {
                        let canonical = format!(
                            "{}::{}",
                            display_path(&parsed.path, cwd),
                            candidate.qualified_name
                        );
                        return Err((
                            3,
                            format!(
                                "symbol not found: {qualified}; heading segments need bracket quoting; canonical target={} (shell-quote the target)",
                                quote_metadata(&canonical)
                            ),
                        ));
                    }
                }
                return Err((
                    3,
                    format!(
                        "symbol not found: {qualified}; run `pira_nav outline {}` to inspect available items",
                        display_path(&parsed.path, cwd)
                    ),
                ));
            }
            [(index, _)] => *index,
            _ => {
                let locations = matches
                    .iter()
                    .take(8)
                    .map(|(_, symbol)| {
                        format!(
                            "{}:{}",
                            display_path(&parsed.path, cwd),
                            symbol.start_row + 1
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err((
                    3,
                    format!(
                        "ambiguous symbol `{qualified}`: {} matches at {locations}; use a location or selector",
                        matches.len()
                    ),
                ));
            }
        }
    } else {
        let (_, line, column) = parse_location(target)
            .ok_or_else(|| (2, format!("invalid source location: {target}")))?;
        if line == 0 || column == Some(0) {
            return Err((
                2,
                "show positions are one-based; use FILE:1 or FILE:1:1".into(),
            ));
        }
        parsed
            .symbols
            .iter()
            .enumerate()
            .filter(|symbol| {
                column.map_or_else(
                    || symbol.1.contains_line(line),
                    |column| symbol.1.contains_position(line, column),
                )
            })
            .min_by_key(|(_, symbol)| symbol.byte_len())
            .map(|(index, _)| index)
            .ok_or_else(|| {
                (
                    3,
                    format!(
                        "no named source item contains line {line}; use FILE:START-END or --window N for parser-free text"
                    ),
                )
            })?
    };
    Ok((parsed, &parsed.symbols[symbol_index]))
}

fn target_path(target: &str, cwd: &Path) -> Option<PathBuf> {
    if let Some((path, _, _)) = parse_location(target) {
        return Some(absolute_lexical(Path::new(path), cwd));
    }
    split_existing_symbol_target(target, cwd).map(|(path, _)| path)
}

fn parse_line_range(value: &str) -> Option<(&str, i64, i64)> {
    let (path, range) = value.rsplit_once(':')?;
    if path.ends_with(':') {
        return None;
    }
    let separator = range
        .char_indices()
        .find(|(index, ch)| *index > 0 && *ch == '-')?
        .0;
    Some((
        path,
        range[..separator].parse().ok()?,
        range[separator + 1..].parse().ok()?,
    ))
}

fn split_existing_symbol_target(target: &str, cwd: &Path) -> Option<(PathBuf, String)> {
    for (index, _) in target.match_indices("::") {
        let path = absolute_lexical(Path::new(&target[..index]), cwd);
        if path.is_file() {
            return Some((path, target[index + 2..].to_owned()));
        }
    }
    None
}
