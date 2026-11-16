"""Exercise the generated first-boot permission block and real Tor config checks.
All writes and Tor execution are inside an isolated filesystem/network fixture.
"""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class FirstBootTorTests(unittest.TestCase):
    def test_first_boot_keeps_identity_private_and_restart_valid(self):
        builder = (ROOT / 'image-recipe/_archived/build-auto-installer-iso.sh').read_text()
        setup = builder.split("<<'TORSCRIPT'\n", 1)[1].split('\nTORSCRIPT', 1)[0]
        block = setup[setup.index('# Wait for Tor to create'):setup.index('# Sync hostnames')]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'permission-block.sh').write_text('sleep() { :; }\nTOR_DIR=/fixture/tor\nLOG=/fixture/log\n' + block)
            (root / 'verify.py').write_text('''import pathlib,subprocess,stat
root=pathlib.Path('/fixture')
hs=root/'tor/hidden_service_archipelago';hs.mkdir(parents=True)
key=hs/'hs_ed25519_secret_key';key.write_bytes(b'synthetic-identity-preservation-marker');key.chmod(0o600)
hostname=hs/'hostname';hostname.write_text('fixture.onion\\n');hostname.chmod(0o600)
config=root/'torrc';config.write_text('DataDirectory /fixture/data\\nSocksPort 0\\nHiddenServiceDir /fixture/tor/hidden_service_archipelago\\nHiddenServicePort 80 127.0.0.1:80\\n')
def verify():
 return subprocess.run(['/usr/bin/tor','--verify-config','-f',str(config)],capture_output=True,text=True)
hs.chmod(0o750)
before=verify();assert before.returncode!=0 and 'too permissive' in before.stdout+before.stderr,before.stdout+before.stderr
subprocess.run(['/bin/bash','/fixture/permission-block.sh'],check=True)
assert stat.S_IMODE(hs.stat().st_mode)==0o700
assert stat.S_IMODE(hostname.stat().st_mode)==0o600
assert key.read_bytes()==b'synthetic-identity-preservation-marker'
after=verify();assert after.returncode==0,after.stdout+after.stderr
print('PASS original0750 rejected; generated setup preserves identity and0700 verifies')
''')
            result = subprocess.run(['bwrap','--unshare-all','--die-with-parent',
                '--ro-bind','/usr','/usr','--symlink','usr/bin','/bin',
                '--symlink','usr/lib','/lib','--symlink','usr/lib64','/lib64',
                '--proc','/proc','--dev','/dev','--tmpfs','/tmp',
                '--dir','/etc','--ro-bind','/etc/passwd','/etc/passwd','--ro-bind','/etc/group','/etc/group',
                '--bind',str(root),'/fixture','/usr/bin/python3','/fixture/verify.py'],
                capture_output=True,text=True,timeout=30)
            self.assertEqual(result.returncode,0,result.stdout+result.stderr)


if __name__ == '__main__':
    unittest.main()
