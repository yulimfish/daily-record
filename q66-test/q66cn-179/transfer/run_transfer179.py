#!/usr/bin/env python3
"""Setup and boot Daily-Q66-Connect on Mirage .179 with daily_record transfer probe."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from mirage_workspace import stage_probe
WT_ROOT = HERE.parents[2]
MAIN_REPO = WT_ROOT
BUILD = MAIN_REPO / "build"
MIRAGE = Path("/Volumes/Yulimfish/Mirage")
CTL_BIN = MIRAGE / "Packages/MirageKit/.build/debug/miragectl"
BRIDGE_BIN = BUILD / "mirage-bridge/AstroBoxBridge/target/smoke"
FACETORY_PACKAGER = BUILD / "Facetory/rust/target/debug/examples/package_lua_watchface"
RUN179 = (BUILD / "run179").resolve(strict=True)
DEVICE = "Daily-Q66-Connect"


def make_env(setup: bool) -> tuple[dict[str, str], Path]:
    root = Path(os.environ.get("Q66_TEST_TMP_ROOT", tempfile.gettempdir())).resolve()
    work = root / "daily179-transfer"
    marker = work / ".mirage-transfer"
    if setup:
        work.mkdir(mode=0o700, parents=True)
        marker.write_text(DEVICE)
    elif work.is_symlink() or not marker.is_file() or marker.read_text() != DEVICE:
        raise RuntimeError(f"No managed transfer fixture under {root}")
    lib = work / "lib"
    if lib.is_symlink() or (lib / "Devices").is_symlink():
        raise RuntimeError("Expected a private Mirage library")
    if setup:
        for d in ("Devices", "Downloads", "Profiles", "Firmwares"):
            (lib / d).mkdir(parents=True)
        fw_dir = lib / "Firmwares" / "miwear.watch.q66cn_v4.100.179_full_a93678a9"
        shutil.copytree(
            MAIN_REPO / "q66-test/q66cn-179/library/Firmwares/miwear.watch.q66cn_v4.100.179_full_a93678a9",
            fw_dir,
        )

    tmp = work / "tmp"
    tmp.mkdir(exist_ok=True)
    env = dict(
        os.environ,
        MIRAGE_ROOT=str(MIRAGE),
        MIRAGECTL=str(CTL_BIN),
        MIRAGE_LIBRARY=str(lib),
        TMPDIR=str(tmp),
        MIRAGE_QEMU=str(MIRAGE / "External/qemu-miwear/build/qemu-system-arm"),
        FACETORY_PACKAGER=str(FACETORY_PACKAGER),
        MAB_SMOKE=str(BRIDGE_BIN),
        CARGO_HOME=str(BUILD / "cargo-home"),
        CARGO_TARGET_DIR=str(work / "target"),
        DAILY_RECORD_MIRAGE_FIXTURE="1",
        RUSTUP_HOME=str(BUILD / "rustup-home"),
        CANOPUS_ROOT=str(RUN179 / "canopus"),
        CANOPUS_SMOKE_DEVICE=DEVICE,
        CARGO_NET_OFFLINE="true",
        PATH="/opt/homebrew/opt/llvm/bin:" + os.environ["PATH"],
    )
    return env, work


def ctl(env: dict[str, str], *args: str, check: bool = True) -> str:
    r = subprocess.run([str(CTL_BIN), *args], env=env, capture_output=True, text=True)
    if check and r.returncode != 0:
        raise RuntimeError(f"miragectl {' '.join(args)}: {r.stderr or r.stdout}")
    return r.stdout


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["setup", "boot", "shutdown", "info", "clean"])
    args = parser.parse_args()
    env, work = make_env(args.action == "setup")

    if args.action == "setup":
        stage = stage_probe(work, HERE)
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
        log_path = work / "setup.log"
        print(f"Installer log: {log_path}")
        try:
            with log_path.open("w") as f:
                r = subprocess.run(cmd, cwd=RUN179 / "canopus", env=env, stdout=f, stderr=subprocess.STDOUT)
        finally:
            ctl(env, "shutdown", DEVICE, check=False)
        if r.returncode != 0:
            return r.returncode
        ls_out = ctl(env, "fs", "ls", DEVICE, "nand_data", "/canopus/m.daily_record")
        print("/canopus/m.daily_record:", ls_out.strip())
        return 0

    if args.action == "boot":
        print(ctl(env, "boot", DEVICE))
        print(ctl(env, "list"))
        return 0

    if args.action == "shutdown":
        print(ctl(env, "shutdown", DEVICE, check=False))
        return 0

    if args.action == "info":
        print(ctl(env, "list"))
        return 0

    if args.action == "clean":
        ctl(env, "shutdown", DEVICE, check=False)
        ctl(env, "delete", DEVICE, check=False)
        if work.exists():
            shutil.rmtree(work)
        print("cleaned")
        return 0

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
