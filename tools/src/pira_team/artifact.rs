use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const INSTRUCTIONS: &str = include_str!("docs/handoff.md");

pub struct Contract {
    pub format: String,
    pub schema: Option<Value>,
    pub columns: Option<Vec<String>>,
    validator: Option<jsonschema::Validator>,
}

#[derive(Debug)]
pub struct Artifact {
    pub status: &'static str,
    pub format: String,
    pub content: String,
}

impl Contract {
    pub fn new(
        format: String,
        schema_path: Option<&Path>,
        columns: Option<&str>,
    ) -> Result<Self, String> {
        if !["auto", "markdown", "text", "json", "csv"].contains(&format.as_str()) {
            return Err("--format must be auto, markdown, text, json or csv".into());
        }
        if schema_path.is_some() && format != "json" {
            return Err("--schema requires --format json".into());
        }
        if columns.is_some() && format != "csv" {
            return Err("--columns requires --format csv".into());
        }
        let columns = columns
            .map(|s| {
                serde_json::from_str::<Vec<String>>(s)
                    .map_err(|e| format!("--columns must be a JSON string array: {e}"))
            })
            .transpose()?;
        if columns
            .as_ref()
            .is_some_and(|c| c.is_empty() || c.iter().any(|s| s.is_empty()))
        {
            return Err("--columns must contain nonempty column names".into());
        }
        let schema = schema_path
            .map(|p| {
                use std::io::Read;
                let mut bytes = Vec::new();
                std::fs::File::open(p)
                    .and_then(|f| f.take(1024 * 1024 + 1).read_to_end(&mut bytes))
                    .map_err(|e| format!("read schema: {e}"))?;
                if bytes.len() > 1024 * 1024 {
                    return Err("schema exceeds 1 MiB".into());
                }
                serde_json::from_slice::<Value>(&bytes).map_err(|e| format!("parse schema: {e}"))
            })
            .transpose()?;
        Self::from_parts(format, schema, columns)
    }

    pub fn restore(value: &Value) -> Result<Self, String> {
        let format = value["format"]
            .as_str()
            .ok_or("missing persisted format")?
            .to_owned();
        let columns: Option<Vec<String>> = serde_json::from_value(value["columns"].clone())
            .map_err(|e| format!("invalid persisted columns: {e}"))?;
        let schema = (!value["schema"].is_null()).then(|| value["schema"].clone());
        if !["auto", "markdown", "text", "json", "csv"].contains(&format.as_str())
            || (schema.is_some() && format != "json")
            || (columns.is_some() && format != "csv")
            || columns
                .as_ref()
                .is_some_and(|c| c.is_empty() || c.iter().any(String::is_empty))
        {
            return Err("invalid persisted output contract".into());
        }
        Self::from_parts(format, schema, columns)
    }

    fn from_parts(
        format: String,
        schema: Option<Value>,
        columns: Option<Vec<String>>,
    ) -> Result<Self, String> {
        let validator = schema
            .as_ref()
            .map(|s| {
                jsonschema::meta::validate(s).map_err(|e| format!("invalid schema: {e}"))?;
                // No HTTP/file resolver features: schemas cannot trigger network or file reads.
                jsonschema::options()
                    .should_validate_formats(true)
                    .build(s)
                    .map_err(|e| format!("compile schema (external references disabled): {e}"))
            })
            .transpose()?;
        Ok(Self {
            format,
            schema,
            columns,
            validator,
        })
    }

    pub fn description(&self) -> Value {
        json!({"format": self.format, "schema": self.schema, "columns": self.columns,
            "csv_dialect": "comma-delimited UTF-8 with header; consistent field counts",
            "validation_scope": "format and supplied constraints only, not factual accuracy"})
    }

    pub fn handoff_name(&self) -> &str {
        match self.format.as_str() {
            "markdown" => "handoff.md",
            "text" => "handoff.txt",
            "json" => "handoff.json",
            "csv" => "handoff.csv",
            _ => "handoff",
        }
    }

    pub fn validate_submission(&self, candidate: &str, bytes: &[u8]) -> Result<Artifact, String> {
        let (status, format) = Self::control(candidate)?;
        if self.format != "auto" && self.format != format {
            return Err(format!("expected format {}", self.format));
        }
        let content = std::str::from_utf8(bytes).map_err(|e| format!("handoff UTF-8: {e}"))?;
        self.validate_content(status, &format, content)
    }

    pub fn control(candidate: &str) -> Result<(&'static str, String), String> {
        let value = parse_control(candidate)?;
        handoff_sha256(&value)?;
        if value.as_object().unwrap().len() != 3 {
            return Err("control requires exactly status, format and handoff_sha256".into());
        }
        let status = match value["status"].as_str() {
            Some("completed") => "completed",
            Some("needs_decision") => "needs_decision",
            Some("incomplete") => "incomplete",
            _ => return Err("invalid outcome status".into()),
        };
        let format = value["format"].as_str().ok_or("missing format")?;
        if !["markdown", "text", "json", "csv"].contains(&format) {
            return Err("unsupported handoff format".into());
        }
        Ok((status, format.to_owned()))
    }

    fn validate_content(
        &self,
        status: &'static str,
        format: &str,
        content: &str,
    ) -> Result<Artifact, String> {
        validate_text(content)?;
        match format {
            "json" => {
                let data: Value =
                    serde_json::from_str(content).map_err(|e| format!("content JSON: {e}"))?;
                if let Some(validator) = &self.validator
                    && status == "completed"
                {
                    let errors: Vec<_> = validator
                        .iter_errors(&data)
                        .take(8)
                        .map(|e| format!("{}: {e}", e.instance_path))
                        .collect();
                    if !errors.is_empty() {
                        return Err(format!("JSON schema: {}", errors.join("; ")));
                    }
                }
            }
            "csv" => {
                // PIRA: csv intentionally accepts several quoting dialects. Validate shape,
                // not strict RFC-4180 syntax; callers needing stricter syntax should use JSON.
                let mut reader = csv::ReaderBuilder::new()
                    .flexible(false)
                    .from_reader(content.as_bytes());
                let header = reader.headers().map_err(|e| format!("CSV header: {e}"))?;
                if header.is_empty() {
                    return Err("CSV requires a header".into());
                }
                if status == "completed"
                    && self
                        .columns
                        .as_ref()
                        .is_some_and(|c| !header.iter().eq(c.iter().map(String::as_str)))
                {
                    return Err("CSV header does not match --columns in order".into());
                }
                let mut record = csv::StringRecord::new();
                while reader
                    .read_record(&mut record)
                    .map_err(|e| format!("CSV row: {e}"))?
                {}
            }
            _ => {} // Markdown and text have no general syntax-validity criterion.
        }
        Ok(Artifact {
            status,
            format: format.into(),
            content: content.into(),
        })
    }
}

fn validate_text(content: &str) -> Result<(), String> {
    if content.trim().is_empty() || content.contains('\0') {
        return Err("content must be nonempty UTF-8 text without NUL".into());
    }
    Ok(())
}

pub(super) fn validate_review_checkpoint(path: &Path) -> Result<(), String> {
    let bytes = read_handoff_bytes(path)?;
    let content = std::str::from_utf8(&bytes).map_err(|e| format!("checkpoint UTF-8: {e}"))?;
    validate_text(content)
}

fn parse_control(candidate: &str) -> Result<Value, String> {
    if candidate.len() > 4096 {
        return Err("control response exceeds 4 KiB".into());
    }
    let value: Value = serde_json::from_str(candidate).map_err(|e| format!("control JSON: {e}"))?;
    if !value.is_object() {
        return Err("control response must be an object".into());
    }
    Ok(value)
}

fn handoff_sha256(control: &Value) -> Result<&str, String> {
    let hash = control
        .get("handoff_sha256")
        .ok_or("missing handoff submission: final control lacks handoff_sha256")?;
    hash.as_str()
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| "invalid handoff submission: handoff_sha256 must be 64 hex digits".into())
}

pub fn submitted_bytes(candidate: &str, path: &Path) -> Result<Vec<u8>, String> {
    let control =
        parse_control(candidate).map_err(|e| format!("invalid handoff submission: {e}"))?;
    let expected = handoff_sha256(&control)?;
    let bytes = read_handoff_bytes(path)
        .map_err(|e| format!("cannot read submitted handoff draft: {e}"))?;
    let actual: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if !actual.eq_ignore_ascii_case(expected) {
        return Err("invalid handoff submission: handoff_sha256 does not match draft bytes".into());
    }
    Ok(bytes)
}

fn read_handoff_bytes(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    crate::lifecycle::private_path(path.parent().ok_or("missing handoff directory")?, true)?;
    crate::lifecycle::private_path(path, false)?;
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW);
    }
    let file = open.open(path).map_err(|e| format!("open handoff: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.metadata().map_err(|e| e.to_string())?.nlink() != 1 {
            return Err("handoff must not be a hard link".into());
        }
    }
    let mut bytes = Vec::new();
    file.take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err("handoff exceeds 8 MiB".into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn control_outcome_is_available_before_handoff_content_validation() {
        let hash = "0".repeat(64);
        for status in ["completed", "needs_decision", "incomplete"] {
            let candidate =
                json!({"status":status,"format":"json","handoff_sha256":hash}).to_string();
            assert_eq!(
                Contract::control(&candidate).unwrap(),
                (status, "json".into())
            );
        }
        for candidate in [
            "not JSON".to_owned(),
            json!({"status":"completed","format":"text"}).to_string(),
            json!({"status":"completed","format":"text","handoff_sha256":"invalid"}).to_string(),
            json!({"status":"completed","format":"xml","handoff_sha256":hash}).to_string(),
            json!({"status":"failed","format":"text","handoff_sha256":hash}).to_string(),
            json!({"status":"completed","format":"text","handoff_sha256":hash,"extra":true})
                .to_string(),
        ] {
            assert!(Contract::control(&candidate).is_err());
        }
        assert!(
            Contract::control(&" ".repeat(4097))
                .unwrap_err()
                .contains("4 KiB")
        );
    }
    #[test]
    fn validates_content_and_constraints() {
        let c = Contract::new("auto".into(), None, None).unwrap();
        for (format, content) in [
            ("markdown", "# Review"),
            ("json", "{}"),
            ("csv", "a,b\n1,2\n"),
            ("text", "hello"),
        ] {
            assert!(c.validate_content("completed", format, content).is_ok());
        }
        assert!(c.validate_content("completed", "json", "[1").is_err());
        assert!(c.validate_content("completed", "csv", "a,b\n1\n").is_err());
        let c = Contract::new("csv".into(), None, Some(r#"["b","a"]"#)).unwrap();
        assert!(
            c.validate_content("completed", "csv", "a,b\n1,2\n")
                .is_err()
        );
        assert!(
            c.validate_content("needs_decision", "csv", "question\nchoice\n")
                .is_ok()
        );
    }
}
