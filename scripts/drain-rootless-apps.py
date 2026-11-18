#!/usr/bin/env python3
"""Stop managed apps before the runtime user manager tears down its networking.

Invoked by the system shutdown barrier after the backend stops. No containers,
images, volumes, credentials or enabled-unit decisions are deleted here.
"""
import json
import os
import pwd
import re
import subprocess


def quadlet_units(rows, source_path):
    selected = []
    for row in rows:
        name = row['unit']
        if not re.fullmatch(r'[A-Za-z0-9_][A-Za-z0-9_.@:-]*\.service', name):
            continue
        if row['active'] not in ('active', 'activating', 'deactivating'):
            continue
        if source_path(name).strip().endswith('.container'):
            selected.append(name)
    return sorted(selected)


def drain(run):
    rows = json.loads(run(['systemctl', '--user', 'list-units', '--all', '--type=service', '--output=json']))
    units = quadlet_units(rows, lambda name: run(['systemctl', '--user', 'show', name, '-p', 'SourcePath', '--value']))
    errors = []
    if units:
        # One transaction preserves declared inter-app ordering and allows
        # independent services to stop concurrently with their existing grace.
        try:
            run(['systemctl', '--user', 'stop', *units], timeout=240)
        except (RuntimeError, OSError, subprocess.SubprocessError):
            errors.append('managed stop transaction failed')
        for name in units:
            try:
                result = run(['systemctl', '--user', 'show', name, '-p', 'Result', '--value']).strip()
                if result != 'success':
                    errors.append(name)
            except (RuntimeError, OSError, subprocess.SubprocessError):
                errors.append(name + ' result unavailable')
    # Do not let one failed daemon skip the remaining legacy drain. Report all
    # failures only after both groups had their chance to stop with networking.
    if any(r['unit'] == 'podman-restart.service' and r['active'] == 'active' for r in rows):
        try:
            run(['systemctl', '--user', 'stop', 'podman-restart.service'], timeout=120)
            if run(['systemctl', '--user', 'show', 'podman-restart.service', '-p', 'Result', '--value']).strip() != 'success':
                errors.append('podman-restart.service')
        except (RuntimeError, OSError, subprocess.SubprocessError):
            errors.append('legacy stop transaction failed')
    if errors:
        raise RuntimeError('Managed app stop reported failure: ' + ', '.join(errors))
    print('Managed rootless app shutdown completed.', flush=True)


def main():
    if os.geteuid() != 0:
        raise SystemExit('Rootless app shutdown barrier must run as root')
    account = pwd.getpwnam('archipelago')
    prefix = ['/usr/sbin/runuser', '-u', account.pw_name, '--', '/usr/bin/env',
              'XDG_RUNTIME_DIR=/run/user/' + str(account.pw_uid), 'HOME=' + account.pw_dir]

    def run(argv, timeout=30):
        # Never echo command output: future container metadata can be private.
        result = subprocess.run(prefix + argv, cwd='/', capture_output=True, text=True, timeout=timeout)
        if result.returncode:
            raise RuntimeError('Managed rootless shutdown command failed: ' + argv[0])
        return result.stdout

    drain(run)


if __name__ == '__main__':
    main()
