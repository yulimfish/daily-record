#!/usr/bin/env python3
"""End-to-end verification using a synthetic-only Mirage test-peer fixture and AstroBox-NG:
- Live multi-session recording on Mirage Q66CN 4.100.179 (Session 1 archived a1_* + Session 2 active)
- Watch UI Export: ON + AutoFree: explicitly enabled for this test
- Real AstroBox-NG headless pluginsystem sync over RFCOMM + CanopusConnect (Two-Phase Persist-Before-Commit)
- Immediate watch storage reclaim (all synced .wav + archived a1_idx_*.bin & a1_times.bin deleted)
- Plugin reload (disable -> enable -> render) persistence verification

The staged Cargo.toml enables mirage-test-peer for this synthetic fixture only; it is not a production build.
"""
import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import zlib

SCRIPT_DIR = Path(__file__).resolve().parent
REPO = SCRIPT_DIR.parents[2]
BUILD = REPO / "build"
RUN179 = (BUILD / "run179").resolve(strict=True)
MIRAGE = Path("/Volumes/Yulimfish/Mirage")
CTL_BIN = MIRAGE / "Packages/MirageKit/.build/debug/miragectl"
BRIDGE_BIN = BUILD / "mirage-bridge/AstroBoxBridge/target/smoke"
FACETORY_PACKAGER = BUILD / "Facetory/rust/target/debug/examples/package_lua_watchface"
E2E_BIN = Path(os.environ.get("Q66_E2E_BIN", "/tmp/astrobox-ng-target/debug/astrobox-mirage-e2e"))
ABP_PATH: Path | None = None

WORK_ROOT = Path(os.environ.get("Q66_TEST_TMP_ROOT", Path(tempfile.gettempdir()) / "opencode" / "q66-test"))
WORK = WORK_ROOT / "not-started"
LIB = WORK / "lib"
TMP = WORK / "tmp"
SHOTS = WORK / "shots"
BUILD_WORK = WORK / "build"
STAGE = BUILD_WORK / "stage"
E2E_DATA = WORK / "astrobox-data"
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
        DAILY_RECORD_MIRAGE_FIXTURE="1",
        CARGO_TARGET_DIR=str(BUILD_WORK / "cargo-target"),
        PATH="/opt/homebrew/opt/llvm/bin:" + os.environ["PATH"],
    )


def ctl(env: dict[str, str], *args: object, check: bool = True) -> str:
    r = subprocess.run([str(CTL_BIN), *map(str, args)], env=env, capture_output=True, text=True)
    if check and r.returncode != 0:
        raise RuntimeError(f"miragectl {' '.join(map(str, args))}: {r.stderr or r.stdout}")
    return r.stdout


def ctl_bytes(env: dict[str, str], *args: object) -> bytes:
    r = subprocess.run([str(CTL_BIN), *map(str, args)], env=env, capture_output=True)
    if r.returncode != 0:
        detail = (r.stderr or r.stdout).decode("utf-8", errors="replace")
        raise RuntimeError(f"miragectl {' '.join(map(str, args))}: {detail}")
    return r.stdout


def validate_autofree_config(raw: bytes) -> None:
    if len(raw) != 16 or raw[:4] != b"DRC1" or raw[4] != 1:
        raise RuntimeError(f"AutoFree config has invalid DRC1 header/length: {raw[:5]!r}, {len(raw)} bytes")
    flags = raw[5]
    if flags != 0x06:
        raise RuntimeError(f"Expected AutoFree ON + explicit opt-in DRC1 flags 0x06, got {flags:#04x}")
    if raw[6:12] != bytes(6):
        raise RuntimeError("AutoFree config has nonzero reserved bytes")
    stored_crc = int.from_bytes(raw[12:16], "little")
    if zlib.crc32(raw[:12]) & 0xFFFFFFFF != stored_crc:
        raise RuntimeError("AutoFree config CRC mismatch")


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


def stage_synthetic_module() -> Path:
    if BUILD_WORK.exists():
        raise RuntimeError(f"Refusing to overwrite existing isolated build directory: {BUILD_WORK}")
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
    if not re.search(r"(?m)^mirage-test-peer\s*=\s*\[\s*\]\s*$", cargo_toml):
        raise RuntimeError("daily_record Cargo.toml is missing the non-default mirage-test-peer feature")
    # Canopus builds with --no-default-features --features device. Only the
    # temporary manifest may include the synthetic peer in that feature.
    cargo_toml, count = re.subn(
        r"(?m)^device\s*=\s*\[", 'device = [\n    "mirage-test-peer",', cargo_toml
    )
    if count != 1:
        raise RuntimeError("Expected exactly one device feature for the Mirage fixture")
    (STAGE / "Cargo.toml").write_text(cargo_toml)
    shutil.copy2(REPO / "daily_record/Cargo.lock", STAGE / "Cargo.lock")
    shutil.copy2(REPO / "daily_record/Canopus-179.toml", STAGE / "Canopus.toml")
    log(f"Staged synthetic Mirage test-peer fixture at {STAGE}; this is not a production build")
    return STAGE


def toggle_is_on(path: Path, y: int) -> bool:
    rows, bpp = png_rows(path)
    samples = [rows[row][106 * bpp : 106 * bpp + 3] for row in range(max(0, y - 18), min(len(rows), y + 19), 2)]
    return any(g > 100 and g > r + 30 for r, g, _ in samples)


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
    log(f"[{tag}] Device booted")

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
        sized = re.fullmatch(r"(.+) \(\d+ B\)", line)
        candidate = sized[1] if sized else toks[-1]
        if candidate in (".", ".."):
            continue
        names.append(candidate)
    return names


def main() -> int:
    global WORK, LIB, TMP, SHOTS, BUILD_WORK, STAGE, E2E_DATA, DEVICE, ABP_PATH, E2E_BIN
    parser = argparse.ArgumentParser()
    parser.add_argument("--keep-tmp", action="store_true", help="Keep this run's isolated temporary directory")
    parser.add_argument("--abp-path", type=Path, required=True, help="New daily-record.abp built by the parent run")
    parser.add_argument("--e2e-bin", type=Path, default=E2E_BIN, help="AstroBox-NG Mirage E2E host binary")
    args = parser.parse_args()

    WORK_ROOT.mkdir(parents=True, exist_ok=True)
    WORK = Path(tempfile.mkdtemp(prefix="sync-reclaim-", dir=WORK_ROOT))
    LIB, TMP, SHOTS = WORK / "lib", WORK / "tmp", WORK / "shots"
    BUILD_WORK, STAGE = WORK / "build", WORK / "build" / "stage"
    E2E_DATA = WORK / "astrobox-data"
    DEVICE = f"Daily-Q66-SyncReclaim-{os.getpid()}"
    ABP_PATH = args.abp_path.expanduser().resolve()
    E2E_BIN = args.e2e_bin.expanduser().resolve()

    def remove_isolated_work() -> None:
        if WORK.parent.resolve() != WORK_ROOT.resolve() or not WORK.name.startswith("sync-reclaim-"):
            raise RuntimeError(f"Refusing cleanup outside isolated sync_reclaim root: {WORK}")
        shutil.rmtree(WORK, ignore_errors=True)

    if not E2E_BIN.is_file():
        remove_isolated_work()
        raise RuntimeError(f"Missing AstroBox-NG E2E host binary: {E2E_BIN}")
    if not ABP_PATH.is_file():
        remove_isolated_work()
        raise RuntimeError(f"Missing newly built plugin package: {ABP_PATH}")

    env = make_env()
    log("=== Mirage Q66CN 4.100.179 synthetic fixture + AstroBox-NG sync/reclaim E2E ===")
    log(f"DEVICE={DEVICE} MIRAGE_LIBRARY={LIB} BUILD_WORK={BUILD_WORK} E2E_DATA={E2E_DATA}")
    log(f"ABP_PATH={ABP_PATH} E2E_BIN={E2E_BIN} synthetic_test_peer=true (not production)")

    try:
        return exercise_sync(env)
    finally:
        log("Shutting down our Mirage device cleanly...")
        ctl(env, "shutdown", DEVICE, check=False)
        (WORK / "run.log").write_text("\n".join(LOG_LINES) + "\n")
        if not args.keep_tmp:
            ctl(env, "delete", DEVICE, check=False)
            remove_isolated_work()


def exercise_sync(env: dict[str, str]) -> int:
    stage_synthetic_module()

    # Step 1 builds a synthetic test-peer fixture, never a production module.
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
    log("Step 1: Building and activating the synthetic Mirage test-peer fixture (not production)...")
    smoke_log = WORK / "band11_smoke.log"
    with smoke_log.open("w") as f:
        res = subprocess.run(cmd, cwd=RUN179 / "canopus", env=env, stdout=f, stderr=subprocess.STDOUT)
    log(f"Installer log saved under {smoke_log}")
    if res.returncode != 0:
        raise RuntimeError(f"band11_smoke.py failed with rc={res.returncode}")

    abstates = sorted(TMP.glob("canopus-b11-*/abstate"))
    if not abstates:
        raise RuntimeError(f"No abstate directory found under {TMP}")
    abstate = abstates[-1]
    log(f"Using abstate={abstate}")

    return record_and_sync(env, abstate)


def record_and_sync(env: dict[str, str], abstate: Path) -> int:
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
        expected_wavs = sorted(hashlib.sha256(ctl_bytes(
            env, "fs", "get", DEVICE, "nand_data", f"/canopus/m.daily_record/{name}"
        )).digest() for name in all_pre_wavs)

        # Step 3: Reboot, activate, open Daily Record UI, explicitly enable Export and AutoFree.
        port, key, addr = boot_and_activate(env, abstate, "sync")
        open_daily_record_ui(env, "sync")
        ctl(env, "screenshot", DEVICE, SHOTS / "sync-04-before-export-on.png")

        log("Step 3a: Tapping Export toggle (106, 421) so Export: ON...")
        ctl(env, "tap", DEVICE, 106, 421)
        time.sleep(1.5)
        ctl(env, "screenshot", DEVICE, SHOTS / "sync-05-export-on.png")
        if not toggle_is_on(SHOTS / "sync-05-export-on.png", 421):
            raise RuntimeError("Synthetic export is unavailable")

        log("Step 3b: Scrolling down to explicitly enable AutoFree (default is OFF)...")
        ctl(env, "swipe", DEVICE, 106, 450, 106, 150, 250)
        time.sleep(1.2)
        ctl(env, "tap", DEVICE, 106, 466)
        time.sleep(1.0)
        ctl(env, "screenshot", DEVICE, SHOTS / "sync-06-autofree-visible.png")
        if not toggle_is_on(SHOTS / "sync-06-autofree-visible.png", 466):
            raise RuntimeError("AutoFree did not turn ON; refusing to run the reclaim test")

        # Scroll back up so top banner + hooks line are visible
        ctl(env, "swipe", DEVICE, 106, 150, 106, 450, 250)
        time.sleep(1.0)

        # Step 4: Drive real AstroBox-NG headless sync over live RFCOMM + CanopusConnect
        log(
            f"Step 4: Launching AstroBox-NG headless E2E ({E2E_BIN}) against {DEVICE} "
            f"(expected_segs={len(all_pre_wavs)})..."
        )
        e2e_env = dict(
            os.environ,
            TMPDIR=str(TMP),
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
            if "[PERSIST OK]" in line or "PASS astrobox-mirage-e2e:" in line:
                log("  " + line)
        if e2e_res.returncode != 0:
            (WORK / "host-failure.log").write_text(e2e_out.replace(key, "[redacted]").replace(addr, "[redacted]"))
            raise RuntimeError(f"astrobox-mirage-e2e failed with rc={e2e_res.returncode}")
        if "PASS astrobox-mirage-e2e:" not in e2e_out:
            raise RuntimeError("Missing AstroBox plugin reload verification")
        saved_wavs = sorted(hashlib.sha256(path.read_bytes()).digest()
                            for path in E2E_DATA.glob("plugin-data/*/files/persist/*.wav"))
        if not saved_wavs or saved_wavs != expected_wavs:
            raise RuntimeError("Persisted WAVs differ from the pre-sync watch recordings")
        log(f"Verified SHA-256 of all {len(saved_wavs)} persisted WAVs against the source")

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
        if "config.bin" not in parse_fs_ls(post_ls_raw):
            raise RuntimeError("Expected persisted AutoFree config.bin after sync")
        config_raw = ctl_bytes(env, "fs", "get", DEVICE, "nand_data", "/canopus/m.daily_record/config.bin")
        validate_autofree_config(config_raw)
        log("Verified DRC1 AutoFree flags=0x06 (enabled + explicit opt-in) and CRC")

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
            f"PASS ALL CHECKS: {len(all_pre_wavs)} segments across 2 sessions from the synthetic test-peer fixture "
            "synced via AstroBox-NG, verified on disk & across plugin reload, and immediately reclaimed from watch NAND!"
        )
        return 0
    except Exception as exc:
        log(f"Sync verification failed ({type(exc).__name__})")
        raise


if __name__ == "__main__":
    raise SystemExit(main())
