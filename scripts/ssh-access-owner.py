#!/usr/bin/python3
"""Fixed owner-account SSH settings. Invoked only by the compiled root owner.
No caller-selected paths, users, commands, ssh options or private keys.
"""
import base64
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import stat
import subprocess
import sys
import tempfile

STATE = Path('/etc/archipelago/ssh-access.json')
KEYS = Path('/etc/ssh/archipelago-owner-authorized-keys')
DROPIN = Path('/etc/ssh/sshd_config.d/00-00-archipelago-owner-access.conf')
ENV = {'PATH': '/usr/sbin:/usr/bin:/sbin:/bin', 'LC_ALL': 'C'}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def protected(path, missing=False):
    for item in [*reversed(path.parents), path]:
        try:
            mode = item.lstat()
        except FileNotFoundError:
            require(missing and item == path, 'SSH settings directory is missing')
            return
        require(mode.st_uid == 0 and not mode.st_mode & 0o022 and not stat.S_ISLNK(mode.st_mode),
                'SSH settings path is not root protected')
        require(stat.S_ISDIR(mode.st_mode) if item != path else
                (stat.S_ISREG(mode.st_mode) and mode.st_nlink == 1 and mode.st_size <= 65536),
                'Unsupported SSH settings path')


def command(args):
    p = subprocess.run(args, env=ENV, cwd='/', stdin=subprocess.DEVNULL,
                       capture_output=True, timeout=10)
    require(p.returncode == 0, 'SSH configuration check or reload failed: ' +
            p.stderr.decode(errors='replace')[:300])
    return p.stdout.decode()


def parse_key(text, label):
    require(isinstance(text, str) and 0 < len(text) <= 3000 and '\n' not in text.strip()
            and '\r' not in text and '\x00' not in text, 'Paste one SSH public key')
    require(isinstance(label, str) and len(label) <= 80 and
            all(ord(c) >= 32 and ord(c) != 127 for c in label), 'Invalid key label')
    fields = text.strip().split()
    require(len(fields) >= 2 and fields[0] in ('ssh-ed25519', 'ssh-rsa',
            'ecdsa-sha2-nistp256', 'ecdsa-sha2-nistp384', 'ecdsa-sha2-nistp521',
            'sk-ssh-ed25519@openssh.com', 'sk-ecdsa-sha2-nistp256@openssh.com'),
            'Use an SSH public key without authorized_keys options')
    try:
        raw = base64.b64decode(fields[1], validate=True)
    except ValueError:
        raise ValueError('Invalid public-key encoding') from None
    require(len(raw) >= 8 and len(raw) <= 2200, 'Invalid public-key length')
    length = int.from_bytes(raw[:4], 'big')
    require(raw[4:4+length] == fields[0].encode(), 'Public-key type does not match its data')
    canonical = fields[0] + ' ' + base64.b64encode(raw).decode()
    with tempfile.NamedTemporaryFile(mode='w', prefix='archy-public-key-') as f:
        f.write(canonical + '\n'); f.flush()
        command(['/usr/bin/ssh-keygen', '-l', '-f', f.name])
    return {'public_key': canonical, 'label': label.strip(), 'fingerprint':
            'SHA256:' + base64.b64encode(hashlib.sha256(raw).digest()).decode().rstrip('=')}


def effective(user):
    output = command(['/usr/sbin/sshd', '-T', '-C',
                      'user=' + user + ',host=localhost,addr=127.0.0.1'])
    return dict(line.split(' ', 1) for line in output.splitlines() if ' ' in line)


def atomic(path, content):
    if content is None:
        path.unlink(missing_ok=True)
        return
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix='.archy-ssh-', delete=False) as f:
        name = f.name
        try:
            os.fchmod(f.fileno(), 0o644)
            f.write(content); f.flush(); os.fsync(f.fileno())
            os.replace(name, path)
        finally:
            Path(name).unlink(missing_ok=True)


def status(user, state):
    config = effective(user)
    return {'owner': user, 'password_login': config.get('passwordauthentication') == 'yes',
            'authentication_methods': config.get('authenticationmethods', 'unknown'),
            'keys': [{k: row[k] for k in ('label', 'fingerprint')} for row in state['keys']],
            'supported': True}


def run(request):
    require(os.geteuid() == 0, 'SSH settings require the host owner')
    require(not Path('/etc/archipelago-c01/access.json').exists(),
            'SSH settings require an admitted access-policy transaction on this protected deployment')
    owner_path = Path('/etc/archipelago/owner-account')
    protected(owner_path)
    user = owner_path.read_text().strip()
    require(re.fullmatch(r'[a-z][a-z0-9_-]{1,30}', user) and user not in
            ('root', 'archipelago', 'nobody'), 'Installed interactive owner account required')
    require(pwd.getpwnam(user).pw_uid >= 1000, 'Owner must be an interactive account')
    require(type(request) is dict and request.get('action') in
            ('get', 'password', 'add-key', 'remove-key'), 'Unknown SSH settings operation')
    fields = {'get': {'action'}, 'password': {'action', 'enabled'},
              'add-key': {'action', 'public_key', 'label'},
              'remove-key': {'action', 'fingerprint'}}[request['action']]
    require(set(request) == fields, 'Unexpected SSH settings fields')
    for path in (STATE, KEYS, DROPIN):
        protected(path, missing=True)
    old = {p: p.read_bytes() if p.exists() else None for p in (STATE, KEYS, DROPIN)}
    state = json.loads(old[STATE]) if old[STATE] else {'version': 1, 'keys': []}
    require(state.get('version') == 1 and type(state.get('keys')) is list and
            len(state['keys']) <= 16, 'Invalid SSH key state')
    before = status(user, state)
    if request['action'] == 'get':
        return before
    config = effective(user)
    enabled = before['password_login']
    if request['action'] == 'password':
        require(type(request['enabled']) is bool, 'Password-login setting must be boolean')
        enabled = request['enabled']
    elif request['action'] == 'add-key':
        key = parse_key(request['public_key'], request['label'])
        require(not any(x['fingerprint'] == key['fingerprint'] for x in state['keys']),
                'This public key is already installed')
        require(len(state['keys']) < 16, 'At most sixteen managed SSH keys are supported')
        state['keys'].append(key)
    else:
        fingerprint = request['fingerprint']
        require(any(x['fingerprint'] == fingerprint for x in state['keys']), 'SSH key not found')
        state['keys'] = [x for x in state['keys'] if x['fingerprint'] != fingerprint]
    # Preserve existing administrator key sources; own only this additional file.
    paths = config.get('authorizedkeysfile', '.ssh/authorized_keys').split()
    paths = [p for p in paths if p not in ('none', str(KEYS))]
    require(all(re.fullmatch(r'[a-zA-Z0-9_./%~-]+', p) for p in paths),
            'Existing SSH key-file configuration requires manual review')
    paths.append(str(KEYS))
    dropin = ('# Managed by Archipelago SSH access\nMatch User ' + user +
              '\n    PasswordAuthentication ' + ('yes' if enabled else 'no') +
              '\n    AuthorizedKeysFile ' + ' '.join(paths) + '\nMatch all\n').encode()
    if old[DROPIN]:
        require(old[DROPIN].startswith(b'# Managed by Archipelago SSH access\n'),
                'Existing SSH drop-in is not owned by this setting')
    try:
        atomic(KEYS, ''.join(x['public_key'] + '\n' for x in state['keys']).encode())
        atomic(DROPIN, dropin)
        command(['/usr/sbin/sshd', '-t'])
        checked = effective(user)
        require(checked.get('passwordauthentication') == ('yes' if enabled else 'no')
                and str(KEYS) in checked.get('authorizedkeysfile', '').split(),
                'Other SSH policy prevents applying this setting')
        if enabled:
            require(checked.get('authenticationmethods') in ('any', 'password'),
                    'Other SSH policy requires a key before password login')
        command(['/usr/bin/systemctl', 'reload', 'ssh.service'])
        atomic(STATE, (json.dumps(state) + '\n').encode())
    except Exception:
        for path, content in old.items():
            atomic(path, content)
        command(['/usr/sbin/sshd', '-t'])
        command(['/usr/bin/systemctl', 'reload', 'ssh.service'])
        raise
    return status(user, state)


if __name__ == '__main__':
    try:
        raw = sys.stdin.buffer.read(4097)
        require(len(raw) <= 4096, 'SSH request too large')
        lock_path = Path('/etc/archipelago/.ssh-access.lock')
        protected(lock_path, missing=True)
        with os.fdopen(os.open(lock_path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600), 'r+') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            print(json.dumps(run(json.loads(raw))))
    except Exception as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
