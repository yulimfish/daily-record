#!/usr/bin/env python3
"""Build the incomplete plugin into its isolated build directory."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import zipfile


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--package", action="store_true")
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    target = Path(os.environ.get("CARGO_TARGET_DIR", root.parent / "build" / "astrobox")).resolve()
    command = ["cargo", "build", "--target", "wasm32-wasip2"]
    if args.release:
        command.append("--release")
    if args.offline:
        command.append("--offline")
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target)
    subprocess.run(command, cwd=root, env=env, check=True)
    manifest_path = root / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    wasm = target / "wasm32-wasip2" / ("release" if args.release else "debug") / manifest["entry"]
    dist = target / "dist"
    dist.mkdir(parents=True, exist_ok=True)
    if args.package:
        output = dist / "daily-record-incomplete.abp"
        with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.write(manifest_path, "manifest.json")
            archive.write(wasm, manifest["entry"])
        print(output)


if __name__ == "__main__":
    main()
