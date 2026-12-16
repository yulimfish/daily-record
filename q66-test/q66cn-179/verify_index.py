"""Verify a single continuous Q66CN probe session against the recovered WAVs."""
import hashlib
from pathlib import Path
import struct

# Matches daily_record_core::segment_index, NORMAL through WRITE_ERROR.
VALID_REASONS = range(5)


def verify_index(directory: Path, segments: int, end_reason: int) -> None:
    prior = bytes(32)
    session = None
    first_frame = 0
    if end_reason not in VALID_REASONS or segments < 0:
        raise ValueError("invalid expected session bounds")
    wavs = {path.name for path in directory.glob('*.wav')}
    if len(wavs) != segments or any(f'{i}.wav' not in wavs for i in range(1, segments + 1)):
        raise ValueError("missing or unexpected WAV in continuous session")
    records = {path.name for path in directory.glob('idx_*.bin')}
    if len(records) != segments + 1 or any(f'idx_{i}.bin' not in records for i in range(1, segments + 2)):
        raise ValueError("missing or unexpected index record")
    for seq in range(1, segments + 2):
        path = directory / f"idx_{seq}.bin"
        raw = path.read_bytes()
        final = seq == segments + 1
        if len(raw) != (94 if final else 156) or raw[:4] != b"DRI2":
            raise ValueError(f"{path.name}: invalid DRI2 layout")
        if session is None:
            session = raw[4:20]
        if raw[4:20] != session or int.from_bytes(raw[20:28], 'little') != seq:
            raise ValueError(f"{path.name}: session or sequence mismatch")
        if raw[-64:-32] != prior or hashlib.sha256(raw[:-32]).digest() != raw[-32:]:
            raise ValueError(f"{path.name}: broken DRI2 hash chain")
        prior = raw[-32:]
        if final:
            if raw[28:30] != bytes((3, end_reason)):
                raise ValueError(f"{path.name}: incorrect End record")
            continue
        wav = (directory / f"{seq}.wav").read_bytes()
        frames = (len(wav) - 44) // 2
        # These probes seal ordinary segments normally, including before a
        # low-space End. Only a recovered final tail is marked interrupted.
        expected_reason = 1 if end_reason == 1 and seq == segments else 0
        if raw[91] != expected_reason:
            raise ValueError(f"{path.name}: unexpected segment reason {raw[91]}, expected {expected_reason}")
        if (frames <= 0 or len(wav) != 44 + frames * 2
                or struct.unpack_from('<BQQIHQ', raw, 28) != (1, first_frame, frames, 16000, 1, len(wav))
                or raw[59:91] != hashlib.sha256(wav).digest()):
            raise ValueError(f"{path.name}: segment does not match WAV")
        first_frame += frames
