"""Verify Mirage Q66CN 4.100.179 real `algo_sleep` observation output (no injection)."""
import struct
import sys
from pathlib import Path

REPORT_BYTES = 160
SCAN_MS = 16 * 60 * 1000
STATUS_NAMES = {0: "Unknown", 1: "Sleeping", 2: "SleepingReal", 3: "Awake"}
PROBE_ERRORS = {0: "ok", 1: "UnsupportedTarget", 2: "FirmwareMismatch", 3: "InvalidState"}


def name(raw: int) -> str:
    return STATUS_NAMES.get(raw, f"raw={raw}")


def verify(path: Path) -> None:
    raw = path.read_bytes()
    if len(raw) != REPORT_BYTES:
        raise ValueError(f"{path.name}: expected {REPORT_BYTES} bytes, got {len(raw)}")
    if raw[:4] != b"SCN1":
        raise ValueError(f"{path.name}: bad magic {raw[:4]!r}")

    fields = struct.unpack("<39I", raw[4:])
    ticks, elapsed_ms, initial, last, probe_err, probe_errors, invalid_last = fields[0:7]
    counts = fields[7:11]
    transitions, screen_off, screen_on, finished = fields[11:15]
    log = [fields[15 + 3 * i:15 + 3 * i + 3] for i in range(8)]

    if sum(counts) + probe_errors != ticks:
        raise ValueError(f"tick accounting mismatch: counts={counts} errors={probe_errors} ticks={ticks}")
    if screen_off + screen_on != ticks:
        raise ValueError(f"screen accounting mismatch: off={screen_off} on={screen_on} ticks={ticks}")
    if probe_err != 0 or probe_errors != 0:
        raise ValueError(
            f"sleep reader refused {probe_errors} polls, last={PROBE_ERRORS.get(probe_err, probe_err)} "
            f"(invalid_state_raw={invalid_last})"
        )
    if finished != 1:
        raise ValueError(f"scan unfinished after {elapsed_ms} ms / {ticks} ticks")
    if elapsed_ms < SCAN_MS:
        raise ValueError(f"scan shorter than {SCAN_MS} ms: {elapsed_ms} ms")

    observed = ", ".join(f"{name(i)}={counts[i]}" for i in range(4) if counts[i])
    print(f"status ticks: {observed} (initial={name(initial)}, last={name(last)})")
    print(f"screen ticks: off={screen_off} on={screen_on}; polls={ticks} over {elapsed_ms} ms")
    for tick, before, after in log[:transitions]:
        if tick == 0 and before == 0 and after == 0:
            continue
        print(f"transition at tick {tick}: {name(before)} -> {name(after)}")

    if transitions == 0:
        print(
            f"NO REAL algo_sleep TRANSITION OBSERVED: status stayed {name(last)} for {elapsed_ms} ms "
            "without injection"
        )
    else:
        print(f"REAL algo_sleep TRANSITIONS OBSERVED: {transitions}")
    print(
        f"VERIFIED SLEEPSCAN: {ticks} polls, {elapsed_ms} ms, transitions={transitions}, "
        f"screen_off_ticks={screen_off}, screen_on_ticks={screen_on}"
    )


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
