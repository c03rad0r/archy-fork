#!/usr/bin/env python3
"""Native staged authority, synthetic store/time only, isolated backend runner."""
import fcntl
import json
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import sys
import time
from unittest.mock import patch

assert os.geteuid() == 0 and os.environ.get('ARCHY_TEST_ISOLATED') == '1'
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'scripts'))
import c01_children
import c01_nts
import c01_recovery
import c01_supervisor

binary, root = Path(sys.argv[1]), Path(sys.argv[2])
shutil.copyfile(binary, root / 'native')
binary = root / 'native'; binary.chmod(0o755)
binding = {'local_identity': [1] * 32, 'incarnation': [2] * 32, 'reader_schema': 2, 'writer_schema': 2}
key = root / 'key'; key.write_bytes(bytes([7] * 32)); key.chmod(0o600)
keyfd = os.open(key, os.O_RDONLY | os.O_CLOEXEC)
keymeta = os.fstat(keyfd)
parent = os.getpid()
address = '\0c01-stage-fixture-' + os.urandom(16).hex()
control, child_control = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
app_gate, app_child_gate = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
pids = []


def close_except(keep):
    for name in os.listdir('/proc/self/fd'):
        fd = int(name)
        if fd > 2 and fd not in keep:
            try: os.close(fd)
            except OSError: pass


def receive(channel, expected, seconds=5):
    channel.settimeout(seconds)
    assert channel.recv(8192) == expected


def send(channel, value):
    channel.send(json.dumps(value, separators=(',', ':')).encode())


try:
    pid = os.fork()
    if pid == 0:
        try:
            close_except({child_control.fileno(), keyfd})
            c01_children.drop_credentials(60002, 60002, parent)
            listener = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET)
            listener.bind(address); listener.listen(2)
            child_control.send(b'LISTENING')
            app, _ = listener.accept()
            child_control.send(b'CONNECTED')
            receive(child_control, b'EXEC')
            copies = {slot: fcntl.fcntl(fd, fcntl.F_DUPFD_CLOEXEC, 32) for slot, fd in
                      {3: child_control.fileno(), 4: app.fileno(), 5: listener.fileno(), 9: keyfd}.items()}
            for slot, fd in copies.items(): os.dup2(fd, slot, inheritable=True)
            close_except(set(copies))
            os.execve(binary, ['archipelago', 'c01-authority-v3'], {'PATH': '/usr/bin:/bin'})
        except BaseException:
            import traceback; traceback.print_exc(); os._exit(111)
    pids.append(pid); authority_pid = pid
    child_control.close()
    receive(control, b'LISTENING')
    pid = os.fork()
    if pid == 0:
        try:
            close_except({app_child_gate.fileno()})
            c01_children.drop_credentials(60001, 60001, parent)
            app = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET); app.connect(address)
            app_child_gate.recv(1)
            os._exit(0)
        except BaseException: os._exit(111)
    pids.append(pid); app_pid = pid
    app_child_gate.close()
    receive(control, b'CONNECTED')
    control.send(b'EXEC')
    send(control, {'version': 3, 'role': 'authority', 'process_id': authority_pid, 'data_dir': str(root / 'data'),
        'store_dir': str(root / 'store'), 'binding': binding, 'key_file': {'device': keymeta.st_dev, 'inode': keymeta.st_ino},
        'peer': {'pid': app_pid, 'uid': 60001, 'gid': 60001}, 'admin': None, 'provision': False,
        'old_writers_excluded': True, 'staged_recovery': True})
    receive(control, b'STORE_READY')
    time.sleep(2.2)  # Deliberately exceed the fresh-observation budget BEFORE collection.
    assert not select.select([control], [], [], 0)[0]
    qualification = c01_recovery.PlatformQualification(os.uname().release, c01_recovery.clocksource(),
        '12' * 32, 5_000_000, 100_000_000, 10)
    collector_parent, collector_child = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
    pid = os.fork()
    if pid == 0:
        try:
            close_except({collector_child.fileno()})
            assert c01_children.LIBC.prctl(1, signal.SIGKILL, 0, 0, 0) == 0 and os.getppid() == parent
            def fixture_collect(policy):
                for entry in Path('/proc/self/fd').iterdir():
                    try: meta = os.fstat(int(entry.name))
                    except OSError: continue
                    assert (meta.st_dev, meta.st_ino) != (keymeta.st_dev, keymeta.st_ino)
                stamp = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
                return c01_nts.Observation(None, c01_recovery.boot_id(), time.time_ns(), stamp,
                                           0, 100_000_000, stamp)
            with patch.object(c01_nts, 'collect', fixture_collect):
                c01_supervisor.collect_and_authorize(collector_child, qualification, binding, bytes([7] * 16),
                    {'pid': authority_pid, 'uid': 60002, 'gid': 60002}, address, c01_supervisor.now() + 5_000_000_000)
            os._exit(0)
        except BaseException:
            import traceback; traceback.print_exc(); os._exit(111)
    pids.append(pid)
    collector_child.close()
    receive(collector_parent, b'COLLECTING')
    admin = json.loads(collector_parent.recv(8192))
    assert set(admin) == {'pid', 'uid', 'gid'} and admin['pid'] != pid and (admin['uid'], admin['gid']) == (60002, 60002)
    send(control, admin)
    collector_parent.send(b'RELAYED')
    receive(control, b'AUTHORIZED')
    receive(collector_parent, b'ADMIN_SENT')
    collector_parent.send(b'RELEASE')
    end = time.monotonic() + 3
    while time.monotonic() < end:
        reaped, status = os.waitpid(pid, os.WNOHANG)
        if reaped:
            assert status == 0; pids.remove(pid); break
        time.sleep(0.005)
    assert pid not in pids, 'collector did not retire'
    collector_parent.close()
    assert os.lseek(keyfd, 0, os.SEEK_CUR) == 32  # Only the native child's shared open description read it.
    print('PASS staged-native-store-ready-before-keyless-collector-and-late-inherited-admin', flush=True)
finally:
    for pid in pids:
        try: os.kill(pid, signal.SIGKILL)
        except ProcessLookupError: pass
    for pid in pids: os.waitpid(pid, 0)
    for channel in (control, app_gate): channel.close()
    os.close(keyfd)
