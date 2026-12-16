#!/usr/bin/env python3
"""End-to-end Mirage Q66CN 4.100.179 verification for production daily_record.ko:
1. Build & install unmodified production daily_record.ko (--features device via band11_smoke.py).
2. UI visual & interactive test (212x520): ui_idle.png, ui_toggles.png, Record ~11s -> ui_recording.png -> Stop.
   Verify 1.wav (valid WAV + PCM), idx_1.bin (DRI2 + SHA-256), seg_times.bin (real timestamp).
3. Multi-session rotation test: Record a 2nd time without deleting session 1 -> Stop.
   Verify archived session 1 (a1_1.wav, a1_idx_1.bin, a1_times.bin) + active session 2 coexist.
4. config.bin persistence across reboot: toggle Sleep[Exp] ON -> verify 16B DRC1 config.bin ->
   reboot & reload -> verify config.bin survives & UI shows Sleep[Exp]: ON (ui_config_persisted.png).
5. Anti-brick corrupt-files startup chaos test: inject corrupt config.bin, garbage session.bin,
   truncated 17B open.tmp, stale idx_99.tmp -> reboot & activate -> verify zero panic/boot-loop,
    clean UI launch (ui_post_chaos.png), and Record -> Stop succeeds cleanly.
6–7. Reboot with a valid DRS1 checkpoint and a damaged renamed WAV or oversized
    index. Verify quarantine, preservation of prior audio and explicit restart.
8. Reboot with different audio in open.tmp and the published WAV. Preserve both
   and verify the recovered segment, interrupted End and next recording.
9. Shut down Mirage while recording, without tapping Stop. Check that the next
   boot recovers the exact checkpointed samples and leaves recording idle.
"""
from __future__ import annotations

import argparse
import datetime
import hashlib
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import zlib

SCRIPT_DIR = Path(__file__).resolve().parent
OUT_DIR = SCRIPT_DIR
REPO = SCRIPT_DIR.parents[2]
BUILD = REPO / "build"
RUN179 = (BUILD / "run179").resolve(strict=True)
MIRAGE = Path("/Volumes/Yulimfish/Mirage")
CTL_BIN = MIRAGE / "Packages/MirageKit/.build/debug/miragectl"
BRIDGE_BIN = BUILD / "mirage-bridge/AstroBoxBridge/target/smoke"
PACKAGER_BIN = BUILD / "Facetory/rust/target/debug/examples/package_lua_watchface"
FW_NAME = "miwear.watch.q66cn_v4.100.179_full_a93678a9"
FW_SRC = REPO / "q66-test/q66cn-179/library/Firmwares" / FW_NAME

WORK_ROOT = Path(os.environ.get("Q66_TEST_TMP_ROOT", Path(tempfile.gettempdir()) / "opencode" / "q66-test"))
WORK = WORK_ROOT / "not-started"
CARGO_TARGET = WORK / "cargo-target"
DEVICE = f"Daily-Q66-AntiBrick-{os.getpid()}"

sys.path.insert(0, str(RUN179 / "canopus/scripts/emu"))
sys.path.insert(0, str(SCRIPT_DIR.parent))
from emu_config import wake_panel  # noqa: E402
from ui_pages import png_rows  # noqa: E402
from verify_index import verify_index  # noqa: E402


class Logger:
    def __init__(self, path: Path):
        self.path = path
        self.lines: list[str] = []

    def log(self, msg: str = "") -> None:
        ts = datetime.datetime.now().strftime("%H:%M:%S")
        line = f"[{ts}] {msg}" if msg else ""
        print(line, flush=True)
        self.lines.append(line)

    def flush_file(self) -> None:
        self.path.write_text("\n".join(self.lines) + "\n", encoding="utf-8")


def make_env() -> dict[str, str]:
    lib = WORK / "lib"
    tmp = WORK / "tmp"
    WORK.mkdir(parents=True, exist_ok=True)
    lib.mkdir(parents=True, exist_ok=True)
    tmp.mkdir(parents=True, exist_ok=True)
    CARGO_TARGET.mkdir(parents=True, exist_ok=True)
    for d in ("Devices", "Downloads", "Profiles", "Firmwares"):
        (lib / d).mkdir(exist_ok=True)

    env = dict(
        os.environ,
        MIRAGE_ROOT=str(MIRAGE),
        MIRAGECTL=str(CTL_BIN),
        MIRAGE_LIBRARY=str(lib),
        TMPDIR=str(tmp),
        MIRAGE_QEMU=str(MIRAGE / "External/qemu-miwear/build/qemu-system-arm"),
        FACETORY_PACKAGER=str(PACKAGER_BIN),
        MAB_SMOKE=str(BRIDGE_BIN),
        CARGO_HOME=str(BUILD / "cargo-home"),
        RUSTUP_HOME=str(BUILD / "rustup-home"),
        CARGO_TARGET_DIR=str(CARGO_TARGET),
        CANOPUS_ROOT=str(RUN179 / "canopus"),
        CANOPUS_SMOKE_DEVICE=DEVICE,
        CARGO_NET_OFFLINE="true",
        PATH="/opt/homebrew/opt/llvm/bin:" + os.environ["PATH"],
    )

    fw_dst = lib / "Firmwares" / FW_NAME
    if not fw_dst.exists():
        # Try symlink first to conserve /tmp disk space; fall back to copy if miragectl ignores symlinks.
        fw_dst.symlink_to(FW_SRC)
        r = subprocess.run([str(CTL_BIN), "firmware", "list"], env=env, capture_output=True, text=True)
        if FW_NAME not in (r.stdout or ""):
            fw_dst.unlink()
            shutil.copytree(FW_SRC, fw_dst)
    return env


def ctl(env: dict[str, str], *args: object, check: bool = True, timeout: int = 120) -> str:
    r = subprocess.run(
        [str(CTL_BIN), *map(str, args)],
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if check and r.returncode != 0:
        raise RuntimeError(f"miragectl {' '.join(map(str, args))}: {r.stderr or r.stdout}")
    return r.stdout


def ctl_bytes(env: dict[str, str], *args: object, timeout: int = 120) -> bytes:
    r = subprocess.run(
        [str(CTL_BIN), *map(str, args)],
        env=env,
        capture_output=True,
        timeout=timeout,
    )
    if r.returncode != 0:
        raise RuntimeError(
            f"miragectl {' '.join(map(str, args))}: "
            f"{(r.stderr or r.stdout).decode('utf-8', errors='replace')}"
        )
    return r.stdout


def run_bridge(env: dict[str, str], port: str, key: str, addr: str, state: Path, *methods: str) -> str:
    r = subprocess.run(
        [str(BRIDGE_BIN), str(port), key, str(state), *methods],
        env=dict(env, MAB_BAND=addr),
        capture_output=True,
        text=True,
        timeout=180,
    )
    out = (r.stdout or "") + (r.stderr or "")
    if r.returncode != 0 or '"ok":false' in out:
        raise RuntimeError(f"Bridge request failed (exit {r.returncode})")
    return out


def stage_production_daily_record() -> Path:
    stage = WORK / "stage"
    stage.mkdir(parents=True)
    shutil.copytree(REPO / "daily_record/src", stage / "src")
    cargo_toml = (REPO / "daily_record/Cargo.toml").read_text(encoding="utf-8")
    cargo_toml = cargo_toml.replace(
        'daily-record-core = { path = ".." }',
        f'daily-record-core = {{ path = "{REPO}" }}',
    )
    cargo_toml = cargo_toml.replace(
        "../build/Aeris-UI/crates/aeris-ui",
        f"{REPO}/build/Aeris-UI/crates/aeris-ui",
    )
    (stage / "Cargo.toml").write_text(cargo_toml, encoding="utf-8")
    shutil.copy2(REPO / "daily_record/Cargo.lock", stage / "Cargo.lock")
    shutil.copy2(REPO / "daily_record/Canopus-179.toml", stage / "Canopus.toml")
    return stage


def installer_page(path: Path) -> str | None:
    rows, bpp = png_rows(path)

    def rgb(x: int, y: int) -> tuple[int, int, int]:
        p = rows[y][x * bpp : x * bpp + 3]
        return p[0], p[1], p[2]

    if min(rgb(20, 100)) > 60 and min(rgb(20, 237)) > 20 and max(rgb(20, 275)) < 10:
        return "ready"
    if min(rgb(106, 275)) > 8:
        for y in range(80, 400, 3):
            red, _, blue = rgb(20, y)
            if blue > 150 and blue > red + 60:
                return "log"
    return None


def start_installer(env: dict[str, str], shot: Path) -> None:
    for attempt in range(5):
        ctl(env, "screenshot", DEVICE, shot)
        page = installer_page(shot)
        if page == "log":
            return
        if page == "ready":
            ctl(env, "tap", DEVICE, 106, 237)
            return
        if attempt == 0:
            ctl(env, "tap", DEVICE, 106, 260)
        elif attempt < 4:
            ctl(env, "swipe", DEVICE, 5, 260, 202, 260, 300)
        else:
            break
        time.sleep(1.5)
    raise RuntimeError(f"Installer watchface not visible: {shot}")


def boot_and_reload(env: dict[str, str], abstate: Path, logger: Logger, label: str) -> None:
    logger.log(f"[{label}] Booting {DEVICE} (--no-shell)...")
    ctl(env, "boot", DEVICE, "--no-shell")
    time.sleep(60)
    info = ctl(env, "info", DEVICE)
    addr = [l.split()[-1] for l in info.splitlines() if l.startswith("bt addr")][0]
    key = [l.split()[-1] for l in info.splitlines() if l.startswith("bound")][0]
    port = [l for l in ctl(env, "list").splitlines() if DEVICE in l][0].split("BT :")[1].rstrip(")")
    logger.log(f"[{label}] Device booted, loading Supervisor...")
    run_bridge(env, port, key, addr, abstate, 'setWatchface={"id":"000000000031"}')
    time.sleep(8)
    start_installer(env, WORK / f"installer-{label}.png")
    for _ in range(9):
        time.sleep(2.5)
        ctl(env, "tap", DEVICE, 106, 30)
    logger.log(f"[{label}] Switching to e2e activation face (000000000032)...")
    run_bridge(env, port, key, addr, abstate, 'setWatchface={"id":"000000000032"}')
    for _ in range(4):
        time.sleep(2.0)
        ctl(env, "tap", DEVICE, 106, 20)


def pixel_rgb(path: Path, x: int, y: int) -> tuple[int, int, int]:
    rows, bpp = png_rows(path)
    p = rows[y][x * bpp : x * bpp + 3]
    return p[0], p[1], p[2]


def has_green_band(path: Path, x: int, y_min: int, y_max: int) -> tuple[bool, tuple[int, int, int]]:
    best = (0, 0, 0)
    for y in range(y_min, y_max + 1, 2):
        c = pixel_rgb(path, x, y)
        if (c[1] - c[0]) > (best[1] - best[0]):
            best = c
    return (best[1] > 100 and best[1] > best[0] + 30), best


def is_screen_black(path: Path) -> bool:
    for x, y in ((106, 100), (106, 260), (106, 400), (40, 200), (170, 320)):
        if max(pixel_rgb(path, x, y)) > 5:
            return False
    return True


def ensure_awake(env: dict[str, str], logger: Logger, label: str) -> None:
    os.environ["MIRAGE_LIBRARY"] = env["MIRAGE_LIBRARY"]
    probe = WORK / f"awake-{label}.png"
    ctl(env, "screenshot", DEVICE, probe)
    if not is_screen_black(probe):
        return
    logger.log(f"[{label}] Screen is asleep; waking panel via QMP double-tap...")
    wake_panel(DEVICE)
    time.sleep(1.0)
    ctl(env, "screenshot", DEVICE, probe)
    if is_screen_black(probe):
        ctl(env, "button", DEVICE, "home", check=False)
        time.sleep(1.5)


def is_daily_record_screen(path: Path) -> bool:
    """Checks that the screen shows Daily Record's dark card (0x1C1C1E) and Record/Stop button."""
    card_bg = pixel_rgb(path, 160, 140)
    btn_bg = pixel_rgb(path, 106, 318)
    # Banner/card background is rgb(24, 28, 33) (RGB565 0x1C1C1E); primary button is blue (Accent) or red (Error).
    card_ok = 15 <= card_bg[0] <= 45 and 15 <= card_bg[1] <= 45 and 15 <= card_bg[2] <= 50
    btn_colored = max(btn_bg) > 120 and (btn_bg[2] > btn_bg[0] + 40 or btn_bg[0] > btn_bg[2] + 40)
    return card_ok and btn_colored


def open_daily_record_ui(env: dict[str, str], logger: Logger, label: str) -> None:
    """Opens app launcher, scrolls to the bottom, and taps Daily Record."""
    for attempt in range(3):
        ensure_awake(env, logger, f"{label}-{attempt}")
        ctl(env, "tap", DEVICE, 106, 20)
        time.sleep(1.0)
        # Swipe up from bottom to open app launcher
        ctl(env, "swipe", DEVICE, 106, 500, 106, 100, 250)
        time.sleep(2.5)
        for _ in range(25):
            ctl(env, "swipe", DEVICE, 106, 450, 106, 80, 200)
            time.sleep(0.4)
        time.sleep(0.5)
        launcher_shot = WORK / f"launcher-{label}-{attempt}.png"
        ctl(env, "screenshot", DEVICE, launcher_shot)
        # On Q66CN 4.100.179, at bottom of launcher Daily Record icon is centered at (106, 80) above 更多 (y~270).
        ctl(env, "tap", DEVICE, 106, 80)
        time.sleep(2.0)
        probe = WORK / f"ui-probe-{label}-{attempt}.png"
        ctl(env, "screenshot", DEVICE, probe)
        if is_daily_record_screen(probe):
            logger.log(f"[{label}] Daily Record UI opened cleanly (attempt {attempt + 1}).")
            return
        logger.log(
            f"[{label}] UI check attempt {attempt + 1} did not match Daily Record "
            f"(card={pixel_rgb(probe, 160, 140)}, btn={pixel_rgb(probe, 106, 318)}); retrying..."
        )
        # Return to watchface via back swipe
        ctl(env, "swipe", DEVICE, 5, 260, 202, 260, 300)
        time.sleep(1.5)
    raise RuntimeError(f"[{label}] Failed to open Daily Record UI after 3 attempts")


def scroll_ui_down(env: dict[str, str]) -> None:
    ctl(env, "swipe", DEVICE, 106, 450, 106, 150, 300)
    time.sleep(0.7)
    ctl(env, "swipe", DEVICE, 106, 450, 106, 150, 300)
    time.sleep(0.8)


def scroll_ui_up(env: dict[str, str]) -> None:
    ctl(env, "swipe", DEVICE, 106, 150, 106, 450, 300)
    time.sleep(0.7)
    ctl(env, "swipe", DEVICE, 106, 150, 106, 450, 300)
    time.sleep(0.8)


def fs_ls_dict(env: dict[str, str], path: str) -> dict[str, int]:
    out = ctl(env, "fs", "ls", DEVICE, "nand_data", path)
    entries: dict[str, int] = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[1].isdigit():
            entries[parts[2]] = int(parts[1])
    return entries


def validate_wav(raw: bytes, label: str) -> tuple[int, str]:
    assert len(raw) > 44, f"{label}: WAV too short ({len(raw)} B)"
    assert raw[0:4] == b"RIFF", f"{label}: bad RIFF magic {raw[0:4]!r}"
    riff_sz = struct.unpack("<I", raw[4:8])[0]
    assert riff_sz == len(raw) - 8, f"{label}: RIFF size mismatch ({riff_sz} vs {len(raw) - 8})"
    assert raw[8:12] == b"WAVE", f"{label}: bad WAVE magic {raw[8:12]!r}"
    assert raw[12:16] == b"fmt ", f"{label}: bad fmt chunk {raw[12:16]!r}"
    fmt_sz, audio_fmt, channels, sr, byte_rate, block_align, bps = struct.unpack("<IHHIIHH", raw[16:36])
    assert fmt_sz == 16 and audio_fmt == 1, f"{label}: unexpected fmt ({fmt_sz}, {audio_fmt})"
    assert channels == 1 and sr == 16000 and bps == 16, f"{label}: unexpected PCM params ({channels}ch, {sr}Hz, {bps}bit)"
    assert byte_rate == 32000 and block_align == 2, f"{label}: unexpected rates ({byte_rate}, {block_align})"
    assert raw[36:40] == b"data", f"{label}: bad data chunk {raw[36:40]!r}"
    data_sz = struct.unpack("<I", raw[40:44])[0]
    assert data_sz == len(raw) - 44, f"{label}: data size mismatch ({data_sz} vs {len(raw) - 44})"
    assert data_sz > 0 and data_sz % 2 == 0, f"{label}: invalid PCM byte length {data_sz}"
    sha = hashlib.sha256(raw).hexdigest()
    return data_sz // 2, sha


def validate_dri2_segment(raw: bytes, expected_wav_len: int, expected_wav_sha: str, label: str) -> dict:
    assert len(raw) == 156, f"{label}: expected 156 B DRI2 segment, got {len(raw)}"
    assert raw[0:4] == b"DRI2", f"{label}: bad DRI2 magic {raw[0:4]!r}"
    sid = raw[4:20]
    seq = struct.unpack("<Q", raw[20:28])[0]
    kind = raw[28]
    assert kind == 1, f"{label}: expected KIND_SEGMENT=1, got {kind}"
    first_frame, frames, sr, ch, byte_len = struct.unpack("<QQIHQ", raw[29:59])
    wav_sha = raw[59:91].hex()
    reason = raw[91]
    assert reason in range(5) and frames * 2 + 44 == expected_wav_len, f"{label}: invalid reason or frames"
    record_hash = raw[124:156]
    calc_hash = hashlib.sha256(raw[0:124]).digest()
    assert record_hash == calc_hash, f"{label}: DRI2 record_hash mismatch"
    assert byte_len == expected_wav_len, f"{label}: DRI2 bytes mismatch ({byte_len} vs {expected_wav_len})"
    assert wav_sha == expected_wav_sha, f"{label}: DRI2 sha256 mismatch ({wav_sha} vs {expected_wav_sha})"
    assert sr == 16000 and ch == 1, f"{label}: unexpected sr/ch ({sr}/{ch})"
    return {
        "session_id": sid.hex(),
        "seq": seq,
        "first_frame": first_frame,
        "frames": frames,
        "bytes": byte_len,
        "reason": reason,
    }


def validate_seg_times(raw: bytes, label: str) -> list[tuple[int, int]]:
    assert len(raw) > 0 and len(raw) % 12 == 0, f"{label}: invalid seg_times size {len(raw)}"
    out = []
    for off in range(0, len(raw), 12):
        seg, epoch_ms = struct.unpack("<IQ", raw[off : off + 12])
        assert seg >= 1, f"{label}: invalid seg={seg}"
        assert epoch_ms > 0, f"{label}: epoch_ms is 0 for seg={seg}"
        out.append((seg, epoch_ms))
    return out


def validate_config_bin(raw: bytes, expected_sleep: bool, expected_autofree: bool, label: str) -> dict:
    assert len(raw) == 16, f"{label}: expected 16 B config.bin, got {len(raw)}"
    assert raw[0:4] == b"DRC1", f"{label}: bad config magic {raw[0:4]!r}"
    assert raw[4] == 1, f"{label}: unexpected config version {raw[4]}"
    assert raw[6:12] == b"\x00" * 6, f"{label}: non-zero reserved bytes {raw[6:12]!r}"
    stored_crc = struct.unpack("<I", raw[12:16])[0]
    calc_crc = zlib.crc32(raw[0:12]) & 0xFFFFFFFF
    assert stored_crc == calc_crc, f"{label}: CRC mismatch ({stored_crc:#x} vs {calc_crc:#x})"
    flags = raw[5]
    # Newly written settings must match the entire byte, including opt-in.
    expected_flags = int(expected_sleep) | (0x06 if expected_autofree else 0)
    assert flags == expected_flags, f"{label}: flags={flags:#04x}, expected {expected_flags:#04x}"
    sleep_on = bool(flags & 1)
    autofree_on = (flags & 0x06) == 0x06
    return {"magic": "DRC1", "version": raw[4], "flags": flags, "sleep": sleep_on, "autofree": autofree_on}


def recovery_banner(shot: Path) -> bytes:
    # Only the subtitle in the non-scrolled 212x520 view, excluding dynamic stats.
    rows, bpp = png_rows(shot)
    assert len(rows) == 520 and len(rows[0]) == 212 * bpp
    return b''.join(row[18 * bpp:194 * bpp] for row in rows[122:146])


def verify_session(env, names, prefix, logger, *, end_reason=0):
    root = '/canopus/m.daily_record'
    directory = WORK / 'readback' / (prefix or ('interrupted' if end_reason else 'active'))
    directory.mkdir(parents=True)
    for name in names:
        if not name.startswith(prefix):
            continue
        local = name[len(prefix):]
        if not re.fullmatch(r'\d+\.wav|idx_\d+\.bin', local):
            continue
        raw = ctl_bytes(env, 'fs', 'get', DEVICE, 'nand_data', f'{root}/{name}')
        assert len(raw) == names[name], f'{name}: short read'
        (directory / local).write_bytes(raw)
    count = len(list(directory.glob('*.wav')))
    assert count > 0, f'{prefix}: missing recorded audio'
    verify_index(directory, count, end_reason)
    offset = 0
    for seq in range(1, count + 1):
        raw = (directory / f'{seq}.wav').read_bytes()
        frames, _ = validate_wav(raw, f'{prefix}{seq}.wav')
        assert all(v == i % 65536 for i, (v,) in enumerate(struct.iter_unpack('<H', raw[44:]), offset)), f'{prefix}{seq}.wav: PCM discontinuity'
        offset += frames
    logger.log(f'Checked {directory.name}: {count} WAVs, {offset} continuous frames, End={end_reason}.')
    return directory


def verify_checkpoint_faults(env, abstate, logger, previous_wav, previous_idx):
    # Only mutate the disposable device created by this invocation, while stopped.
    assert Path(env['MIRAGE_LIBRARY']).resolve() == (WORK / 'lib').resolve()
    root = '/canopus/m.daily_record'

    def get(name):
        return ctl_bytes(env, 'fs', 'get', DEVICE, 'nand_data', f'{root}/{name}')

    def put(name, data):
        path = WORK / 'chaos_payloads' / name
        path.write_bytes(data)
        ctl(env, 'fs', 'put', DEVICE, 'nand_data', path, f'{root}/{name}')
        assert get(name) == data, f'Fault injection failed for {name}'

    for step, fault in [(6, 'short-wav'), (7, 'oversized-index'), (8, 'conflicting-wav')]:
        names = fs_ls_dict(env, root)
        assert names.get('idx_2.bin') == 94 and '2.wav' not in names
        assert 'open.tmp' not in names and 'session.bin' not in names
        assert get('1.wav') == previous_wav and get('idx_1.bin') == previous_idx
        end = get('idx_2.bin')
        assert end[28:30] == bytes([3, 0]) and end[30:62] == previous_idx[-32:]
        assert hashlib.sha256(end[:-32]).digest() == end[-32:]
        (WORK / f'{fault}-original-end.bin').write_bytes(end)
        frames = (len(previous_wav) - 44) // 2
        prefix = struct.pack('<4s16sIQQIH2x', b'DRS1', previous_idx[4:20], 2, frames, 4, 16000, 1)
        checkpoint = prefix + hashlib.sha256(prefix).digest()
        ctl(env, 'fs', 'rm', DEVICE, 'nand_data', f'{root}/idx_2.bin')
        put('session.bin', checkpoint)
        if step == 6:
            tail = previous_wav[:17]
            put('2.wav', tail)
        elif step == 7:
            tail = previous_wav[:48]
            put('open.tmp', tail)
            put('idx_2.bin', bytes(513))
        else:
            # Two valid PCM16 frames continue the preceding simulated ramp.
            source = struct.pack('<HH', frames % 65536, (frames + 1) % 65536)
            put('open.tmp', bytes(44) + source)
            header = bytearray(previous_wav[:44])
            struct.pack_into('<I', header, 4, 40)
            struct.pack_into('<I', header, 40, 4)
            expected = bytes(header) + source
            tail = expected[:-1] + bytes([expected[-1] ^ 1])
            put('2.wav', tail)

        boot_and_reload(env, abstate, logger, fault)
        open_daily_record_ui(env, logger, fault)
        initial = OUT_DIR / f'{fault}-initial.png'
        ctl(env, 'screenshot', DEVICE, initial)
        assert recovery_banner(initial) == recovery_banner(OUT_DIR / 'ui_post_chaos.png'), fault
        ctl(env, 'tap', DEVICE, 106, 346)
        time.sleep(4)
        shot = OUT_DIR / f'{fault}-recording.png'
        ctl(env, 'screenshot', DEVICE, shot)
        red, _, blue = pixel_rgb(shot, 106, 318)
        assert red > 150 and red > blue + 50, f'{fault}: Record did not start'
        if step < 8:
            assert recovery_banner(shot) == recovery_banner(OUT_DIR / 'ui_idle.png'), f'{fault}: stale recovery status'
        else:
            assert recovery_banner(shot) != recovery_banner(initial), 'Stale conflict status'
        ctl(env, 'tap', DEVICE, 106, 346)
        time.sleep(3)
        ctl(env, 'shutdown', DEVICE)
        time.sleep(2)

        names = fs_ls_dict(env, root)
        assert not {'open.tmp', 'session.bin', 'session.tmp', 'rot.tmp', '2.wav'} & names.keys()
        assert get(f'{step - 4}.pcm') == tail
        if step < 8:
            assert get(f'{step - 5}.bad') == checkpoint
        else:
            assert get('a5_2.wav') == expected
            recovered = get('a5_idx_2.bin')
            info = validate_dri2_segment(recovered, len(expected), hashlib.sha256(expected).hexdigest(), fault)
            assert info['seq'] == 2 and info['first_frame'] == frames and info['reason'] == 1
            assert recovered[:20] == previous_idx[:20] and recovered[92:124] == previous_idx[-32:]
            interrupted = get('a5_idx_3.bin')
            assert interrupted[:20] == recovered[:20] and interrupted[20:30] == struct.pack('<QBB', 3, 3, 1)
            assert interrupted[30:62] == recovered[-32:] and hashlib.sha256(interrupted[:62]).digest() == interrupted[62:]
        assert get(f'a{step - 3}_1.wav') == previous_wav
        assert get(f'a{step - 3}_idx_1.bin') == previous_idx
        wav, idx, end = get('1.wav'), get('idx_1.bin'), get('idx_2.bin')
        count, digest = validate_wav(wav, fault)
        meta = validate_dri2_segment(idx, len(wav), digest, fault)
        assert meta['seq'] == 1 and meta['first_frame'] == 0 and meta['reason'] == 0
        assert idx[4:20] != previous_idx[4:20] and idx[92:124] == bytes(32)
        assert end[:20] == idx[:20] and end[20:30] == struct.pack('<QBB', 2, 3, 0)
        assert end[30:62] == idx[-32:] and hashlib.sha256(end[:62]).digest() == end[62:]
        assert all(sample == i % 65536 for i, (sample,) in enumerate(struct.iter_unpack('<H', wav[44:])))
        logger.log(f'PASS Step {step}: {fault}, verified checkpoint handling, tail and prior WAV; new recording {count} frames, normal End.')
        previous_wav, previous_idx = wav, idx


def verify_recording_interruption(env, abstate, logger):
    root = '/canopus/m.daily_record'
    boot_and_reload(env, abstate, logger, 'before-interruption')
    open_daily_record_ui(env, logger, 'before-interruption')
    ctl(env, 'tap', DEVICE, 106, 346)
    for _ in range(3):
        time.sleep(4.5)
        ctl(env, 'tap', DEVICE, 106, 30)
    shot = OUT_DIR / 'before-interruption.png'
    ctl(env, 'screenshot', DEVICE, shot)
    red, _, blue = pixel_rgb(shot, 106, 318)
    assert red > 150 and red > blue + 50, 'Recording stopped before interruption'
    # QEMU exits without the app finalizing its session. This is not a physical power cut.
    ctl(env, 'shutdown', DEVICE)
    before = fs_ls_dict(env, root)
    assert {'session.bin', 'open.tmp'} <= before.keys(), 'Missing live recording checkpoint'
    meta = ctl_bytes(env, 'fs', 'get', DEVICE, 'nand_data', f'{root}/session.bin')
    tail = ctl_bytes(env, 'fs', 'get', DEVICE, 'nand_data', f'{root}/open.tmp')
    assert len(meta) == 80 and meta[:4] == b'DRS1' and hashlib.sha256(meta[:48]).digest() == meta[48:]
    seq, first, length, rate, channels = struct.unpack_from('<IQQIH', meta, 20)
    assert seq >= 2 and first == (seq - 1) * 131050 and (rate, channels) == (16000, 1)
    assert meta[46:48] == bytes(2) and f'{seq}.wav' not in before
    sealed = [ctl_bytes(env, 'fs', 'get', DEVICE, 'nand_data', f'{root}/{n}.wav') for n in range(1, seq)]
    assert length > 0 and length % 2 == 0 and 44 + length <= len(tail) == before['open.tmp']
    (WORK / 'interrupted-session.bin').write_bytes(meta)
    (WORK / 'interrupted-open.tmp').write_bytes(tail)
    boot_and_reload(env, abstate, logger, 'after-interruption')
    open_daily_record_ui(env, logger, 'after-interruption')
    shot = OUT_DIR / 'after-interruption.png'
    ctl(env, 'screenshot', DEVICE, shot)
    red, _, blue = pixel_rgb(shot, 106, 318)
    assert blue > 150 and blue > red + 50, 'Unexpected automatic recording after reboot'
    assert recovery_banner(shot) == recovery_banner(OUT_DIR / 'conflicting-wav-recording.png'), 'Recovered tail status mismatch'
    ctl(env, 'shutdown', DEVICE)
    after = fs_ls_dict(env, root)
    assert not {'open.tmp', 'session.bin', 'session.tmp', 'rot.tmp'} & after.keys()
    directory = verify_session(env, after, '', logger, end_reason=1)
    assert len(list(directory.glob('*.wav'))) == seq
    for n, original in enumerate(sealed, 1):
        assert (directory / f'{n}.wav').read_bytes() == original, f'{n}.wav changed during recovery'
    idx = (directory / f'idx_{seq}.bin').read_bytes()
    assert idx[4:20] == meta[4:20] and idx[91] == 1
    assert (directory / f'{seq}.wav').read_bytes()[44:] == tail[44:44 + length]
    if len(tail) > 44 + length:
        preserved = [name for name in after.keys() - before.keys() if name.endswith('.pcm')]
        assert len(preserved) == 1
        assert ctl_bytes(env, 'fs', 'get', DEVICE, 'nand_data', f'{root}/{preserved[0]}') == tail
    logger.log(f'PASS Step 9: recording interrupted, recovered {length // 2} frames in WAV {seq}, idle after reboot.')


def main() -> int:
    if not __debug__:
        raise RuntimeError("Verification requires Python assertions enabled")
    parser = argparse.ArgumentParser()
    parser.add_argument("--no-cleanup", action="store_true", help="Keep this run's isolated temporary directory")
    args = parser.parse_args()

    global WORK, CARGO_TARGET, OUT_DIR
    WORK_ROOT.mkdir(parents=True, exist_ok=True)
    WORK = Path(tempfile.mkdtemp(prefix="antibrick-", dir=WORK_ROOT))
    CARGO_TARGET = WORK / "cargo-target"
    OUT_DIR = WORK / "artifacts"
    OUT_DIR.mkdir(parents=True)

    def remove_isolated_work() -> None:
        if WORK.parent.resolve() != WORK_ROOT.resolve() or not WORK.name.startswith("antibrick-"):
            raise RuntimeError(f"Refusing cleanup outside isolated antibrick root: {WORK}")
        shutil.rmtree(WORK, ignore_errors=True)

    logger = Logger(OUT_DIR / "run.log")
    logger.log(f"Isolated artifacts: {OUT_DIR}")
    env = make_env()
    passed = False

    try:
        # =====================================================================
        # STEP 1: Build & Install Production daily_record.ko
        # =====================================================================
        logger.log("=== STEP 1: Build & Install Production daily_record.ko ===")
        stage = stage_production_daily_record()
        cmd = [
            sys.executable,
            "-B",
            "-u",
            "scripts/emu/band11_smoke.py",
            "179",
            "--region",
            "cn",
            "--module",
            str(stage),
            "--activate",
            "--keep-device",
        ]
        smoke_log = WORK / "band11-smoke.log"
        with smoke_log.open("w", encoding="utf-8") as f:
            res = subprocess.run(cmd, cwd=RUN179 / "canopus", env=env, stdout=f, stderr=subprocess.STDOUT)
        smoke_out = smoke_log.read_text(encoding="utf-8", errors="replace")
        logger.log(f"Installer log saved under {smoke_log}")
        if res.returncode != 0:
            raise RuntimeError(f"band11_smoke.py failed with exit code {res.returncode}")

        ko_match = re.search(r"(\d+)\s+daily_record\.ko", smoke_out)
        assert ko_match, "daily_record.ko not listed in smoke output"
        assert "activate result=5" in smoke_out, "activation result=5 missing"
        assert re.search(r"after-activate .*slot0=state:(?:9|13),", smoke_out), "active state 9/13 missing"
        logger.log(f"PASS Step 1: production daily_record.ko ({ko_match.group(1)} bytes) built & activated.")

        abstate_matches = sorted((WORK / "tmp").glob("canopus-b11-*/abstate"), key=lambda p: p.stat().st_mtime)
        assert abstate_matches, f"Could not locate abstate under {WORK}"
        abstate = abstate_matches[-1]

        # =====================================================================
        # STEP 2: UI Visual & Interactive Test + Session 1 Recording
        # =====================================================================
        logger.log("=== STEP 2: UI Visual & Interactive Test (212x520) + Session 1 ===")
        boot_and_reload(env, abstate, logger, "boot1")
        open_daily_record_ui(env, logger, "boot1")

        ctl(env, "screenshot", DEVICE, OUT_DIR / "ui_idle.png")
        logger.log("Captured ui_idle.png")
        ctl(env, "tap", DEVICE, 106, 421)
        time.sleep(1.5)
        denied = OUT_DIR / "export_denied.png"
        ctl(env, "screenshot", DEVICE, denied)
        assert not has_green_band(denied, 106, 409, 435)[0], "Production export unexpectedly enabled"

        scroll_ui_down(env)
        ctl(env, "screenshot", DEVICE, OUT_DIR / "ui_toggles.png")
        logger.log("Captured ui_toggles.png")

        scroll_ui_up(env)
        # Tap Record button (center x=106, y=346)
        logger.log("Tapping Record (106, 346) for ~11s capture...")
        ctl(env, "tap", DEVICE, 106, 346)
        time.sleep(4.0)
        ctl(env, "tap", DEVICE, 106, 30)  # keep screen awake
        time.sleep(4.0)
        ctl(env, "tap", DEVICE, 106, 30)  # keep screen awake
        time.sleep(3.2)
        ctl(env, "screenshot", DEVICE, OUT_DIR / "ui_recording.png")
        rec_btn_rgb = pixel_rgb(OUT_DIR / "ui_recording.png", 106, 318)
        logger.log(f"Captured ui_recording.png (primary btn top strip RGB={rec_btn_rgb})")
        assert rec_btn_rgb[0] > 150 and rec_btn_rgb[0] > rec_btn_rgb[2] + 50, (
            f"Expected red Stop button during recording, got RGB={rec_btn_rgb}"
        )

        logger.log("Tapping Stop (106, 346)...")
        ctl(env, "tap", DEVICE, 106, 346)
        time.sleep(3.0)
        ctl(env, "shutdown", DEVICE)
        time.sleep(2.0)

        files_s1 = fs_ls_dict(env, "/canopus/m.daily_record")
        logger.log(f"Session 1 files: {files_s1}")
        assert "1.wav" in files_s1, "1.wav missing after Session 1"
        assert "idx_1.bin" in files_s1, "idx_1.bin missing after Session 1"
        assert "seg_times.bin" in files_s1, "seg_times.bin missing after Session 1"

        wav1 = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/1.wav")
        idx1 = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/idx_1.bin")
        times1 = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/seg_times.bin")

        frames1, sha1 = validate_wav(wav1, "Session1/1.wav")
        dri1 = validate_dri2_segment(idx1, len(wav1), sha1, "Session1/idx_1.bin")
        st1 = validate_seg_times(times1, "Session1/seg_times.bin")
        st1_segs = {seg for seg, _ in st1}
        assert 1 in st1_segs, f"Session1/seg_times.bin missing segment 1 entry: {st1}"
        logger.log(
            f"PASS Step 2: 1.wav ({len(wav1)} B, {frames1} frames = {frames1/16000:.2f}s, sha256={sha1[:16]}...), "
            f"idx_1.bin DRI2 verified (sid={dri1['session_id'][:12]}...), seg_times.bin={st1}"
        )
        if "2.wav" in files_s1 and "idx_2.bin" in files_s1:
            wav2 = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/2.wav")
            idx2 = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/idx_2.bin")
            f2, s2 = validate_wav(wav2, "Session1/2.wav")
            validate_dri2_segment(idx2, len(wav2), s2, "Session1/idx_2.bin")
            assert 2 in st1_segs, f"Session1/seg_times.bin missing segment 2 entry after rotation: {st1}"
            logger.log(f"  Also verified segment 2 rotation: 2.wav ({len(wav2)} B, {f2} frames) + seg_times contains segs 1 & 2")

        # =====================================================================
        # STEP 3 & 4a: Multi-Session Rotation + Toggle Sleep[Exp] -> config.bin
        # =====================================================================
        logger.log("=== STEP 3 & 4a: Multi-Session Rotation + Sleep[Exp] Toggle ===")
        boot_and_reload(env, abstate, logger, "boot2")
        open_daily_record_ui(env, logger, "boot2")

        logger.log("Starting 2nd recording WITHOUT deleting Session 1 files...")
        ctl(env, "tap", DEVICE, 106, 346)
        time.sleep(5.5)
        probe_s2 = WORK / "s2-recording.png"
        ctl(env, "screenshot", DEVICE, probe_s2)
        s2_btn_rgb = pixel_rgb(probe_s2, 106, 318)
        logger.log(f"Session 2 recording btn RGB={s2_btn_rgb}")
        assert s2_btn_rgb[0] > 150 and s2_btn_rgb[0] > s2_btn_rgb[2] + 50, (
            f"2nd recording failed to enter active Recording state (RGB={s2_btn_rgb})"
        )
        ctl(env, "tap", DEVICE, 106, 346)
        time.sleep(3.0)

        # Scroll down and toggle Sleep[Exp] ON (at y=391 when scrolled to bottom)
        scroll_ui_down(env)
        before_sleep = WORK / "before-sleep-toggle.png"
        ctl(env, "screenshot", DEVICE, before_sleep)
        green_before, rgb_before = has_green_band(before_sleep, 106, 364, 416)
        logger.log(f"Tapping Sleep[Exp] toggle (106, 391); green_before={green_before}, best_rgb={rgb_before}")
        ctl(env, "tap", DEVICE, 106, 391)
        time.sleep(1.5)
        after_sleep = WORK / "after-sleep-toggle.png"
        ctl(env, "screenshot", DEVICE, after_sleep)
        green_after, rgb_after = has_green_band(after_sleep, 106, 364, 416)
        logger.log(f"Sleep[Exp] toggle green_after={green_after}, best_rgb={rgb_after}")
        assert not green_before and green_after, (
            f"Sleep[Exp] toggle did not switch ON visually: before={rgb_before}, after={rgb_after}"
        )

        ctl(env, "shutdown", DEVICE)
        time.sleep(2.0)

        files_s2 = fs_ls_dict(env, "/canopus/m.daily_record")
        logger.log(f"Post-Session-2 files: {files_s2}")
        for req in ("a1_1.wav", "a1_idx_1.bin", "a1_times.bin", "1.wav", "idx_1.bin", "seg_times.bin", "config.bin"):
            assert req in files_s2, f"Expected file {req} missing after Session 2 + config toggle"

        a1_wav = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/a1_1.wav")
        a1_idx = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/a1_idx_1.bin")
        a1_times = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/a1_times.bin")
        _, a1_sha = validate_wav(a1_wav, "Archived/a1_1.wav")
        assert a1_sha == sha1, "Archived a1_1.wav SHA-256 differs from Session 1 1.wav!"
        a1_dri = validate_dri2_segment(a1_idx, len(a1_wav), a1_sha, "Archived/a1_idx_1.bin")
        a1_st = validate_seg_times(a1_times, "Archived/a1_times.bin")
        assert a1_times == times1, f"Archived a1_times.bin differs from Session 1 seg_times.bin ({a1_st} vs {st1})"

        s2_wav = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/1.wav")
        s2_idx = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/idx_1.bin")
        s2_times = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/seg_times.bin")
        s2_frames, s2_sha = validate_wav(s2_wav, "Session2/1.wav")
        s2_dri = validate_dri2_segment(s2_idx, len(s2_wav), s2_sha, "Session2/idx_1.bin")
        s2_st = validate_seg_times(s2_times, "Session2/seg_times.bin")
        assert 1 in {seg for seg, _ in s2_st}, f"Session2/seg_times.bin missing segment 1: {s2_st}"
        assert s2_dri["session_id"] != a1_dri["session_id"], "Session 2 reused Session 1 ID!"

        cfg_raw = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/config.bin")
        cfg_parsed = validate_config_bin(cfg_raw, expected_sleep=True, expected_autofree=False, label="Boot2/config.bin")
        logger.log(
            f"PASS Step 3: Archived a1_1.wav (sha={a1_sha[:12]}..., times={a1_st}) & Active Session 2 "
            f"1.wav ({len(s2_wav)} B, {s2_frames} frames, sid={s2_dri['session_id'][:12]}..., times={s2_st}) coexist!"
        )
        logger.log(f"PASS Step 4a: config.bin verified: {cfg_parsed}")

        # =====================================================================
        # STEP 4b: config.bin Persistence Across Reboot
        # =====================================================================
        logger.log("=== STEP 4b: config.bin Persistence Across Reboot ===")
        boot_and_reload(env, abstate, logger, "boot3")
        open_daily_record_ui(env, logger, "boot3")
        scroll_ui_down(env)
        ctl(env, "screenshot", DEVICE, OUT_DIR / "ui_config_persisted.png")
        persisted_green, persisted_rgb = has_green_band(OUT_DIR / "ui_config_persisted.png", 106, 364, 416)
        logger.log(f"Captured ui_config_persisted.png (Sleep[Exp] green={persisted_green}, best_rgb={persisted_rgb})")
        assert persisted_green, (
            f"Persisted Sleep[Exp]: ON green color not rendered after reboot (RGB={persisted_rgb})"
        )
        ctl(env, "shutdown", DEVICE)
        time.sleep(2.0)

        cfg_after = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/config.bin")
        validate_config_bin(cfg_after, expected_sleep=True, expected_autofree=False, label="Boot3/config.bin")
        logger.log("PASS Step 4b: config.bin survived reboot and UI restored Sleep[Exp]: ON.")

        # =====================================================================
        # STEP 5: Anti-Brick Corrupt-Files Startup Chaos Test
        # =====================================================================
        logger.log("=== STEP 5: Anti-Brick Corrupt-Files Startup Chaos Test ===")
        chaos_dir = WORK / "chaos_payloads"
        chaos_dir.mkdir(exist_ok=True)
        bad_cfg = chaos_dir / "config.bin"
        bad_sess = chaos_dir / "session.bin"
        bad_open = chaos_dir / "open.tmp"
        bad_idx_tmp = chaos_dir / "idx_99.tmp"

        bad_cfg.write_bytes(b"\xde\xad\xbe\xef" * 4)  # 16B garbage config.bin
        bad_sess.write_bytes(b"\xca\xfe\xba\xbe" * 20)  # 80B garbage session.bin
        bad_open.write_bytes(b"TRUNCATED_OPEN_17")  # exact 17-byte truncated open.tmp
        bad_idx_tmp.write_bytes(b"STALE_IDX_TMP")  # 13B stale idx_99.tmp

        for remote_name, local_file in (
            ("config.bin", bad_cfg),
            ("session.bin", bad_sess),
            ("open.tmp", bad_open),
            ("idx_99.tmp", bad_idx_tmp),
        ):
            remote_path = f"/canopus/m.daily_record/{remote_name}"
            ctl(env, "fs", "rm", DEVICE, "nand_data", remote_path, check=False)
            ctl(env, "fs", "put", DEVICE, "nand_data", local_file, remote_path)

        files_chaos_in = fs_ls_dict(env, "/canopus/m.daily_record")
        logger.log(f"Injected chaos files into /canopus/m.daily_record: {files_chaos_in}")
        assert files_chaos_in.get("config.bin") == 16
        assert files_chaos_in.get("session.bin") == 80
        assert files_chaos_in.get("open.tmp") == 17
        assert files_chaos_in.get("idx_99.tmp") == 13

        # Boot & activate under corrupt files!
        boot_and_reload(env, abstate, logger, "boot4-chaos")
        open_daily_record_ui(env, logger, "boot4-chaos")
        ctl(env, "screenshot", DEVICE, OUT_DIR / "ui_post_chaos.png")
        chaos_sleep_rgb = pixel_rgb(OUT_DIR / "ui_post_chaos.png", 106, 466)
        logger.log(f"Captured ui_post_chaos.png (zero panic; Sleep[Exp] top-strip RGB={chaos_sleep_rgb} -> default OFF)")
        assert max(chaos_sleep_rgb) < 80, (
            f"Expected Sleep[Exp] fallback to default OFF (dark gray) on corrupt config.bin, got RGB={chaos_sleep_rgb}"
        )

        # Verify tapping Record -> Stop still succeeds cleanly post-chaos!
        logger.log("Post-chaos: tapping Record (106, 346) for ~5s...")
        ctl(env, "tap", DEVICE, 106, 346)
        time.sleep(5.2)
        post_rec_probe = WORK / "post-chaos-recording.png"
        ctl(env, "screenshot", DEVICE, post_rec_probe)
        post_rec_rgb = pixel_rgb(post_rec_probe, 106, 318)
        clean = recovery_banner(OUT_DIR / 'ui_idle.png')
        assert recovery_banner(OUT_DIR / 'ui_post_chaos.png') != clean, 'Missing recovery warning'
        assert recovery_banner(post_rec_probe) == clean, 'Stale recovery warning on new recording'
        logger.log(f"Post-chaos recording btn RGB={post_rec_rgb}")
        assert post_rec_rgb[0] > 150 and post_rec_rgb[0] > post_rec_rgb[2] + 50, (
            f"Post-chaos Record failed to start (RGB={post_rec_rgb})"
        )
        ctl(env, "tap", DEVICE, 106, 346)
        time.sleep(3.0)

        # Also verify toggling Sleep[Exp] post-chaos cleanly overwrites the corrupt config.bin with valid DRC1!
        scroll_ui_down(env)
        ctl(env, "tap", DEVICE, 106, 391)
        time.sleep(1.5)
        post_chaos_cfg_shot = WORK / "post-chaos-sleep-toggle.png"
        ctl(env, "screenshot", DEVICE, post_chaos_cfg_shot)
        healed_green, healed_rgb = has_green_band(post_chaos_cfg_shot, 106, 364, 416)
        logger.log(f"Post-chaos Sleep[Exp] toggle green={healed_green}, best_rgb={healed_rgb}")
        assert healed_green, f"Post-chaos Sleep[Exp] toggle failed to turn green (RGB={healed_rgb})"

        ctl(env, "shutdown", DEVICE)
        time.sleep(2.0)

        e2e_post_chaos = ctl(env, "fs", "get", DEVICE, "nand_data", "/canopus/e2e.log").replace("\r", "")
        logger.log(f"Post-chaos e2e.log:\n{e2e_post_chaos.strip()}")
        assert "activate result=5" in e2e_post_chaos, "Post-chaos activation failed!"
        assert re.search(r"after-activate .*slot0=state:(?:9|13),", e2e_post_chaos), "Post-chaos active state missing!"

        files_post_chaos = fs_ls_dict(env, "/canopus/m.daily_record")
        logger.log(f"Post-chaos files after Record->Stop: {files_post_chaos}")
        assert "session.bin" not in files_post_chaos, "Stale garbage session.bin was not cleaned up!"
        assert "open.tmp" not in files_post_chaos, "Truncated open.tmp was not cleaned up!"
        assert ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/1.pcm") == bad_open.read_bytes()
        assert "idx_99.tmp" not in files_post_chaos, "Stale idx_99.tmp was not cleaned up!"
        for req in ("a1_1.wav", "a2_1.wav", "1.wav", "idx_1.bin", "seg_times.bin", "config.bin"):
            assert req in files_post_chaos, f"Expected {req} missing post-chaos!"

        healed_cfg = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/config.bin")
        healed_cfg_parsed = validate_config_bin(
            healed_cfg, expected_sleep=True, expected_autofree=False, label="PostChaos/config.bin"
        )

        s3_wav = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/1.wav")
        s3_idx = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/idx_1.bin")
        s3_times = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/seg_times.bin")
        s3_frames, s3_sha = validate_wav(s3_wav, "PostChaos/1.wav")
        s3_dri = validate_dri2_segment(s3_idx, len(s3_wav), s3_sha, "PostChaos/idx_1.bin")
        s3_st = validate_seg_times(s3_times, "PostChaos/seg_times.bin")
        assert 1 in {seg for seg, _ in s3_st}, f"PostChaos/seg_times.bin missing segment 1: {s3_st}"
        logger.log(
            f"PASS Step 5: Zero panic/boot-loop under corrupt files; stale transients cleaned; "
            f"corrupt config.bin healed ({healed_cfg_parsed}); "
            f"new recording 1.wav ({len(s3_wav)} B, {s3_frames} frames, sid={s3_dri['session_id'][:12]}..., times={s3_st}) "
            f"and archived a1/a2 coexist cleanly!"
        )
        for prefix in ('a1_', 'a2_', ''):
            verify_session(env, files_post_chaos, prefix, logger)
        verify_checkpoint_faults(env, abstate, logger, s3_wav, s3_idx)
        verify_recording_interruption(env, abstate, logger)
        logger.log("=== ALL 9 VERIFICATION STEPS PASSED ===")
        passed = True
        return 0
    finally:
        logger.log("Shutting down Daily-Q66-AntiBrick cleanly...")
        ctl(env, "shutdown", DEVICE, check=False)
        time.sleep(1.5)
        logger.flush_file()
        if passed and not args.no_cleanup:
            ctl(env, "delete", DEVICE, check=False)
            remove_isolated_work()
            logger.log("Cleaned up this run's isolated antibrick temporary directory.")


if __name__ == "__main__":
    raise SystemExit(main())
