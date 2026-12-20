use std::fmt;
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::util;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    Stdout,
    Stderr,
}

impl fmt::Display for StreamKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LineMeta {
    #[serde(rename = "line")]
    pub line: usize,
    pub stream: StreamKind,
    pub offset: u64,
    #[serde(rename = "length")]
    pub length: u64,
    #[serde(default)]
    pub score: i64,
    #[serde(default)]
    pub flags: u32,
}

pub mod line_flag {
    pub const FAILURE: u32 = 1 << 0;
    pub const SUCCESS: u32 = 1 << 1;
    pub const SUCCESSFUL_CHECK: u32 = 1 << 2;
    pub const DIFF: u32 = 1 << 3;
    pub const ERROR: u32 = 1 << 4;
    pub const FAILED_TEST: u32 = 1 << 5;
    pub const WARNING: u32 = 1 << 6;
    pub const NOTE: u32 = 1 << 7;
    pub const KEYWORD: u32 = 1 << 8;
    pub const PATH: u32 = 1 << 9;
    pub const METRIC: u32 = 1 << 10;
    pub const MARKER: u32 = 1 << 11;
    pub const STACK: u32 = 1 << 12;
    pub const STDERR: u32 = 1 << 13;
    pub const POSITION: u32 = 1 << 14;
    pub const NONZERO_TAIL: u32 = 1 << 15;
    pub const NUMERIC_ANOMALY: u32 = 1 << 16;
    pub const INFORMATIVE: u32 = 1 << 17;
    pub const COMMAND_BOUNDARY: u32 = 1 << 18;
    pub const INTEREST: u32 = 1 << 19;

    pub const HIGH_CONFIDENCE: u32 =
        FAILURE | SUCCESS | ERROR | FAILED_TEST | WARNING | NUMERIC_ANOMALY;
    pub const STABLE_TEMPLATE: u32 = FAILURE
        | SUCCESS
        | SUCCESSFUL_CHECK
        | DIFF
        | ERROR
        | FAILED_TEST
        | WARNING
        | NOTE
        | KEYWORD
        | PATH
        | METRIC
        | MARKER
        | STACK
        | STDERR
        | NONZERO_TAIL
        | NUMERIC_ANOMALY
        | COMMAND_BOUNDARY
        | INTEREST;
}

impl LineMeta {
    pub fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }
}

#[derive(Debug)]
pub struct CapturedStream {
    data: CapturedStreamData,
    preserve_file: bool,
    pub length: u64,
    pub observed_length: u64,
    pub sha256: [u8; 32],
    pub binary: bool,
    pub non_utf8: bool,
}

#[derive(Debug)]
pub enum CapturedStreamData {
    Memory(Arc<[u8]>),
    File(PathBuf),
}

impl CapturedStream {
    pub fn memory(
        bytes: Vec<u8>,
        observed_length: u64,
        sha256: [u8; 32],
        binary: bool,
        non_utf8: bool,
    ) -> Self {
        let length = bytes.len() as u64;
        Self {
            data: CapturedStreamData::Memory(bytes.into()),
            preserve_file: false,
            length,
            observed_length,
            sha256,
            binary,
            non_utf8,
        }
    }

    pub fn file(
        path: PathBuf,
        length: u64,
        observed_length: u64,
        sha256: [u8; 32],
        binary: bool,
        non_utf8: bool,
    ) -> Self {
        Self {
            data: CapturedStreamData::File(path),
            preserve_file: false,
            length,
            observed_length,
            sha256,
            binary,
            non_utf8,
        }
    }

    fn reader(&self) -> Result<RawReader, String> {
        match &self.data {
            CapturedStreamData::Memory(bytes) => {
                Ok(RawReader::Memory(Cursor::new(Arc::clone(bytes))))
            }
            CapturedStreamData::File(path) => Ok(RawReader::File(BufReader::new(
                util::open_regular_file(path, "capture spool")?,
            ))),
        }
    }

    pub fn open(&self) -> Result<CapturedStreamReader, String> {
        Ok(CapturedStreamReader(self.reader()?))
    }
}

impl Drop for CapturedStream {
    fn drop(&mut self) {
        if !self.preserve_file
            && let CapturedStreamData::File(path) = &self.data
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[derive(Debug)]
pub struct CaptureResult {
    pub redirected_stream: Option<StreamKind>,
    pub stdout: CapturedStream,
    pub stderr: CapturedStream,
    pub timeline: Vec<LineMeta>,
    pub total_lines: usize,
    pub stdout_lines: usize,
    pub stderr_lines: usize,
    pub timeline_truncated: bool,
    pub retention_truncated: bool,
    pub drain_truncated: bool,
    pub cancelled: bool,
    pub exit_code: i32,
    pub start_ms: u128,
    pub end_ms: u128,
    pub duration_ms: u128,
    pub cwd: String,
    pub cwd_native: crate::native_path::NativePath,
    pub(crate) checkpoint: CaptureCheckpoint,
}

impl Drop for CaptureResult {
    fn drop(&mut self) {
        self.checkpoint.finish(&mut self.stdout, &mut self.stderr);
    }
}

#[derive(Debug, Default)]
pub(crate) struct CaptureCheckpoint {
    store: Option<PathBuf>,
    id: Option<String>,
    announced_or_periodic: bool,
    _owner: Option<crate::storage::LiveOwnerLease>,
    may_retire: std::cell::Cell<bool>,
}

impl CaptureCheckpoint {
    pub(crate) fn new(
        store: Option<&Path>,
        live_id: Option<String>,
        recovery_id: Option<String>,
        owner: Option<crate::storage::LiveOwnerLease>,
    ) -> Self {
        Self {
            store: store.map(Path::to_owned),
            announced_or_periodic: live_id.is_some(),
            id: live_id.or(recovery_id),
            _owner: owner,
            may_retire: std::cell::Cell::new(false),
        }
    }

    pub(crate) fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    pub(crate) fn live_id(&self) -> Option<&str> {
        self.id().filter(|_| self.announced_or_periodic)
    }

    pub(crate) fn finish_replay(&self, exit_code: i32, delivery: &Result<(), String>) {
        self.may_retire.set(delivery.is_ok());
        if let (Some(store), Some(id)) = (&self.store, self.id()) {
            let outcome = crate::storage::publish_replayed_exit(store, id, exit_code);
            self.may_retire.set(delivery.is_ok() && outcome.is_ok());
            if self.may_retire.get() {
                self.remove_checkpoint(store);
            }
            if let Err(error) =
                outcome.and_then(|()| crate::storage::clean_replayed_exit(store, id))
            {
                crate::util::diagnostic_line(&format!(
                    "pira_ctx: warning: could not finalize watch outcome for {id}: {error}"
                ));
            }
        }
    }

    pub(crate) fn published(&self, store: &Path) {
        self.may_retire.set(true);
        self.remove_checkpoint(store);
    }

    fn remove_checkpoint(&self, store: &Path) {
        if let Some(id) = self.id() {
            crate::storage::remove_live_checkpoint(store, id);
        }
    }

    // Publication attempts immediate removal; drop retries it before releasing spools/lease.
    fn finish(&self, stdout: &mut CapturedStream, stderr: &mut CapturedStream) {
        if let Some(store) = &self.store {
            if self.may_retire.get() {
                self.remove_checkpoint(store);
            } else {
                stdout.preserve_file = true;
                stderr.preserve_file = true;
                if let Some(id) = self.id() {
                    crate::util::diagnostic_line(&format!(
                        "pira_ctx: capture not published; retained private snapshot {id}; use stats/raw/exec for recovery (snapshot may be stale)"
                    ));
                } else {
                    crate::util::diagnostic_line(
                        "pira_ctx: capture not published and no recovery checkpoint could be written; any file-backed spools remain in STORE/live/spools",
                    );
                }
            }
        }
    }
}

impl CaptureResult {
    pub fn total_bytes(&self) -> u64 {
        self.stdout.length.saturating_add(self.stderr.length)
    }

    pub fn observed_bytes(&self) -> u64 {
        self.stdout
            .observed_length
            .saturating_add(self.stderr.observed_length)
    }

    pub fn readers(&self) -> Result<StreamReaders, String> {
        StreamReaders::from_spools(&self.stdout, &self.stderr)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
// Readers own decoded rows; a live writer serializes a prefix of its private snapshot.
pub struct Metadata<Timeline = Vec<LineMeta>> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirected_stream: Option<StreamKind>,
    #[serde(default = "default_compat_version")]
    pub compat_version: u32,
    #[serde(default)]
    pub tool_version: String,
    #[serde(default)]
    pub command_argv: Vec<String>,
    #[serde(default)]
    pub original_command_argv: Vec<String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd_native: Option<crate::native_path::NativePath>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub start_unix_ms: u128,
    #[serde(default)]
    pub end_unix_ms: u128,
    #[serde(default)]
    pub duration_ms: u128,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub stdout_bytes: u64,
    #[serde(default)]
    pub stderr_bytes: u64,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub observed_stdout_bytes: u64,
    #[serde(default)]
    pub observed_stderr_bytes: u64,
    #[serde(default)]
    pub observed_total_bytes: u64,
    #[serde(default)]
    pub retention_truncated: bool,
    #[serde(default)]
    pub drain_truncated: bool,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub stdout_lines: usize,
    #[serde(default)]
    pub stderr_lines: usize,
    #[serde(default)]
    pub total_lines: usize,
    #[serde(default)]
    pub detected_paths: Vec<String>,
    #[serde(default)]
    pub binary_stdout: bool,
    #[serde(default)]
    pub binary_stderr: bool,
    #[serde(default)]
    pub non_utf8_stdout: bool,
    #[serde(default)]
    pub non_utf8_stderr: bool,
    #[serde(default)]
    pub line_timeline: Timeline,
    #[serde(default)]
    pub suggested_keywords: Vec<String>,
    #[serde(default)]
    pub store_dir: String,
    #[serde(default)]
    pub store_path: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub result_id: String,
    #[serde(default)]
    pub workspace_id: String,
    #[serde(default)]
    pub workspace_hash: String,
    #[serde(default)]
    pub scope_hash: String,
    #[serde(default)]
    pub stdout_sha256: String,
    #[serde(default)]
    pub stderr_sha256: String,
    #[serde(default)]
    pub timeline_truncated: bool,
}

impl Metadata {
    pub(crate) fn compatibility_version(
        cwd: Option<&crate::native_path::NativePath>,
        drain_truncated: bool,
        redirected: Option<StreamKind>,
    ) -> u32 {
        if cwd.is_some_and(|path| path.requires_native()) {
            7
        } else if drain_truncated {
            6
        } else if redirected.is_some() {
            5
        } else {
            4
        }
    }
}

fn default_compat_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListedEntry {
    pub id: String,
    pub filename: String,
    pub timestamp: String,
    pub start_ms: u128,
    pub exit: i32,
    pub bytes: u64,
    pub lines: usize,
    pub command: String,
    pub path: PathBuf,
    pub workspace_hash: String,
    #[serde(default = "capture_kind")]
    pub kind: String,
    #[serde(default = "complete_state")]
    pub state: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub running: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn capture_kind() -> String {
    "capture".into()
}

fn complete_state() -> String {
    "complete".into()
}

impl ListedEntry {
    pub fn from_metadata(metadata: &Metadata, path: PathBuf) -> Self {
        Self {
            id: metadata.result_id.clone(),
            filename: metadata.filename.clone(),
            timestamp: metadata.created_at.clone(),
            start_ms: metadata.start_unix_ms,
            exit: metadata.exit_code,
            bytes: metadata.total_bytes,
            lines: metadata.total_lines,
            command: util::redacted_argv_display(&metadata.command_argv),
            path,
            workspace_hash: metadata.workspace_hash.clone(),
            kind: "capture".into(),
            state: if metadata.cancelled {
                "cancelled".into()
            } else {
                "complete".into()
            },
            running: false,
        }
    }
}

#[derive(Debug)]
pub struct StreamReaders {
    stdout: SectionReader,
    stderr: SectionReader,
}

#[derive(Debug, Clone)]
pub struct BlockDescriptor {
    pub codec: u8,
    pub logical_offset: u64,
    pub uncompressed_length: u64,
    pub stored_length: u64,
    pub payload_offset: u64,
    pub content_sha256: Option<[u8; 32]>,
}

#[derive(Debug)]
enum SectionReader {
    Raw {
        reader: RawReader,
        base: u64,
        length: u64,
    },
    Blocks {
        file: File,
        base: u64,
        length: u64,
        blocks: Arc<[BlockDescriptor]>,
        cache: Option<(usize, Vec<u8>)>,
    },
}

#[derive(Debug)]
enum RawReader {
    File(BufReader<File>),
    Memory(Cursor<Arc<[u8]>>),
}

impl Read for RawReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::File(reader) => reader.read(buffer),
            Self::Memory(reader) => reader.read(buffer),
        }
    }
}

impl Seek for RawReader {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::File(reader) => reader.seek(position),
            Self::Memory(reader) => reader.seek(position),
        }
    }
}

pub struct CapturedStreamReader(RawReader);

impl Read for CapturedStreamReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buffer)
    }
}

impl StreamReaders {
    fn from_spools(stdout: &CapturedStream, stderr: &CapturedStream) -> Result<Self, String> {
        Ok(Self {
            stdout: SectionReader::Raw {
                reader: stdout.reader()?,
                base: 0,
                length: stdout.length,
            },
            stderr: SectionReader::Raw {
                reader: stderr.reader()?,
                base: 0,
                length: stderr.length,
            },
        })
    }

    pub(crate) fn from_live_paths(
        stdout_path: &Path,
        stderr_path: &Path,
        committed: Option<(u64, u64)>,
    ) -> Result<Self, String> {
        let section = |path: &Path, committed: Option<u64>| {
            let file = crate::storage::open_live_spool(path)?;
            let length = match committed {
                Some(length) => length,
                None => file.metadata().map_err(|e| e.to_string())?.len(),
            };
            Ok::<_, String>(SectionReader::Raw {
                reader: RawReader::File(BufReader::new(file)),
                base: 0,
                length,
            })
        };
        Ok(Self {
            stdout: section(stdout_path, committed.map(|n| n.0))?,
            stderr: section(stderr_path, committed.map(|n| n.1))?,
        })
    }

    pub(crate) fn lengths(&self) -> (u64, u64) {
        (self.stdout.length(), self.stderr.length())
    }

    pub fn from_paths(
        stdout_path: &std::path::Path,
        stdout_base: u64,
        stdout_length: u64,
        stderr_path: &std::path::Path,
        stderr_base: u64,
        stderr_length: u64,
    ) -> Result<Self, String> {
        Ok(Self {
            stdout: SectionReader::Raw {
                reader: RawReader::File(BufReader::new(util::open_regular_file(
                    stdout_path,
                    "capture stdout",
                )?)),
                base: stdout_base,
                length: stdout_length,
            },
            stderr: SectionReader::Raw {
                reader: RawReader::File(BufReader::new(util::open_regular_file(
                    stderr_path,
                    "capture stderr",
                )?)),
                base: stderr_base,
                length: stderr_length,
            },
        })
    }

    pub fn from_blocks(
        path: &std::path::Path,
        stdout_base: u64,
        stdout_length: u64,
        stdout_blocks: Arc<[BlockDescriptor]>,
        stderr_base: u64,
        stderr_length: u64,
        stderr_blocks: Arc<[BlockDescriptor]>,
    ) -> Result<Self, String> {
        Ok(Self {
            stdout: SectionReader::Blocks {
                file: util::open_regular_file(path, "capture result")?,
                base: stdout_base,
                length: stdout_length,
                blocks: stdout_blocks,
                cache: None,
            },
            stderr: SectionReader::Blocks {
                file: util::open_regular_file(path, "capture result")?,
                base: stderr_base,
                length: stderr_length,
                blocks: stderr_blocks,
                cache: None,
            },
        })
    }

    pub fn read_display_line(&mut self, line: &LineMeta) -> Result<String, String> {
        let bytes = self.read_bounded(line, util::MAX_DISPLAY_READ_BYTES)?;
        Ok(util::sanitize_terminal(&String::from_utf8_lossy(&bytes)))
    }

    pub fn read_full_display_line(&mut self, line: &LineMeta) -> Result<String, String> {
        // Interest matching covers every retained indexed byte, not display excerpts.
        let bytes = self.read_bounded(line, u64::MAX)?;
        Ok(util::sanitize_terminal(&String::from_utf8_lossy(&bytes)))
    }

    pub fn read_security_line(&mut self, line: &LineMeta) -> Result<String, String> {
        let bytes = self.read_bounded(line, util::MAX_DISPLAY_READ_BYTES)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn read_search_line(
        &mut self,
        line: &LineMeta,
    ) -> Result<(String, crate::security::ContentRisk), String> {
        if line.length > util::MAX_SEARCH_LINE_BYTES {
            return Err(
                "search line exceeds coverage limit; use exec for full-capture analysis".into(),
            );
        }
        let bytes = self.read_bounded(line, util::MAX_SEARCH_LINE_BYTES)?;
        let raw = String::from_utf8_lossy(&bytes);
        let risk = crate::security::inspect(&raw);
        Ok((util::sanitize_terminal(&raw), risk))
    }

    fn read_bounded(&mut self, line: &LineMeta, maximum: u64) -> Result<Vec<u8>, String> {
        let reader = self.parts_mut(line.stream);
        let section_length = reader.length();
        validate_line(line, section_length)?;
        if line.length <= maximum {
            return reader.read_range(line.offset, line.length);
        }
        let prefix_length = maximum / 2;
        let suffix_length = maximum - prefix_length;
        let mut bytes = reader.read_range(line.offset, prefix_length)?;
        bytes.extend_from_slice(b" ... [line read truncated] ... ");
        bytes.extend_from_slice(
            &reader.read_range(line.offset + line.length - suffix_length, suffix_length)?,
        );
        Ok(bytes)
    }

    pub fn copy_line<W: Write>(&mut self, line: &LineMeta, output: &mut W) -> Result<(), String> {
        let reader = self.parts_mut(line.stream);
        let section_length = reader.length();
        validate_line(line, section_length)?;
        reader.copy_range(line.offset, line.length, output)
    }

    pub fn copy_section<W: Write>(
        &mut self,
        stream: StreamKind,
        output: &mut W,
    ) -> Result<(), String> {
        let reader = self.parts_mut(stream);
        let length = reader.length();
        reader.copy_range(0, length, output)
    }

    pub fn read_section_prefix(
        &mut self,
        stream: StreamKind,
        maximum: u64,
    ) -> Result<Vec<u8>, String> {
        let reader = self.parts_mut(stream);
        let length = reader.length().min(maximum);
        reader.read_range(0, length)
    }

    pub(crate) fn read_section_range(
        &mut self,
        stream: StreamKind,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, String> {
        self.parts_mut(stream).read_range(offset, length)
    }

    fn parts_mut(&mut self, stream: StreamKind) -> &mut SectionReader {
        match stream {
            StreamKind::Stdout => &mut self.stdout,
            StreamKind::Stderr => &mut self.stderr,
        }
    }
}

impl SectionReader {
    fn length(&self) -> u64 {
        match self {
            Self::Raw { length, .. } | Self::Blocks { length, .. } => *length,
        }
    }
    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, String> {
        let size = usize::try_from(length).map_err(|_| "range too large")?;
        let mut out = Vec::with_capacity(size);
        self.copy_range(offset, length, &mut out)?;
        Ok(out)
    }
    fn copy_range<W: Write>(
        &mut self,
        offset: u64,
        length: u64,
        out: &mut W,
    ) -> Result<(), String> {
        if offset.checked_add(length).is_none_or(|e| e > self.length()) {
            return Err("stream range exceeds section".into());
        }
        match self {
            Self::Raw { reader, base, .. } => {
                reader
                    .seek(SeekFrom::Start(*base + offset))
                    .map_err(|e| e.to_string())?;
                let mut limited = reader.take(length);
                let copied = std::io::copy(&mut limited, out).map_err(util::io_error)?;
                if copied != length {
                    return Err(format!(
                        "short stream read: expected {length} bytes, read {copied}"
                    ));
                }
                Ok(())
            }
            Self::Blocks {
                file,
                base,
                blocks,
                cache,
                ..
            } => {
                let end = offset + length;
                let first =
                    blocks.partition_point(|b| b.logical_offset + b.uncompressed_length <= offset);
                for (index, b) in blocks.iter().enumerate().skip(first) {
                    if b.logical_offset >= end {
                        break;
                    }
                    let bend = b.logical_offset + b.uncompressed_length;
                    if cache.as_ref().is_none_or(|(i, _)| *i != index) {
                        file.seek(SeekFrom::Start(*base + b.payload_offset))
                            .map_err(|e| e.to_string())?;
                        let mut stored = vec![
                            0;
                            usize::try_from(b.stored_length)
                                .map_err(|_| "block too large")?
                        ];
                        file.read_exact(&mut stored).map_err(|e| e.to_string())?;
                        let decoded = match b.codec {
                            0 => stored,
                            1 => lz4_flex::block::decompress(
                                &stored,
                                usize::try_from(b.uncompressed_length)
                                    .map_err(|_| "block too large")?,
                            )
                            .map_err(|e| format!("lz4 decode: {e}"))?,
                            _ => return Err("unsupported block codec".into()),
                        };
                        if decoded.len() as u64 != b.uncompressed_length {
                            return Err("decoded block length mismatch".into());
                        }
                        if b.content_sha256.is_some_and(|expected| {
                            <[u8; 32]>::from(sha2::Sha256::digest(&decoded)) != expected
                        }) {
                            return Err("corrupt result: block checksum mismatch".into());
                        }
                        *cache = Some((index, decoded));
                    }
                    let data = &cache.as_ref().unwrap().1;
                    let from = offset.max(b.logical_offset) - b.logical_offset;
                    let to = end.min(bend) - b.logical_offset;
                    out.write_all(&data[from as usize..to as usize])
                        .map_err(util::io_error)?;
                }
                Ok(())
            }
        }
    }
}

fn validate_line(line: &LineMeta, section_length: u64) -> Result<(), String> {
    if line
        .offset
        .checked_add(line.length)
        .is_none_or(|end| end > section_length)
    {
        return Err(format!("invalid timeline offset at L{}", line.line));
    }
    Ok(())
}

#[cfg(test)]
mod block_lookup_tests {
    use super::*;

    #[test]
    fn block_output_errors_preserve_broken_pipe_classification() {
        struct FailedWriter(std::io::ErrorKind);
        impl Write for FailedWriter {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(self.0, "fixture output failure"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let path = std::env::temp_dir().join(format!("ctx-output-error-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let mut reader = SectionReader::Blocks {
            file: File::open(&path).unwrap(),
            base: 0,
            length: 3,
            blocks: vec![BlockDescriptor {
                codec: 0,
                logical_offset: 0,
                uncompressed_length: 3,
                stored_length: 3,
                payload_offset: 0,
                content_sha256: None,
            }]
            .into(),
            cache: None,
        };
        let broken = reader.copy_range(0, 3, &mut FailedWriter(std::io::ErrorKind::BrokenPipe));
        let other = reader.copy_range(
            0,
            3,
            &mut FailedWriter(std::io::ErrorKind::PermissionDenied),
        );
        drop(reader);
        std::fs::remove_file(path).unwrap();
        assert_eq!(broken.unwrap_err(), util::BROKEN_PIPE);
        assert_eq!(other.unwrap_err(), "fixture output failure");
    }

    #[test]
    fn compressed_length_mismatch_returns_error_instead_of_panicking() {
        let path = std::env::temp_dir().join(format!("ctx-lz4-length-{}", std::process::id()));
        let payload = lz4_flex::block::compress(b"abc");
        std::fs::write(&path, &payload).unwrap();
        for length in [2, 3, 5] {
            let mut reader = SectionReader::Blocks {
                file: File::open(&path).unwrap(),
                base: 0,
                length,
                blocks: vec![BlockDescriptor {
                    codec: 1,
                    logical_offset: 0,
                    uncompressed_length: length,
                    stored_length: payload.len() as u64,
                    payload_offset: 0,
                    content_sha256: None,
                }]
                .into(),
                cache: None,
            };
            let result = reader.read_range(0, length);
            if length == 3 {
                assert_eq!(result.unwrap(), b"abc");
            } else {
                assert!(result.is_err());
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn raw_copy_rejects_premature_eof_but_preserves_exact_and_empty_reads() {
        let mut reader = SectionReader::Raw {
            reader: RawReader::Memory(Cursor::new(Arc::from(&b"abc"[..]))),
            base: 0,
            length: 4,
        };
        let mut output = Vec::new();
        let error = reader.copy_range(0, 4, &mut output).unwrap_err();
        assert_eq!(error, "short stream read: expected 4 bytes, read 3");
        assert_eq!(output, b"abc");
        assert_eq!(reader.read_range(0, 3).unwrap(), b"abc");
        assert!(reader.read_range(3, 0).unwrap().is_empty());
    }

    #[test]
    fn indexed_reads_preserve_variable_blocks_crossings_and_checksums() {
        let path = std::env::temp_dir().join(format!(
            "pira-block-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let parts = [vec![b'a'; 113], vec![b'b'; 257], vec![b'c'; 61]];
        let mut payload = Vec::new();
        let mut blocks = Vec::new();
        let mut logical = 0;
        for (i, part) in parts.iter().enumerate() {
            let stored = if i == 1 {
                lz4_flex::block::compress(part)
            } else {
                part.clone()
            };
            blocks.push(BlockDescriptor {
                codec: u8::from(i == 1),
                logical_offset: logical,
                uncompressed_length: part.len() as u64,
                stored_length: stored.len() as u64,
                payload_offset: payload.len() as u64,
                content_sha256: Some(sha2::Sha256::digest(part).into()),
            });
            logical += part.len() as u64;
            payload.extend(stored);
        }
        std::fs::write(&path, payload).unwrap();
        let expected = parts.concat();
        let mut reader = SectionReader::Blocks {
            file: File::open(&path).unwrap(),
            base: 0,
            length: logical,
            blocks: blocks.clone().into(),
            cache: None,
        };
        for (offset, len) in [(0, 431), (112, 4), (120, 8), (3, 1), (431, 0), (0, 0)] {
            assert_eq!(
                reader.read_range(offset, len).unwrap(),
                expected[offset as usize..(offset + len) as usize]
            );
        }
        assert!(reader.read_range(431, 1).is_err());
        blocks[1].content_sha256 = Some([0; 32]);
        let mut corrupt = SectionReader::Blocks {
            file: File::open(&path).unwrap(),
            base: 0,
            length: logical,
            blocks: blocks.into(),
            cache: None,
        };
        assert!(corrupt.read_range(113, 1).unwrap_err().contains("checksum"));
        drop(reader);
        drop(corrupt);
        std::fs::remove_file(path).unwrap();
    }
}
