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


def stop_batches(units):
    # Older installed LND Quadlets lack After= edges to these providers.
    # Keep Bitcoin RPC and Tor alive while consumers flush/stop. Selecting
    # only already-active units never starts a missing or user-stopped app.
    providers = {'bitcoin-core.service', 'bitcoin-knots.service', 'lnd-tor.service'}
    batches = [[u for u in units if u not in providers]]
    # Podman teardown shares runtime/network locks. Core's potentially long
    # database flush must not consume Tor's much shorter stop budget.
    batches.extend([u] for u in ['lnd-tor.service', 'bitcoin-core.service', 'bitcoin-knots.service'] if u in units)
    return [batch for batch in batches if batch]


def drain_legacy_filebrowser(run):
    # The first-boot Cloud container predates Quadlet and uses unless-stopped,
    # which Debian's podman-restart.service intentionally does not select.
    # Never stop arbitrary legacy containers or change a stopped app's intent.
    if run(['podman', 'ps', '--filter', 'name=^filebrowser$', '--format', '{{.Names}}']).strip() != 'filebrowser':
        return
    info = json.loads(run(['podman', 'inspect', 'filebrowser']))[0]
    if not info['State']['Running'] or (info['Config'].get('Labels') or {}).get('PODMAN_SYSTEMD_UNIT'):
        return
    mounts = {m['Destination']: m['Source'] for m in info['Mounts'] if m['Type'] == 'bind'}
    image = info.get('ImageName', '')
    if (info.get('Name') != 'filebrowser'
            or not re.fullmatch(r'source\.archipelago-foundation\.org/lfg2025/filebrowser(?::[A-Za-z0-9_.-]+|@sha256:[0-9a-f]{64})', image)
            or mounts.get('/srv') != '/var/lib/archipelago/filebrowser'
            or mounts.get('/data') != '/var/lib/archipelago/filebrowser-data'):
        raise RuntimeError('Legacy FileBrowser identity does not match managed Cloud storage')
    run(['podman', 'stop', '--time=30', 'filebrowser'], timeout=45)


def drain(run):
    rows = json.loads(run(['systemctl', '--user', 'list-units', '--all', '--type=service', '--output=json']))
    units = quadlet_units(rows, lambda name: run(['systemctl', '--user', 'show', name, '-p', 'SourcePath', '--value']))
    errors = []
    if units:
        # Preserve declared ordering within each batch. The system service
        # bounds the aggregate drain; do not shorten existing unit grace
        # (Bitcoin600s/LND330s) with a smaller caller timeout.
        for batch in stop_batches(units):
            try:
                run(['systemctl', '--user', 'stop', *batch], timeout=None)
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
    try:
        drain_legacy_filebrowser(run)
    except (RuntimeError, OSError, subprocess.SubprocessError, ValueError, KeyError, IndexError):
        errors.append('legacy FileBrowser drain failed')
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
