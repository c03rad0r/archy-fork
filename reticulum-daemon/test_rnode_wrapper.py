"""Synthetic RNS 1.3.5 serial/crypto fixtures; never opens a real tty."""
import hashlib
import os
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import patch

import archy_rnodeconf as wrapper


class WrapperTests(unittest.TestCase):
    def test_exit_zero_without_writer_is_failure(self):
        for message in ("Could not find specified port", "Device signature validated", "RNode did not respond"):
            def main():
                print(message)
                raise SystemExit(0)
            with self.assertRaises(ValueError):
                wrapper.install(SimpleNamespace(main=main), "/dev/ttyACM0")

    def test_actual_writer_exit_is_required(self):
        import subprocess
        def main():
            subprocess.call(["esptool", "write_flash", "0x0", "fixture.bin"])
        for code in (0, 1):
            with patch.object(subprocess, "call", return_value=code):
                if code:
                    with self.assertRaises(ValueError):
                        wrapper.install(SimpleNamespace(main=main), "/dev/ttyACM0")
                else:
                    wrapper.install(SimpleNamespace(main=main), "/dev/ttyACM0")

    def test_arbitrary_and_missing_targets_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            alias = os.path.join(directory, "radio")
            os.symlink("/dev/null", alias)
            for path in (alias, "/dev/null", "/dev/ttyACM99999999", "--help"):
                with self.assertRaises((ValueError, OSError)):
                    wrapper.serial_target(path)


class SyntheticSerialTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.home = tempfile.TemporaryDirectory()
        # Upstream creates its cache on import. Keep it outside real app/home data.
        with patch.dict(os.environ, HOME=cls.home.name):
            from RNS.Utilities import rnodeconf
        cls.rns = rnodeconf
        from cryptography.hazmat.primitives.asymmetric import rsa
        from cryptography.hazmat.primitives import serialization
        cls.key = rsa.generate_private_key(public_exponent=65537, key_size=1024)
        pub = cls.key.public_key().public_bytes(serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo)
        cls.rns.known_keys = [["LOCAL", pub.hex()]]

    @classmethod
    def tearDownClass(cls):
        cls.home.cleanup()

    def radio(self, *, corrupt_signature=False, mismatch=False, missing=False):
        from cryptography.hazmat.primitives import hashes
        from cryptography.hazmat.primitives.asymmetric import padding
        r = self.rns
        eeprom = bytearray(256)
        eeprom[:11] = bytes([0xC3, 0xC8, 1, 0, 0, 0, 7, 0, 0, 0, 1])
        checksum = hashlib.md5(eeprom[:11]).digest()
        eeprom[11:27] = checksum
        eeprom[27:155] = self.key.sign(checksum, padding.PSS(mgf=padding.MGF1(hashes.SHA256()), salt_length=padding.PSS.MAX_LENGTH), hashes.SHA256())
        eeprom[155] = 0x73
        if corrupt_signature:
            eeprom[28] ^= 1
        def frame(command, data):
            return bytes([0xC0, command]) + r.KISS.escape(bytes(data)) + b'\xc0'
        stream = frame(0x08, [0x46]) + frame(0x50, [1, 86])
        stream += frame(0x60, b'\x01' + b'a' * 32)
        if not missing:
            stream += frame(0x60, b'\x02' + (b'b' if mismatch else b'a') * 32)
        stream += frame(0x51, eeprom)

        class Serial:
            name = "synthetic-only"
            def __init__(self): self.data = bytearray(stream)
            @property
            def is_open(self): return bool(self.data)
            @property
            def in_waiting(self): return len(self.data)
            def read(self, count):
                result = bytes(self.data[:count])
                del self.data[:count]
                return result

        node = r.RNode(Serial())
        node.readLoop()  # exercise upstream's actual KISS unescaping/parser
        node.parse_eeprom()  # actual RSA verification, not a boolean mock
        return node

    def test_serial_eeprom_signature_and_firmware_are_verified(self):
        result = wrapper.verified_state(self.radio(), "heltecv4")
        self.assertEqual(result["firmware"], "1.86")
        self.assertEqual(result["sha256"], (b'a' * 32).hex())

    def test_corrupt_signature_missing_hash_mismatch_wrong_board_and_disconnect(self):
        for options in ({"corrupt_signature": True}, {"mismatch": True}, {"missing": True}):
            with self.subTest(options=options), self.assertRaises(ValueError):
                wrapper.verified_state(self.radio(**options), "heltecv4")
        with self.assertRaises(ValueError):
            wrapper.verified_state(self.radio(), "heltecv3")
        with self.assertRaises(ValueError):
            wrapper.verified_state(None, "heltecv4")


if __name__ == "__main__":
    unittest.main()
