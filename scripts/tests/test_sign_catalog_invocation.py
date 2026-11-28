"""Wrapper routing/preflight tests; fixture signer never reads a mnemonic."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
PINNED_SIGNER_LINE = 'BIN="/tmp/archy-sign-bin/release/archipelago"'
DID = 'did:key:z6Mkfu5LT8d4DjETtrkATvHh9Dvcbnr7zBCUwfau8Sw7DLWT'


class SignCatalogInvocation(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name) / 'reviewed source'
        self.scripts = self.root / 'scripts'
        self.scripts.mkdir(parents=True)
        (self.root / 'releases').mkdir()
        self.outside = Path(self.temp.name) / 'elsewhere'
        self.outside.mkdir()
        source = (SCRIPTS / 'sign-catalog.sh').read_text()
        self.assertEqual(source.count(PINNED_SIGNER_LINE), 1)
        # Only the appointed executable path is injected in the test copy.
        # Production source retains its separately selected signer custody.
        signer = self.root / 'fixture-signer'
        (self.scripts / 'sign-catalog.sh').write_text(source.replace(PINNED_SIGNER_LINE, f'BIN="{signer}"'))
        signer.write_text('''#!/usr/bin/python3
import json,sys
from pathlib import Path
assert sys.argv[1:3] == ['ceremony','sign']
p=Path(sys.argv[3]); value=json.loads(p.read_text())
value['signed_by']=''' + repr(DID) + '''
value['signature']='fixture-only-not-cryptographic'
p.write_text(json.dumps(value,indent=2))
(Path(__file__).parent/'signer-called.json').write_text(json.dumps(sys.argv[1:]))
''')
        signer.chmod(0o700)
        for module in ('release_payload.py', 'image_verifier_inputs.py'):
            shutil.copyfile(SCRIPTS / module, self.scripts / module)
        (self.scripts / 'check-catalog-registry-trust.py').write_text('''import argparse,json
from pathlib import Path
p=argparse.ArgumentParser();p.add_argument('--repo');p.add_argument('--catalog');a=p.parse_args()
root=Path(__file__).resolve().parents[1]
assert Path(a.repo)==root and Path(a.catalog).is_relative_to(root)
(root/'registry-called.json').write_text(json.dumps(vars(a)))
''')
        (self.scripts / 'check-arm-catalog-images.py').write_text('''import json,sys
from pathlib import Path
root=Path(__file__).resolve().parents[1]
assert json.loads(Path(sys.argv[1]).read_text())['architecture']=='aarch64'
(root/'platform-called.json').write_text(json.dumps(sys.argv[1:]))
if (root/'reject-platform').exists():sys.exit(17)
''')

    def write_catalog(self, relative, arm=False):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        value = {'schema': 1, 'apps': {'native': {'version': '1'}}}
        if arm:
            value['architecture'] = 'aarch64'
        path.write_text(json.dumps(value))
        return path

    def invoke(self, *args):
        return subprocess.run(['bash', str(self.scripts/'sign-catalog.sh'), *args],
                              cwd=self.outside, input='', text=True, capture_output=True, timeout=10)

    def test_x86_default_uses_invoked_checkout_and_appointed_signer(self):
        catalog = self.write_catalog('releases/runtime-migration-v1/app-catalog.json')
        result = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads((self.root/'signer-called.json').read_text()), ['ceremony','sign',str(catalog)])
        self.assertEqual(json.loads((self.root/'registry-called.json').read_text())['repo'], str(self.root))
        self.assertFalse((self.root/'platform-called.json').exists())

    def test_migration_signer_rejects_legacy_destination(self):
        old = self.write_catalog('releases/app-catalog.json')
        content = old.read_bytes()
        result = self.invoke('--catalog', str(old))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(old.read_bytes(), content)
        self.assertFalse((self.root / 'signer-called.json').exists())

    def test_explicit_arm_catalog_uses_same_checkout_helpers(self):
        catalog = self.write_catalog('private candidate/app-catalog-arm64.json', arm=True)
        result = self.invoke('--architecture','aarch64','--catalog','private candidate/app-catalog-arm64.json')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads((self.root/'platform-called.json').read_text()), [str(catalog)])
        self.assertEqual(json.loads((self.root/'signer-called.json').read_text())[-1], str(catalog))

    def test_platform_failure_stops_before_signer_or_mnemonic_prompt(self):
        self.write_catalog('releases/app-catalog-arm64.json', arm=True)
        (self.root/'reject-platform').touch()
        result = self.invoke('--architecture','aarch64')
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root/'signer-called.json').exists())
        self.assertNotIn('Paste your 24-word', result.stdout)


if __name__ == '__main__':
    unittest.main()
