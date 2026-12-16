"""Private Q66CN .179 device library and disposable Canopus module staging."""
import os
from pathlib import Path
import shutil
import tempfile


def prepare_run(device: str, probe: Path) -> tuple[Path, Path]:
    root = Path(os.environ.get('Q66_TEST_TMP_ROOT', tempfile.gettempdir())).resolve()
    root.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix=device + '-', dir=root))
    for subdir in ('Devices', 'Downloads', 'Profiles', 'Firmwares'):
        (work / 'lib' / subdir).mkdir(parents=True)
    firmware = probe.parent / 'library/Firmwares/miwear.watch.q66cn_v4.100.179_full_a93678a9'
    (work / 'lib/Firmwares' / firmware.name).symlink_to(firmware.resolve(strict=True))
    return work, stage_probe(work, probe)


def stage_probe(work: Path, probe: Path) -> Path:
    # Preserve the relative Rust source imports and keep build/dist off the source volume.
    repo = probe.parents[2]
    stage = work / probe.relative_to(repo)
    stage.mkdir(parents=True)
    for name in ('Cargo.toml', 'Canopus.toml', 'Cargo.lock'):
        if (probe / name).is_file():
            shutil.copy2(probe / name, stage / name)
    manifest = stage / 'Cargo.toml'
    source = manifest.read_text()
    if '../../../../Canopus/' in source:
        manifest.write_text(source.replace('../../../../Canopus/', f'{repo.parent}/Canopus/'))
    shutil.copytree(probe / 'src', stage / 'src')
    for name in ('daily_record', 'src', 'Cargo.toml', 'Cargo.lock'):
        (work / name).symlink_to(repo / name)
    return stage
