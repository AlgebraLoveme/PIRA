use std::io::Write;
use std::path::{Path, PathBuf};

use super::{LspRange, PositionEncoding, SemanticTarget, file_path_from_uri};
use crate::command::{CommandError, CommandResult, lsp_error, output_error};
use crate::lsp::{LspTypeItem, SourcePositions};
use crate::util::{display_path, local_disk_path, quote_metadata, read_source, sanitize_metadata};

#[derive(Clone, Copy, PartialEq, Eq)]
enum IndexedFile {
    Target,
    External,
}

#[derive(Default)]
pub(super) struct CoordinateSources {
    last_file: Option<(PathBuf, Option<String>)>,
    indexed: Option<IndexedFile>,
    lines: Vec<usize>,
}

fn normalize_local(
    path: &Path,
    target: &SemanticTarget,
    cache: &mut Option<CoordinateSources>,
    range: LspRange,
    encoding: PositionEncoding,
) -> Result<Option<LspRange>, CommandError> {
    let cache = cache.get_or_insert_with(CoordinateSources::default);
    let (file, source) = if local_disk_path(path) == local_disk_path(&target.path) {
        (IndexedFile::Target, target.source.as_ref())
    } else {
        if cache
            .last_file
            .as_ref()
            .is_none_or(|(cached, _)| cached != path)
        {
            // Drop the previous source before reading. Cache unavailable files too.
            cache.last_file = None;
            cache.indexed = None;
            cache.last_file = Some((path.to_owned(), result_source(path, target)));
        }
        let Some((_, Some(source))) = &cache.last_file else {
            return Ok(None);
        };
        (IndexedFile::External, source.as_str())
    };

    // Keep only one index; switching files reuses its allocation, not its offsets.
    if cache.indexed != Some(file) {
        SourcePositions::reindex(source, &mut cache.lines);
        cache.indexed = Some(file);
    }
    SourcePositions::with_index(source, encoding, &cache.lines)
        .normalize_range(range)
        .map(Some)
        .map_err(lsp_error)
}

// The lexical check precedes *all* filesystem operations on a server-supplied path.
// read_source then rejects symlink components (including before `..`).
fn result_source(path: &Path, target: &SemanticTarget) -> Option<String> {
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
        || !crate::util::local_disk_path(path)
            .starts_with(crate::util::local_disk_path(&target.read_root).as_ref())
    {
        return None;
    }
    read_source(path).ok()
}

pub(super) fn render_selection_range(
    relation: &LspTypeItem,
    target: &SemanticTarget,
    cache: &mut Option<CoordinateSources>,
    output: &mut dyn Write,
) -> CommandResult {
    let normalized = match file_path_from_uri(&relation.uri).map_err(lsp_error)? {
        Some(path) => normalize_local(
            &path,
            target,
            cache,
            relation.selection_range,
            relation.encoding,
        )?,
        None => None,
    };
    if let Some(range) = normalized {
        write!(output, " selection_range={}", format_lsp_range(range)).map_err(output_error)
    } else {
        write!(
            output,
            " lsp_selection_range={} encoding={}",
            format_lsp_range(relation.selection_range),
            relation.encoding.as_str()
        )
        .map_err(output_error)
    }
}

pub(super) fn render_site_range(
    uri: &str,
    range: LspRange,
    encoding: PositionEncoding,
    target: &SemanticTarget,
    cwd: &Path,
    cache: &mut Option<CoordinateSources>,
) -> Result<String, (i32, String)> {
    let Some(path) = file_path_from_uri(uri).map_err(lsp_error)? else {
        return Ok(format!(
            "{}:{}:{}",
            sanitize_metadata(uri),
            format_lsp_range(range),
            encoding.as_str()
        ));
    };
    let normalized = normalize_local(&path, target, cache, range, encoding)?;
    Ok(match normalized {
        Some(range) => format!("{}:{}", display_path(&path, cwd), format_lsp_range(range)),
        None => format!(
            "{}:{}:{}",
            display_path(&path, cwd),
            format_lsp_range(range),
            encoding.as_str()
        ),
    })
}

pub(super) fn render_location_fields(
    uri: &str,
    range: LspRange,
    encoding: PositionEncoding,
    target: &SemanticTarget,
    cwd: &Path,
    cache: &mut Option<CoordinateSources>,
    output: &mut dyn Write,
) -> CommandResult {
    if let Some(path) = file_path_from_uri(uri).map_err(lsp_error)? {
        let normalized = normalize_local(&path, target, cache, range, encoding)?;
        if let Some(range) = normalized {
            write!(
                output,
                " file={} range={}",
                quote_metadata(&display_path(&path, cwd)),
                format_lsp_range(range)
            )
            .map_err(output_error)?;
        } else {
            write!(
                output,
                " file={} lsp_range={} encoding={}",
                quote_metadata(&display_path(&path, cwd)),
                format_lsp_range(range),
                encoding.as_str()
            )
            .map_err(output_error)?;
        }
    } else {
        write!(
            output,
            " uri={} lsp_range={} encoding={}",
            quote_metadata(uri),
            format_lsp_range(range),
            encoding.as_str()
        )
        .map_err(output_error)?;
    }
    Ok(())
}

pub(super) fn format_lsp_range(range: LspRange) -> String {
    format!(
        "L{}:{}-{}:{}",
        range.start.line + 1,
        range.start.character + 1,
        range.end.line + 1,
        range.end.character + 1
    )
}
