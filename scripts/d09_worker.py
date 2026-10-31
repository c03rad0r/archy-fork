"""Fixed manager-owned executor. All authoritative transitions go to live owner."""
import fcntl
import importlib.util
import json
import os
import pathlib
import socket
import struct
import time

from d09_store import atomic, read, secure, sync_dir
from d09_wire import MAX, canonical, parse

# Same implementation as the authority, loaded only from the protected package.
spec = importlib.util.spec_from_file_location('d09_owner', pathlib.Path(__file__).with_name('d09-lifecycle-owner.py'))
owner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(owner)


def call(incarnation, method, **fields):
    req = dict(incarnation_id=incarnation, method=method, **fields)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.settimeout(10)
        conn.connect(str(owner.PRIVATE))
        pid, uid, gid = struct.unpack('3i', conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if uid != 0:
            raise PermissionError('owner peer')
        conn.sendall(canonical(req))
        conn.shutdown(socket.SHUT_WR)
        raw = b''
        while True:
            block = conn.recv(8192)
            if not block:
                break
            raw += block
            if len(raw) > MAX:
                raise ValueError('owner response size')
        result = parse(raw)
        if 'value' not in result:
            raise PermissionError('owner refused continuity')
        return result


class Worker:
    def __init__(self, transaction, incarnation):
        self.transaction, self.incarnation = transaction, incarnation
        self.refresh()
        if transaction != self.value['transaction_id']:
            raise PermissionError('transaction mismatch')

    def refresh(self):
        result = call(self.incarnation, 'get')
        self.binding, self.value = result['binding'], result['value']

    def transition(self, phase, intent=None, consume=None, **fields):
        result = call(self.incarnation, 'transition', updates=dict(phase=phase, **fields),
                      intent=intent, consume=consume)
        self.binding, self.value = result['binding'], result['value']

    def observed_start(self, action):
        current = owner.service()
        if current['ActiveState'] != 'active' or not current['InvocationID'] or current['MainPID'] == '0':
            raise ValueError('activation not observed')
        # Read the kernel's live executable reference, not the mutable pathname.
        import hashlib
        with open('/proc/' + str(int(current['MainPID'])) + '/exe', 'rb') as executable:
            hashed = hashlib.file_digest(executable, 'sha256').hexdigest()
        artifacts = self.binding['artifacts' if action == 'APPLY' else 'restore_artifacts']
        if hashed != artifacts['backend']:
            raise ValueError('unauthorized running artifact')
        if current['InvocationID'] == self.value['receipt']['prior_invocation_id']:
            raise ValueError('prior invocation still running')
        try:
            owner.PERMIT.unlink()
            sync_dir(owner.RUN)
        except FileNotFoundError:
            pass
        return current['InvocationID']

    def disposition(self, name, action):
        dest = owner.DESTINATIONS[name]
        spec = self.binding['objects'][name]
        suffix = '.d09-' + self.transaction
        staged = dest.with_name(dest.name + suffix + ('.new' if action == 'APPLY' else '.restore'))
        retained = dest.with_name(dest.name + suffix + ('.old' if action == 'APPLY' else '.failed'))
        wanted = spec['new' if action == 'APPLY' else 'restore']
        before = spec['old' if action == 'APPLY' else 'new']
        absent = owner.digest(b'ABSENT')
        phase = 'CONFIG_INTENT' if name == 'config' else 'PAYLOAD_INTENT'
        intent = dict(object=name, action=action, before=before, after=wanted,
                      stage=owner.object_digest(staged), retained=owner.object_digest(retained))
        current = owner.object_digest(dest)
        if action == 'RESTORE' and current == spec['old']:
            before = current
        old_intent = self.value['intent']
        # Already-desired bytes are completion only after an attributable intent.
        # Recovery may legitimately find the exact original preimage (including
        # absent config), but still journals/restores/reloads before activation.
        if current == wanted:
            if action == 'APPLY' and not (old_intent and old_intent.get('object') == name):
                if self.value['receipt']['phase'] not in ('CONFIG_COMMITTED', 'PAYLOAD_COMMITTED', 'RELOAD_INTENT', 'RELOADED', 'START_INTENT', 'AWAITING_OBSERVATION'):
                    raise ValueError('unattributed postimage')
            self.transition(phase, intent=intent)
            return
        if current != before and not (current == absent and owner.object_digest(retained) == before and old_intent and old_intent.get('object') == name):
            raise ValueError('foreign payload/config')
        if wanted != absent and owner.object_digest(staged) != wanted:
            raise ValueError('missing/foreign staged payload')
        self.transition(phase, intent=intent)
        fd = secure(dest.parent, True)
        try:
            # Verify again under the externally provisioned writer exclusion.
            if owner.object_digest(dest) == before and before != absent:
                if retained.exists() or retained.is_symlink():
                    raise ValueError('retained evidence collision')
                os.rename(dest.name, retained.name, src_dir_fd=fd, dst_dir_fd=fd)
                os.fsync(fd)
            if wanted != absent:
                os.rename(staged.name, dest.name, src_dir_fd=fd, dst_dir_fd=fd)
                os.fsync(fd)
            if owner.object_digest(dest) != wanted:
                raise ValueError('postimage mismatch')
        finally:
            os.close(fd)

    def execute(self, key, request):
        if request['operation'] == 'ACK_OBSERVATION':
            result = call(self.incarnation, 'observation', digest=request['observer_receipt_digest'])
            obs = result['observation']
            self.transition('COMPLETE', consume=key, outcome='COMPLETE', reason='NONE',
                            namespace_observation_digest=obs['namespace_observation_digest'],
                            preservation_observation_digest=obs['preservation_observation_digest'])
            return
        action = 'APPLY' if request['operation'] == 'APPLY' else 'RESTORE'
        r = self.value['receipt']
        if r['phase'] in ('AWAITING_OBSERVATION', 'COMPLETE', 'RETAINED') and r['config_action'] == action:
            if action == 'RESTORE' and request['reason'] == 'AUTOMATIC_FAILURE':
                self.transition('CONFLICT', consume=key, outcome='RECOVERY_REQUIRED', reason='PARTIAL_RECOVERY')
                return
            if owner.service()['InvocationID'] != r['observed_invocation_id']:
                raise ValueError('no repeat activation under stale invocation')
            self.transition(r['phase'], consume=key)
            return
        # A worker lost around start must observe the existing exact successor;
        # it may never stop it and blindly repeat the activation.
        if r['phase'] == 'START_INTENT':
            current = owner.service()
            if current['ActiveState'] == 'active' and current['InvocationID'] != r['prior_invocation_id']:
                self.transition('AWAITING_OBSERVATION', consume=key,
                                observed_invocation_id=self.observed_start(action))
                return
            raise ValueError('unresolved start outcome')
        if r['phase'] in ('DISPATCH_INTENT', 'HANDOFF_READY', 'COMPLETE', 'AWAITING_OBSERVATION'):
            self.transition('EXECUTING', config_action=action, outcome='PENDING', reason='NONE',
                            namespace_observation_digest=None, preservation_observation_digest=None,
                            observed_invocation_id=None)
        if self.value['receipt']['phase'] in ('EXECUTING', 'STOP_INTENT'):
            current = owner.service()
            stopped = current['MainPID'] == '0' and current['ActiveState'] in ('inactive', 'failed') and current['Job'] in ('', '0', '0 /')
            if self.value['receipt']['phase'] == 'STOP_INTENT' and not stopped and current['Job'] not in ('', '0', '0 /'):
                raise ValueError('outstanding stop job must resolve before retry')
            self.transition('STOP_INTENT', prior_invocation_id=current['InvocationID'] or None,
                            config_action=action)
            try:
                owner.PERMIT.unlink()
                sync_dir(owner.RUN)
            except FileNotFoundError:
                pass
            if not stopped:
                owner.command('/usr/bin/systemctl', 'stop', owner.SERVICE)
            current = owner.service()
            if current['MainPID'] != '0' or current['ActiveState'] not in ('inactive', 'failed') or current['Job'] not in ('', '0', '0 /'):
                raise ValueError('stop/exclusion unproven')
            self.transition('STOPPED')
        phase = self.value['receipt']['phase']
        if phase in ('STOPPED', 'CONFIG_INTENT'):
            if action == 'APPLY':
                helper = pathlib.Path('/usr/libexec/archipelago-d09-prepare-workspace')
                if owner.digest(read(helper)) != self.binding['helper_digest']:
                    raise ValueError('helper changed after admission')
                # This helper deliberately rejects root and preserves existing
                # Work/history. Its executable and HOME are fixed, not wire data.
                owner.command('/usr/bin/setpriv', '--reuid=' + str(self.binding['requester_uid']),
                              '--regid=' + str(self.binding['requester_gid']), '--init-groups',
                              '/usr/bin/env', '-i', 'HOME=/home/archipelago', 'PATH=/usr/bin:/bin',
                              '/bin/bash', str(helper), '/home/archipelago')
            spec = self.binding['objects']['config']
            self.transition('CONFIG_INTENT', intent=self.value['intent'], config_action=action,
                            config_pre_digest=spec['old'], config_post_digest=spec['new'],
                            config_current_digest=owner.object_digest(owner.DESTINATIONS['config']))
            self.disposition('config', action)
            self.transition('CONFIG_COMMITTED', config_current_digest=owner.object_digest(owner.DESTINATIONS['config']))
        if self.value['receipt']['phase'] in ('CONFIG_COMMITTED', 'PAYLOAD_INTENT'):
            start = (self.value['intent'] or {}).get('object')
            names = ['frontend', 'backend']
            if start in names:
                names = names[names.index(start):]
            for name in names:
                self.disposition(name, action)
                # A committed per-object intent is retained until the next one.
                self.transition('PAYLOAD_INTENT', intent=dict(object=name, action=action, committed=True))
            self.transition('PAYLOAD_COMMITTED', frontend_restoration='SUCCEEDED' if action == 'RESTORE' else 'NOT_REQUIRED',
                            backend_restoration='SUCCEEDED' if action == 'RESTORE' else 'NOT_REQUIRED')
        if self.value['receipt']['phase'] in ('PAYLOAD_COMMITTED', 'RELOAD_INTENT'):
            reopening = self.value['receipt']['phase'] == 'RELOAD_INTENT'
            self.transition('RELOAD_INTENT')
            if reopening:
                if owner.command('/usr/bin/systemctl', 'show', owner.SERVICE, '-p', 'NeedDaemonReload', '--value') != 'no':
                    raise ValueError('reload result unresolved; no blind manager retry')
            else:
                owner.command('/usr/bin/systemctl', 'daemon-reload')
            effective = owner.command('/usr/bin/systemctl', 'show', owner.SERVICE,
                                      '-p', 'ReadWritePaths', '-p', 'ProtectHome', '-p', 'ExecStart', '-p', 'DropInPaths')
            expected = self.binding['effective_config'][action]
            if owner.digest(effective.encode()) != expected:
                raise ValueError('effective config differs from admission')
            self.transition('RELOADED', effective_config_observation_digest=expected)
        if self.value['receipt']['phase'] == 'RELOADED':
            self.transition('START_INTENT')
            atomic(owner.PERMIT, canonical({'transaction_id': self.transaction}), 0o600)
            # Exactly one ordinary start. Lost replies leave START_INTENT.
            owner.command('/usr/bin/systemctl', 'start', owner.SERVICE)
            invocation = self.observed_start(action)
            self.transition('AWAITING_OBSERVATION', consume=key, observed_invocation_id=invocation)


def run(transaction, incarnation):
    lock = os.open(owner.ROOT / 'lifecycle.lock', os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    fcntl.flock(lock, fcntl.LOCK_EX)
    worker = Worker(transaction, incarnation)
    try:
        while worker.value['inbox']:
            key = worker.value['inbox'][0]
            worker.execute(key, worker.value['requests'][key]['request'])
            worker.refresh()
    except Exception:
        # A definitively failed ordinary activation may use the admitted failure
        # scope once. Unknown manager jobs/processes must remain held instead.
        r = worker.value['receipt']
        current = owner.service()
        if r['phase'] == 'START_INTENT' and r['config_action'] == 'APPLY' and current['MainPID'] == '0' and current['ActiveState'] in ('inactive', 'failed') and current['Job'] in ('', '0', '0 /'):
            try:
                worker.transition('EXECUTING', config_action='RESTORE', outcome='PENDING', reason='AUTOMATIC_FAILURE')
                worker.execute(key, dict(worker.value['requests'][key]['request'], operation='RECOVER'))
                return
            except Exception:
                pass
        # Preserve all bytes and the outstanding notice. No local downgrade or
        # cleanup, even if the authority was lost while the worker was alive.
        try:
            owner.PERMIT.unlink()
            sync_dir(owner.RUN)
        except FileNotFoundError:
            pass
        owner.command('/usr/bin/systemctl', '--no-block', 'stop', owner.SERVICE)
        worker.transition('CONFLICT', intent=worker.value['intent'], outcome='RECOVERY_REQUIRED', reason='PARTIAL_RECOVERY')
        raise
