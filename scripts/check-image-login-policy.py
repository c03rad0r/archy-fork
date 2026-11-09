#!/usr/bin/env python3
"""Read-only login-policy gate for an extracted candidate image.

Supply `sshd -T` output captured inside that candidate, not host sshd output.
This check does not qualify firewall, Secure Boot, updates, or installed-node UAT.
"""
import argparse
from pathlib import Path
import re


def validate(root, sshd_effective):
    root = Path(root)
    accounts = {}
    for row in (root / 'etc/shadow').read_text().splitlines():
        columns = row.split(':')
        if len(columns) > 1:
            accounts[columns[0]] = columns[1]
    for name in ('root', 'archipelago'):
        if not accounts.get(name, '').startswith(('!', '*')):
            raise ValueError('candidate image login account is not locked: ' + name)
    effective = dict(line.split(None, 1) for line in sshd_effective.splitlines() if len(line.split(None, 1)) == 2)
    for name in ('passwordauthentication', 'kbdinteractiveauthentication', 'permitrootlogin'):
        if effective.get(name) != 'no':
            raise ValueError('effective SSH policy must disable ' + name)
    files = [root / 'etc/sudoers', *(root / 'etc/sudoers.d').glob('*')]
    for path in files:
        if path.is_file():
            text = '\n'.join(line.split('#', 1)[0] for line in path.read_text().splitlines()).replace('\\\n', '')
            if re.search(r'NOPASSWD\s*:\s*ALL(?:\s|,|$)', text):
                raise ValueError('candidate image contains unrestricted passwordless sudo: ' + path.name)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, required=True)
    parser.add_argument('--sshd-effective', type=Path, required=True)
    args = parser.parse_args()
    if args.root.resolve() == Path('/'):
        raise SystemExit('Use an extracted candidate image, not the running host')
    try:
        validate(args.root, args.sshd_effective.read_text())
    except (ValueError, OSError) as error:
        raise SystemExit('REFUSED: ' + str(error))
    print('Candidate image login policy passed; complete host/installed-node qualification remains required')
