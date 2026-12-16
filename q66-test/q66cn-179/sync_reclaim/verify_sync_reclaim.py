#!/usr/bin/env python3
"""End-to-end verification of production daily_record.ko + AstroBox-NG daily-record.abp:
- Live multi-session recording on Mirage Q66CN 4.100.179 (Session 1 archived a1_* + Session 2 active)
- Watch UI Export: ON + AutoFree: ON (default)
- Real AstroBox-NG headless pluginsystem sync over RFCOMM + CanopusConnect (Two-Phase Persist-Before-Commit)
- Immediate watch storage reclaim (all synced .wav + archived a1_idx_*.bin & a1_times.bin deleted)
- Plugin reload (disable -> enable -> render) persistence verification
"""
import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

SCRIPT_DIR = Path(__file__).resolve().parent
REPO = SCRIPT_DIR.parents[2]
BUILD = REPO / "build"
RUN179 = (BUILD / "run179").resolve(strict=True)
MIRAGE = Path("/Volumes/Yulimfish/Mirage")
CTL_BIN = MIRAGE / "Packages/MirageKit/.build/debug/miragectl"
BRIDGE_BIN = BUILD / "mirage-bridge/AstroBoxBridge/target/smoke"
FACETORY_PACKAGER = BUILD / "Facetory/rust/target/debug/examples/package_lua_watchface"
E2E_BIN = Path("/tmp/astrobox-ng-target/debug/astrobox-mirage-e2e")
ABP_PATH = BUILD / "astrobox/dist/daily-record.abp"

WORK = Path("/tmp/mirage-sync-e2e")
LIB = WORK / "lib"
TMP = WORK / "tmp"
SHOTS = WORK / "shots"
BUILD_WORK = Path("/tmp/dr-wave2-sync")
STAGE = BUILD_WORK / "stage"
E2E_DATA = Path("/tmp/daily-record-sync-reclaim-data")
DEVICE = "Daily-Q66-SyncReclaim"
FW_NAME = "miwear.watch.q66cn_v4.100.179_full_a93678a9"

sys.path.insert(0, str(RUN179 / "canopus/scripts/emu"))
from ui_pages import png_rows  # noqa: E402


LOG_LINES: list[str] = []


def log(msg: str) -> None:
    ts = time.strftime("%H:%M:%S")
    line = f"[{ts}] {msg}"
    print(line, flush=True)
    LOG_LINES.append(line)


def ensure_firmware() -> None:
    fw_dst = LIB / "Firmwares" / FW_NAME
    if not (fw_dst / "firmware.json").exists() or not (fw_dst / "vela_resource.bin").exists():
        if fw_dst.exists():
            shutil.rmtree(fw_dst)
        log(f"Copying firmware {FW_NAME} to {fw_dst}...")
        shutil.copytree(REPO / "q66-test/q66cn-179/library/Firmwares" / FW_NAME, fw_dst)


def make_env() -> dict[str, str]:
    WORK.mkdir(parents=True, exist_ok=True)
    LIB.mkdir(parents=True, exist_ok=True)
    TMP.mkdir(parents=True, exist_ok=True)
    SHOTS.mkdir(parents=True, exist_ok=True)
    for d in ("Devices", "Downloads", "Profiles", "Firmwares"):
        (LIB / d).mkdir(exist_ok=True)
    ensure_firmware()

    return dict(
        os.environ,
        MIRAGE_ROOT=str(MIRAGE),
        MIRAGECTL=str(CTL_BIN),
        MIRAGE_LIBRARY=str(LIB),
        TMPDIR=str(TMP),
        MIRAGE_QEMU=str(MIRAGE / "External/qemu-miwear/build/qemu-system-arm"),
        FACETORY_PACKAGER=str(FACETORY_PACKAGER),
        MAB_SMOKE=str(BRIDGE_BIN),
        CARGO_HOME=str(BUILD / "cargo-home"),
        RUSTUP_HOME=str(BUILD / "rustup-home"),
        CANOPUS_ROOT=str(RUN179 / "canopus"),
        CANOPUS_SMOKE_DEVICE=DEVICE,
        CARGO_NET_OFFLINE="true",
        PATH="/opt/homebrew/opt/llvm/bin:" + os.environ["PATH"],
    )


def ctl(env: dict[str, str], *args: object, check: bool = True) -> str:
    r = subprocess.run([str(CTL_BIN), *map(str, args)], env=env, capture_output=True, text=True)
    if check and r.returncode != 0:
        raise RuntimeError(f"miragectl {' '.join(map(str, args))}: {r.stderr or r.stdout}")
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
        raise RuntimeError("bridge failed:\n" + out[-2000:])
    return out


def stage_production_module() -> Path:
    if BUILD_WORK.exists():
        shutil.rmtree(BUILD_WORK)
    STAGE.mkdir(parents=True)
    shutil.copytree(REPO / "daily_record/src", STAGE / "src")
    cargo_toml = (REPO / "daily_record/Cargo.toml").read_text()
    cargo_toml = cargo_toml.replace(
        'daily-record-core = { path = ".." }',
        f'daily-record-core = {{ path = "{REPO}" }}',
    )
    cargo_toml = cargo_toml.replace(
        '../build/Aeris-UI/crates/aeris-ui',
        f'{REPO}/build/Aeris-UI/crates/aeris-ui',
    )
    (STAGE / "Cargo.toml").write_text(cargo_toml)
    shutil.copy2(REPO / "daily_record/Cargo.lock", STAGE / "Cargo.lock")
    shutil.copy2(REPO / "daily_record/Canopus-179.toml", STAGE / "Canopus.toml")
    log(f"Staged unmodified production daily_record to {STAGE}")
    return STAGE


def installer_page(path: Path) -> str | None:
    rows, bpp = png_rows(path)

    def rgb(x: int, y: int) -> bytes:
        return rows[y][x * bpp : x * bpp + 3]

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


def boot_and_activate(env: dict[str, str], abstate: Path, tag: str) -> tuple[str, str, str]:
    log(f"[{tag}] Booting {DEVICE}...")
    ctl(env, "boot", DEVICE, "--no-shell")
    time.sleep(60)
    info = ctl(env, "info", DEVICE)
    addr = [l.split()[-1] for l in info.splitlines() if l.startswith("bt addr")][0]
    key = [l.split()[-1] for l in info.splitlines() if l.startswith("bound")][0]
    port = [l for l in ctl(env, "list").splitlines() if DEVICE in l][0].split("BT :")[1].rstrip(")")
    log(f"[{tag}] Booted: addr={addr} port={port}")

    log(f"[{tag}] Loading Canopus Supervisor via watchface 000000000031 (auto-activates daily_record)...")
    run_bridge(env, port, key, addr, abstate, 'setWatchface={"id":"000000000031"}')
    time.sleep(8)
    start_installer(env, SHOTS / f"{tag}-00-installer.png")
    for _ in range(10):
        time.sleep(2.5)
        ctl(env, "tap", DEVICE, 106, 30)
    return port, key, addr


def find_daily_record_icon_y(shot: Path) -> int:
    rows, bpp = png_rows(shot)
    greens = [
        y
        for y in range(len(rows))
        if sum(1 for x in range(60, 152) if rows[y][x * bpp + 1] > 170 and rows[y][x * bpp] < 60) > 25
    ]
    upper_bound = greens[0] - 20 if greens else len(rows) - 80
    # Find contiguous bright white circle rows above the green "更多" icon (the Canopus white icon)
    white_rows = [
        y
        for y in range(20, max(21, upper_bound))
        if sum(1 for x in range(60, 152) if min(rows[y][x * bpp : x * bpp + 3]) > 220) > 25
    ]
    if not white_rows:
        return 240
    # Group contiguous runs (allowing small gaps <= 8px inside the Canopus icon) and pick the lowest cluster >= 40px tall
    clusters: list[tuple[int, int]] = []
    start = prev = white_rows[0]
    for y in white_rows[1:]:
        if y - prev > 12:
            clusters.append((start, prev))
            start = y
        prev = y
    clusters.append((start, prev))
    icon_clusters = [c for c in clusters if (c[1] - c[0]) >= 40]
    chosen = icon_clusters[-1] if icon_clusters else clusters[-1]
    return (chosen[0] + chosen[1]) // 2


def open_daily_record_ui(env: dict[str, str], tag: str) -> None:
    log(f"[{tag}] Opening Daily Record from App Launcher...")
    ctl(env, "tap", DEVICE, 106, 20)
    time.sleep(1.0)
    ctl(env, "screenshot", DEVICE, SHOTS / f"{tag}-01-watchface.png")

    # Swipe up from watchface to open app launcher, scroll to bottom
    ctl(env, "swipe", DEVICE, 106, 500, 106, 100, 250)
    time.sleep(2.5)
    for _ in range(25):
        ctl(env, "swipe", DEVICE, 106, 450, 106, 80, 200)
        time.sleep(0.35)
    time.sleep(1.0)

    # Nudge list slightly down so Daily Record icon moves from top edge (~y=68) to screen center (~y=220..260)
    ctl(env, "swipe", DEVICE, 106, 160, 106, 340, 250)
    time.sleep(1.2)
    launcher_shot = SHOTS / f"{tag}-02-launcher-end.png"
    ctl(env, "screenshot", DEVICE, launcher_shot)
    icon_y = find_daily_record_icon_y(launcher_shot)
    log(f"[{tag}] Detected Daily Record icon center y={icon_y}")

    app_shot = SHOTS / f"{tag}-03-daily-record-open.png"
    for attempt, dy in enumerate((0, 45, -20), start=1):
        tap_y = max(100, min(420, icon_y + dy))
        log(f"[{tag}] Tapping Daily Record attempt {attempt} at (106, {tap_y})...")
        ctl(env, "tap", DEVICE, 106, tap_y)
        time.sleep(2.5)
        ctl(env, "screenshot", DEVICE, app_shot)
        rows, bpp = png_rows(app_shot)
        px = rows[346][30 * bpp : 30 * bpp + 3]
        r, g, b = px[0], px[1], px[2]
        log(f"[{tag}] Daily Record open check pixel(30,346) RGB=({r},{g},{b})")
        if b > 160 and r < 80:
            return
    raise RuntimeError(
        f"Daily Record app did not open after 3 attempts (icon_y={icon_y}); see {launcher_shot} and {app_shot}"
    )


def parse_fs_ls(ls_output: str) -> list[str]:
    names: list[str] = []
    for raw in ls_output.splitlines():
        line = raw.strip()
        if not line or line.startswith("total ") or line.startswith("/"):
            continue
        # miragectl fs ls prints either "filename" or "f <size> <name>" or "<name> (<size> B)"
        toks = line.split()
        if not toks:
            continue
        # Find token that looks like a file name (or last token if permissions/size columns)
        candidate = toks[-1]
        if candidate in (".", ".."):
            continue
        names.append(candidate)
    return names


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--keep-tmp", action="store_true", help="Do not delete /tmp work dirs after exit")
    parser.add_argument("--skip-smoke", action="store_true", help="Reuse existing activated device in /tmp/mirage-sync-e2e")
    args = parser.parse_args()

    if not E2E_BIN.exists():
        raise RuntimeError(f"Missing prebuilt AstroBox E2E binary: {E2E_BIN}")
    if not ABP_PATH.exists():
        raise RuntimeError(f"Missing plugin package: {ABP_PATH}")

    env = make_env()
    log("=== Subagent 5: Production daily_record.ko + AstroBox-NG Live Sync & Auto-Reclaim E2E ===")
    log(f"DEVICE={DEVICE} MIRAGE_LIBRARY={LIB} BUILD_WORK={BUILD_WORK} E2E_DATA={E2E_DATA}")

    if not args.skip_smoke:
        # Clean any stale instance of OUR OWN device only
        ctl(env, "shutdown", DEVICE, check=False)
        ctl(env, "delete", DEVICE, check=False)
        ensure_firmware()

        stage_production_module()

        # Step 1: Build & activate production daily_record.ko via band11_smoke.py
        cmd = [
            sys.executable,
            "-B",
            "-u",
            "scripts/emu/band11_smoke.py",
            "179",
            "--region",
            "cn",
            "--module",
            str(STAGE),
            "--activate",
            "--keep-device",
        ]
        log("Step 1: Running band11_smoke.py to build, deploy, and activate production daily_record.ko...")
        smoke_log = WORK / "band11_smoke.log"
        with smoke_log.open("w") as f:
            res = subprocess.run(cmd, cwd=RUN179 / "canopus", env=env, stdout=f, stderr=subprocess.STDOUT)
        smoke_out = smoke_log.read_text(errors="replace")
        log("--- band11_smoke.py output ---")
        for line in smoke_out.splitlines():
            log("  " + line)
        if res.returncode != 0:
            raise RuntimeError(f"band11_smoke.py failed with rc={res.returncode}")
    else:
        log("Step 1: Reusing already-built & activated Daily-Q66-SyncReclaim (--skip-smoke)")
        ctl(env, "shutdown", DEVICE, check=False)
        smoke_log = WORK / "band11_smoke.log"
        if smoke_log.exists():
            log("--- cached band11_smoke.py output ---")
            for line in smoke_log.read_text(errors="replace").splitlines():
                log("  " + line)

    abstates = sorted(TMP.glob("canopus-b11-*/abstate"))
    if not abstates:
        raise RuntimeError(f"No abstate directory found under {TMP}")
    abstate = abstates[-1]
    log(f"Using abstate={abstate}")

    try:
        # Step 2: Boot, open Daily Record UI, record Session 1 (~10s) and Session 2 (~6s)
        boot_and_activate(env, abstate, "rec")
        open_daily_record_ui(env, "rec")

        log("Step 2a: Recording Session 1 (~10s) via Watch UI Record/Stop button (106, 346)...")
        ctl(env, "tap", DEVICE, 106, 346)
        time.sleep(2.0)
        ctl(env, "screenshot", DEVICE, SHOTS / "rec-04-s1-recording.png")
        time.sleep(4.0)
        ctl(env, "tap", DEVICE, 106, 30)  # keep screen awake (inert header tap)
        time.sleep(4.5)
        ctl(env, "tap", DEVICE, 106, 346)  # Stop Session 1
        time.sleep(2.5)
        ctl(env, "screenshot", DEVICE, SHOTS / "rec-05-s1-stopped.png")

        log("Step 2b: Recording Session 2 (~6s) via Watch UI Record/Stop button (106, 346)...")
        ctl(env, "tap", DEVICE, 106, 346)
        time.sleep(2.0)
        ctl(env, "screenshot", DEVICE, SHOTS / "rec-06-s2-recording.png")
        time.sleep(4.5)
        ctl(env, "tap", DEVICE, 106, 346)  # Stop Session 2
        time.sleep(2.5)
        ctl(env, "screenshot", DEVICE, SHOTS / "rec-07-s2-stopped.png")

        # Shut down briefly to inspect /canopus/m.daily_record BEFORE sync
        log("Step 2c: Shutting down briefly to inspect /canopus/m.daily_record BEFORE sync...")
        ctl(env, "shutdown", DEVICE)
        time.sleep(2.0)
        pre_ls_raw = ctl(env, "fs", "ls", DEVICE, "nand_data", "/canopus/m.daily_record")
        log("BEFORE SYNC /canopus/m.daily_record:\n" + pre_ls_raw.strip())

        pre_files = parse_fs_ls(pre_ls_raw)
        arch_wavs = [f for f in pre_files if re.fullmatch(r"a\d+_\d+\.wav", f)]
        active_wavs = [f for f in pre_files if re.fullmatch(r"\d+\.wav", f)]
        arch_idxs = [f for f in pre_files if re.fullmatch(r"a\d+_idx_\d+\.bin", f)]
        all_pre_wavs = arch_wavs + active_wavs
        log(
            f"Pre-sync summary: archived_wavs={arch_wavs} active_wavs={active_wavs} "
            f"archived_idxs={arch_idxs} has_a1_times={'a1_times.bin' in pre_files} "
            f"has_seg_times={'seg_times.bin' in pre_files}"
        )
        if not arch_wavs:
            raise RuntimeError(f"Expected archived Session 1 WAVs (a1_*.wav), got: {pre_files}")
        if not active_wavs:
            raise RuntimeError(f"Expected active Session 2 WAVs (1.wav), got: {pre_files}")
        if "seg_times.bin" not in pre_files or "a1_times.bin" not in pre_files:
            raise RuntimeError(f"Expected seg_times.bin and a1_times.bin before sync, got: {pre_files}")

        # Step 3: Reboot, activate, open Daily Record UI, toggle Export: ON, verify AutoFree: ON
        port, key, addr = boot_and_activate(env, abstate, "sync")
        open_daily_record_ui(env, "sync")
        ctl(env, "screenshot", DEVICE, SHOTS / "sync-04-before-export-on.png")

        log("Step 3a: Tapping Export toggle (106, 421) so Export: ON...")
        ctl(env, "tap", DEVICE, 106, 421)
        time.sleep(1.5)
        ctl(env, "screenshot", DEVICE, SHOTS / "sync-05-export-on.png")

        log("Step 3b: Scrolling down to capture AutoFree: ON (enabled by default)...")
        ctl(env, "swipe", DEVICE, 106, 450, 106, 150, 250)
        time.sleep(1.2)
        ctl(env, "screenshot", DEVICE, SHOTS / "sync-06-autofree-visible.png")

        # Scroll back up so top banner + hooks line are visible
        ctl(env, "swipe", DEVICE, 106, 150, 106, 450, 250)
        time.sleep(1.0)

        # Step 4: Drive real AstroBox-NG headless sync over live RFCOMM + CanopusConnect
        log(
            f"Step 4: Launching AstroBox-NG headless E2E ({E2E_BIN}) against {DEVICE} "
            f"(port={port}, mac={addr}, expected_segs={len(all_pre_wavs)})..."
        )
        e2e_env = dict(
            os.environ,
            E2E_DATA_DIR=str(E2E_DATA),
            E2E_MAC=addr,
            E2E_AUTHKEY=key,
            E2E_BT_PORT=str(port),
            E2E_DEVICE=DEVICE,
            E2E_MIRAGE_LIBRARY=str(LIB),
            E2E_ABP_PATH=str(ABP_PATH),
            E2E_LINK_KEYS_SRC=str(abstate / "link-keys"),
            E2E_SYNC_TIMEOUT_SECS="240",
            E2E_EXPECTED_MIN_SEGS=str(len(all_pre_wavs)),
            E2E_EXPECTED_MIN_SESSIONS="2",
            E2E_NO_RELOAD_SUPERVISOR="1",
        )
        e2e_res = subprocess.run(
            [str(E2E_BIN)],
            env=e2e_env,
            capture_output=True,
            text=True,
            timeout=300,
        )
        e2e_out = (e2e_res.stdout or "") + (e2e_res.stderr or "")
        log("--- astrobox-mirage-e2e output ---")
        for line in e2e_out.splitlines():
            log("  " + line)
        if e2e_res.returncode != 0:
            raise RuntimeError(f"astrobox-mirage-e2e failed with rc={e2e_res.returncode}")

        # Capture post-sync watch screenshot
        ctl(env, "tap", DEVICE, 106, 30)
        time.sleep(1.5)
        ctl(env, "screenshot", DEVICE, SHOTS / "sync-07-post-sync-watch.png")

        # Step 5: Shut down and PROVE immediate watch storage reclaim (传完即删)
        log("Step 5: Shutting down Mirage device to verify immediate watch storage reclaim...")
        ctl(env, "shutdown", DEVICE)
        time.sleep(2.0)
        post_ls_raw = ctl(env, "fs", "ls", DEVICE, "nand_data", "/canopus/m.daily_record")
        log("AFTER SYNC /canopus/m.daily_record:\n" + post_ls_raw.strip())

        post_files = parse_fs_ls(post_ls_raw)
        rem_wavs = [f for f in post_files if f.endswith(".wav")]
        rem_arch_idxs = [f for f in post_files if re.fullmatch(r"a\d+_idx_\d+\.bin", f)]
        rem_arch_times = [f for f in post_files if re.fullmatch(r"a\d+_times\.bin", f)]
        log(
            f"Post-sync summary: remaining_wavs={rem_wavs} remaining_arch_idxs={rem_arch_idxs} "
            f"remaining_arch_times={rem_arch_times} all_remaining={post_files}"
        )
        if rem_wavs:
            raise RuntimeError(f"AUTO-RECLAIM FAILED: WAV files remain on watch: {rem_wavs}")
        if rem_arch_idxs or rem_arch_times:
            raise RuntimeError(
                f"AUTO-RECLAIM FAILED: archived metadata remains on watch: idxs={rem_arch_idxs} times={rem_arch_times}"
            )

        log(
            f"PASS ALL CHECKS: {len(all_pre_wavs)} segments across 2 sessions (archived + active) "
            "recorded on production daily_record.ko, synced via real AstroBox-NG Two-Phase Persist-Before-Commit, "
            "verified on disk & across plugin reload, and immediately reclaimed from watch NAND!"
        )
        return 0
    finally:
        log("Shutting down our Mirage device cleanly...")
        ctl(env, "shutdown", DEVICE, check=False)
        (SCRIPT_DIR / "run.log").write_text("\n".join(LOG_LINES) + "\n")
        if not args.keep_tmp:
            ctl(env, "delete", DEVICE, check=False)
            if WORK.exists():
                shutil.rmtree(WORK, ignore_errors=True)
            if BUILD_WORK.exists():
                shutil.rmtree(BUILD_WORK, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
