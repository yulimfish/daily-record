#!/usr/bin/env python3
"""Build daily_record with Aeris UI, deploy to Mirage Q66CN 4.100.179 (Daily-Q66-UI),
open the Daily Record native UI page, capture screenshots, and shut down cleanly.
"""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

SCRIPT_DIR = Path(__file__).resolve().parent
REPO = SCRIPT_DIR.parents[2]  # wt-ui
BUILD = REPO / "build"
RUN = (BUILD / "run179").resolve(strict=True)
MIRAGE = Path("/Volumes/Yulimfish/Mirage")
CTL_BIN = MIRAGE / "Packages/MirageKit/.build/debug/miragectl"
BRIDGE_BIN = BUILD / "mirage-bridge/AstroBoxBridge/target/smoke"
DEVICE = "Daily-Q66-UI-" + uuid.uuid4().hex[:8]
WORK = Path(tempfile.mkdtemp(prefix=DEVICE))
STAGE = WORK / "stage"
SHOT_DIR = WORK / "screenshots"

sys.path.insert(0, str(RUN / "canopus/scripts/emu"))
from ui_pages import png_rows  # noqa: E402

ENV = dict(
    os.environ,
    MIRAGE_ROOT=str(MIRAGE),
    MIRAGECTL=str(CTL_BIN),
    MIRAGE_LIBRARY=str(WORK / "lib"),
    TMPDIR=str(WORK),
    MIRAGE_QEMU=str(MIRAGE / "External/qemu-miwear/build/qemu-system-arm"),
    FACETORY_PACKAGER=str(BUILD / "Facetory/rust/target/debug/examples/package_lua_watchface"),
    MAB_SMOKE=str(BRIDGE_BIN),
    CARGO_HOME=str(BUILD / "cargo-home"),
    CARGO_TARGET_DIR=str(WORK / "target"),
    RUSTUP_HOME=str(BUILD / "rustup-home"),
    CANOPUS_ROOT=str(RUN / "canopus"),
    CANOPUS_SMOKE_DEVICE=DEVICE,
    CARGO_NET_OFFLINE="true",
    PATH="/opt/homebrew/opt/llvm/bin:" + os.environ["PATH"],
)


def ctl(*args, check=True):
    r = subprocess.run([str(CTL_BIN), *map(str, args)], env=ENV, capture_output=True, text=True)
    if check and r.returncode != 0:
        raise RuntimeError(f"miragectl {' '.join(map(str, args))}: {r.stderr or r.stdout}")
    return r.stdout


def run_bridge(port, key, addr, state, *methods):
    r = subprocess.run(
        [str(BRIDGE_BIN), str(port), key, str(state), *methods],
        env=dict(ENV, MAB_BAND=addr),
        capture_output=True,
        text=True,
        timeout=180,
    )
    out = (r.stdout or "") + (r.stderr or "")
    if r.returncode != 0 or '"ok":false' in out:
        raise RuntimeError(f"Bridge request failed (exit {r.returncode})")
    return out


def installer_page(path):
    rows, bpp = png_rows(path)
    def rgb(x, y):
        return rows[y][x * bpp:x * bpp + 3]
    if min(rgb(20, 100)) > 60 and min(rgb(20, 237)) > 20 and max(rgb(20, 275)) < 10:
        return "ready"
    if min(rgb(106, 275)) > 8:
        for y in range(80, 400, 3):
            red, _, blue = rgb(20, y)
            if blue > 150 and blue > red + 60:
                return "log"
    return None


def start_installer(shot):
    for attempt in range(4):
        ctl("screenshot", DEVICE, shot)
        page = installer_page(shot)
        if page == "log":
            return
        if page == "ready":
            ctl("tap", DEVICE, 106, 237)
            return
        if attempt == 0:
            ctl("tap", DEVICE, 106, 260)
        elif attempt < 3:
            ctl("swipe", DEVICE, 5, 260, 202, 260, 300)
        else:
            break
        time.sleep(1.5)
    raise RuntimeError(f"Installer watchface not visible: {shot}")


def boot_and_reload(abstate):
    ctl("boot", DEVICE, "--no-shell")
    time.sleep(60)
    info = ctl("info", DEVICE)
    addr = [l.split()[-1] for l in info.splitlines() if l.startswith("bt addr")][0]
    key = [l.split()[-1] for l in info.splitlines() if l.startswith("bound")][0]
    port = [l for l in ctl("list").splitlines() if DEVICE in l][0].split("BT :")[1].rstrip(")")
    run_bridge(port, key, addr, abstate, 'setWatchface={"id":"000000000031"}')
    time.sleep(8)
    start_installer(SHOT_DIR / "00-installer.png")
    for _ in range(8):
        time.sleep(2.5)
        ctl("tap", DEVICE, 106, 30)
    run_bridge(port, key, addr, abstate, 'setWatchface={"id":"000000000032"}')
    time.sleep(4)


def stage_module():
    STAGE.mkdir(parents=True)
    shutil.copytree(REPO / "daily_record/src", STAGE / "src")
    cargo_toml = (REPO / "daily_record/Cargo.toml").read_text()
    cargo_toml = cargo_toml.replace(
        'daily-record-core = { path = ".." }',
        f'daily-record-core = {{ path = "{REPO}" }}',
    )
    cargo_toml = cargo_toml.replace('../build/Aeris-UI/crates/aeris-ui', f'{BUILD}/Aeris-UI/crates/aeris-ui')
    (STAGE / "Cargo.toml").write_text(cargo_toml)
    shutil.copy2(REPO / "daily_record/Cargo.lock", STAGE / "Cargo.lock")
    shutil.copy2(REPO / "daily_record/Canopus-179.toml", STAGE / "Canopus.toml")


def main():
    print(f"Isolated run: {WORK}", flush=True)
    for name in ("Devices", "Downloads", "Profiles", "Firmwares"):
        (WORK / "lib" / name).mkdir(parents=True)
    firmware = SCRIPT_DIR.parent / "library/Firmwares/miwear.watch.q66cn_v4.100.179_full_a93678a9"
    (WORK / "lib/Firmwares" / firmware.name).symlink_to(firmware.resolve(strict=True))
    SHOT_DIR.mkdir(parents=True, exist_ok=True)

    stage_module()

    cmd = [
        sys.executable, "-B", "-u", "scripts/emu/band11_smoke.py",
        "179", "--region", "cn",
        "--module", str(STAGE),
        "--activate", "--keep-device",
    ]
    print(f"Running band11_smoke.py for {DEVICE}...", flush=True)
    log_path = WORK / "ui-smoke.log"
    try:
        with log_path.open("w") as log:
            res = subprocess.run(cmd, cwd=RUN / "canopus", env=ENV, stdout=log, stderr=subprocess.STDOUT)
        if res.returncode != 0:
            return res.returncode
        abstate = next(WORK.glob("canopus-b11-*/abstate"))
        boot_and_reload(abstate)
        ctl("tap", DEVICE, 106, 20)
        time.sleep(1)
        ctl("screenshot", DEVICE, SHOT_DIR / "01-watchface.png")

        # Open app launcher and scroll to the bottom where Manager & Daily Record live
        ctl("swipe", DEVICE, 106, 500, 106, 100, 250)
        time.sleep(2.5)
        for _ in range(25):
            ctl("swipe", DEVICE, 106, 450, 106, 80, 200)
            time.sleep(0.4)
        ctl("screenshot", DEVICE, SHOT_DIR / "02-launcher-end.png")

        # Daily Record appears above More on .179.
        ctl("tap", DEVICE, 106, 80)
        time.sleep(2.0)
        capture_button("03-idle.png", recording=False)

        # Also try tapping Record button (y = 68 + 240 + 36 = 344)
        ctl("tap", DEVICE, 106, 344)
        time.sleep(2.5)
        capture_button("04-after-record.png", recording=True)

        # Tap Stop button (y = 344)
        ctl("tap", DEVICE, 106, 344)
        time.sleep(1.5)
        capture_button("05-after-stop.png", recording=False)
    finally:
        ctl("shutdown", DEVICE, check=False)
        ctl("delete", DEVICE, check=False)
    return 0


def capture_button(name, recording):
    path = SHOT_DIR / name
    ctl("screenshot", DEVICE, path)
    rows, bpp = png_rows(path)
    red, _, blue = rows[318][106 * bpp:106 * bpp + 3]
    primary, other = (red, blue) if recording else (blue, red)
    if primary < 150 or primary <= other + 50:
        raise RuntimeError(f"Unexpected recording state in {path}")


if __name__ == "__main__":
    sys.exit(main())
