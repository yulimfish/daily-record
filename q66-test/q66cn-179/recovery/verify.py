"""Check the isolated cross-reboot recovery probe's private directory after shutdown."""
import argparse
import hashlib
import struct
import wave
from pathlib import Path

SEG1_FRAMES = 131050
SEG2_FRAMES = 16000
ODD_TAIL = b'\xaa'
CORRUPT_BODY = b'corrupt-existing-file'
PREFIX_MAGIC = b'DRP1'


def expected_pcm(first, count):
    return b''.join(struct.pack('<H', i % 65536) for i in range(first, first + count))


def check_wav(path, first, frames):
    with wave.open(str(path), 'rb') as wav:
        if wav.getparams()[:4] != (1, 2, 16000, frames) or path.stat().st_size != 44 + frames * 2:
            raise ValueError(f'invalid wav metadata or size: {path.name}')
        data = wav.readframes(frames)
    if data != expected_pcm(first, frames):
        raise ValueError(f'PCM mismatch in {path.name}')
    return data


def check_prefix(path):
    raw = path.read_bytes()
    if len(raw) != 64:
        raise ValueError(f'unexpected prefix.bin length: {len(raw)}')
    magic, segment, header_offset, verified_pcm_len, sample_rate, channels, reserved = struct.unpack(
        '<4sIQQIHH', raw[:32]
    )
    digest = raw[32:64]
    if magic != PREFIX_MAGIC:
        raise ValueError(f'invalid prefix.bin magic: {magic!r}')
    if digest != hashlib.sha256(raw[:32]).digest():
        raise ValueError('prefix.bin sha256 mismatch')
    if (segment, header_offset, verified_pcm_len, sample_rate, channels, reserved) != (
        2, 44, SEG2_FRAMES * 2 + 1, 16000, 1, 0
    ):
        raise ValueError('unexpected prefix.bin fields')


def verify_boot1(directory):
    expected_names = {'1.wav', 'open.tmp', 'prefix.bin'}
    actual_names = {p.name for p in directory.iterdir()}
    if actual_names != expected_names:
        raise ValueError(f'unexpected boot1 directory contents: {sorted(actual_names)}')

    check_wav(directory / '1.wav', 0, SEG1_FRAMES)
    seg2_pcm = expected_pcm(SEG1_FRAMES, SEG2_FRAMES)
    raw_open = (directory / 'open.tmp').read_bytes()
    if raw_open != (b'\x00' * 44) + seg2_pcm + ODD_TAIL:
        raise ValueError('boot1 open.tmp mismatch')
    check_prefix(directory / 'prefix.bin')
    print(
        f'verified boot1 pre-reboot state: 1.wav ({SEG1_FRAMES} frames), '
        f'unsealed open.tmp ({len(raw_open)} B), synced prefix.bin (64 B), no 2.wav/done.bin'
    )


def verify_boot2(directory):
    expected_names = {'1.wav', '2.wav', 'open.tmp', 'prefix.bin', 'corrupt.wav', 'done.bin'}
    actual_names = {p.name for p in directory.iterdir()}
    if actual_names != expected_names:
        raise ValueError(f'unexpected boot2 directory contents: {sorted(actual_names)}')

    check_wav(directory / '1.wav', 0, SEG1_FRAMES)
    seg2_pcm = check_wav(directory / '2.wav', SEG1_FRAMES, SEG2_FRAMES)

    raw_open = (directory / 'open.tmp').read_bytes()
    if raw_open != (b'\x00' * 44) + seg2_pcm + ODD_TAIL:
        raise ValueError('open.tmp was modified or truncated')

    check_prefix(directory / 'prefix.bin')

    if (directory / 'corrupt.wav').read_bytes() != CORRUPT_BODY:
        raise ValueError('corrupt.wav was overwritten or modified')

    done = (directory / 'done.bin').read_bytes()
    if len(done) != 48:
        raise ValueError(f'unexpected done.bin length: {len(done)}')
    frames, discarded, repeat_ok, corrupt_rejected = struct.unpack('<IIII', done[:16])
    recorded_sha = done[16:48]
    actual_sha = hashlib.sha256((directory / '2.wav').read_bytes()).digest()

    if frames != SEG2_FRAMES:
        raise ValueError(f'unexpected recovered frames: {frames}')
    if discarded != 1:
        raise ValueError(f'unexpected discarded tail bytes: {discarded}')
    if repeat_ok != 1:
        raise ValueError('idempotent repeat recovery did not succeed')
    if corrupt_rejected != 1:
        raise ValueError('corrupt destination was not rejected')
    if recorded_sha != actual_sha:
        raise ValueError('recorded sha256 disagrees with 2.wav')

    print(
        f'verified boot2 cross-reboot recovery: 1.wav ({SEG1_FRAMES} frames), '
        f'recovered 2.wav ({frames} frames, discarded {discarded} B, sha256={actual_sha.hex()[:16]}...), '
        f'preserved open.tmp, prefix.bin and corrupt.wav, repeat_ok=1, corrupt_rejected=1'
    )


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--phase', choices=['boot1', 'boot2'], default='boot2')
    args = parser.parse_args()
    if args.phase == 'boot1':
        verify_boot1(args.directory)
    else:
        verify_boot2(args.directory)
