mod batch;
pub(crate) mod render;
mod target;

use crate::command::{
    CommandResult, input_error, output_error, parse_location, positive_usize, usage,
};
use crate::language::Language;
use crate::lsp_options::LspOptions;
use crate::structural::StructuralResolver;
use crate::util::absolute_lexical;
use batch::{BatchOutput, ShowIdentity};
use std::io::Write;
use std::path::Path;
use target::{SourceTarget, resolve_symbol};

const DEFAULT_SHOW_MAX_ITEMS: usize = 20;
const DEFAULT_SHOW_MAX_BYTES: usize = 32 * 1024;
pub(crate) fn command_show(
    args: &[String],
    explicit: Option<Language>,
    cwd: &Path,
    lsp: &LspOptions,
    output: &mut dyn Write,
) -> CommandResult {
    execute_show(parse_show_options(args)?, explicit, cwd, lsp, output)
}

pub(crate) fn execute_show(
    options: ShowOptions,
    explicit: Option<Language>,
    cwd: &Path,
    lsp: &LspOptions,
    output: &mut dyn Write,
) -> CommandResult {
    let mut last_file = None;
    let mut resolver = StructuralResolver::new(lsp, cwd)?;
    if let Some(window) = options.window {
        if options.targets.len() != 1 {
            return usage("show --window requires exactly one FILE:LINE[:COLUMN] target");
        }
        if options.max_items.is_some() {
            return usage("show --max-items does not apply to a single --window target");
        }
        let target = &options.targets[0];
        let (path_text, line, _) = parse_location(&target.value).ok_or_else(|| {
            (
                2,
                "show --window requires a FILE:LINE[:COLUMN] target".into(),
            )
        })?;
        if line == 0 {
            return Err((2, "show line coordinates are one-based".into()));
        }
        let path = absolute_lexical(Path::new(path_text), cwd);
        let start = line.saturating_sub(window).max(1);
        let end = line.saturating_add(window);
        let mut item = Vec::new();
        let source_bytes = render::render_line_range(
            &path,
            start,
            end,
            cwd,
            options
                .glance
                .then_some(options.max_bytes.unwrap_or(usize::MAX)),
            &mut item,
        )?;
        return write_single(output, &item, source_bytes, options.max_bytes);
    }
    let single = options.targets.len() == 1;
    let max_items = options.max_items.unwrap_or(DEFAULT_SHOW_MAX_ITEMS);
    let mut batch = BatchOutput::new(options.max_bytes.unwrap_or(DEFAULT_SHOW_MAX_BYTES));
    for target in &options.targets {
        if batch.full(max_items) {
            break;
        }
        let source = SourceTarget::classify(&target.value, cwd);
        if single && options.max_items.is_some() {
            if target.file_slice.is_some() {
                return usage("show --max-items does not apply to a single sliced target");
            }
            if matches!(source, SourceTarget::File { lines: None, .. }) {
                return usage("show --max-items does not apply to a single FILE target");
            }
        }
        let limit = if single {
            options.max_bytes.unwrap_or(usize::MAX)
        } else {
            batch.remaining_bytes()
        };
        let glance_limit = options.glance.then_some(limit);
        let Some(identity) = ShowIdentity::before_resolution(target, &source) else {
            let direct = single && options.max_bytes.is_none();
            let (parsed, symbol) =
                match resolve_symbol(&target.value, explicit, cwd, &mut last_file, &mut resolver) {
                    Ok(found) => found,
                    Err(error) if direct => return Err(error),
                    Err(error) => {
                        batch.fail(&target.value, error);
                        continue;
                    }
                };
            let render = |output: &mut dyn Write| {
                render::symbol(target, parsed, symbol, cwd, glance_limit, output)
            };
            if direct {
                return render(output).map(|_| ());
            }
            if batch.reserve_symbol(ShowIdentity::Symbol(
                parsed.path.clone(),
                symbol.start_byte,
                symbol.end_byte,
            )) {
                let mut item = Vec::new();
                let bytes = render(&mut item)?;
                batch.admit(item, bytes);
            }
            continue;
        };
        let render = |item: &mut Vec<u8>| match source {
            SourceTarget::File { path, lines } => {
                render::file(target, &path, lines, cwd, glance_limit, item)
            }
            SourceTarget::Symbol => {
                let (parsed, symbol) =
                    resolve_symbol(&target.value, explicit, cwd, &mut last_file, &mut resolver)?;
                render::symbol(target, parsed, symbol, cwd, glance_limit, item)
            }
        };
        if single {
            let mut item = Vec::new();
            let bytes = render(&mut item)?;
            return write_single(output, &item, bytes, options.max_bytes);
        }
        batch.render_unique(&target.value, identity, render);
    }
    batch.finish(options.targets.len(), output)
}

fn write_single(
    output: &mut dyn Write,
    item: &[u8],
    source_bytes: usize,
    max_bytes: Option<usize>,
) -> CommandResult {
    if let Some(limit) = max_bytes
        && source_bytes > limit
    {
        writeln!(
            output,
            "# pira_nav show targets=1 shown=0 omitted=1 byte_limited=1 max_bytes={limit}"
        )
        .map_err(output_error)
    } else {
        output.write_all(item).map_err(output_error)
    }
}

#[derive(Default)]
pub(crate) struct ShowOptions {
    pub(crate) targets: Vec<ShowTarget>,
    max_items: Option<usize>,
    max_bytes: Option<usize>,
    window: Option<usize>,
    pub(crate) glance: bool,
}

pub(crate) struct ShowTarget {
    pub value: String,
    pub(crate) file_slice: Option<ShowFileSlice>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum ShowFileSlice {
    Head(usize),
    Tail(usize),
    Range(i64, i64),
}

impl ShowTarget {
    pub fn new(value: String) -> Self {
        Self {
            value,
            file_slice: None,
        }
    }

    pub fn into_options(self, max_bytes: usize) -> ShowOptions {
        ShowOptions {
            targets: vec![self],
            max_bytes: Some(max_bytes),
            ..ShowOptions::default()
        }
    }
}

pub(crate) fn apply_show_range(target: Option<&mut ShowTarget>, value: &str) -> CommandResult {
    let (start, end) = value
        .split_once(':')
        .and_then(|(a, b)| Some((a.parse::<i64>().ok()?, b.parse::<i64>().ok()?)))
        .ok_or_else(|| input_error("--range requires signed START:END"))?;
    if start == 0 || end == 0 {
        return Err(input_error("range indices are 1-based; zero is invalid"));
    }
    let target = target.ok_or_else(|| input_error("--range must follow its TARGET"))?;
    if target.file_slice.is_some() {
        return Err(input_error(
            "only one of --range, --head, or --tail may follow each TARGET",
        ));
    }
    target.file_slice = Some(ShowFileSlice::Range(start, end));
    Ok(())
}

pub(crate) fn parse_show_options(args: &[String]) -> Result<ShowOptions, (i32, String)> {
    let mut targets = Vec::new();
    let mut max_items = None;
    let mut max_bytes = None;
    let mut window = None;
    let mut glance = false;
    let mut index = 0;
    while index < args.len() {
        let option = args[index].as_str();
        if option == "--" {
            targets.extend(args[index + 1..].iter().cloned().map(ShowTarget::new));
            break;
        } else if option == "--glance" {
            if glance {
                return Err((2, "--glance may be specified only once".into()));
            }
            glance = true;
            index += 1;
        } else if matches!(
            option,
            "--max-items" | "--max-bytes" | "--window" | "--head" | "--tail" | "--range"
        ) {
            let value = args
                .get(index + 1)
                .ok_or_else(|| (2, format!("{option} requires a positive integer")))?;
            if option == "--window" {
                if window.is_some() {
                    return Err((2, "--window may be specified only once".into()));
                }
                window = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| (2, "--window requires a non-negative integer".into()))?,
                );
            } else if option == "--range" {
                apply_show_range(targets.last_mut(), value)?;
            } else if matches!(option, "--head" | "--tail") {
                let parsed = value
                    .parse::<usize>()
                    .map_err(|_| (2, format!("{option} requires a non-negative integer")))?;
                let target = targets.last_mut().ok_or_else(|| {
                    (
                        2,
                        format!("{option} must follow the bare FILE it applies to"),
                    )
                })?;
                if target.file_slice.is_some() {
                    return Err((
                        2,
                        "only one of --range, --head, or --tail may follow each TARGET".into(),
                    ));
                }
                target.file_slice = Some(if option == "--head" {
                    ShowFileSlice::Head(parsed)
                } else {
                    ShowFileSlice::Tail(parsed)
                });
            } else {
                let parsed = positive_usize(value, option)?;
                let slot = if option == "--max-items" {
                    &mut max_items
                } else {
                    &mut max_bytes
                };
                if slot.replace(parsed).is_some() {
                    return Err((2, format!("{option} may be specified only once")));
                }
            }
            index += 2;
        } else if option.starts_with('-') {
            return Err((
                2,
                format!(
                    "unknown option `{option}`; pass each file or symbol as a direct target; run pira_nav show --help"
                ),
            ));
        } else {
            targets.push(ShowTarget::new(args[index].clone()));
            index += 1;
        }
    }
    if targets.is_empty() {
        return Err((
            2,
            "show requires at least one file, selector, file:line[:column], or file::symbol".into(),
        ));
    }
    if window.is_some() && targets.iter().any(|target| target.file_slice.is_some()) {
        return Err((
            2,
            "--window cannot be combined with --range, --head or --tail".into(),
        ));
    }
    Ok(ShowOptions {
        targets,
        max_items,
        max_bytes,
        window,
        glance,
    })
}
