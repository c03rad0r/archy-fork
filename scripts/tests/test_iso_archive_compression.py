"""Exercise the builder's archive staging with real GNU tar and disposable data."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[2]

class ArchiveCompression(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        source = (REPO / 'image-recipe/_archived/build-auto-installer-iso.sh').read_text()
        start = source.index('compress_iso_archive() {')
        end = source.index('\n}\ncompress_iso_archive', start) + 2
        self.script = source[start:end] + '\ncompress_iso_archive "$1" "$2"\n'

    def stage(self, source):
        result = self.root / 'payload.tar'
        subprocess.run(['bash', '-euo', 'pipefail', '-c', self.script, 'fixture', str(source), str(result)], check=True, capture_output=True)
        return result

    def test_compressed_tar_autodetection_preserves_contents_modes_and_links(self):
        tree = self.root / 'tree'; tree.mkdir()
        original = tree / 'program'; original.write_bytes(b'release payload\n' * 10000); original.chmod(0o751)
        os.link(original, tree / 'hardlink'); (tree / 'symlink').symlink_to('program')
        archive = self.root / 'original.tar'
        subprocess.run(['tar', '-cf', str(archive), '-C', str(tree), '.'], check=True)
        result = self.stage(archive)
        self.assertLess(result.stat().st_size, archive.stat().st_size)
        self.assertEqual(subprocess.check_output(['gzip', '-dc', str(result)]), archive.read_bytes())
        out = self.root / 'installed'; out.mkdir()
        subprocess.run(['tar', '-xf', str(result), '-C', str(out)], check=True)
        self.assertEqual((out / 'program').read_bytes(), original.read_bytes())
        self.assertEqual((out / 'program').stat().st_mode & 0o777, 0o751)
        self.assertEqual((out / 'program').stat().st_ino, (out / 'hardlink').stat().st_ino)
        self.assertEqual(os.readlink(out / 'symlink'), 'program')

    def test_incompressible_input_is_kept_without_size_growth(self):
        source = self.root / 'random-input'; source.write_bytes(os.urandom(4096))
        self.assertEqual(self.stage(source).read_bytes(), source.read_bytes())

if __name__ == '__main__':
    unittest.main()
