import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "archive_config", Path(__file__).resolve().parents[1] / "archive-stale-bitcoin-config.py"
)
helper = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helper)


class ArchiveConfigTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def test_fresh_install_and_repeat_are_noops(self):
        self.assertFalse(helper.archive(self.root / "absent"))
        self.assertFalse(helper.archive(self.root))
        self.assertEqual(list(self.root.iterdir()), [])

    def test_archive_preserves_inode_private_mode_and_all_data(self):
        config = self.root / "bitcoin.conf"
        config.write_bytes(b"rpcpassword=fixture-only\n")
        config.chmod(0o600)
        before = config.stat()
        wallet = self.root / "wallet.dat"
        wallet.write_bytes(b"preserve-wallet")
        self.assertTrue(helper.archive(self.root))
        backup, = self.root.glob("bitcoin.conf.disabled-*")
        self.assertEqual(backup.stat().st_ino, before.st_ino)
        self.assertEqual(backup.stat().st_mode, before.st_mode)
        self.assertEqual(backup.read_bytes(), b"rpcpassword=fixture-only\n")
        self.assertEqual(wallet.read_bytes(), b"preserve-wallet")
        self.assertFalse(helper.archive(self.root))

    def test_config_symlink_is_preserved_without_touching_target(self):
        target = self.root / "wallet.dat"
        target.write_bytes(b"wallet")
        config = self.root / "bitcoin.conf"
        config.symlink_to(target)
        with self.assertRaises(ValueError):
            helper.archive(self.root)
        self.assertTrue(config.is_symlink())
        self.assertEqual(target.read_bytes(), b"wallet")

    def test_backup_collision_preserves_both_files(self):
        config = self.root / "bitcoin.conf"
        config.write_bytes(b"original")
        backup = self.root / "bitcoin.conf.disabled-collision"
        backup.write_bytes(b"previous")
        with patch.object(helper.secrets, "token_hex", return_value="collision"):
            with self.assertRaises(FileExistsError):
                helper.archive(self.root)
        self.assertEqual(config.read_bytes(), b"original")
        self.assertEqual(backup.read_bytes(), b"previous")

    def test_symlink_data_directory_is_refused(self):
        link = self.root / "alias"
        link.symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(OSError):
            helper.archive(link)


if __name__ == "__main__":
    unittest.main()
