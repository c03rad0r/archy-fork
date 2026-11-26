"""Clock identity parity vectors; no clock certification or live owner access."""
import sys
from pathlib import Path
import unittest
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import c01_nts as n

ARM = 'processor: 0\nCPU implementer: 0x41\nCPU architecture: 8\nCPU variant: 0x0\nCPU part: 0xd08\nCPU revision: 3\nFeatures: fp asimd aes\n'
def fixture(path, limit):
    return {'/proc/cpuinfo': ARM, '/sys/firmware/devicetree/base/model': 'test ARM board\0',
            '/sys/firmware/devicetree/base/compatible': 'test,board\0test,soc\0'}.get(path, 'fixture')

class ArmIdentity(unittest.TestCase):
    def test_rust_python_shared_vector_and_full_cpu_binding(self):
        identity = n.platform_identity_from('aarch64', fixture)
        self.assertEqual(bytes(identity['hardware']).hex(), '630d4721b0f9b1ec2d24f91d68294f701b3917ca2c5dfa46a076a36007559f59')
        for changed in (ARM.replace('0xd08', '0xd0b'), ARM.replace(' aes', ''),
                        ARM + '\n' + ARM.replace('processor: 0', 'processor: 1')):
            value = n.platform_identity_from('aarch64', lambda p, l: changed if p == '/proc/cpuinfo' else fixture(p, l))
            self.assertNotEqual(identity['hardware'], value['hardware'])
        for key in ('CPU implementer', 'CPU architecture', 'CPU variant', 'CPU part', 'CPU revision', 'Features'):
            changed = '\n'.join(line for line in ARM.splitlines() if not line.startswith(key))
            with self.assertRaises(n.Unavailable):
                n.platform_identity_from('aarch64', lambda p, l: changed if p == '/proc/cpuinfo' else fixture(p, l))
        for second in (ARM, ARM.replace('processor: 0\n', '')):
            with self.assertRaises(n.Unavailable):
                n.platform_identity_from('aarch64', lambda p, l: ARM + '\n' + second if p == '/proc/cpuinfo' else fixture(p, l))

    def test_board_fallback_is_only_for_absence(self):
        def absent(path, limit):
            if 'devicetree' in path:
                raise FileNotFoundError(path)
            return fixture(path, limit)
        self.assertNotEqual(n.platform_identity_from('aarch64', absent)['hardware'],
                            n.platform_identity_from('aarch64', fixture)['hardware'])
        def denied(path, limit):
            if 'devicetree' in path:
                raise PermissionError(path)
            return fixture(path, limit)
        with self.assertRaises(PermissionError):
            n.platform_identity_from('aarch64', denied)
        with self.assertRaises(n.Unavailable):
            n.platform_identity_from('arm', fixture)

if __name__ == '__main__':
    unittest.main()
