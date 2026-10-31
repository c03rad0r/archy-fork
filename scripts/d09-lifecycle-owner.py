#!/usr/bin/python3 -I
"""Fixed, outside-updater D09 authority. Public transport: submit and inspect.

The manager-owned worker holds the lifecycle lock across stop/config/payload/
reload/start. Only this still-live authority may advance its protected journal.
Neither worker nor managed updater can seed continuity from a restored ledger.
"""
import argparse
import copy
import fcntl
import hashlib
import json
import os
import pathlib
import secrets
import socket
import stat
import struct
import subprocess
import sys
import threading
import time

# -I excludes caller PYTHONPATH and cwd. This directory is installed root-owned.
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from d09_wire import MAX, canonical, decode, digest, parse, validate
from d09_store import Store, ContinuityError, atomic, read, secure, sync_dir

ROOT = pathlib.Path('/var/lib/archipelago-d09')
RUN = pathlib.Path('/run/archipelago-d09')
BINDING = pathlib.Path('/etc/archipelago-d09/binding.json')
SOCKET = RUN / 'lifecycle.sock'
PRIVATE = RUN / 'owner.sock'
SERVICE = 'archipelago.service'
PROGRAM = '/usr/libexec/archipelago-d09-owner'
PERMIT = RUN / 'start-permit'
DESTINATIONS = {'frontend': pathlib.Path('/opt/archipelago/web-ui'),
                'backend': pathlib.Path('/usr/local/bin/archipelago'),
                'config': pathlib.Path('/etc/systemd/system/archipelago.service.d/60-terminal-workspace.conf')}


def boot_id():
    return pathlib.Path('/proc/sys/kernel/random/boot_id').read_text().strip().replace('-', '')


def process(pid):
    raw = pathlib.Path('/proc/%d/stat' % pid).read_text()
    return {'pid': pid, 'start_ticks': int(raw[raw.rindex(')') + 2:].split()[19]),
            'boot_id': boot_id()}


def command(*args):
    return subprocess.check_output(args, timeout=30, env={'PATH': '/usr/sbin:/usr/bin:/sbin:/bin', 'LANG': 'C'}, text=True).strip()


def service():
    return dict(line.split('=', 1) for line in command('/usr/bin/systemctl', 'show', SERVICE,
                '-p', 'InvocationID', '-p', 'MainPID', '-p', 'ActiveState', '-p', 'Job').splitlines())


def receive(conn):
    conn.settimeout(5)
    raw = b''
    while True:
        chunk = conn.recv(min(8192, MAX + 1 - len(raw)))
        if not chunk:
            break
        raw += chunk
        if len(raw) > MAX:
            raise ValueError('message size')
    return raw


def refusal(reason, hashed=None, reservation='NONE'):
    return {'schema_version': 1, 'status': 'REFUSED', 'outcome': 'REFUSED',
            'reason': reason, 'reservation': reservation, 'request_digest': hashed,
            'acceptance': None, 'receipt': None, 'receipt_digest': None}


def object_digest(path):
    """Exact bytes/type/mode/ownership; symlinks and hardlinks are not admitted."""
    path = pathlib.Path(path)
    if not path.exists():
        if path.is_symlink():
            raise PermissionError('foreign symlink')
        return digest(b'ABSENT')
    entries = []
    def visit(p):
        st = p.lstat()
        if not (stat.S_ISDIR(st.st_mode) or stat.S_ISREG(st.st_mode)):
            raise PermissionError('foreign object type')
        fd = secure(p, stat.S_ISDIR(st.st_mode))
        try:
            item = [str(p.relative_to(path)), stat.S_IMODE(st.st_mode), st.st_uid, st.st_gid]
            if stat.S_ISDIR(st.st_mode):
                item.append('directory')
                entries.append(item)
                for child in sorted(p.iterdir()):
                    visit(child)
            else:
                h = __import__('hashlib').sha256()
                with os.fdopen(os.dup(fd), 'rb') as f:
                    for block in iter(lambda: f.read(1024 * 1024), b''):
                        h.update(block)
                item.append(h.hexdigest())
                entries.append(item)
        finally:
            os.close(fd)
    visit(path)
    return digest(canonical(entries))


class Owner:
    def __init__(self):
        binding_raw = read(BINDING)
        self.binding = json.loads(binding_raw)
        self.binding_digest = digest(binding_raw)
        self.mutex = threading.RLock()
        self.dispatch_mutex = threading.Lock()
        self.incarnation = secrets.token_hex(16)
        self.boot = boot_id()
        # Only the appointed provisioner's one-use volatile bootstrap can admit
        # sequence zero. A missing ledger is never provisioned by this process.
        bootstrap = RUN / 'bootstrap.json'
        admitted = False
        if bootstrap.exists():
            token = json.loads(read(bootstrap))
            admitted = token == {'boot_id': self.boot, 'binding_digest': digest(read(BINDING)),
                                'ledger_digest': digest(read(ROOT / 'ledger.json'))}
            bootstrap.unlink()
            sync_dir(RUN)
        self.store = Store(ROOT, self.binding, admitted=admitted)
        self.hold()

    def check(self):
        self.store.check()
        if hasattr(self, 'binding_digest') and digest(read(BINDING)) != self.binding_digest:
            self.store.anchor = None
            raise ContinuityError('provisioned authority binding changed')

    def hold(self):
        try:
            PERMIT.unlink()
            sync_dir(RUN)
        except FileNotFoundError:
            pass
        # BindsTo + the prerequisite ConditionPathExists exclude activation.
        # Only an already admitted transaction carries stop/hold authority.
        if self.store.value['receipt'] is not None or self.store.value.get('prerequisite') is not None:
            command('/usr/bin/systemctl', '--no-block', 'stop', SERVICE)

    def prerequisite_artifact(self, current):
        if current['ActiveState'] != 'active' or current['MainPID'] == '0' or not current['InvocationID']:
            raise ValueError('prerequisite invocation not observed')
        with open('/proc/%d/exe' % int(current['MainPID']), 'rb') as executable:
            hashed = hashlib.file_digest(executable, 'sha256').hexdigest()
        if hashed != self.binding['prerequisite']['backend_sha256']:
            raise ValueError('wrong running prerequisite artifact')
        return dict(invocation_id=current['InvocationID'], process=process(int(current['MainPID'])))

    def activate_prerequisite(self):
        # Called only by the appointed root provisioner on the private socket.
        # Keep the ordinary public submit schema and grant-B exclusion intact.
        with self.mutex:
            self.check()
            v = self.store.value
            if v['sequence'] != 0 or v['receipt'] is not None or any(
                    v[k] for k in ('requests', 'inbox', 'journal', 'intents', 'readmissions')):
                raise PermissionError('grant A cannot activate an admitted transaction')
            grant = self.binding['prerequisite']
            if self.revoked():
                raise PermissionError('authority revoked')
            prior = v.get('prerequisite')
            if prior is not None:
                if prior['state'] != 'STARTED' or prior['owner_incarnation'] != self.incarnation or prior['boot_id'] != self.boot:
                    raise PermissionError('prerequisite start outcome requires external resolution')
                observed = self.prerequisite_artifact(service())
                if observed != prior['observation']:
                    raise PermissionError('prerequisite invocation changed')
                return {'prerequisite_started': True, 'invocation_id': observed['invocation_id']}
            current = service()
            if current['MainPID'] != '0' or current['ActiveState'] not in ('inactive', 'failed') or current['Job'] not in ('', '0', '0 /'):
                raise PermissionError('prerequisite service/job not drained')
            self.preflight()
            if digest(read(DESTINATIONS['backend'])) != grant['backend_sha256']:
                raise ValueError('prerequisite backend differs from grant A')
            effective = command('/usr/bin/systemctl', 'show', SERVICE,
                                '-p', 'ReadWritePaths', '-p', 'ProtectHome', '-p', 'ExecStart', '-p', 'DropInPaths')
            if digest(effective.encode()) != grant['effective_config_digest']:
                raise ValueError('prerequisite effective configuration differs from grant A')
            record = dict(state='START_INTENT', grant_digest=grant['grant_digest'],
                          owner_incarnation=self.incarnation, boot_id=self.boot,
                          backend_sha256=grant['backend_sha256'], observation=None)
            # Consumption precedes the permit and manager call. Any lost outcome
            # is retained and cannot issue another start, including after reboot.
            self.store.commit_prerequisite(record)
        try:
            atomic(PERMIT, canonical({'prerequisite_grant_digest': grant['grant_digest']}))
            command('/usr/bin/systemctl', 'start', SERVICE)
            with self.mutex:
                self.check()
                observed = self.prerequisite_artifact(service())
                PERMIT.unlink()
                sync_dir(RUN)
                self.store.commit_prerequisite(dict(record, state='STARTED', observation=observed))
            return {'prerequisite_started': True, 'invocation_id': observed['invocation_id']}
        except BaseException:
            with self.mutex:
                try:
                    self.store.commit_prerequisite(dict(record, state='START_UNCERTAIN'))
                except (OSError, ValueError, ContinuityError):
                    pass
                self.hold()
            raise
        finally:
            try:
                if read(PERMIT) == canonical({'prerequisite_grant_digest': grant['grant_digest']}):
                    PERMIT.unlink()
                    sync_dir(RUN)
            except FileNotFoundError:
                pass

    def authorize(self, req, peer):
        pid, uid, gid = peer
        if uid not in (0, self.binding['requester_uid']):
            raise PermissionError('caller')
        if 'operation' not in req:
            return
        route = req['route']
        if pid == os.getpid() and uid == 0 and route == 'AUTOMATIC':
            # Sole reconciler's failure notice, never a JSON caller identity.
            return
        if route in ('OBSERVER', 'BOOT'):
            if uid != 0 or route == 'BOOT':
                raise PermissionError('external owner/observer')
        else:
            cgroup = pathlib.Path('/proc/%d/cgroup' % pid).read_text()
            if not any(line.split(':', 2)[-1] == '/system.slice/' + SERVICE for line in cgroup.splitlines()):
                raise PermissionError('caller outside bound invocation')
            if req['requester_invocation_id'] != service()['InvocationID']:
                raise PermissionError('caller invocation')
            if route == 'GUARD' and uid != 0:
                raise PermissionError('guard principal')

    def receipt(self, req):
        r = self.store.value['receipt']
        if r is None:
            r = dict(schema_version=1, transaction_id=req['transaction_id'],
                     target_binding_digest=req['target_binding_digest'], composition_digest=req['composition_digest'],
                     boot_id=self.boot, executor=None, prior_invocation_id=req['requester_invocation_id'],
                     observed_invocation_id=None, phase='HANDOFF_READY', outcome='PENDING', reason='NONE',
                     config_action='NONE', config_pre_digest=None, config_post_digest=None,
                     config_current_digest=None, frontend_restoration='NOT_ATTEMPTED',
                     backend_restoration='NOT_ATTEMPTED', effective_config_observation_digest=None,
                     namespace_observation_digest=None, preservation_observation_digest=None,
                     sequence=1, previous_receipt_digest=None)
        r = copy.deepcopy(r)
        r.update(operation=req['operation'], request_digest=digest(canonical(req)),
                 grant_digest=req['grant_digest'], admission_epoch_id=self.store.value['epoch'])
        return r

    def accepted(self, entry):
        self.check()
        r = self.store.value['receipt']
        return dict(schema_version=1, status='ACCEPTED', outcome=r['outcome'], reason=r['reason'],
                    reservation='RETAINED', request_digest=entry['acceptance']['request_digest'],
                    acceptance=entry['acceptance'], receipt=r, receipt_digest=digest(canonical(r)))

    def revoked(self):
        path = ROOT / 'revocation.json'
        if not path.exists():
            return False
        value = json.loads(read(path))
        if set(value) != {'target_binding_digest', 'transaction_id', 'grant_digest'} or any(
                value[k] != self.binding[k] for k in ('target_binding_digest', 'transaction_id')):
            raise ContinuityError('uncertain revocation authority')
        if value['grant_digest'] not in (*self.binding['grants'].values(), self.binding.get('prerequisite', {}).get('grant_digest')):
            raise ContinuityError('unknown revocation grant')
        r = self.store.value['receipt']
        if r and r['reason'] != 'AUTHORITY_REVOKED':
            r = dict(r, outcome='RECOVERY_REQUIRED', phase='READMISSION_REQUIRED', reason='AUTHORITY_REVOKED')
            self.store.commit(self.store.value, r)
        return True

    def preflight(self):
        # Initial admission is non-consuming and must leave the running
        # prerequisite invocation untouched if any admitted bytes changed.
        for name, dest in DESTINATIONS.items():
            obj = self.binding['objects'][name]
            if object_digest(dest) != obj['old']:
                raise ValueError('foreign preimage')
            for generation, suffix in [('new', '.new'), ('restore', '.restore')]:
                staged = dest.with_name(dest.name + '.d09-' + self.binding['transaction_id'] + suffix)
                if object_digest(staged) != obj[generation]:
                    raise ValueError('admitted snapshot changed')
        if digest(read(pathlib.Path('/usr/libexec/archipelago-d09-prepare-workspace'))) != self.binding['helper_digest']:
            raise ValueError('helper changed')

    def submit(self, req, peer):
        validate('submit_request', req)
        hashed = digest(canonical(req))
        try:
            self.authorize(req, peer)
        except PermissionError:
            return refusal('AUTHORIZATION', hashed)
        for key, reason in [('target_binding_digest', 'TARGET_MISMATCH'), ('composition_digest', 'COMPOSITION_MISMATCH')]:
            if req[key] != self.binding[key]:
                return refusal(reason, hashed)
        with self.mutex:
            try:
                self.check()
                revoked = self.revoked()
            except ContinuityError:
                return refusal('CONTINUITY_REQUIRED', hashed, 'UNKNOWN')
            v = copy.deepcopy(self.store.value)
            key = ':'.join(req[k] for k in ('transaction_id', 'operation', 'request_id'))
            if key in v['requests']:
                entry = v['requests'][key]
                if canonical(entry['request']) != canonical(req):
                    return refusal('IDEMPOTENCY_MISMATCH', hashed, 'RETAINED')
                # Lookup precedes sequence/grant/inbox admission; no mutation.
                return self.accepted(entry)
            if revoked:
                return refusal('AUTHORITY_REVOKED', hashed, 'RETAINED' if v['receipt'] else 'NONE')
            if req['expected_sequence'] != v['sequence']:
                return refusal('STALE_SEQUENCE', hashed, 'RETAINED' if v['receipt'] else 'NONE')
            if req['transaction_id'] != v['transaction_id']:
                return refusal('ACTIVE_TRANSACTION', hashed)
            if v['sequence'] >= 9007199254740991:
                return refusal('SEQUENCE_EXHAUSTED', hashed)
            current_grant = v['notice_grant'] or self.binding['grants'].get(req['route'])
            if req['grant_digest'] != current_grant:
                return refusal('GRANT_INVALID', hashed)
            if req['operation'] == 'APPLY' and (v['receipt'] or req['grant_digest'] in v['grants']):
                return refusal('GRANT_REPLAY', hashed, 'RETAINED')
            if req['operation'] == 'APPLY':
                prerequisite = v.get('prerequisite')
                if 'prerequisite' not in self.binding or not prerequisite or prerequisite['state'] != 'STARTED':
                    return refusal('DISPATCH_PENDING', hashed)
                if req['requester_invocation_id'] != prerequisite['observation']['invocation_id']:
                    return refusal('IDENTITY_MISMATCH', hashed)
                try:
                    self.preflight()
                except (OSError, ValueError, KeyError):
                    return refusal('FOREIGN_STATE', hashed)
            if req['operation'] != 'APPLY' and v['receipt'] is None:
                return refusal('UNKNOWN_TRANSACTION', hashed)
            if len(v['inbox']) >= 64:
                return refusal('INBOX_FULL', hashed, 'RETAINED')
            if req['operation'] == 'ACK_OBSERVATION':
                try:
                    self.observation(req['observer_receipt_digest'])
                except (ValueError, OSError, KeyError):
                    return refusal('OBSERVATION_MISSING', hashed, 'RETAINED')
            a = {k: req[k] for k in ('schema_version', 'transaction_id', 'request_id', 'operation',
                                    'target_binding_digest', 'composition_digest', 'grant_digest')}
            a.update(request_digest=hashed, admission_epoch_id=v['epoch'], accepted_sequence=v['sequence'] + 1)
            v['requests'][key] = {'request': req, 'acceptance': a}
            v['inbox'].append(key)
            if req['operation'] == 'APPLY':
                v['grants'].append(req['grant_digest'])
            r = self.receipt(req)
            self.store.commit(v, r)
            return self.accepted(v['requests'][key])

    def inspect(self, req, peer):
        validate('inspect_request', req)
        self.authorize(req, peer)
        result = dict(schema_version=1, challenge=req['challenge'], target_binding_digest=req['target_binding_digest'],
                      transaction_id=req['transaction_id'], status='UNKNOWN', reason='CONTINUITY_REQUIRED',
                      admission_epoch_id=None, head_sequence=None, head_digest=None, receipt=None, receipt_digest=None)
        with self.mutex:
            if req['target_binding_digest'] != self.binding['target_binding_digest']:
                result['reason'] = 'TARGET_MISMATCH'
                return result
            try:
                self.check()
                self.revoked()
            except ContinuityError:
                return result
            v = self.store.value
            if req['transaction_id'] not in (None, v['transaction_id']):
                result['reason'] = 'UNKNOWN_TRANSACTION'
                return result
            r = v['receipt']
            if r and r['outcome'] == 'COMPLETE' and service()['InvocationID'] != r['observed_invocation_id']:
                return result
            result.update(status='TRANSACTION' if r else 'NO_D09_TRANSACTION', reason=r['reason'] if r else 'NONE',
                          admission_epoch_id=v['epoch'], head_sequence=v['sequence'],
                          transaction_id=v['transaction_id'] if r else None, receipt=r,
                          head_digest=digest(canonical(r)) if r else digest(self.store.raw),
                          receipt_digest=digest(canonical(r)) if r else None)
            return result

    def observation(self, hashed):
        raw = read(ROOT / 'observations' / (hashed + '.json'))
        if digest(raw) != hashed:
            raise ValueError('observer receipt digest')
        obs = json.loads(raw)
        fields = {'transaction_id', 'target_binding_digest', 'composition_digest', 'observed_invocation_id',
                  'effective_config_observation_digest', 'config_current_digest',
                  'namespace_observation_digest', 'preservation_observation_digest'}
        if set(obs) != fields:
            raise ValueError('observer receipt fields')
        r = self.store.value['receipt']
        if not r or r['phase'] != 'AWAITING_OBSERVATION':
            raise ValueError('observation phase')
        for key in ('transaction_id', 'target_binding_digest', 'composition_digest', 'observed_invocation_id',
                    'effective_config_observation_digest', 'config_current_digest'):
            if obs[key] != r[key]:
                raise ValueError('observation binding')
        if service()['InvocationID'] != obs['observed_invocation_id']:
            raise ValueError('stale invocation')
        for key in ('namespace_observation_digest', 'preservation_observation_digest'):
            if len(obs[key]) != 64 or any(c not in '0123456789abcdef' for c in obs[key]):
                raise ValueError('observation digest')
            evidence = read(ROOT / 'observations' / (obs[key] + '.json'))
            if digest(evidence) != obs[key]:
                raise ValueError('independent evidence missing or altered')
            detail = json.loads(evidence)
            if detail['observed_invocation_id'] != obs['observed_invocation_id'] or detail['transaction_id'] != obs['transaction_id']:
                raise ValueError('independent evidence invocation')
            if key == 'namespace_observation_digest':
                if detail['default_terminal_created'] is not True or detail['default_terminal_workspace'] != '/home/archipelago/Work' or detail['namespace_writable'] != ['/home/archipelago/Work', '/home/archipelago/.local/state/archipelago/sessions']:
                    raise ValueError('namespace/default-terminal not observed')
            else:
                if set(detail['preserved']) != {'work', 'history', 'custom_fragments'} or any(
                        item['before'] != item['after'] or len(item['before']) != 64 for item in detail['preserved'].values()):
                    raise ValueError('preservation not observed')
        return obs

    def worker_call(self, request, peer):
        # Private socket is root-only; additionally pin exact PID/start/cgroup
        # to the manager-owned, durably named worker before granting any step.
        if peer[1] != 0:
            raise PermissionError('worker uid')
        if request == {'method': 'activate_prerequisite'}:
            return self.activate_prerequisite()
        with self.mutex:
            if request == {'method': 'readmit'}:
                return self.readmit()
            self.check()
            if self.revoked():
                raise PermissionError('execution authority revoked')
            v = copy.deepcopy(self.store.value)
            execution = v['execution']
            if not execution or request['incarnation_id'] != execution['incarnation_id']:
                raise PermissionError('superseded worker')
            cgroup = pathlib.Path('/proc/%d/cgroup' % peer[0]).read_text()
            if not any(line.split(':', 2)[-1] == '/system.slice/' + execution['unit'] for line in cgroup.splitlines()):
                raise PermissionError('worker manager identity')
            actual = process(peer[0])
            actual['incarnation_id'] = request['incarnation_id']
            if execution.get('executor') not in (None, actual):
                raise PermissionError('worker incarnation')
            execution['executor'] = actual
            if request['method'] == 'observation':
                obs = self.observation(request['digest'])
                return dict(self.worker_snapshot(v), observation=obs)
            if request['method'] == 'get':
                return self.worker_snapshot(v)
            if request['method'] != 'transition':
                raise ValueError('worker method')
            r = copy.deepcopy(v['receipt'])
            updates = request['updates']
            if set(updates) - set(r):
                raise ValueError('receipt fields')
            r.update(updates)
            r['executor'] = actual
            r['boot_id'] = self.boot
            v['intent'] = request['intent']
            if request.get('consume') is not None:
                key = request['consume']
                if key not in v['inbox']:
                    raise ValueError('notice already consumed')
                v['inbox'].remove(key)
                v['consumed'].append(key)
            self.store.commit(v, r)
            return self.worker_snapshot(self.store.value)

    def worker_snapshot(self, value):
        # The private pipe has the same bound as public transport. Historical
        # acceptances/64-entry inbox stay in the owner; expose only the next
        # notice and current execution state, never an unbounded full ledger.
        keys = value['inbox'][:1]
        v = {k: value[k] for k in ('transaction_id', 'receipt', 'intent', 'execution')}
        v.update(inbox=keys, requests={k: value['requests'][k] for k in keys})
        return {'binding': self.binding, 'value': v}

    def readmit(self):
        record = json.loads(read(ROOT / 'readmission.json'))
        validate('external_readmission_record', record)
        # Root-only appointed-provisioner channel authenticated this exact record
        # against external latest-consumption history before installation.
        preserved = Store(ROOT, self.binding, admitted=False)
        v = copy.deepcopy(preserved.value)
        r = v['receipt']
        hashed = digest(canonical(record))
        if hashed in v['readmissions']:
            # A lost acknowledgement may be reread only through this still-live
            # anchor. It never consumes the record again or admits a new owner.
            self.check()
            if record['new_epoch_id'] != v['epoch']:
                raise ValueError('stale readmission record')
            os.close(preserved.fd)
            os.close(preserved.head_fd)
            return {'readmitted': True}
        if r is None:
            raise ValueError('empty/missing historical transaction cannot be readmitted')
        index = {k: self.binding[k] for k in ('target_binding_digest', 'composition_digest', 'transaction_id')}
        history = {k: v[k] for k in ('requests', 'consumed', 'grants', 'epochs', 'readmissions')}
        expected = dict(index, predecessor_epoch_id=v['epoch'], head_sequence=v['sequence'],
                        observed_boot_id=boot_id(), preserved_head_digest=digest(canonical(r)),
                        preserved_journal_digest=digest(canonical({'receipts': v['journal'], 'intents': v['intents']})),
                        preserved_consumed_history_digest=digest(canonical(history)),
                        preserved_target_index_digest=digest(canonical(index)))
        if any(record[k] != value for k, value in expected.items()):
            raise ValueError('readmission preserved-state binding')
        if record['new_epoch_id'] in v['epochs'] or record['new_grant_digest'] in v['grants'] or hashed in v['readmissions']:
            raise ValueError('readmission replay')
        if record['allowed_action'] == 'RESUME_SAME_TRANSACTION':
            if not record['execution_grant_digest'] or record['execution_grant_digest'] in v['grants']:
                raise ValueError('new execution authority required')
            if r['phase'] in ('CONFLICT', 'READMISSION_REQUIRED'):
                raise ValueError('readmission does not reconcile a conflict')
        v['epoch'] = record['new_epoch_id']
        v['notice_grant'] = record['new_grant_digest']
        v['execution_grant'] = record['execution_grant_digest']
        v['epochs'].append(v['epoch'])
        v['grants'].append(record['new_grant_digest'])
        if record['execution_grant_digest']:
            v['grants'].append(record['execution_grant_digest'])
        v['readmissions'].append(hashed)
        # Existing worker identity is retained until actual death is proven by
        # dispatch. A readmission is not a worker supersession or lifecycle reset.
        r = copy.deepcopy(r)
        r['admission_epoch_id'] = v['epoch']
        r['boot_id'] = boot_id()
        r['outcome'] = 'RECOVERY_REQUIRED'
        r['reason'] = 'CONTINUITY_REQUIRED'
        if record['allowed_action'] == 'PRESERVE_ONLY':
            r.update(phase='READMISSION_REQUIRED', outcome='RECOVERY_REQUIRED', reason='CONTINUITY_REQUIRED')
        preserved.anchor = digest(read(ROOT / 'ledger.json'))
        preserved.commit(v, r)
        self.store = preserved
        return {'readmitted': True}

    def dispatch(self):
        with self.dispatch_mutex, self.mutex:
            self.check()
            if self.revoked():
                self.hold()
                return
            v = copy.deepcopy(self.store.value)
            if v['receipt'] and v['receipt']['phase'] in ('CONFLICT', 'READMISSION_REQUIRED'):
                self.hold()
                return
            if not v['inbox']:
                r = v['receipt']
                if r and r['phase'] == 'AWAITING_OBSERVATION':
                    current = service()
                    if current['ActiveState'] in ('inactive', 'failed') and current['MainPID'] == '0' and current['Job'] in ('', '0', '0 /'):
                        if r['config_action'] == 'RESTORE':
                            self.store.commit(v, dict(r, phase='CONFLICT', outcome='RECOVERY_REQUIRED', reason='PARTIAL_RECOVERY'))
                            self.hold()
                            return
                        request = dict(schema_version=1, operation='RECOVER', route='AUTOMATIC', reason='AUTOMATIC_FAILURE',
                                       transaction_id=v['transaction_id'], request_id=secrets.token_hex(16),
                                       target_binding_digest=self.binding['target_binding_digest'],
                                       composition_digest=self.binding['composition_digest'],
                                       grant_digest=v['notice_grant'] or self.binding['grants']['AUTOMATIC'], expected_sequence=v['sequence'],
                                       requester_invocation_id=r['observed_invocation_id'], observer_receipt_digest=None)
                        self.submit(request, (os.getpid(), 0, 0))
                return
            if v['execution']:
                unit = v['execution']['unit']
                state = command('/usr/bin/systemctl', 'show', unit, '-p', 'ActiveState', '--value')
                if state not in ('inactive', 'failed'):
                    return  # queued/alive/unknown never duplicates a worker
                executor = v['execution'].get('executor')
                if executor:
                    try:
                        if process(executor['pid'])['start_ticks'] == executor['start_ticks']:
                            return
                    except FileNotFoundError:
                        pass
            incarnation = secrets.token_hex(16)
            unit = 'archipelago-d09-' + v['transaction_id'] + '-' + incarnation + '.service'
            v['execution'] = {'unit': unit, 'incarnation_id': incarnation, 'executor': None}
            r = dict(v['receipt'])
            # Reopen retains the side-effect phase and intent; never rewind it.
            if r['phase'] == 'HANDOFF_READY':
                r['phase'] = 'DISPATCH_INTENT'
            lockfd = os.open(ROOT / 'lifecycle.lock', os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
            try:
                try:
                    fcntl.flock(lockfd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    return
                self.store.commit(v, r)
            finally:
                os.close(lockfd)
            # Fixed system-manager service; never a scope or updater child.
            command('/usr/bin/systemd-run', '--unit=' + unit, '--no-block',
                    '--property=Type=exec', '--property=UMask=0077',
                    '--property=StandardInput=null', '--property=StandardOutput=journal',
                    PROGRAM, '--worker', v['transaction_id'], '--incarnation', incarnation)


def serve_socket(path, handler, mode, gid):
    try:
        path.unlink()
    except FileNotFoundError:
        pass
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(str(path))
    os.chown(path, 0, gid)
    os.chmod(path, mode)
    listener.listen(16)
    while True:
        conn, _ = listener.accept()
        try:
            peer = struct.unpack('3i', conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
            response = handler(parse(receive(conn)), peer)
            conn.sendall(canonical(response))
        except Exception:
            # No malformed request can turn into a success or an absent ledger.
            try:
                conn.sendall(canonical(refusal('INTERNAL_UNCERTAIN', reservation='UNKNOWN')))
            except OSError:
                pass
        finally:
            conn.close()


def main():
    if os.geteuid() != 0:
        raise SystemExit('root required')
    parser = argparse.ArgumentParser()
    parser.add_argument('--worker')
    parser.add_argument('--incarnation')
    args = parser.parse_args()
    if args.worker:
        from d09_worker import run
        run(args.worker, args.incarnation)
        return
    lock = os.open(ROOT / 'owner.lock', os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    owner = Owner()
    threading.Thread(target=serve_socket, args=(PRIVATE, owner.worker_call, 0o600, 0), daemon=True).start()
    def public(req, peer):
        if type(req) is not dict:
            return refusal('MALFORMED')
        return owner.submit(req, peer) if 'operation' in req else owner.inspect(req, peer)
    threading.Thread(target=serve_socket, args=(SOCKET, public, 0o660, owner.binding['requester_gid']), daemon=True).start()
    while True:
        try:
            owner.dispatch()
        except (OSError, ValueError, ContinuityError, subprocess.SubprocessError):
            owner.hold()
        time.sleep(0.5)


if __name__ == '__main__':
    main()
