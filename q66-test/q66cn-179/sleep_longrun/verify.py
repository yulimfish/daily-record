"""Verify Mirage Q66CN 4.100.179 screen-off long-run + sleep-detection acceptance output."""
import hashlib
import struct
import sys
import wave
from pathlib import Path

SEG_FULL_FRAMES = 131_050


def expected_pcm(first: int, count: int) -> bytes:
    return b"".join(struct.pack("<H", (first + i) % 65536) for i in range(count))


def check_wav(path: Path, first: int) -> int:
    with wave.open(str(path), "rb") as w:
        nch, sampwidth, rate, nframes = w.getparams()[:4]
        if (nch, sampwidth, rate) != (1, 2, 16000):
            raise ValueError(f"{path.name}: unexpected WAV params {(nch, sampwidth, rate)}")
        if path.stat().st_size != 44 + nframes * 2:
            raise ValueError(f"{path.name}: file size mismatch")
        pcm = w.readframes(nframes)
    if pcm != expected_pcm(first, nframes):
        raise ValueError(f"{path.name}: PCM sample mismatch against 16-bit counter starting at {first}")
    return nframes


def verify(directory: Path) -> None:
    names = {p.name for p in directory.iterdir()}
    for forbidden in ("open.tmp", "session.bin", "session.tmp"):
        if forbidden in names:
            raise ValueError(f"unexpected leftover file: {forbidden}")
    if "sleep_done.bin" not in names:
        raise ValueError("missing sleep_done.bin")

    raw = (directory / "sleep_done.bin").read_bytes()
    if len(raw) != 40:
        raise ValueError(f"sleep_done.bin unexpected len {len(raw)}")
    (
        magic,
        phase,
        init_status,
        sleep_status,
        wake_status,
        screen_off_ticks,
        screen_on_ticks,
        idx_segs,
        idx_frames,
        end_reason,
    ) = struct.unpack("<4sIIIIIIIII", raw)

    if magic != b"SLP1":
        raise ValueError(f"bad sleep_done.bin magic {magic!r}")
    if phase != 3:
        raise ValueError(f"expected final phase=3, got {phase}")
    if init_status not in (0, 3):
        raise ValueError(f"unexpected initial sleep status {init_status}")
    if sleep_status != 2 or wake_status != 3:
        raise ValueError(f"unexpected sleep/wake status ({sleep_status}, {wake_status})")
    if screen_off_ticks < 40:
        raise ValueError(f"expected >= 40 screen-off ticks (>= 2s), got {screen_off_ticks}")
    if idx_segs < 3 or end_reason != 0:
        raise ValueError(
            f"expected >= 3 segments and end_reason=0 (REASON_NORMAL), got segs={idx_segs} end={end_reason}"
        )

    total_frames = 0
    for s in range(1, idx_segs + 1):
        wav_path = directory / f"{s}.wav"
        if not wav_path.exists():
            raise ValueError(f"missing {wav_path.name}")
        nf = check_wav(wav_path, total_frames)
        if s < idx_segs and nf != SEG_FULL_FRAMES:
            raise ValueError(f"{wav_path.name}: expected full {SEG_FULL_FRAMES} frames, got {nf}")
        if s == idx_segs and nf == 0:
            raise ValueError(f"{wav_path.name}: final segment has 0 frames")
        total_frames += nf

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

    print(
        f"VERIFIED SLEEP+LONGRUN: {idx_segs - 1} full 256 KiB WAVs + sleep-sealed {idx_segs}.wav, "
        f"total {total_frames} continuous lossless PCM16 frames, "
        f"screen_off_ticks={screen_off_ticks}, screen_on_ticks={screen_on_ticks}, "
        f"sleep_status={init_status}->{sleep_status}->{wake_status}, "
        f"SegmentIndex ({idx_segs + 1} chained DRI2 records, end_reason={end_reason})"
    )


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
