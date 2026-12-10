"""Exercise the CLI reader using the v3 and v4 layouts, not a current writer."""
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile


def digest(data):
    return hashlib.sha256(data).digest()


def envelope(version, flags):
    out = b"legacy row\n"
    err = b"legacy error\n"
    metadata = json.dumps(dict(
        compat_version=version, stdout_bytes=len(out), stderr_bytes=len(err),
        total_bytes=len(out) + len(err), stdout_lines=1, stderr_lines=1, total_lines=2,
        stdout_sha256=digest(out).hex(), stderr_sha256=digest(err).hex()
    )).encode()
    # Stream, offset delta, length; v4 adds a zigzag-encoded score per row.
    # Encoded 7 = -4, encoded 4 = +2; their raw orders differ.
    rows = bytes([1, 0, len(err), 0, 0, len(out)]) if version == 3 else bytes([
        1, 0, len(err), 7, 0, 0, len(out), 4])
    index = struct.pack("<Q", 2) + rows

    def table(data):
        # One uncompressed block: codec + padding, logical offset, lengths, payload offset.
        n = len(data)
        descriptor = struct.pack("<QB7x4Q", 1, 0, 0, n, n, 0)
        return descriptor if version == 3 else descriptor + digest(data)

    ot, et = table(out), table(err)
    sections = (metadata, index, ot, et, out, err)
    header = f"PIRACTX{version}".encode() + struct.pack("<II6Q", version, flags, *map(len, sections))
    auth = digest(index + ot + et) if flags else digest(index)
    return header + digest(metadata) + auth + digest(out) + digest(err) + b"".join(sections)


def require(condition, detail):
    if not condition:
        raise AssertionError(detail)


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    record = root / "legacy.piractx"
    def read(mode, *args):
        return subprocess.run([sys.argv[1], mode, "--store-dir", str(root / "store"), str(record), *args],
                              cwd=root, capture_output=True, timeout=10)

    for version, flags in [(3, 0), (3, 1), (4, 1)]:
        record.write_bytes(envelope(version, flags))
        subprocess_result = read("verify")
        require(subprocess_result.returncode == 0, (version, flags, subprocess_result.stderr))
        for mode, args, expected in [
                ("raw", ["--stdout"], b"legacy row\n"),
                ("raw", ["--stderr"], b"legacy error\n"),
                ("range", ["1:2"], b"legacy error\nlegacy row\n")]:
            result = read(mode, *args)
            require((result.returncode, result.stdout, result.stderr) == (0, expected, b""),
                    (version, flags, mode, args, result))

        # Both rows match. V3 has no scores; v4 encodes -2 for stderr and +2 for stdout.
        ranked = read("search", "legacy", "--limit", "1")
        selected = b"L1 stderr: legacy error" if version == 3 else b"L2 stdout: legacy row"
        require(ranked.returncode == 0 and ranked.stderr == b"" and
                ranked.stdout.splitlines()[1:] == [selected], (version, flags, ranked))

    good = envelope(3, 1)
    current = envelope(4, 1)
    def replace(offset, field):
        return good[:offset] + field + good[offset + len(field):]
    for label, data, message in [
            ("version", replace(8, struct.pack("<I", 4)), b"unsupported pira_ctx format version 4"),
            ("v3 flags", replace(12, struct.pack("<I", 2)), b"unsupported PIRACTX3 flags"),
            ("trailing byte", good + b"x", b"inconsistent PIRACTX3 sections"),
            ("wrong digest scope", replace(96, envelope(3, 0)[96:128]), b"metadata/index checksum mismatch"),
            ("v4 requires authentication", b"PIRACTX4" + struct.pack("<II", 4, 0) + good[16:],
             b"unsupported PIRACTX4 flags"),
            ("v4 authenticated with unknown flag", envelope(4, 3), b"unsupported PIRACTX4 flags"),
            ("v4 wrong digest scope", current[:96] + envelope(4, 0)[96:128] + current[128:],
             b"metadata/index checksum mismatch")]:
        record.write_bytes(data)
        result = read("verify")
        require(result.returncode == 125 and result.stdout == b"" and message in result.stderr,
                (label, result))
