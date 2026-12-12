"""Verify end-to-end live simulated-mic capture, 256 KiB sealing, SegmentIndex, and SIGKILL recovery."""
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
    if "e2e_done.bin" not in names:
        raise ValueError("missing e2e_done.bin")

    done = (directory / "e2e_done.bin").read_bytes()
    if len(done) != 36:
        raise ValueError(f"e2e_done.bin unexpected len {len(done)}")
    magic, kind, seg, rec_frames, disc, idx_segs, idx_frames, end_reason, avail_kb = struct.unpack(
        "<4sIIIIIIII", done
    )
    if magic != b"E2E1":
        raise ValueError(f"bad e2e_done.bin magic {magic!r}")
    if kind != 1 or seg < 2 or rec_frames == 0:
        raise ValueError(f"unexpected recovery summary: kind={kind} seg={seg} rec_frames={rec_frames} disc={disc}")
    if idx_segs != seg or end_reason != 1:
        raise ValueError(f"unexpected SegmentIndex summary: segs={idx_segs} end={end_reason} expected seg={seg}")
    if avail_kb == 0:
        raise ValueError("statfs avail_kb was 0")

    total_frames = 0
    for s in range(1, seg + 1):
        wav_path = directory / f"{s}.wav"
        if not wav_path.exists():
            raise ValueError(f"missing {wav_path.name}")
        nf = check_wav(wav_path, total_frames)
        if s < seg and nf != SEG_FULL_FRAMES:
            raise ValueError(f"{wav_path.name}: expected full {SEG_FULL_FRAMES} frames, got {nf}")
        if s == seg and nf != rec_frames:
            raise ValueError(f"{wav_path.name}: expected recovered {rec_frames} frames, got {nf}")
        total_frames += nf

    if total_frames != idx_frames:
        raise ValueError(f"total_frames {total_frames} != idx_frames {idx_frames}")

    # Verify all SegmentIndex records (1..=seg + End record seg+1)
    for seq in range(1, seg + 2):
        idx_path = directory / f"idx_{seq}.bin"
        if not idx_path.exists():
            raise ValueError(f"missing {idx_path.name}")
        raw = idx_path.read_bytes()
        if raw[:4] != b"DRI2":
            raise ValueError(f"{idx_path.name}: bad magic")
        if hashlib.sha256(raw[:-32]).digest() != raw[-32:]:
            raise ValueError(f"{idx_path.name}: sha256 mismatch")

    print(
        f"VERIFIED E2E: {seg - 1} full 256 KiB WAVs + post-SIGKILL recovered {seg}.wav ({rec_frames} frames, "
        f"discarded {disc} B), total {total_frames} continuous lossless PCM16 frames, "
        f"SegmentIndex ({seg + 1} chained DRI2 records, end_reason={end_reason}), statfs avail={avail_kb} KiB"
    )


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
