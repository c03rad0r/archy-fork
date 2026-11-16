"""SSH access transactions against real sshd in disposable namespaces."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class OwnerTests(unittest.TestCase):
    def test_real_policy_keys_rejection_and_rollback(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Path(directory)
            (fixture / 'systemctl').write_text('''#!/bin/sh
if [ -f /fixture/fail-reload ]; then rm /fixture/fail-reload; exit 1; fi
exit 0
''')
            (fixture / 'systemctl').chmod(0o755)
            (fixture / 'exercise.py').write_text('''import importlib.util,pathlib,subprocess,json,os
os.umask(0o022)
os.chmod('/etc',0o755)
spec=importlib.util.spec_from_file_location('owner','/owner.py');m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)
def put(path,text):
 p=pathlib.Path(path);p.parent.mkdir(parents=True,exist_ok=True);p.write_text(text);p.chmod(0o644)
put('/etc/passwd','root:x:0:0:root:/root:/bin/sh\\nsshd:x:100:100:sshd:/run/sshd:/usr/sbin/nologin\\noptiplex:x:1001:1001:Owner:/home/optiplex:/bin/sh\\n')
put('/etc/group','root:x:0:\\nsshd:x:100:\\noptiplex:x:1001:\\n')
put('/etc/archipelago/owner-account','optiplex\\n')
pathlib.Path('/etc/ssh/sshd_config.d').mkdir(parents=True)
pathlib.Path('/run/sshd').mkdir(parents=True)
subprocess.run(['/usr/bin/ssh-keygen','-q','-t','ed25519','-N','','-f','/etc/ssh/hostkey'],check=True)
subprocess.run(['/usr/bin/ssh-keygen','-q','-t','ed25519','-N','','-f','/fixture/clientkey'],check=True)
put('/etc/ssh/sshd_config','Include /etc/ssh/sshd_config.d/*.conf\\nHostKey /etc/ssh/hostkey\\nPasswordAuthentication no\\nPermitRootLogin no\\nUsePAM no\\nAuthorizedKeysFile .ssh/authorized_keys\\n')
key=pathlib.Path('/fixture/clientkey.pub').read_text().strip()
assert m.run({'action':'get'})['password_login'] is False
result=m.run({'action':'add-key','public_key':key,'label':'Laptop'})
assert len(result['keys'])==1
fingerprint=result['keys'][0]['fingerprint']
assert fingerprint in subprocess.check_output(['/usr/bin/ssh-keygen','-l','-f','/fixture/clientkey.pub'],text=True)
assert '.ssh/authorized_keys' in m.effective('optiplex')['authorizedkeysfile']
for bad in [key+'\\n'+key,'command="sh" '+key,'-----BEGIN OPENSSH PRIVATE KEY-----','ssh-ed25519 AAAA']:
 try:m.run({'action':'add-key','public_key':bad,'label':'bad'});raise AssertionError('invalid key accepted')
 except ValueError:pass
before={p:p.read_bytes() for p in (m.STATE,m.KEYS,m.DROPIN)}
pathlib.Path('/fixture/fail-reload').touch()
try:m.run({'action':'password','enabled':True});raise AssertionError('failed reload accepted')
except ValueError:pass
assert all(p.read_bytes()==b for p,b in before.items())
assert not m.run({'action':'get'})['password_login']
assert m.run({'action':'password','enabled':True})['password_login']
assert m.effective('root')['permitrootlogin']=='no'
assert m.effective('root')['passwordauthentication']=='no'
assert m.run({'action':'remove-key','fingerprint':fingerprint})['keys']==[]
assert not m.run({'action':'password','enabled':False})['password_login']
# A root-owned symlink must never redirect a settings write.
m.STATE.unlink();m.STATE.symlink_to('/fixture/sentinel')
put('/fixture/sentinel','untouched')
try:m.run({'action':'password','enabled':True});raise AssertionError('symlink accepted')
except ValueError:pass
assert pathlib.Path('/fixture/sentinel').read_text()=='untouched'
print('PASS real sshd owner-only password/key transactions, invalid keys, reload rollback, symlink refusal')
''')
            p = subprocess.run(['bwrap','--unshare-all','--die-with-parent','--uid','0','--gid','0',
                '--ro-bind','/usr','/usr','--symlink','usr/bin','/bin','--symlink','usr/sbin','/sbin',
                '--symlink','usr/lib','/lib','--symlink','usr/lib64','/lib64',
                '--proc','/proc','--dev','/dev','--tmpfs','/tmp','--tmpfs','/etc','--tmpfs','/run',
                '--bind',str(fixture),'/fixture','--ro-bind',str(ROOT/'scripts/ssh-access-owner.py'),'/owner.py',
                '--ro-bind',str(fixture/'systemctl'),'/usr/bin/systemctl',
                '/usr/bin/python3','/fixture/exercise.py'],capture_output=True,text=True,timeout=45)
            self.assertEqual(p.returncode,0,p.stdout+p.stderr)


if __name__=='__main__':
    unittest.main()
