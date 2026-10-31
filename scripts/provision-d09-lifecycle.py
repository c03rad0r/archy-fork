#!/usr/bin/python3 -I
"""Appointed root provisioner; accepts the coordinator's exact admitted tuple.

Package/prerequisite installation and caller privilege exclusion precede this
entry. Inputs are fixed protected incoming snapshots, never updater paths.
No overwriting/reprovisioning a ledger and no authority minted by this program.
"""
import argparse
import importlib.util
import json
import os
import pathlib
import pwd
import shutil
import socket
import struct
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from d09_store import atomic, initial, read, secure, sync_dir
from d09_wire import MAX, canonical, digest, parse, validate

spec = importlib.util.spec_from_file_location('d09_owner', pathlib.Path(__file__).with_name('d09-lifecycle-owner.py'))
owner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(owner)


def copy_snapshot(source, dest):
    if dest.exists() or dest.is_symlink():
        raise ValueError('stage already exists; retained for reconciliation')
    if source.is_dir():
        shutil.copytree(source, dest, symlinks=False)
        for directory, _, files in os.walk(dest, topdown=False):
            for name in files:
                fd = secure(pathlib.Path(directory) / name)
                os.fsync(fd)
                os.close(fd)
            sync_dir(directory)
    else:
        atomic(dest, read(source), source.stat().st_mode & 0o777)
    sync_dir(dest.parent)


def install_package():
    current = owner.service()
    if current['MainPID'] != '0' or current['ActiveState'] not in ('inactive', 'failed'):
        raise ValueError('prerequisite requires externally drained management invocation')
    package = pathlib.Path(__file__).resolve().parent.parent
    for directory, mode in ((owner.ROOT, 0o700), (owner.ROOT / 'incoming', 0o700),
                            (owner.ROOT / 'observations', 0o700), (owner.RUN, 0o755),
                            (owner.BINDING.parent, 0o755), (owner.DESTINATIONS['config'].parent, 0o755)):
        directory.mkdir(mode=mode, exist_ok=True)
        fd = secure(directory, True)
        os.close(fd)
    if owner.BINDING.exists() or (owner.ROOT / 'ledger.json').exists():
        raise ValueError('existing D09 authority; package replacement needs separate recovery')
    scripts = {'d09-lifecycle-owner.py': 'archipelago-d09-owner',
               'd09-lifecycle-client.py': 'archipelago-d09ctl',
               'provision-d09-lifecycle.py': 'archipelago-d09-provision',
               'dashboard-public-guard.py': 'archipelago-d09-public-guard'}
    for source, dest in scripts.items():
        atomic(pathlib.Path('/usr/libexec') / dest, read(package / 'scripts' / source), 0o755)
    # The fixed worker imports the same owner implementation by its source name.
    for source in ('d09-lifecycle-owner.py', 'd09_wire.py', 'd09_store.py', 'd09_worker.py', 'd09-wire-schema.json'):
        atomic(pathlib.Path('/usr/libexec') / source, read(package / 'scripts' / source), 0o644)
    configs = package / 'image-recipe/configs'
    atomic(pathlib.Path('/usr/libexec/archipelago-d09-prepare-workspace'), read(configs / 'prepare-terminal-workspace.sh'), 0o755)
    atomic(pathlib.Path('/usr/libexec/archipelago-d09-terminal-workspace.conf'), read(configs / '60-terminal-workspace.conf'), 0o644)
    atomic(pathlib.Path('/etc/systemd/system/archipelago-d09-lifecycle.service'), read(configs / 'archipelago-d09-lifecycle.service'), 0o644)
    atomic(owner.DESTINATIONS['config'].with_name('50-d09-lifecycle.conf'), read(configs / '50-d09-lifecycle.conf'), 0o644)
    owner.command('/usr/bin/systemctl', 'daemon-reload')
    owner.command('/usr/bin/systemctl', 'enable', 'archipelago-d09-lifecycle.service')


def provision(admission):
    binding = json.loads(read(admission))
    required = {'schema_version', 'target_binding_digest', 'composition_digest', 'admission_epoch_id',
                'transaction_id', 'grants', 'objects', 'artifacts', 'restore_artifacts',
                'effective_config', 'exclusion_evidence_digest', 'helper_digest', 'prerequisite'}
    if set(binding) != required or binding['schema_version'] != 1:
        raise ValueError('admission fields')
    account = pwd.getpwnam('archipelago')
    if account.pw_dir != '/home/archipelago' or account.pw_uid == 0:
        raise ValueError('service account')
    binding.update(requester_uid=account.pw_uid, requester_gid=account.pw_gid)
    # Reuse normative request grammar to check every authority token and route.
    routes = {'UPDATER': ('APPLY', 'APPLY_REQUEST'), 'AUTOMATIC': ('RECOVER', 'AUTOMATIC_FAILURE'),
              'MANUAL': ('RECOVER', 'MANUAL_REQUEST'), 'GUARD': ('RECOVER', 'CRASH_NOTICE'),
              'OBSERVER': ('ACK_OBSERVATION', 'OBSERVATION_READY')}
    if set(binding['grants']) != set(routes):
        raise ValueError('operation grants')
    grant_a = binding['prerequisite']
    if type(grant_a) is not dict or set(grant_a) != {'grant_digest', 'backend_sha256', 'effective_config_digest'} or any(
            type(value) is not str or len(value) != 64 or any(c not in '0123456789abcdef' for c in value)
            for value in grant_a.values()):
        raise ValueError('exact prerequisite grant-A binding required')
    if grant_a['grant_digest'] in binding['grants'].values():
        raise ValueError('grant A must be distinct from transaction/notice grants')
    for route, (op, reason) in routes.items():
        validate('submit_request', dict(schema_version=1, operation=op, route=route, reason=reason,
                 transaction_id=binding['transaction_id'], request_id=binding['admission_epoch_id'],
                 target_binding_digest=binding['target_binding_digest'], composition_digest=binding['composition_digest'],
                 grant_digest=binding['grants'][route], expected_sequence=0,
                 requester_invocation_id=None if route == 'OBSERVER' else binding['admission_epoch_id'],
                 observer_receipt_digest=binding['composition_digest'] if route == 'OBSERVER' else None))
    if (owner.ROOT / 'ledger.json').exists() or owner.BINDING.exists():
        raise ValueError('existing authority; use external readmission')
    if set(binding['objects']) != set(owner.DESTINATIONS):
        raise ValueError('payload/config objects')
    # The appointed provisioner installs independent exclusion evidence through
    # its existing coordinator channel; the updater has no access to this input.
    if digest(read(owner.ROOT / 'incoming/exclusion.json')) != binding['exclusion_evidence_digest']:
        raise ValueError('prerequisite exclusion evidence')
    helper = pathlib.Path('/usr/libexec/archipelago-d09-prepare-workspace')
    if digest(read(helper)) != binding['helper_digest']:
        raise ValueError('workspace helper binding')
    current = owner.service()
    if current['MainPID'] != '0' or current['ActiveState'] not in ('inactive', 'failed'):
        raise ValueError('prerequisite old updater not drained')
    guard = pathlib.Path('/usr/libexec/archipelago-d09-public-guard')
    # Validate all supplied objects BEFORE producing any stage files. Both
    # frontend generations include the containment-preserving nginx template.
    for name, dest in owner.DESTINATIONS.items():
        obj = binding['objects'][name]
        if set(obj) != {'old', 'new', 'restore'} or owner.object_digest(dest) != obj['old']:
            raise ValueError('old object binding')
        for generation in ('new', 'restore'):
            source = owner.ROOT / 'incoming' / (generation + '-' + name)
            if owner.object_digest(source) != obj[generation]:
                raise ValueError('incoming snapshot binding')
            if name == 'frontend':
                template = source / 'archipelago-runtime/image-recipe/configs/nginx-archipelago.conf'
                if not template.exists():
                    raise ValueError('missing rollback containment template')
                original = read(template)
                check = owner.ROOT / ('guard-check-' + digest(original) + '.conf')
                atomic(check, original, 0o644)
                owner.command('/usr/bin/python3', '-I', str(guard), '--protect-template', str(check))
                if read(check) != original:
                    raise ValueError('frontend must be admitted with protected nginx template')
                if generation == 'new':
                    for preserved in ('aiui', 'archipelago-companion.apk'):
                        if (dest / preserved).exists() and not (source / preserved).exists():
                            raise ValueError('frontend omits retained companion asset')
            if name == 'config':
                if generation == 'new' and read(source) != read(pathlib.Path('/usr/libexec/archipelago-d09-terminal-workspace.conf')):
                    raise ValueError('owned postimage differs from fixed package')
                if generation == 'restore' and obj['restore'] != obj['old']:
                    raise ValueError('configuration recovery must restore exact preimage')
    for name, dest in owner.DESTINATIONS.items():
        for generation, suffix in [('new', '.new'), ('restore', '.restore')]:
            source = owner.ROOT / 'incoming' / (generation + '-' + name)
            if source.exists():
                staged = dest.with_name(dest.name + '.d09-' + binding['transaction_id'] + suffix)
                copy_snapshot(source, staged)
                if owner.object_digest(staged) != binding['objects'][name][generation]:
                    raise ValueError('staged snapshot mismatch')
    value = initial(binding)
    atomic(owner.BINDING, canonical(binding))
    atomic(owner.ROOT / 'ledger.json', canonical(value))
    public = {k: binding[k] for k in ('target_binding_digest', 'composition_digest', 'transaction_id',
                                     'grants', 'artifacts', 'restore_artifacts')}
    atomic(owner.BINDING.with_name('client.json'), canonical(public), 0o644)
    atomic(owner.RUN / 'bootstrap.json', canonical({'boot_id': owner.boot_id(),
           'binding_digest': digest(read(owner.BINDING)), 'ledger_digest': digest(canonical(value))}))


def activate_prerequisite():
    """One grant-A start, after --admission and a live owner; no local permit."""
    fd = secure(owner.RUN, True)
    os.close(fd)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.settimeout(40)
        conn.connect(str(owner.PRIVATE))
        _, uid, _ = struct.unpack('3i', conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if uid != 0:
            raise PermissionError('unauthenticated lifecycle owner')
        conn.sendall(canonical({'method': 'activate_prerequisite'}))
        conn.shutdown(socket.SHUT_WR)
        raw = b''
        while True:
            part = conn.recv(8192)
            if not part:
                break
            raw += part
            if len(raw) > MAX:
                raise ValueError('oversized prerequisite acknowledgement')
        response = parse(raw)
        if set(response) != {'prerequisite_started', 'invocation_id'} or response['prerequisite_started'] is not True:
            raise PermissionError('owner refused prerequisite activation; preserve grant-A state')
        return response


def readmit(record_path, external_history_path):
    raw = read(record_path)
    record = json.loads(raw)
    validate('external_readmission_record', record)
    history_raw = read(external_history_path)
    history = json.loads(history_raw)
    # This file is supplied by the appointed coordinator from OUTSIDE the target
    # rollback domain. Root installation is the existing authentication channel.
    if digest(history_raw) != record['external_history_digest'] or history['sequence'] != record['external_history_sequence']:
        raise ValueError('external history binding')
    for key in ('target_binding_digest', 'composition_digest', 'transaction_id',
                'preserved_head_digest', 'preserved_journal_digest', 'preserved_consumed_history_digest',
                'preserved_target_index_digest', 'predecessor_epoch_id', 'head_sequence'):
        if history[key] != record[key]:
            raise ValueError('external latest-consumption history')
    atomic(owner.ROOT / 'readmission.json', canonical(record))
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.settimeout(10)
        conn.connect(str(owner.PRIVATE))
        conn.sendall(canonical({'method': 'readmit'}))
        conn.shutdown(socket.SHUT_WR)
        response = conn.recv(65536)
        if json.loads(response).get('readmitted') is not True:
            raise ValueError('owner refused readmission')
    public_path = owner.BINDING.with_name('client.json')
    public = json.loads(read(public_path))
    public['grants'] = {route: record['new_grant_digest'] for route in public['grants']}
    atomic(public_path, canonical(public), 0o644)


def main():
    if os.geteuid() != 0:
        raise SystemExit('root required')
    p = argparse.ArgumentParser()
    group = p.add_mutually_exclusive_group(required=True)
    group.add_argument('--install-package', action='store_true')
    group.add_argument('--activate-prerequisite', action='store_true')
    group.add_argument('--admission', type=pathlib.Path)
    group.add_argument('--readmission', type=pathlib.Path)
    group.add_argument('--observation', type=pathlib.Path)
    group.add_argument('--revocation', type=pathlib.Path)
    p.add_argument('--external-history', type=pathlib.Path)
    args = p.parse_args()
    if args.install_package:
        install_package()
    elif args.activate_prerequisite:
        print(json.dumps(activate_prerequisite(), sort_keys=True))
    elif args.admission:
        provision(args.admission)
    elif args.readmission:
        if not args.external_history:
            p.error('--external-history is required for readmission')
        readmit(args.readmission, args.external_history)
    elif args.revocation:
        record = json.loads(read(args.revocation))
        if set(record) != {'target_binding_digest', 'transaction_id', 'grant_digest'}:
            raise ValueError('revocation fields')
        atomic(owner.ROOT / 'revocation.json', canonical(record))
    else:
        # The separate observer supplies namespace/default-terminal and Work/
        # history/custom-fragment evidence. This program does not self-approve it.
        raw = read(args.observation)
        atomic(owner.ROOT / 'observations' / (digest(raw) + '.json'), raw)
        print(digest(raw))


if __name__ == '__main__':
    main()
