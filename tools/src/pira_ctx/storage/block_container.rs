//! Block-indexed containers: v3/v4 readers, v4 writer and their on-disk layout.
use super::{
    MAX_METADATA_BYTES, StoredResult, publish_immutable, read_bounded_metadata, read_hash,
    read_u32, read_u64, validate_metadata,
};
use crate::model::{BlockDescriptor, CaptureResult, Metadata, StreamKind};
use crate::util;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub(super) const MAGIC_V3: &[u8; 8] = b"PIRACTX3";
pub(super) const MAGIC_V4: &[u8; 8] = b"PIRACTX4";
const FORMAT_VERSION: u32 = 4;
const BLOCK_HEADER_BYTES: u64 = 8 + 4 + 4 + 8 * 6 + 32 * 4;
const MAX_INDEX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BLOCK_TABLE_BYTES: u64 = 64 * 1024 * 1024;
const BLOCK_BYTES: u64 = 256 * 1024;
const V3_BLOCK_DESCRIPTOR_BYTES: usize = 40;
const V4_BLOCK_DESCRIPTOR_BYTES: usize = 72;
const MAX_DECODED_LINES: usize = 2_000_000;
const FLAG_AUTHENTICATED_TABLES: u32 = 1;

#[derive(Clone, Copy)]
pub(super) enum BlockFormat {
    V3 = 3,
    V4 = 4,
}

pub(super) fn read(
    format: BlockFormat,
    path: &Path,
    mut file: File,
    file_length: u64,
) -> Result<StoredResult, String> {
    let version = read_u32(&mut file)?;
    if version != format as u32 {
        return Err(format!("unsupported pira_ctx format version {version}"));
    }
    let flags = read_u32(&mut file)?;
    let accepted_flags = match format {
        BlockFormat::V3 => flags & !FLAG_AUTHENTICATED_TABLES == 0,
        BlockFormat::V4 => flags == FLAG_AUTHENTICATED_TABLES,
    };
    if !accepted_flags {
        return Err(format!("unsupported PIRACTX{version} flags"));
    }
    let metadata_length = read_u64(&mut file)?;
    let index_length = read_u64(&mut file)?;
    let stdout_table_length = read_u64(&mut file)?;
    let stderr_table_length = read_u64(&mut file)?;
    let stdout_length = read_u64(&mut file)?;
    let stderr_length = read_u64(&mut file)?;
    let metadata_hash = read_hash(&mut file)?;
    let index_hash = read_hash(&mut file)?;
    let stdout_hash = read_hash(&mut file)?;
    let stderr_hash = read_hash(&mut file)?;
    let expected = BLOCK_HEADER_BYTES
        .checked_add(metadata_length)
        .and_then(|v| v.checked_add(index_length))
        .and_then(|v| v.checked_add(stdout_table_length))
        .and_then(|v| v.checked_add(stderr_table_length))
        .and_then(|v| v.checked_add(stdout_length))
        .and_then(|v| v.checked_add(stderr_length))
        .ok_or("capture length overflow")?;
    if expected != file_length
        || metadata_length > MAX_METADATA_BYTES
        || index_length > MAX_INDEX_BYTES
        || stdout_table_length > MAX_BLOCK_TABLE_BYTES
        || stderr_table_length > MAX_BLOCK_TABLE_BYTES
    {
        return Err(format!(
            "corrupt result: inconsistent PIRACTX{version} sections"
        ));
    }
    let metadata_bytes = read_bounded_metadata(&mut file, metadata_length)?;
    let index_bytes = read_bounded_metadata(&mut file, index_length)?;
    let stdout_table = read_bounded_metadata(&mut file, stdout_table_length)?;
    let stderr_table = read_bounded_metadata(&mut file, stderr_table_length)?;
    let actual_metadata_hash: [u8; 32] = Sha256::digest(&metadata_bytes).into();
    let actual_index_hash: [u8; 32] = if flags & FLAG_AUTHENTICATED_TABLES != 0 {
        let mut hasher = Sha256::new();
        hasher.update(&index_bytes);
        hasher.update(&stdout_table);
        hasher.update(&stderr_table);
        hasher.finalize().into()
    } else {
        Sha256::digest(&index_bytes).into()
    };
    if actual_metadata_hash != metadata_hash || actual_index_hash != index_hash {
        return Err("corrupt result: metadata/index checksum mismatch".into());
    }
    let mut metadata: Metadata = serde_json::from_slice(&metadata_bytes)
        .map_err(|e| format!("invalid result metadata: {e}"))?;
    let compatibility = match format {
        BlockFormat::V3 => 3,
        BlockFormat::V4 => Metadata::compatibility_version(
            metadata.cwd_native.as_ref(),
            metadata.drain_truncated,
            metadata.redirected_stream,
        ),
    };
    if metadata.compat_version != compatibility {
        return Err("unsupported metadata compatibility version".into());
    }
    let decode_table = match format {
        BlockFormat::V3 => decode_block_table_v3,
        BlockFormat::V4 => decode_block_table_v4,
    };
    let decode_lines = match format {
        BlockFormat::V3 => decode_line_index_v3,
        BlockFormat::V4 => decode_line_index_v4,
    };
    let stdout_blocks = decode_table(&stdout_table, metadata.stdout_bytes, stdout_length)?;
    let stderr_blocks = decode_table(&stderr_table, metadata.stderr_bytes, stderr_length)?;
    metadata.line_timeline =
        decode_lines(&index_bytes, metadata.stdout_bytes, metadata.stderr_bytes)?;
    validate_metadata(&metadata, metadata.stdout_bytes, metadata.stderr_bytes)?;
    if metadata.stdout_sha256 != util::hex(&stdout_hash)
        || metadata.stderr_sha256 != util::hex(&stderr_hash)
    {
        return Err("corrupt result: stream hashes disagree".into());
    }
    let stdout_offset = BLOCK_HEADER_BYTES
        + metadata_length
        + index_length
        + stdout_table_length
        + stderr_table_length;
    Ok(StoredResult {
        metadata,
        path: path.to_path_buf(),
        format_version: version,
        stdout_offset,
        stderr_offset: stdout_offset + stdout_length,
        stdout_hash: Some(stdout_hash),
        stderr_hash: Some(stderr_hash),
        stdout_blocks: Some(stdout_blocks.into()),
        stderr_blocks: Some(stderr_blocks.into()),
        live: None,
    })
}

pub(super) fn write_container(
    path: &Path,
    metadata: &Metadata,
    capture: &CaptureResult,
) -> Result<(), String> {
    if !metadata.line_timeline.is_empty() {
        return Err(
            "v4 container metadata must omit rows stored in the separate line index".into(),
        );
    }
    let metadata_bytes = serde_json::to_vec(metadata).map_err(|error| error.to_string())?;
    let line_index = encode_line_index_v4(&capture.timeline)?;
    if metadata_bytes.len() as u64 > MAX_METADATA_BYTES {
        return Err("capture metadata is too large to store safely".to_string());
    }
    if line_index.len() as u64 > MAX_INDEX_BYTES {
        return Err("capture line index is too large to store safely".to_string());
    }
    let metadata_hash: [u8; 32] = Sha256::digest(&metadata_bytes).into();
    let stdout_table_length = block_table_length(capture.stdout.length)?;
    let stderr_table_length = block_table_length(capture.stderr.length)?;
    let temporary = path.with_extension(format!("piractx.tmp-{}", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut output = options
        .open(&temporary)
        .map_err(|error| format!("create {}: {error}", temporary.display()))?;
    let result = (|| {
        write_zeros(&mut output, BLOCK_HEADER_BYTES)?;
        output
            .write_all(&metadata_bytes)
            .map_err(|error| error.to_string())?;
        output
            .write_all(&line_index)
            .map_err(|error| error.to_string())?;
        let stdout_table_offset = output.stream_position().map_err(|e| e.to_string())?;
        write_zeros(&mut output, stdout_table_length)?;
        let stderr_table_offset = output.stream_position().map_err(|e| e.to_string())?;
        write_zeros(&mut output, stderr_table_length)?;
        let (stdout_blocks, stdout_stored) = write_block_stream(&capture.stdout, &mut output)?;
        let (stderr_blocks, stderr_stored) = write_block_stream(&capture.stderr, &mut output)?;
        let stdout_table = encode_block_table_v4(&stdout_blocks);
        let stderr_table = encode_block_table_v4(&stderr_blocks);
        if stdout_table.len() as u64 != stdout_table_length
            || stderr_table.len() as u64 != stderr_table_length
        {
            return Err("block table length changed while storing capture".into());
        }
        output
            .seek(SeekFrom::Start(stdout_table_offset))
            .map_err(|e| e.to_string())?;
        output.write_all(&stdout_table).map_err(|e| e.to_string())?;
        output
            .seek(SeekFrom::Start(stderr_table_offset))
            .map_err(|e| e.to_string())?;
        output.write_all(&stderr_table).map_err(|e| e.to_string())?;
        let mut index_hasher = Sha256::new();
        index_hasher.update(&line_index);
        index_hasher.update(&stdout_table);
        index_hasher.update(&stderr_table);
        let line_index_hash: [u8; 32] = index_hasher.finalize().into();
        output.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        output.write_all(MAGIC_V4).map_err(|e| e.to_string())?;
        output
            .write_all(&FORMAT_VERSION.to_le_bytes())
            .map_err(|e| e.to_string())?;
        output
            .write_all(&FLAG_AUTHENTICATED_TABLES.to_le_bytes())
            .map_err(|e| e.to_string())?;
        for length in [
            metadata_bytes.len() as u64,
            line_index.len() as u64,
            stdout_table_length,
            stderr_table_length,
            stdout_stored,
            stderr_stored,
        ] {
            write_u64(&mut output, length)?;
        }
        for hash in [
            metadata_hash,
            line_index_hash,
            capture.stdout.sha256,
            capture.stderr.sha256,
        ] {
            output.write_all(&hash).map_err(|e| e.to_string())?;
        }
        output.sync_all().map_err(|error| error.to_string())?;
        drop(output);
        publish_immutable(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn write_zeros(output: &mut File, length: u64) -> Result<(), String> {
    let zeros = [0_u8; 8192];
    let mut remaining = length;
    while remaining > 0 {
        let count = usize::try_from(remaining.min(zeros.len() as u64)).unwrap();
        output
            .write_all(&zeros[..count])
            .map_err(|e| e.to_string())?;
        remaining -= count as u64;
    }
    Ok(())
}
fn write_u64(writer: &mut File, value: u64) -> Result<(), String> {
    writer
        .write_all(&value.to_le_bytes())
        .map_err(|error| error.to_string())
}

fn encode_line_index_v4(lines: &[crate::model::LineMeta]) -> Result<Vec<u8>, String> {
    if lines.len() > MAX_DECODED_LINES {
        return Err(format!("line index exceeds hard limit {MAX_DECODED_LINES}"));
    }
    let mut out = Vec::with_capacity(8 + lines.len().saturating_mul(17));
    out.extend_from_slice(&(lines.len() as u64).to_le_bytes());
    let mut previous = [0_u64; 2];
    for line in lines {
        let stream = match line.stream {
            StreamKind::Stdout => 0_u8,
            StreamKind::Stderr => 1_u8,
        };
        out.push(stream);
        let slot = stream as usize;
        let delta = line
            .offset
            .checked_sub(previous[slot])
            .ok_or("non-monotonic line offset")?;
        put_varint(&mut out, delta);
        put_varint(&mut out, line.length);
        put_varint(&mut out, zigzag_encode(line.score));
        previous[slot] = line.offset;
    }
    Ok(out)
}

fn decode_line_index_v3(
    bytes: &[u8],
    stdout: u64,
    stderr: u64,
) -> Result<Vec<crate::model::LineMeta>, String> {
    if bytes.len() < 8 {
        return Err("corrupt line index".into());
    }
    let count = u64::from_le_bytes(bytes[..8].try_into().unwrap());
    let count = usize::try_from(count).map_err(|_| "line index too large")?;
    let maximum_count = bytes.len().saturating_sub(8) / 3;
    if count > maximum_count {
        return Err("corrupt line index: impossible line count".into());
    }
    if count > MAX_DECODED_LINES {
        return Err("corrupt line index: too many lines".into());
    }
    let mut position = 8_usize;
    let mut previous = [0_u64; 2];
    let mut lines = Vec::with_capacity(count.min(1_000_000));
    for index in 0..count {
        let stream_byte = *bytes.get(position).ok_or("truncated line index")?;
        position += 1;
        let stream = match stream_byte {
            0 => StreamKind::Stdout,
            1 => StreamKind::Stderr,
            _ => return Err("invalid line-index stream".into()),
        };
        let slot = stream_byte as usize;
        let delta = get_varint(bytes, &mut position)?;
        let length = get_varint(bytes, &mut position)?;
        let offset = previous[slot]
            .checked_add(delta)
            .ok_or("line-index offset overflow")?;
        let section = if slot == 0 { stdout } else { stderr };
        if offset.checked_add(length).is_none_or(|end| end > section) {
            return Err("line index exceeds stream".into());
        }
        previous[slot] = offset;
        lines.push(crate::model::LineMeta {
            line: index + 1,
            stream,
            offset,
            length,
            score: 0,
            flags: 0,
        });
    }
    if position != bytes.len() {
        return Err("trailing bytes in line index".into());
    }
    Ok(lines)
}

fn decode_line_index_v4(
    bytes: &[u8],
    stdout: u64,
    stderr: u64,
) -> Result<Vec<crate::model::LineMeta>, String> {
    if bytes.len() < 8 {
        return Err("corrupt line index".into());
    }
    let count = usize::try_from(u64::from_le_bytes(bytes[..8].try_into().unwrap()))
        .map_err(|_| "line index too large")?;
    if count > MAX_DECODED_LINES || count > bytes.len().saturating_sub(8) / 4 {
        return Err("corrupt line index: impossible line count".into());
    }
    let mut position = 8_usize;
    let mut previous = [0_u64; 2];
    let mut lines = Vec::with_capacity(count);
    for index in 0..count {
        let stream_byte = *bytes.get(position).ok_or("truncated line index")?;
        position += 1;
        let stream = match stream_byte {
            0 => StreamKind::Stdout,
            1 => StreamKind::Stderr,
            _ => return Err("invalid line-index stream".into()),
        };
        let slot = stream_byte as usize;
        let delta = get_varint(bytes, &mut position)?;
        let length = get_varint(bytes, &mut position)?;
        let score = zigzag_decode(get_varint(bytes, &mut position)?);
        let offset = previous[slot]
            .checked_add(delta)
            .ok_or("line-index offset overflow")?;
        let section = if slot == 0 { stdout } else { stderr };
        if offset.checked_add(length).is_none_or(|end| end > section) {
            return Err("line index exceeds stream".into());
        }
        previous[slot] = offset;
        lines.push(crate::model::LineMeta {
            line: index + 1,
            stream,
            offset,
            length,
            score,
            flags: 0,
        });
    }
    if position != bytes.len() {
        return Err("trailing bytes in line index".into());
    }
    Ok(lines)
}

fn zigzag_encode(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn zigzag_decode(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}
fn get_varint(bytes: &[u8], position: &mut usize) -> Result<u64, String> {
    let mut value = 0_u64;
    for shift in (0..=63).step_by(7) {
        let byte = *bytes.get(*position).ok_or("truncated varint")?;
        *position += 1;
        if shift == 63 && byte > 1 {
            return Err("oversized varint".into());
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err("oversized varint".into())
}

fn block_table_length(logical_length: u64) -> Result<u64, String> {
    let count = logical_length.div_ceil(BLOCK_BYTES);
    let length = 8_u64
        .checked_add(
            count
                .checked_mul(V4_BLOCK_DESCRIPTOR_BYTES as u64)
                .ok_or("block table overflow")?,
        )
        .ok_or("block table overflow")?;
    if length > MAX_BLOCK_TABLE_BYTES {
        return Err("capture block table is too large to store safely".into());
    }
    Ok(length)
}

fn write_block_stream(
    spool: &crate::model::CapturedStream,
    output: &mut File,
) -> Result<(Vec<BlockDescriptor>, u64), String> {
    const BLOCK: usize = BLOCK_BYTES as usize;
    let mut input = spool.open()?;
    let mut descriptors = Vec::new();
    let mut logical = 0_u64;
    let mut payload = 0_u64;
    let mut buffer = vec![0_u8; BLOCK];
    loop {
        let count = input.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        let compressed = lz4_flex::block::compress(&buffer[..count]);
        let (codec, bytes) = if compressed.len() * 100 <= count * 95 {
            (1_u8, compressed)
        } else {
            (0_u8, buffer[..count].to_vec())
        };
        output.write_all(&bytes).map_err(|e| e.to_string())?;
        descriptors.push(BlockDescriptor {
            codec,
            logical_offset: logical,
            uncompressed_length: count as u64,
            stored_length: bytes.len() as u64,
            payload_offset: payload,
            content_sha256: Some(Sha256::digest(&buffer[..count]).into()),
        });
        logical += count as u64;
        payload += bytes.len() as u64;
    }
    Ok((descriptors, payload))
}
fn encode_block_table_v4(blocks: &[BlockDescriptor]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + blocks.len() * V4_BLOCK_DESCRIPTOR_BYTES);
    out.extend_from_slice(&(blocks.len() as u64).to_le_bytes());
    for b in blocks {
        out.push(b.codec);
        out.extend_from_slice(&[0; 7]);
        for v in [
            b.logical_offset,
            b.uncompressed_length,
            b.stored_length,
            b.payload_offset,
        ] {
            out.extend_from_slice(&v.to_le_bytes())
        }
        out.extend_from_slice(&b.content_sha256.unwrap_or([0_u8; 32]));
    }
    out
}
fn decode_block_table_v3(
    bytes: &[u8],
    logical_length: u64,
    payload_length: u64,
) -> Result<Vec<BlockDescriptor>, String> {
    if bytes.len() < 8 {
        return Err("corrupt block table".into());
    }
    let raw_count = u64::from_le_bytes(bytes[..8].try_into().unwrap());
    let count = usize::try_from(raw_count).map_err(|_| "block table too large")?;
    if bytes.len()
        != 8 + count
            .checked_mul(V3_BLOCK_DESCRIPTOR_BYTES)
            .ok_or("block table overflow")?
    {
        return Err("corrupt block table length".into());
    }
    let mut blocks = Vec::with_capacity(count);
    let mut p = 8;
    let mut logical = 0;
    let mut payload = 0;
    for _ in 0..count {
        let codec = bytes[p];
        if codec > 1 {
            return Err("unsupported block codec".into());
        }
        p += 8;
        let mut values = [0_u64; 4];
        for value in &mut values {
            *value = u64::from_le_bytes(bytes[p..p + 8].try_into().unwrap());
            p += 8
        }
        let b = BlockDescriptor {
            codec,
            logical_offset: values[0],
            uncompressed_length: values[1],
            stored_length: values[2],
            payload_offset: values[3],
            content_sha256: None,
        };
        if b.logical_offset != logical
            || b.payload_offset != payload
            || b.uncompressed_length == 0
            || b.uncompressed_length > BLOCK_BYTES
            || b.stored_length == 0
            || (b.codec == 0 && b.stored_length != b.uncompressed_length)
            || (b.codec == 1 && b.stored_length >= b.uncompressed_length)
        {
            return Err("non-contiguous block table".into());
        }
        logical = logical
            .checked_add(b.uncompressed_length)
            .ok_or("block overflow")?;
        payload = payload
            .checked_add(b.stored_length)
            .ok_or("block overflow")?;
        blocks.push(b)
    }
    if logical != logical_length || payload != payload_length {
        return Err("block table totals disagree".into());
    }
    Ok(blocks)
}

fn decode_block_table_v4(
    bytes: &[u8],
    logical_length: u64,
    payload_length: u64,
) -> Result<Vec<BlockDescriptor>, String> {
    if bytes.len() < 8 {
        return Err("corrupt block table".into());
    }
    let count = usize::try_from(u64::from_le_bytes(bytes[..8].try_into().unwrap()))
        .map_err(|_| "block table too large")?;
    if bytes.len()
        != 8 + count
            .checked_mul(V4_BLOCK_DESCRIPTOR_BYTES)
            .ok_or("block table overflow")?
    {
        return Err("corrupt block table length".into());
    }
    let mut blocks = Vec::with_capacity(count);
    let mut p = 8;
    let mut logical = 0_u64;
    let mut payload = 0_u64;
    for _ in 0..count {
        let codec = bytes[p];
        if codec > 1 {
            return Err("unsupported block codec".into());
        }
        p += 8;
        let mut values = [0_u64; 4];
        for value in &mut values {
            *value = u64::from_le_bytes(bytes[p..p + 8].try_into().unwrap());
            p += 8;
        }
        let content_sha256 = Some(bytes[p..p + 32].try_into().unwrap());
        p += 32;
        let block = BlockDescriptor {
            codec,
            logical_offset: values[0],
            uncompressed_length: values[1],
            stored_length: values[2],
            payload_offset: values[3],
            content_sha256,
        };
        if block.logical_offset != logical
            || block.payload_offset != payload
            || block.uncompressed_length == 0
            || block.uncompressed_length > BLOCK_BYTES
            || block.stored_length == 0
            || (block.codec == 0 && block.stored_length != block.uncompressed_length)
            || (block.codec == 1 && block.stored_length >= block.uncompressed_length)
        {
            return Err("non-contiguous block table".into());
        }
        logical = logical
            .checked_add(block.uncompressed_length)
            .ok_or("block overflow")?;
        payload = payload
            .checked_add(block.stored_length)
            .ok_or("block overflow")?;
        blocks.push(block);
    }
    if logical != logical_length || payload != payload_length {
        return Err("block table totals disagree".into());
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_index_rejects_impossible_count_and_oversized_varint() {
        let mut impossible = 2_u64.to_le_bytes().to_vec();
        impossible.extend_from_slice(&[0, 0, 1]);
        assert!(decode_line_index_v4(&impossible, 1, 0).is_err());

        let mut oversized = 1_u64.to_le_bytes().to_vec();
        oversized.push(0);
        oversized.extend_from_slice(&[0x80; 10]);
        oversized.push(0);
        assert!(decode_line_index_v4(&oversized, 1, 0).is_err());
    }

    #[test]
    fn varint_checks_terminal_bits_without_rejecting_in_range_encodings() {
        for terminal in [0, 1, 2, 0x7f, 0x80] {
            let mut bytes = vec![0x80; 9];
            bytes.push(terminal);
            let decoded = get_varint(&bytes, &mut 0);
            if terminal <= 1 {
                assert_eq!(decoded.unwrap(), u64::from(terminal) << 63);
            } else {
                assert_eq!(decoded.unwrap_err(), "oversized varint");
            }
        }
        let mut bytes = Vec::new();
        put_varint(&mut bytes, u64::MAX);
        assert_eq!(get_varint(&bytes, &mut 0).unwrap(), u64::MAX);
    }

    #[test]
    fn block_table_rejects_oversized_and_inconsistent_blocks() {
        let oversized = encode_block_table_v4(&[BlockDescriptor {
            codec: 0,
            logical_offset: 0,
            uncompressed_length: BLOCK_BYTES + 1,
            stored_length: BLOCK_BYTES + 1,
            payload_offset: 0,
            content_sha256: Some([0; 32]),
        }]);
        assert!(decode_block_table_v4(&oversized, BLOCK_BYTES + 1, BLOCK_BYTES + 1).is_err());

        let bad_raw = encode_block_table_v4(&[BlockDescriptor {
            codec: 0,
            logical_offset: 0,
            uncompressed_length: 8,
            stored_length: 4,
            payload_offset: 0,
            content_sha256: Some([0; 32]),
        }]);
        assert!(decode_block_table_v4(&bad_raw, 8, 4).is_err());
    }
}
