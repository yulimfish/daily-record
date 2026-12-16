"""Run the Mirage Q66CN 4.100.179 low-space acceptance probe.

Boot 1 installs, enables and activates `lowspace179`. Boot 2 reboots and reloads the
installer so the Supervisor activates the module again; the probe then fills the module
directory until `statfs("/data")` reports a net budget inside the low-space warning band,
captures until the recorder refuses a write, and records what was sealed and closed.
Boot 2 has no shell, so the runner cannot read the live volume; it waits the probe out,
shuts the device down, reads the small files plus two filler samples back (filler sizes
come from `fs ls`) and runs `verify.py`.
"""
import os
from pathlib import Path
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
device = 'daily-cn179-lowspace-' + uuid.uuid4().hex[:8]
sys.path.insert(0, str(probe_dir.parent))
from mirage_workspace import prepare_run
work, stage = prepare_run(device, probe_dir)
readback_dir = work / 'readback'
module_path = '/canopus/m.lowspace179'
wait_seconds = 8 * 60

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
    DAILY_RECORD_MIRAGE_FIXTURE='1',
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

    print('=== BOOT 2 (fill /data, then low-space capture) ===', flush=True)
    boot_and_reload(abstate, 'boot2')

    # Boot 2 runs without a shell, so `fs get ... live` cannot answer; wait the probe out instead.
    print(f'waiting {wait_seconds}s for fill + low-space capture', flush=True)
    for minute in range(wait_seconds // 60):
        time.sleep(60)
        print(f'  ... {minute + 1} min', flush=True)
    print('probe wait finished; shutting down for readback', flush=True)

    ctl('shutdown', device)

    print('readback:', readback_dir, flush=True)
    readback_dir.mkdir(parents=True)
    ls_out = ctl('fs', 'ls', device, 'nand_data', module_path)
    (readback_dir / 'ls.txt').write_text(ls_out)
    names = [line.split()[-1] for line in ls_out.splitlines()
             if len(line.split()) >= 3 and line.split()[0].startswith('-')]
    fillers = [n for n in names if n.startswith('fill_')]
    sample = set(fillers[:1] + fillers[-1:])
    for name in names:
        if name in sample or not name.startswith('fill_'):
            ctl('fs', 'get', device, 'nand_data', f'{module_path}/{name}', str(readback_dir / name))

    (work / 'run.log').write_text(boot1_log + '\n' + ls_out + '\n')
    verify = subprocess.run([sys.executable, str(probe_dir / 'verify.py'), str(readback_dir)])
    sys.exit(verify.returncode)
finally:
    subprocess.run([str(ctl_bin), 'shutdown', device], env=env, capture_output=True, timeout=45)
    print('Shutdown complete', flush=True)
