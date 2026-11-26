#!/usr/bin/env python3
"""Actual helper/caller lifetime regression; explicit disposable VM only.

Uses an already-present nginx image. Retains both containers and all reports;
never touches installed app containers. Run as root inside a disposable VM.
"""
import argparse
import json
import os
from pathlib import Path
import subprocess
import time
import urllib.request

parser = argparse.ArgumentParser()
parser.add_argument('--disposable-vm', action='store_true', required=True)
parser.add_argument('--image', required=True)
parser.add_argument('--report', type=Path, required=True)
a = parser.parse_args()
assert os.geteuid() == 0
assert subprocess.check_output(['systemd-detect-virt', '--vm'], text=True).strip() in ('kvm', 'qemu')
a.report.mkdir(mode=0o700, parents=True, exist_ok=False)
os.chdir('/')
u = ['runuser', '-u', 'archipelago', '--', 'env', 'XDG_RUNTIME_DIR=/run/user/1000']
podman = u + ['podman']

def run(cmd):
    return subprocess.run(cmd, check=True, capture_output=True, text=True, timeout=60).stdout

def reachable(port):
    try:
        with urllib.request.urlopen(f'http://127.0.0.1:{port}/', timeout=2) as reply:
            return reply.status == 200
    except OSError:
        return False

# Exact fixed boundary used by crash_recovery::recovery_podman_command.
scoped_prefix = ['systemd-run', '--user', '--scope', '--quiet', '--collect', 'podman']
results = []
for scoped, port in [(False, 18885), (True, 18886)]:
    name = 'archy-recovery-owner-scoped' if scoped else 'archy-recovery-owner-direct'
    unit = name + '-caller'
    assert subprocess.run(podman + ['container', 'exists', name], capture_output=True, timeout=10).returncode == 1
    assert subprocess.run(['systemctl', 'is-active', unit], capture_output=True, timeout=10).returncode != 0
    run(podman + ['create', '--pull=never', '--name', name, '--restart=no',
                  '--publish', f'127.0.0.1:{port}:80', '--entrypoint', 'nginx',
                  a.image, '-g', 'daemon off;'])
    command = (scoped_prefix if scoped else ['podman']) + ['start', name]
    caller = a.report / (name + '.py')
    caller.write_text('import subprocess,time\nsubprocess.run(' + repr(command) +
                      ',check=True)\ntime.sleep(180)\n')
    caller.chmod(0o644)
    # Root-protected parent must be traversable by the fixture user.
    a.report.chmod(0o755)
    try:
        run(['systemd-run', '--unit', unit, '--property=User=archipelago',
             '--property=Delegate=yes', '--property=CPUQuota=50%',
             '--property=MemoryMax=128M', '--property=MemorySwapMax=0',
             '--property=RuntimeMaxSec=190', '--setenv=XDG_RUNTIME_DIR=/run/user/1000',
             '/usr/bin/python3', str(caller)])
        deadline = time.monotonic() + 40
        while not reachable(port):
            assert time.monotonic() < deadline, 'fixture did not start HTTP'
            time.sleep(.5)
        inspected = json.loads(run(podman + ['inspect', name]))[0]
        helper_pid = inspected['State']['ConmonPid']
        helper_cgroup = Path(f'/proc/{helper_pid}/cgroup').read_text()
        if scoped:
            assert '/user.slice/' in helper_cgroup and unit not in helper_cgroup
        else:
            assert unit in helper_cgroup, 'direct control did not reproduce backend ownership'
        run(['systemctl', 'stop', unit])
        time.sleep(2)
        after = reachable(port)
        result = dict(scoped=scoped, container=name, port=port, conmon_pid=helper_pid,
                      conmon_cgroup=helper_cgroup, http_before=True, http_after_caller_stop=after,
                      inspect_before=inspected['State'])
        (a.report / (name + '.json')).write_text(json.dumps(result, indent=2))
        results.append(result)
        assert after == scoped, 'helper ownership did not match expected caller lifetime'
    finally:
        subprocess.run(['systemctl', 'stop', unit], capture_output=True, timeout=30)
        # Only these newly-created fixture containers; preserve their metadata.
        subprocess.run(podman + ['stop', '--time', '5', name], capture_output=True, timeout=30)
(a.report / 'PASS.json').write_text(json.dumps(dict(status='PASS_ACTUAL_CALLER_STOP_AND_HTTP_HELPER_OWNERSHIP', results=results), indent=2))
print('PASS actual direct ownership failure and scoped helper survival')
