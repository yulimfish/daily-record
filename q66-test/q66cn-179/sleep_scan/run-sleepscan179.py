"""Run the Mirage Q66CN 4.100.179 real `algo_sleep` observation probe (no injection).

Boot 1 installs, enables and activates `sleepscan179` (band11_smoke.py shuts the device down
at the end). Boot 2 reboots, reloads the installer so the Supervisor activates the module
again, and then leaves the watch idle while the probe polls the firmware sleep status for
16 minutes. The runner polls `scan.bin` on the live volume until the probe reports
`finished`, shuts the device down, reads the report back and runs `verify.py`.
"""
import os
from pathlib import Path
import struct
import subprocess
import sys
import time
import uuid

probe_dir = Path(__file__).resolve().parent
repo = probe_dir.parents[2]
build = repo / 'build'
run = (build / 'run179').resolve(strict=True)
mirage = Path('/Volumes/Yulimfish/Mirage')
ctl_bin = mirage / 'Packages/MirageKit/.build/debug/miragectl'
bridge_bin = build / 'mirage-bridge/AstroBoxBridge/target/smoke'
device = 'daily-cn179-sleepscan-' + uuid.uuid4().hex[:8]
sys.path.insert(0, str(probe_dir.parent))
from mirage_workspace import prepare_run
work, stage = prepare_run(device, probe_dir)
readback_dir = work / 'readback'
report_path = '/canopus/m.sleepscan179/scan.bin'
poll_seconds = 30
first_report_timeout = 6 * 60
max_wait_seconds = 22 * 60

sys.path.insert(0, str(run / 'canopus/scripts/emu'))
from ui_pages import png_rows  # noqa: E402

env = dict(
    os.environ,
    MIRAGE_ROOT=str(mirage),
    MIRAGECTL=str(ctl_bin),
    MIRAGE_LIBRARY=str(work / 'lib'),
    TMPDIR=str(work),
    MIRAGE_QEMU=str(mirage / 'External/qemu-miwear/build/qemu-system-arm'),
    FACETORY_PACKAGER=str(build / 'Facetory/rust/target/debug/examples/package_lua_watchface'),
    MAB_SMOKE=str(bridge_bin),
    CARGO_HOME=str(build / 'cargo-home'),
    CARGO_TARGET_DIR=str(work / 'target'),
    RUSTUP_HOME=str(build / 'rustup-home'),
    CANOPUS_ROOT=str(run / 'canopus'),
    CANOPUS_SMOKE_DEVICE=device,
    CARGO_NET_OFFLINE='true',
    PATH=f'{build / "py-shim"}:/opt/homebrew/opt/llvm/bin:' + os.environ['PATH'],
)


def ctl(*args, check=True):
    r = subprocess.run([str(ctl_bin), *map(str, args)], env=env, capture_output=True, text=True)
    if check and r.returncode != 0:
        raise RuntimeError(f"miragectl {' '.join(map(str, args))}: {r.stderr or r.stdout}")
    return r.stdout


def installer_page(path):
    rows, bpp = png_rows(path)
    def rgb(x, y):
        return rows[y][x * bpp:x * bpp + 3]
    if min(rgb(20, 100)) > 60 and min(rgb(20, 237)) > 20 and max(rgb(20, 275)) < 10:
        return 'ready'
    if min(rgb(106, 275)) > 8:
        for y in range(80, 400, 3):
            red, _, blue = rgb(20, y)
            if blue > 150 and blue > red + 60:
                return 'log'
    return None


def start_installer(shot):
    for attempt in range(4):
        ctl('screenshot', device, shot)
        page = installer_page(shot)
        if page == 'log':
            return
        if page == 'ready':
            ctl('tap', device, 106, 237)
            return
        if attempt == 0:
            ctl('tap', device, 106, 260)
        elif attempt < 3:
            ctl('swipe', device, 5, 260, 202, 260, 300)
        else:
            break
        time.sleep(1.5)
    raise RuntimeError(f'Installer watchface not visible: {shot}')


def run_bridge(port, key, addr, state, *methods):
    r = subprocess.run(
        [str(bridge_bin), str(port), key, str(state), *methods],
        env=dict(env, MAB_BAND=addr),
        capture_output=True,
        text=True,
        timeout=180,
    )
    out = (r.stdout or '') + (r.stderr or '')
    if r.returncode != 0 or '"ok":false' in out:
        raise RuntimeError(f'Bridge request failed (exit {r.returncode})')
    return out


def boot_and_reload(abstate, tag):
    ctl('boot', device, '--no-shell')
    time.sleep(60)
    info = ctl('info', device)
    addr = [l.split()[-1] for l in info.splitlines() if l.startswith('bt addr')][0]
    key = [l.split()[-1] for l in info.splitlines() if l.startswith('bound')][0]
    port = [l for l in ctl('list').splitlines() if device in l][0].split('BT :')[1].rstrip(')')
    run_bridge(port, key, addr, abstate, 'setWatchface={"id":"000000000031"}')
    time.sleep(10)
    start_installer(work / f'{tag}-installer.png')
    for _ in range(15):
        time.sleep(3)
        ctl('tap', device, 106, 30)
    run_bridge(port, key, addr, abstate, 'setWatchface={"id":"000000000032"}')
    time.sleep(5)


def finished_flag(path: Path):
    try:
        raw = path.read_bytes()
    except OSError:
        return None
    if len(raw) != 160 or raw[:4] != b'SCN1':
        return None
    return struct.unpack('<39I', raw[4:])[14]


command = [
    sys.executable, '-B', '-u', 'scripts/emu/band11_smoke.py',
    '179', '--region', 'cn',
    '--module', str(stage),
    '--activate', '--keep-device',
]
print('device:', device, flush=True)
try:
    with (work / 'boot1.log').open('w') as log:
        result = subprocess.run(command, cwd=run / 'canopus', env=env, stdout=log, stderr=subprocess.STDOUT)
    boot1_log = (work / 'boot1.log').read_text(errors='replace')
    print('Installer log:', work / 'boot1.log', flush=True)
    if result.returncode != 0:
        sys.exit(result.returncode)

    abstate = list(work.glob('canopus-b11-*/abstate'))[0]

    print('=== BOOT 2 (idle observation, no injection) ===', flush=True)
    boot_and_reload(abstate, 'boot2')

    live_report = work / 'scan-live.bin'
    started = time.time()
    deadline = started + max_wait_seconds
    finished = None
    seen = False
    while time.time() < deadline:
        time.sleep(poll_seconds)
        if live_report.exists():
            live_report.unlink()
        ctl('fs', 'get', device, 'live', report_path, str(live_report), check=False)
        finished = finished_flag(live_report)
        if finished is not None:
            seen = True
        if finished == 1:
            break
        if not seen and time.time() - started > first_report_timeout:
            print(f'warning: no live report yet after {first_report_timeout}s; waiting for shutdown readback', flush=True)
    print(f'probe finished flag: {finished}', flush=True)

    ctl('shutdown', device)

    print('readback:', readback_dir, flush=True)
    readback_dir.mkdir(parents=True)
    ls_out = ctl('fs', 'ls', device, 'nand_data', '/canopus/m.sleepscan179')
    for line in ls_out.splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[0].startswith('-'):
            name = parts[-1]
            ctl('fs', 'get', device, 'nand_data', f'/canopus/m.sleepscan179/{name}', str(readback_dir / name))

    subprocess.run([sys.executable, str(probe_dir / 'verify.py'), str(readback_dir / 'scan.bin')], check=True)
    (work / 'run.log').write_text(boot1_log + '\n' + ls_out + '\n')
finally:
    subprocess.run([str(ctl_bin), 'shutdown', device], env=env, capture_output=True, timeout=45)
    print('Shutdown complete', flush=True)
