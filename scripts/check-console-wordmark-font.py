#!/usr/bin/env python3
"""Fail the ISO build if its console font cannot render the original wordmark."""
import gzip
from pathlib import Path
import struct
import sys


def missing_wordmark_glyphs(path):
    data = gzip.decompress(Path(path).read_bytes())
    if data[:2] != b'\x36\x04' or len(data) < 4 or not data[2] & 6:
        raise ValueError('Expected a Debian PSF1 font with a Unicode table')
    count = 512 if data[2] & 1 else 256
    offset = 4 + count * data[3]
    table = data[offset:]
    if not table or len(table) % 2:
        raise ValueError('Truncated console font Unicode table')
    direct = set()
    sequence = False
    for (codepoint,) in struct.iter_unpack('<H', table):
        if codepoint == 0xffff:
            sequence = False
        elif codepoint == 0xfffe:
            sequence = True
        elif not sequence:
            direct.add(codepoint)
    return {ord(char) for char in '▀▄█'} - direct


if __name__ == '__main__':
    missing = missing_wordmark_glyphs(sys.argv[1])
    if missing:
        raise SystemExit('Console font lacks wordmark glyphs: ' +
                         ', '.join(f'U+{value:04X}' for value in sorted(missing)))
    print('Console font contains every original wordmark glyph')
