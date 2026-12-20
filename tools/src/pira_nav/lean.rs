//! Compatibility for section modifiers and string gaps missing from the pinned grammar.
//!
//! PIRA: this is not a replacement Lean grammar. Only these two lexical forms are
//! adapted; other syntax remains the native parser's responsibility. Remove
//! the adapter when the dependency supports Lean's sectionHeader and stringGapFn.

use std::{borrow::Cow, ops::Range};

use tree_sitter::{Node, Parser, Point, Tree};

use super::Symbol;

struct Section {
    start: usize,
    keyword: usize,
    erase: Vec<Range<usize>>,
}

pub struct SectionStart {
    parsed: usize,
    original: usize,
    point: Point,
    header_end: usize,
}

pub struct Parsed {
    pub tree: Tree,
    pub sections: Vec<SectionStart>,
    pub defects: usize,
}

pub fn parse(parser: &mut Parser, source: &str) -> Option<Parsed> {
    let mut lexer = Lexer {
        source,
        offset: 0,
        gaps: Vec::new(),
        nesting: 0,
        invalid_trivia: Vec::new(),
    };
    let mut tokens = Vec::new();
    while let Some(token) = lexer.token() {
        tokens.push(token);
    }
    let mut sections = Vec::new();
    for index in 0..tokens.len() {
        let mut at = index;
        let mut erase = Vec::new();
        if text(source, tokens.get(at)) == "public" {
            erase.push(tokens[at].clone());
            at += 1;
        }
        if text(source, tokens.get(at)) == "noncomputable" {
            at += 1;
        }
        if text(source, tokens.get(at)) == "meta" {
            erase.push(tokens[at].clone());
            at += 1;
        }
        if !erase.is_empty() && text(source, tokens.get(at)) == "section" {
            // Prefer the full header over a suffix starting at `meta`.
            if sections
                .last()
                .is_none_or(|s: &Section| s.keyword != tokens[at].start)
            {
                sections.push(Section {
                    start: tokens[index].start,
                    keyword: tokens[at].start,
                    erase,
                });
            }
        }
    }
    let mut input = Cow::Borrowed(source.as_bytes());
    for range in sections
        .iter()
        .flat_map(|section| &section.erase)
        .chain(&lexer.gaps)
    {
        // Only ASCII modifier bytes or the single gap backslash are replaced.
        input.to_mut()[range.clone()].fill(b' ');
    }
    let tree = parser.parse(input.as_ref(), None)?;
    let positions = SourceIndex::new(source);
    let mut starts = Vec::new();
    let mut confirmed = vec![false; sections.len()];
    let mut defects = 0;
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if node.is_named() && node.kind() == "section" {
            let mut children = node.walk();
            let keyword = node
                .children(&mut children)
                .find(|child| !child.is_named() && child.kind() == "section");
            if let Some(keyword) = keyword {
                let start =
                    match sections.binary_search_by_key(&keyword.start_byte(), |s| s.keyword) {
                        Ok(index) => {
                            confirmed[index] = true;
                            node.start_byte().min(sections[index].start)
                        }
                        Err(_) => node.start_byte(),
                    };
                let first = tokens.partition_point(|t| t.start < start);
                let last = tokens.partition_point(|t| t.start <= keyword.start_byte());
                let header = tokens[first..last]
                    .iter()
                    .map(|t| &source[t.clone()])
                    .collect::<Vec<_>>();
                // Lean Command.sectionHeader accepts only @[expose], followed
                // by public?, noncomputable?, meta? in that order. The optional
                // label uses checkColGt relative to the original command start.
                defects += usize::from(!valid_header(&header));
                let header_end = node
                    .child_by_field_name("name")
                    .map_or(keyword.end_byte(), |name| name.end_byte());
                let leading_start = tokens[..first].last().map_or(0, |token| token.end);
                let bad = lexer
                    .invalid_trivia
                    .partition_point(|range| range.end <= leading_start);
                defects += usize::from(
                    lexer.invalid_trivia[bad..]
                        .iter()
                        .take_while(|range| range.start < header_end)
                        // Module docs are standalone commands, even directly
                        // adjacent to a section. They are not header trivia.
                        .any(|range| {
                            range.end > start || !source[range.clone()].starts_with("/-!")
                        }),
                );
                if let Some(name) = node.child_by_field_name("name")
                    && name.start_position().row > positions.point(start).row
                    && positions.column(source, name.start_byte())
                        <= positions.column(source, start)
                {
                    defects += 1;
                }
                if start < node.start_byte() {
                    starts.push(SectionStart {
                        parsed: node.start_byte(),
                        original: start,
                        point: positions.point(start),
                        header_end,
                    });
                }
            }
        }
        if node.kind() == "interpolation" {
            let mut children = node.walk();
            // The embedded term must exist, not merely comments or a zero-width
            // identifier containing a hidden missing token from error recovery.
            let has_term = node.named_children(&mut children).any(|term| {
                !term.is_extra()
                    && !term.has_error()
                    && !term.is_missing()
                    && term.start_byte() > node.start_byte()
                    && term.end_byte() < node.end_byte()
                    && term.end_byte() > term.start_byte()
            });
            defects += usize::from(!has_term);
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                // Do not let a lexical candidate without a section command
                // become clean code, or undo independent, proven adaptations.
                drop(cursor);
                defects += confirmed.iter().filter(|yes| !**yes).count();
                return Some(Parsed {
                    tree,
                    sections: starts,
                    defects,
                });
            }
        }
    }
}

fn text<'a>(source: &'a str, token: Option<&Range<usize>>) -> &'a str {
    token.map_or("", |range| &source[range.clone()])
}

fn valid_header(mut tokens: &[&str]) -> bool {
    if tokens.starts_with(&["@", "[", "expose", "]"]) {
        tokens = &tokens[4..];
    }
    for keyword in ["public", "noncomputable", "meta"] {
        if tokens.first() == Some(&keyword) {
            tokens = &tokens[1..];
        }
    }
    tokens == ["section"]
}

pub fn restore_sections(source: &str, starts: &[SectionStart], symbols: &mut [Symbol]) {
    for symbol in symbols.iter_mut().filter(|s| s.kind == "section") {
        if let Ok(index) = starts.binary_search_by_key(&symbol.start_byte, |s| s.parsed) {
            let start = &starts[index];
            symbol.start_byte = start.original;
            symbol.start_row = start.point.row;
            symbol.start_column = start.point.column;
            let header = &source[start.original..start.header_end];
            symbol.signature = crate::util::one_line(header.lines().next().unwrap_or(""));
        }
    }
}

struct SourceIndex(Vec<usize>);

impl SourceIndex {
    fn new(source: &str) -> Self {
        Self(
            std::iter::once(0)
                .chain(
                    source
                        .bytes()
                        .enumerate()
                        .filter_map(|(at, byte)| (byte == b'\n').then_some(at + 1)),
                )
                .collect(),
        )
    }

    fn point(&self, offset: usize) -> Point {
        let row = self.0.partition_point(|start| *start <= offset) - 1;
        Point {
            row,
            column: offset - self.0[row],
        }
    }

    fn column(&self, source: &str, offset: usize) -> usize {
        let point = self.point(offset);
        source[self.0[point.row]..offset].chars().count()
    }
}

/// Lean `«escaped»` components contain literal dots and have no backslash escapes.
pub fn name_parts(name: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut quoted = false;
    for ch in name.chars() {
        match ch {
            '«' if !quoted => quoted = true,
            '»' if quoted => quoted = false,
            '.' if !quoted => parts.push(std::mem::take(&mut part)),
            _ => part.push(ch),
        }
    }
    parts.push(part);
    parts
}

pub fn name_position(node: Node<'_>, source: &str) -> Point {
    let name = &source[node.byte_range()];
    let mut quoted = false;
    let mut offset = 0;
    for (at, ch) in name.char_indices() {
        match ch {
            '«' if !quoted => quoted = true,
            '»' if quoted => quoted = false,
            '.' if !quoted => offset = at + 1,
            _ => {}
        }
    }
    let prefix = &name[..offset];
    let row = prefix.bytes().filter(|b| *b == b'\n').count();
    Point {
        row: node.start_position().row + row,
        column: prefix
            .rfind('\n')
            .map_or(node.start_position().column + offset, |at| offset - at - 1),
    }
}

pub fn invalid_end_identifier(node: Node<'_>, source: &str) -> bool {
    // The grammar can consume `end Label` as an application after a missing
    // declaration body. `end` is reserved in Lean, except in a quoted name
    // literal (`end), an escaped identifier («end»), or a dotted identifier.
    node.kind() == "identifier"
        && &source[node.byte_range()] == "end"
        && node
            .parent()
            .is_none_or(|parent| parent.kind() != "name_lit")
}

fn whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

/// Tokens, not lines: comments are trivia; quoted identifiers and literals are
/// opaque. This lexer only locates candidates; parsed command nodes must confirm
/// every section edit before it can be used.
struct Lexer<'a> {
    source: &'a str,
    offset: usize,
    gaps: Vec<Range<usize>>,
    nesting: usize,
    invalid_trivia: Vec<Range<usize>>,
}

impl Lexer<'_> {
    fn rest(&self) -> &str {
        &self.source[self.offset..]
    }
    fn advance(&mut self) {
        if let Some(ch) = self.rest().chars().next() {
            self.offset += ch.len_utf8();
        }
    }

    fn token(&mut self) -> Option<Range<usize>> {
        loop {
            let whitespace_start = self.offset;
            let mut valid_whitespace = true;
            while self.rest().starts_with(whitespace) {
                // Basic.whitespace rejects tabs and isolated CR. Lean's input
                // normalization permits CRLF; source offsets stay unmodified here.
                valid_whitespace &= !self.rest().starts_with('\t')
                    && (!self.rest().starts_with('\r') || self.rest().starts_with("\r\n"));
                self.advance();
            }
            if !valid_whitespace {
                self.invalid_trivia.push(whitespace_start..self.offset);
            }
            if self.rest().starts_with("--") {
                while !self.rest().is_empty() && !self.rest().starts_with('\n') {
                    self.advance();
                }
            } else if self.rest().starts_with("/-") {
                // Doc comments are tokens, not ordinary header trivia. Nested
                // /-- inside an ordinary comment remains comment body text.
                let comment_start = self.offset;
                let is_doc = self.rest().starts_with("/--") || self.rest().starts_with("/-!");
                self.offset += 2;
                let mut depth = 1usize;
                while depth > 0 && !self.rest().is_empty() {
                    if self.rest().starts_with("/-") {
                        self.offset += 2;
                        depth += 1;
                    } else if self.rest().starts_with("-/") {
                        self.offset += 2;
                        depth -= 1;
                    } else {
                        self.advance();
                    }
                }
                if is_doc {
                    self.invalid_trivia.push(comment_start..self.offset);
                }
            } else {
                break;
            }
        }
        let start = self.offset;
        let ch = self.rest().chars().next()?;
        let raw_hashes = self
            .rest()
            .strip_prefix('r')
            .map(|r| r.bytes().take_while(|b| *b == b'#').count());
        if let Some(hashes) =
            raw_hashes.filter(|n| self.rest().as_bytes().get(n + 1) == Some(&b'"'))
        {
            self.offset += hashes + 2;
            let close = format!("\"{}", "#".repeat(hashes));
            self.offset = self
                .rest()
                .find(&close)
                .map_or(self.source.len(), |at| self.offset + at + close.len());
        } else if self.rest().starts_with("s!\"") || self.rest().starts_with("m!\"") {
            self.offset += 3;
            self.string(true);
        } else if ch == '"' {
            self.advance();
            self.string(false);
        } else if ch == '\'' {
            // Character literals cannot contain string gaps.
            self.advance();
            while !self.rest().is_empty() {
                let ch = self.rest().chars().next().unwrap();
                self.advance();
                if ch == '\\' {
                    self.advance();
                } else if ch == '\'' {
                    break;
                }
            }
        } else if ch == '`' {
            self.advance();
            if self.rest().starts_with('`') {
                self.advance();
            }
            // Basic.nameLitAux and the grammar's name_lit consume a complete
            // identifier after the quote. Its text is never a command modifier.
            if self.rest().starts_with(identifier_start) {
                self.identifier();
            }
        } else if identifier_start(ch) {
            self.identifier();
        } else {
            self.advance();
        }
        Some(start..self.offset)
    }

    fn identifier(&mut self) {
        loop {
            if self.rest().starts_with('«') {
                self.advance();
                while !self.rest().is_empty() && !self.rest().starts_with('»') {
                    self.advance();
                }
                if self.rest().starts_with('»') {
                    self.advance();
                }
            } else {
                while self.rest().starts_with(|c: char| {
                    c.is_alphanumeric()
                        || matches!(c, '_' | '\'' | '!' | '?')
                        || (!c.is_ascii() && !c.is_whitespace() && !matches!(c, '«' | '»'))
                }) {
                    self.advance();
                }
            }
            if self.rest().starts_with('.') && self.rest()[1..].starts_with(identifier_start) {
                self.offset += 1;
            } else {
                break;
            }
        }
    }

    fn string(&mut self, interpolated: bool) {
        // Bound recursive strings inside interpolations before the native tree's
        // own depth check. At the ceiling, leave the rest to the native parser.
        if self.nesting >= super::MAX_SYNTAX_DEPTH {
            self.offset = self.source.len();
            return;
        }
        self.nesting += 1;
        while let Some(ch) = self.rest().chars().next() {
            let at = self.offset;
            self.advance();
            match ch {
                '"' => break,
                '\\' => {
                    if self.rest().starts_with('\n') || self.rest().starts_with("\r\n") {
                        let gap = self
                            .rest()
                            .chars()
                            .take_while(|c| whitespace(*c))
                            .collect::<String>();
                        // Lean stringGapFn allows exactly one newline. Preserve
                        // invalid escapes, extra newlines and character literals.
                        if gap.bytes().filter(|b| *b == b'\n').count() == 1 {
                            self.gaps.push(at..at + 1);
                        }
                    }
                    self.advance();
                }
                '{' if interpolated => {
                    // StrInterpolation.interpolatedStrFn always enters a term
                    // here. A second { starts a record/set term, not an escape.
                    let mut depth = 1;
                    while depth > 0 {
                        let Some(token) = self.token() else {
                            break;
                        };
                        match &self.source[token] {
                            "{" => depth += 1,
                            "}" => depth -= 1,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        self.nesting -= 1;
    }
}

fn identifier_start(ch: char) -> bool {
    ch == '«' || ch == '_' || ch.is_alphabetic()
}
