"""Verify Mirage Q66CN 4.100.179 low-space acceptance output."""
import array
import hashlib
import struct
import sys
import wave
from pathlib import Path

DONE_BYTES = 92
RESERVE_BYTES = 8 * 1024 * 1024
SEGMENT_BUDGET_BYTES = 256 * 1024
LOW_SPACE_WARN_BYTES = 2 * 1024 * 1024
SEG_FULL_FRAMES = 131_050
SAMPLE_RATE = 16_000
REASON_NAMES = {0: "NORMAL", 1: "INTERRUPTED", 2: "NO_SPACE", 3: "CAPTURE_ERROR", 4: "WRITE_ERROR", 255: "MISSING"}

_period = array.array("H", range(65536))
if sys.byteorder != "little":
    _period.byteswap()
PERIOD_BYTES = _period.tobytes()


def expected_pcm(first: int, count: int) -> bytes:
    offset = (first % 65536) * 2
    rotated = PERIOD_BYTES[offset:] + PERIOD_BYTES[:offset]
    full, _ = divmod(count, 65536)
    return (rotated * (full + 1))[: count * 2]


def check_wav(path: Path, first: int) -> int:
    with wave.open(str(path), "rb") as w:
        nch, sampwidth, rate, nframes = w.getparams()[:4]
        if (nch, sampwidth, rate) != (1, 2, SAMPLE_RATE):
            raise ValueError(f"{path.name}: unexpected WAV params {(nch, sampwidth, rate)}")
        if path.stat().st_size != 44 + nframes * 2:
            raise ValueError(f"{path.name}: file size mismatch")
        pcm = w.readframes(nframes)
    if pcm != expected_pcm(first, nframes):
        raise ValueError(f"{path.name}: PCM sample mismatch against 16-bit counter starting at {first}")
    return nframes


def parse_listing(path: Path) -> dict:
    sizes = {}
    for line in path.read_text(errors="replace").splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[0].startswith("-"):
            sizes[parts[-1]] = int(parts[1])
    return sizes


def verify(directory: Path) -> None:
    raw = (directory / "lowspace_done.bin").read_bytes()
    if len(raw) != DONE_BYTES:
        raise ValueError(f"lowspace_done.bin unexpected len {len(raw)}")
    if raw[:4] != b"LSP1":
        raise ValueError(f"bad lowspace_done.bin magic {raw[:4]!r}")

    (
        phase,
        fill_files,
        fill_total,
        fill_ticks,
        avail_before,
        avail_after_fill,
        start_err,
        low_space,
        drain_err,
        finalize_ok,
        persisted,
        written,
        idx_segs,
        idx_frames,
        end_reason,
        open_tmp_left,
        session_left,
        restart_err,
        avail_final,
        ticks,
        elapsed_ms,
        buffered_peak,
    ) = struct.unpack("<22I", raw[4:])

    if phase != 3:
        raise ValueError(f"probe did not reach the capture phase: phase={phase} (4 = fill timeout)")
    if start_err != 0:
        raise ValueError(f"capture refused to start in the low-space band: start_err={start_err}")
    if low_space != 1:
        raise ValueError("low-space warning was not raised inside the warning band")
    net_after_fill = avail_after_fill - RESERVE_BYTES
    if not SEGMENT_BUDGET_BYTES <= net_after_fill <= LOW_SPACE_WARN_BYTES:
        raise ValueError(
            f"net budget after fill {net_after_fill} B outside [{SEGMENT_BUDGET_BYTES}, {LOW_SPACE_WARN_BYTES}]"
        )
    if drain_err != 2:
        raise ValueError(f"expected the recorder to stop with OutOfSpace (2), got {drain_err}")
    if restart_err != 102:
        raise ValueError(f"expected a new session to be refused with OutOfSpace (102), got {restart_err}")

    total_frames = 0
    for seg in range(1, idx_segs + 1):
        wav_path = directory / f"{seg}.wav"
        if not wav_path.exists():
            raise ValueError(f"missing {wav_path.name}")
        frames = check_wav(wav_path, total_frames)
        if seg < idx_segs and frames != SEG_FULL_FRAMES:
            raise ValueError(f"{wav_path.name}: expected full {SEG_FULL_FRAMES} frames, got {frames}")
        total_frames += frames
    if total_frames != idx_frames:
        raise ValueError(f"total_frames {total_frames} != idx_frames {idx_frames}")

    for seq in range(1, idx_segs + 2):
        idx_path = directory / f"idx_{seq}.bin"
        if not idx_path.exists():
            if seq == idx_segs + 1 and end_reason == 255:
                break  # no End record was appended; reported by the finalize check below
            raise ValueError(f"missing {idx_path.name}")
        idx_raw = idx_path.read_bytes()
        if idx_raw[:4] != b"DRI2":
            raise ValueError(f"{idx_path.name}: bad magic")
        if hashlib.sha256(idx_raw[:-32]).digest() != idx_raw[-32:]:
            raise ValueError(f"{idx_path.name}: sha256 mismatch")

    sizes = parse_listing(directory / "ls.txt")
    filler_sizes = {name: size for name, size in sizes.items() if name.startswith("fill_")}
    if len(filler_sizes) != fill_files:
        raise ValueError(f"filler files changed: listing has {len(filler_sizes)}, probe wrote {fill_files}")
    if sum(filler_sizes.values()) != fill_total:
        raise ValueError(
            f"filler bytes changed: listing has {sum(filler_sizes.values())}, probe wrote {fill_total}"
        )
    for name in filler_sizes:
        if name in {p.name for p in directory.iterdir()}:
            data = (directory / name).read_bytes()
            if any(b != 0xA5 for b in data):
                raise ValueError(f"{name}: filler content was modified")

    print(
        f"low-space run: filled {fill_total} B in {fill_files} files over {fill_ticks} ticks, "
        f"avail {avail_before} -> {avail_after_fill} B (net {net_after_fill} B), "
        f"warning={low_space}, stop={drain_err}, sealed {idx_segs} segments / {idx_frames} frames, "
        f"written_before_stop={written} persisted_before_stop={persisted}, "
        f"buffered_peak={buffered_peak} B, "
        f"open.tmp_left={open_tmp_left}, session.bin_left={session_left}, "
        f"end_reason={REASON_NAMES.get(end_reason, end_reason)}, finalize_ok={finalize_ok}, "
        f"restart={restart_err}, avail_final={avail_final} B, elapsed={elapsed_ms} ms"
    )

    if open_tmp_left != 0:
        raise ValueError(
            "accepted tail frames were left unsealed in open.tmp; DESIGN requires sealing accepted "
            "frames on a low-space stop"
        )
    if finalize_ok != 1 or end_reason == 255:
        raise ValueError(
            f"SegmentIndex was not closed after the low-space stop (finalize_ok={finalize_ok}, "
            f"end_reason={REASON_NAMES.get(end_reason, end_reason)})"
        )
    if session_left != 0:
        raise ValueError("session.bin was left behind after the low-space stop")

    print(
        f"VERIFIED LOWSPACE: warning raised at net {net_after_fill} B, capture stopped safely with "
        f"OutOfSpace, {idx_segs} sealed segments ({idx_frames} lossless frames), index closed with "
        f"{REASON_NAMES.get(end_reason, end_reason)}, new session refused, {fill_files} filler files intact"
    )


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
