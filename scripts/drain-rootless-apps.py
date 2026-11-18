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
    if units:
        # One transaction preserves declared inter-app ordering and allows
        # independent services to stop concurrently with their existing grace.
        run(['systemctl', '--user', 'stop', *units], timeout=240)
        failed = [name for name in units if run(
            ['systemctl', '--user', 'show', name, '-p', 'Result', '--value']).strip() != 'success']
        if failed:
            raise RuntimeError('Managed app stop reported failure: ' + ', '.join(failed))
    # The packaged restart service owns legacy always-restart containers.
    # Stop it while the user manager, DBus and rootless network are still alive.
    if any(r['unit'] == 'podman-restart.service' and r['active'] == 'active' for r in rows):
        run(['systemctl', '--user', 'stop', 'podman-restart.service'], timeout=120)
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
