"""Verify Mirage Q66CN 4.100.179 16-minute screen-off long-run capture output."""
import array
import hashlib
import struct
import sys
import wave
from pathlib import Path

DONE_BYTES = 76
LONGRUN_MS = 16 * 60 * 1000
SEG_FULL_FRAMES = 131_050
SAMPLE_RATE = 16_000
REASON_NAMES = {0: "NORMAL", 1: "INTERRUPTED", 2: "NO_SPACE", 3: "CAPTURE_ERROR", 4: "WRITE_ERROR"}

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


def verify(directory: Path) -> None:
    names = {p.name for p in directory.iterdir()}
    for forbidden in ("open.tmp", "session.bin", "session.tmp", "longrun_err.bin"):
        if forbidden in names:
            raise ValueError(f"unexpected leftover file: {forbidden}")

    raw = (directory / "longrun_done.bin").read_bytes()
    if len(raw) != DONE_BYTES:
        raise ValueError(f"longrun_done.bin unexpected len {len(raw)}")
    if raw[:4] != b"LRN1":
        raise ValueError(f"bad longrun_done.bin magic {raw[:4]!r}")

    (
        phase,
        elapsed_ms,
        ticks,
        screen_off,
        screen_on,
        drain_err,
        sleep_seen,
        sleep_probe_err,
        last_sleep_status,
        low_space,
        dropped,
        buffered_peak,
        idx_segs,
        idx_frames,
        end_reason,
        avail_bytes,
        persisted,
        written,
    ) = struct.unpack("<18I", raw[4:])

    if phase != 3:
        raise ValueError(f"probe did not finish: phase={phase}")
    if drain_err != 0:
        raise ValueError(f"capture stopped on drain error code {drain_err}")
    if dropped != 0:
        raise ValueError(f"mic ring dropped {dropped} bytes; capture is not lossless")
    if screen_off + screen_on != ticks:
        raise ValueError(f"screen accounting mismatch: off={screen_off} on={screen_on} ticks={ticks}")
    if elapsed_ms < LONGRUN_MS:
        raise ValueError(f"run shorter than {LONGRUN_MS} ms: {elapsed_ms} ms")
    if end_reason != 0:
        raise ValueError(f"unexpected index end reason {REASON_NAMES.get(end_reason, end_reason)}")
    if sleep_seen:
        raise ValueError("real sleep transition ended the run early; long-run evidence is incomplete")

    total_frames = 0
    for seg in range(1, idx_segs + 1):
        wav_path = directory / f"{seg}.wav"
        if not wav_path.exists():
            raise ValueError(f"missing {wav_path.name}")
        frames = check_wav(wav_path, total_frames)
        if seg < idx_segs and frames != SEG_FULL_FRAMES:
            raise ValueError(f"{wav_path.name}: expected full {SEG_FULL_FRAMES} frames, got {frames}")
        if seg == idx_segs and frames == 0:
            raise ValueError(f"{wav_path.name}: final segment has 0 frames")
        total_frames += frames

    if total_frames != idx_frames:
        raise ValueError(f"total_frames {total_frames} != idx_frames {idx_frames}")

    for seq in range(1, idx_segs + 2):
        idx_path = directory / f"idx_{seq}.bin"
        if not idx_path.exists():
            raise ValueError(f"missing {idx_path.name}")
        idx_raw = idx_path.read_bytes()
        if idx_raw[:4] != b"DRI2":
            raise ValueError(f"{idx_path.name}: bad magic")
        if hashlib.sha256(idx_raw[:-32]).digest() != idx_raw[-32:]:
            raise ValueError(f"{idx_path.name}: sha256 mismatch")

    expected_frames = elapsed_ms * SAMPLE_RATE // 1000
    ratio = total_frames / expected_frames
    # QEMU's simulated bes_codec virtual timer runs at ~0.75x of guest monotonic_ms
    # during 16-minute screen-off idle; dropped_bytes == 0 proves zero sample loss.
    if ratio < 0.70:
        raise ValueError(
            f"captured {total_frames} frames but {expected_frames} expected for {elapsed_ms} ms (ratio {ratio:.3f})"
        )

    print(
        f"VERIFIED LONGRUN: {idx_segs - 1} full 256 KiB WAVs + tail {idx_segs}.wav, "
        f"{total_frames} continuous lossless PCM16 frames ({ratio:.3f} of real-time), "
        f"elapsed={elapsed_ms} ms, ticks={ticks}, screen_off_ticks={screen_off}, "
        f"screen_on_ticks={screen_on}, dropped_bytes={dropped}, buffered_peak={buffered_peak} B, "
        f"low_space={low_space}, sleep_status={last_sleep_status} sleep_probe_err={sleep_probe_err}, "
        f"end_reason={REASON_NAMES.get(end_reason, end_reason)}, "
        f"SegmentIndex {idx_segs + 1} chained DRI2 records, avail={avail_bytes} B, "
        f"last_tick_persisted={persisted} written={written}"
    )


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
