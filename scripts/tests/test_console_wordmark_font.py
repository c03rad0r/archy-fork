import gzip
import importlib.util
from pathlib import Path
import struct
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('font_check', ROOT / 'scripts/check-console-wordmark-font.py')
font_check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(font_check)


class ConsoleWordmarkFontTests(unittest.TestCase):
    def check_font(self, codes):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'font.psf.gz'
            payload = b'\x36\x04\x02\x10' + bytes(256 * 16)
            payload += struct.pack('<' + 'H' * len(codes), *codes)
            path.write_bytes(gzip.compress(payload))
            return font_check.missing_wordmark_glyphs(path)

    def test_full_block_without_half_blocks_is_rejected(self):
        self.assertEqual(self.check_font([0x2588, 0xffff]), {0x2580, 0x2584})

    def test_each_original_glyph_is_supported(self):
        self.assertEqual(self.check_font([0x2580, 0xffff, 0x2584, 0xffff, 0x2588, 0xffff]), set())

    def test_multi_character_sequence_does_not_claim_a_single_glyph(self):
        self.assertEqual(self.check_font([0x2588, 0xfffe, 0x2580, 0x2584, 0xffff]), {0x2580, 0x2584})

    def test_installer_and_rootfs_choose_the_qualified_font(self):
        builder = (ROOT / 'image-recipe/_archived/build-auto-installer-iso.sh').read_text()
        self.assertIn('console-setup/fontface47 select VGA', builder)
        self.assertIn('console-setup/fontsize-fb47 select 14', builder)
        self.assertIn('FONTFACE="VGA"\nFONTSIZE="14"', builder)
        self.assertIn('RUN python3 /usr/local/lib/archipelago/check-console-wordmark-font.py /usr/share/consolefonts/Uni2-VGA14.psf.gz', builder)


if __name__ == '__main__':
    unittest.main()
