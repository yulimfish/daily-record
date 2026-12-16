#!/usr/bin/env python3
"""Setup and boot Daily-Q66-Connect on Mirage .179 with daily_record transfer probe."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys

HERE = Path(__file__).resolve().parent
WT_ROOT = HERE.parents[2]
MAIN_REPO = WT_ROOT
BUILD = MAIN_REPO / "build"
MIRAGE = Path("/Volumes/Yulimfish/Mirage")
CTL_BIN = MIRAGE / "Packages/MirageKit/.build/debug/miragectl"
BRIDGE_BIN = BUILD / "mirage-bridge/AstroBoxBridge/target/smoke"
FACETORY_PACKAGER = BUILD / "Facetory/rust/target/debug/examples/package_lua_watchface"
RUN179 = (BUILD / "run179").resolve(strict=True)
DEVICE = "Daily-Q66-Connect"


def make_env() -> tuple[dict[str, str], Path]:
    work = Path("/tmp/daily179-transfer")
    lib = work / "lib"
    work.mkdir(parents=True, exist_ok=True)
    lib.mkdir(parents=True, exist_ok=True)
    for d in ("Devices", "Downloads", "Profiles"):
        (lib / d).mkdir(exist_ok=True)
    fw_dir = lib / "Firmwares" / "miwear.watch.q66cn_v4.100.179_full_a93678a9"
    if (lib / "Firmwares").is_symlink():
        (lib / "Firmwares").unlink()
    (lib / "Firmwares").mkdir(exist_ok=True)
    if not fw_dir.exists():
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


def stage_daily_record(work: Path) -> Path:
    stage = work / "stage"
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True)
    shutil.copytree(WT_ROOT / "daily_record/src", stage / "src")
    cargo_toml = (WT_ROOT / "daily_record/Cargo.toml").read_text()
    cargo_toml = cargo_toml.replace(
        'daily-record-core = { path = ".." }',
        f'daily-record-core = {{ path = "{WT_ROOT}" }}',
    )
    cargo_toml = cargo_toml.replace(
        '../build/Aeris-UI/crates/aeris-ui',
        f'{WT_ROOT}/build/Aeris-UI/crates/aeris-ui',
    )
    (stage / "Cargo.toml").write_text(cargo_toml)
    shutil.copy2(WT_ROOT / "daily_record/Cargo.lock", stage / "Cargo.lock")
    shutil.copy2(WT_ROOT / "daily_record/Canopus-179.toml", stage / "Canopus.toml")

    # In the staged Mirage probe copy only: seed a 1.wav + idx_1.bin and enable export on activate.
    lib_rs = stage / "src/lib.rs"
    src = lib_rs.read_text()
    hook = """
fn seed_demo_recording(cfs: &storage::CanopusFs) {
    use storage::FsOps;
    use sha2::{Digest, Sha256};
    use daily_record_core::segment_index::{append_segment, scan, SegmentRecord};
    if cfs.exists(b"idx_1.bin\\0") && cfs.exists(b"1.wav\\0") {
        return;
    }
    const FRAMES: u32 = 2048;
    const PCM_BYTES: u32 = FRAMES * 2;
    const TOTAL_BYTES: usize = 44 + PCM_BYTES as usize;
    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&(36 + PCM_BYTES).to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes());
    hdr[22..24].copy_from_slice(&1u16.to_le_bytes());
    hdr[24..28].copy_from_slice(&16_000u32.to_le_bytes());
    hdr[28..32].copy_from_slice(&32_000u32.to_le_bytes());
    hdr[32..34].copy_from_slice(&2u16.to_le_bytes());
    hdr[34..36].copy_from_slice(&16u16.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&PCM_BYTES.to_le_bytes());
    if cfs.exists(b"1.tmp\\0") { let _ = cfs.remove(b"1.tmp\\0"); }
    let Ok(fd) = cfs.open(b"1.tmp\\0", FS_CREATE | FS_WRITE | FS_TRUNC) else { return; };
    let mut hasher = Sha256::new();
    if storage::write_all_fd(cfs, fd, &hdr).is_err() { let _ = cfs.close(fd); return; }
    hasher.update(&hdr);
    let mut chunk = [0u8; 256];
    let mut frame_idx = 0usize;
    while frame_idx < FRAMES as usize {
        let n_frames = core::cmp::min(128, FRAMES as usize - frame_idx);
        for j in 0..n_frames {
            let sample = (((frame_idx + j) * 37) & 0xffff) as u16;
            chunk[j * 2..j * 2 + 2].copy_from_slice(&sample.to_le_bytes());
        }
        let slice = &chunk[..n_frames * 2];
        if storage::write_all_fd(cfs, fd, slice).is_err() { let _ = cfs.close(fd); return; }
        hasher.update(slice);
        frame_idx += n_frames;
    }
    if cfs.sync(fd).is_err() || cfs.close(fd).is_err() || cfs.rename(b"1.tmp\\0", b"1.wav\\0").is_err() { return; }
    let wav_hash: [u8; 32] = hasher.finalize().into();
    let session = *b"DAILYREC-XFER-01";
    let mut io = storage::FsIndexIo::new(cfs);
    let Ok(mut cursor) = scan(&mut io, session, |_, _| {}) else { return; };
    let _ = append_segment(&mut io, &mut cursor, &SegmentRecord {
        first_frame: 0, frames: u64::from(FRAMES), sample_rate: 16_000, channels: 1,
        bytes: TOTAL_BYTES as u64, sha256: wav_hash, reason: REASON_NORMAL,
    });
}
"""
    src = src.replace(
        "            STARTUP_RECOVERY.store(rec_code, Ordering::Release);",
        "            STARTUP_RECOVERY.store(rec_code, Ordering::Release);\n            seed_demo_recording(&cfs);\n            set_export_enabled(true);",
    )
    src = src + "\n" + hook
    lib_rs.write_text(src)
    return stage


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["setup", "boot", "shutdown", "info", "clean"])
    args = parser.parse_args()
    env, work = make_env()

    if args.action == "setup":
        stage = stage_daily_record(work)
        # Clean previous Daily-Q66-Connect if any
        ctl(env, "shutdown", DEVICE, check=False)
        ctl(env, "delete", DEVICE, check=False)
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
        with log_path.open("w") as f:
            r = subprocess.run(cmd, cwd=RUN179 / "canopus", env=env, stdout=f, stderr=subprocess.STDOUT)
        out = log_path.read_text(errors="replace")
        print(out)
        if r.returncode != 0:
            return r.returncode
        ls_out = ctl(env, "fs", "ls", DEVICE, "nand_data", "/canopus/m.daily_record")
        print("/canopus/m.daily_record:", ls_out.strip())
        return 0

    if args.action == "boot":
        print(ctl(env, "boot", DEVICE))
        print(ctl(env, "list"))
        print(ctl(env, "info", DEVICE))
        return 0

    if args.action == "shutdown":
        print(ctl(env, "shutdown", DEVICE, check=False))
        return 0

    if args.action == "info":
        print(ctl(env, "list"))
        print(ctl(env, "info", DEVICE))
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
