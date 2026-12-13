import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

script_dir = Path(__file__).resolve().parent
repo = script_dir.parent
parent_build = Path('/Volumes/Yulimfish/Projects/Daily record/build')
run = (parent_build / 'run179').resolve(strict=True)
mirage = Path('/Volumes/Yulimfish/Mirage')
ctl_bin = mirage / 'Packages/MirageKit/.build/debug/miragectl'
bridge_bin = parent_build / 'mirage-bridge/AstroBoxBridge/target/smoke'
packager_bin = parent_build / 'Facetory/rust/target/debug/examples/package_lua_watchface'
canopus_bin = run / 'canopus/target/debug/canopus'
device = 'Daily-Q66-Sleep'

work = run / f'sleep-longrun-{int(time.time())}'
work.mkdir(mode=0o700, parents=True, exist_ok=True)
iso_lib = work / 'lib'
iso_lib.mkdir(mode=0o700, parents=True, exist_ok=True)
(iso_lib / 'Devices').mkdir(mode=0o700, exist_ok=True)
(iso_lib / 'Downloads').mkdir(mode=0o700, exist_ok=True)
subprocess.run(['cp', '-Rc', str(run / 'lib/Firmwares'), str(iso_lib / 'Firmwares')], check=True)
subprocess.run(['cp', '-Rc', str(run / 'lib/Profiles'), str(iso_lib / 'Profiles')], check=True)

module_dir = repo / 'q66-test/q66cn-179/sleep_longrun'
readback_dir = work / 'readback'

sys.path.insert(0, str(run / 'canopus/scripts/emu'))
from ui_pages import png_rows  # noqa: E402
import band11_smoke  # noqa: E402

env = dict(
    os.environ,
    MIRAGE_ROOT=str(mirage),
    MIRAGECTL=str(ctl_bin),
    MIRAGE_LIBRARY=str(iso_lib),
    TMPDIR=str(work),
    MIRAGE_QEMU=str(mirage / 'External/qemu-miwear/build/qemu-system-arm'),
    FACETORY_PACKAGER=str(packager_bin),
    MAB_SMOKE=str(bridge_bin),
    CARGO_HOME=str(parent_build / 'cargo-home'),
    RUSTUP_HOME=str(parent_build / 'rustup-home'),
    CANOPUS_ROOT=str(run / 'canopus'),
    CANOPUS_SMOKE_DEVICE=device,
    CARGO_NET_OFFLINE='true',
    PATH='/opt/homebrew/opt/llvm/bin:' + os.environ['PATH'],
)


def ctl(*args, check=True):
    r = subprocess.run([str(ctl_bin), *map(str, args)], env=env, capture_output=True, text=True)
    if check and r.returncode != 0:
        raise RuntimeError(f"miragectl {' '.join(map(str, args))}: {r.stderr or r.stdout}")
    return r.stdout


def package_face(src_dir: Path, face_id: str, out_bin: Path):
    band11_smoke.png(src_dir / 'preview.png')
    subprocess.run(
        [str(packager_bin), str(src_dir), '--name', 'Canopus', '--package-id', face_id, '--width', '212', '--height', '520', '-o', str(out_bin)],
        env=env,
        check=True,
    )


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
    need_pair = not Path(state).exists()
    proc = subprocess.Popen(
        [str(bridge_bin), str(port), key, str(state), *methods],
        env=dict(env, MAB_BAND=addr),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    deadline = time.time() + 180
    while proc.poll() is None and time.time() < deadline:
        if need_pair:
            ctl('tap', device, 106, 478, check=False)
        time.sleep(2)
    out, _ = proc.communicate(timeout=10)
    print(f'bridge({" ".join(methods[:2])}):\n' + out[-1200:], flush=True)
    if proc.returncode != 0 or '"ok":false' in out:
        raise RuntimeError('bridge failed:\n' + out[-2000:])
    return out


# 1. Build & package sleep179
print('Building & packaging sleep179...', flush=True)
subprocess.run([str(canopus_bin), 'build'], cwd=module_dir, env=env, check=True)
subprocess.run([str(canopus_bin), 'package'], cwd=module_dir, env=env, check=True)
package = module_dir / 'dist/sleep179-1.0.0.canopus'

# 2. Prepare installer + e2e watchfaces
canopus_root = run / 'canopus'
inst_dir = work / 'installer'
inst_dir.mkdir()
prebuilt_inst = parent_build / 'installer-cn179'
for f in [prebuilt_inst / 'main.lua', *prebuilt_inst.glob('*.bin')]:
    shutil.copy(f, inst_dir / f.name)
installer_bin = work / 'installer.bin'
package_face(inst_dir, '000000000031', installer_bin)

e2e_dir = work / 'e2e_wf'
e2e_dir.mkdir()
(e2e_dir / 'manifest.json').write_text('{"id":"000000000032","name":"e2e"}\n')
shutil.copy(canopus_root / 'scripts/emu/band11/e2e_services.lua', e2e_dir / 'main.lua')
e2e_bin = work / 'e2e.bin'
package_face(e2e_dir, '000000000032', e2e_bin)

abstate = work / 'abstate'
fw = 'miwear.watch.q66cn_v4.100.179_full_a93678a9'

print('device:', device, flush=True)
try:
    ctl('create', device, '--firmware', fw)
    ctl('boot', device, '--no-shell')
    time.sleep(60)
    info = ctl('info', device)
    addr = [l.split()[-1] for l in info.splitlines() if l.startswith('bt addr')][0]
    key = [l.split()[-1] for l in info.splitlines() if l.startswith('bound')][0]
    port = [l for l in ctl('list').splitlines() if device in l][0].split('BT :')[1].rstrip(')')

    print('Installing installer watchface...', flush=True)
    run_bridge(port, key, addr, abstate, f'install={{"path":"{installer_bin}","kind":"watchface"}}', 'setWatchface={"id":"000000000031"}')
    time.sleep(10)
    start_installer(work / 'installer-start.png')
    for _ in range(15):
        time.sleep(3)
        ctl('tap', device, 106, 30)

    print('Installing e2e watchface...', flush=True)
    run_bridge(port, key, addr, abstate, f'install={{"path":"{e2e_bin}","kind":"watchface"}}')
    time.sleep(3)
    print('Installing sleep179.canopus & activating via e2e watchface...', flush=True)
    run_bridge(port, key, addr, abstate, f'install={{"path":"{package}","kind":"canopus"}}', 'setWatchface={"id":"000000000032"}', 'canopusModules')

    # Wait for activation + long-run screen-off capture (>= 2 full 256 KiB segments + partial) + sleep/wake!
    print('Waiting for sleep_done.bin on live device (screen-off + sleep/wake)...', flush=True)
    deadline = time.time() + 120
    done = False
    while time.time() < deadline:
        time.sleep(5)
        live_ls = ctl('fs', 'ls', device, 'live', '/data/canopus/m.sleep179', check=False)
        if 'sleep_done.bin' in live_ls:
            print('sleep_done.bin detected on live device!', flush=True)
            done = True
            break
    if not done:
        e2e_log = ctl('fs', 'get', device, 'live', '/data/canopus/e2e.log', check=False)
        print('e2e.log:\n' + e2e_log, flush=True)
        live_ls = ctl('fs', 'ls', device, 'live', '/data/canopus/m.sleep179', check=False)
        print('live /data/canopus/m.sleep179:\n' + live_ls, flush=True)
        raise RuntimeError('Timed out waiting for sleep_done.bin')

    ctl('shutdown', device)
    ls_out = ctl('fs', 'ls', device, 'nand_data', '/canopus/m.sleep179')
    print('=== nand_data /canopus/m.sleep179 ===\n' + ls_out, flush=True)

    if readback_dir.exists():
        shutil.rmtree(readback_dir)
    readback_dir.mkdir(parents=True)
    for line in ls_out.splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[0].startswith('-'):
            name = parts[-1]
            ctl('fs', 'get', device, 'nand_data', f'/canopus/m.sleep179/{name}', str(readback_dir / name))

    v = subprocess.run(
        [sys.executable, str(module_dir / 'verify.py'), str(readback_dir)],
        capture_output=True, text=True, check=True,
    )
    print(v.stdout, flush=True)
    (module_dir / 'run.log').write_text(ls_out + '\n' + v.stdout + '\n')
finally:
    subprocess.run([str(ctl_bin), 'shutdown', device], env=env, capture_output=True, timeout=45)
    print('Shutdown complete', flush=True)
