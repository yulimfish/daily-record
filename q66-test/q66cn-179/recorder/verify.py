"""Check the isolated recorder probe's private directory after shutdown."""
import argparse
import struct
import wave
from pathlib import Path


def verify(directory):
    expected = [131050, 131050, 57900]
    names = {f'{i}.wav' for i in range(1, 4)} | {'done.bin'}
    if {p.name for p in directory.iterdir()} != names:
        raise ValueError('missing or unexpected probe output')
    first = 0
    for index, frames in enumerate(expected, 1):
        path = directory / f'{index}.wav'
        with wave.open(str(path), 'rb') as wav:
            if wav.getparams()[:4] != (1, 2, 16000, frames) or path.stat().st_size != 44 + frames * 2:
                raise ValueError(f'invalid segment {index}')
            data = wav.readframes(frames)
        if data != b''.join(struct.pack('<H', i % 65536) for i in range(first, first + frames)):
            raise ValueError(f'PCM discontinuity in segment {index}')
        first += frames
    persisted, elapsed = struct.unpack('<II', (directory / 'done.bin').read_bytes())
    if persisted != first:
        raise ValueError('persisted count disagrees with readback')
    print(f'{first} frames verified across {len(expected)} WAVs in {elapsed} ms')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    verify(parser.parse_args().directory)
