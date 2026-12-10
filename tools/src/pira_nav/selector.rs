use crate::language::Language;
use crate::model::Symbol;
use crate::parse::ParsedFile;
use crate::util::{hash16, percent_decode, percent_encode};

impl ParsedFile {
    pub fn selector(&self, symbol: &Symbol, shown_path: &str) -> String {
        let bytes = self
            .source
            .get(symbol.start_byte..symbol.end_byte)
            .unwrap_or_default()
            .as_bytes();
        format!(
            "pira://{}/{}#{}/{}@{}",
            self.language.name(),
            percent_encode(shown_path),
            percent_encode(symbol.kind),
            percent_encode(&symbol.qualified_name),
            hash16(bytes)
        )
    }
}

#[derive(Debug)]
pub(crate) struct Selector {
    pub language: Language,
    pub path: String,
    pub kind: String,
    pub qualified: String,
    hash: String,
}

#[derive(Clone, Copy)]
pub(crate) enum Consumer {
    Show,
    Semantic,
}

pub(crate) fn parse_selector(value: &str) -> Result<Selector, String> {
    Selector::parse(value, Consumer::Show)
}

impl Selector {
    pub fn parse<'a>(value: &'a str, consumer: Consumer) -> Result<Self, String> {
        let diagnostic = |show, semantic| match consumer {
            Consumer::Show => show,
            Consumer::Semantic => semantic,
        };
        let rest = value
            .strip_prefix("pira://")
            .ok_or("selector must begin with pira://")?;
        let (language, rest) = rest.split_once('/').ok_or(diagnostic(
            "selector is missing language/path separator",
            "selector is missing its language or path",
        ))?;
        let language = Language::parse_name(language).ok_or_else(|| match consumer {
            Consumer::Show => format!("unsupported selector language `{language}`"),
            Consumer::Semantic => "selector contains an unknown language".into(),
        })?;
        let (path, fragment) = rest.split_once('#').ok_or(diagnostic(
            "selector is missing symbol fragment",
            "selector is missing its symbol identity",
        ))?;
        let split_kind = |s: &'a str| {
            s.split_once('/').ok_or(diagnostic(
                "selector is missing kind/name separator",
                "selector is missing its symbol kind or name",
            ))
        };
        let split_hash = |s: &'a str| {
            let (identity, hash) = s.rsplit_once('@').ok_or(diagnostic(
                "selector is missing source hash",
                "selector is missing its freshness hash",
            ))?;
            if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(diagnostic(
                    "selector source hash is invalid",
                    "selector freshness hash is invalid",
                ));
            }
            Ok((identity, hash))
        };
        // Keep each command's diagnostic precedence for multiply malformed fragments.
        let (kind, name, hash) = match consumer {
            Consumer::Show => {
                let (kind, rest) = split_kind(fragment)?;
                let (name, hash) = split_hash(rest)?;
                (kind, name, hash)
            }
            Consumer::Semantic => {
                let (identity, hash) = split_hash(fragment)?;
                let (kind, name) = split_kind(identity)?;
                (kind, name, hash)
            }
        };
        Ok(Self {
            language,
            path: percent_decode(path)?,
            kind: percent_decode(kind)?,
            qualified: percent_decode(name)?,
            hash: hash.to_ascii_lowercase(),
        })
    }

    pub fn matches(&self, symbol: &Symbol, source: Option<&str>) -> bool {
        self.kind == symbol.kind
            && symbol.name_matches(&self.qualified)
            && source.is_some_and(|s| hash16(s.as_bytes()) == self.hash)
    }
}
