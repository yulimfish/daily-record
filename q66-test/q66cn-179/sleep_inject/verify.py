"""Verify Mirage Q66CN 4.100.179 algo_sleep uORB injection probe output."""
import array
import hashlib
import struct
import sys
import wave
from pathlib import Path

DONE_BYTES = 4 + 4 * 17
SEG_FULL_FRAMES = 131_050
SAMPLE_RATE = 16_000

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
        raise ValueError(f"{path.name}: PCM sample mismatch starting at {first}")
    return nframes


def verify(directory: Path) -> None:
    raw = (directory / "sleepinj_done.bin").read_bytes()
    if len(raw) != DONE_BYTES:
        raise ValueError(f"sleepinj_done.bin unexpected len {len(raw)}")
    if raw[:4] != b"SIJ1":
        raise ValueError(f"bad sleepinj_done.bin magic {raw[:4]!r}")

    (
        phase,
        elapsed_ms,
        prologue_ok,
        orb_adv_ok,
        orb_pub_sleep_ok,
        orb_pub_awake_ok,
        entered_sleep,
        sleep_status_on_pause,
        woke_up,
        awake_status_on_resume,
        paused_ticks,
        s1_segs,
        s1_frames,
        s1_end_reason,
        s2_frames,
        drain_err,
        last_sleep_status,
    ) = struct.unpack("<17I", raw[4:])

    if phase != 7 or drain_err != 0:
        raise ValueError(f"probe did not complete cleanly: phase={phase}, drain_err={drain_err}")
    if prologue_ok != 1 or orb_adv_ok != 1 or orb_pub_sleep_ok != 1 or orb_pub_awake_ok != 1:
        raise ValueError(
            f"uORB injection failed: prologue={prologue_ok}, adv={orb_adv_ok}, "
            f"pub_sleep={orb_pub_sleep_ok}, pub_awake={orb_pub_awake_ok}"
        )
    if entered_sleep != 1 or sleep_status_on_pause != 1:
        raise ValueError(
            f"EnteredSleep not observed via uORB: entered_sleep={entered_sleep}, status={sleep_status_on_pause}"
        )
    if woke_up != 1 or awake_status_on_resume != 3:
        raise ValueError(
            f"WokeUp not observed via uORB: woke_up={woke_up}, status={awake_status_on_resume}"
        )
    if paused_ticks < 70:
        raise ValueError(f"expected >= 70 paused ticks while sleeping, got {paused_ticks}")
    if s1_segs < 1 or s1_frames == 0 or s1_end_reason != 0:
        raise ValueError(
            f"Session 1 invalid: segs={s1_segs}, frames={s1_frames}, end_reason={s1_end_reason}"
        )
    if s2_frames == 0:
        raise ValueError("Session 2 did not capture frames after WokeUp")

    total_frames = 0
    for seg in range(1, s1_segs + 1):
        wav_path = directory / f"{seg}.wav"
        frames = check_wav(wav_path, total_frames)
        if seg < s1_segs and frames != SEG_FULL_FRAMES:
            raise ValueError(f"{wav_path.name}: expected {SEG_FULL_FRAMES} frames, got {frames}")
        total_frames += frames
    if total_frames != s1_frames:
        raise ValueError(f"total_frames {total_frames} != s1_frames {s1_frames}")

    for seq in range(1, s1_segs + 2):
        idx_raw = (directory / f"idx_{seq}.bin").read_bytes()
        if idx_raw[:4] != b"DRI2" or hashlib.sha256(idx_raw[:-32]).digest() != idx_raw[-32:]:
            raise ValueError(f"idx_{seq}.bin invalid")

    print(
        f"VERIFIED SLEEP_INJECT: uORB algo_sleep injected (adv={orb_adv_ok}, pub_sleep={orb_pub_sleep_ok}, "
        f"pub_awake={orb_pub_awake_ok}), EnteredSleep(Sleeping) paused {s1_segs} segs / {s1_frames} frames "
        f"(paused_ticks={paused_ticks}), WokeUp(Awake) resumed {s2_frames} frames, elapsed={elapsed_ms} ms"
    )


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
