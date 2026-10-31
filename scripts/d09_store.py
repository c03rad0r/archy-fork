"""Protected durable D09 ledger, with a live-owner continuity anchor.

No missing-store initialization, disk-seeded restart anchor, or public reset.
All callers serialize access; the outside owner keeps this object alive.
"""
import copy
import os
import pathlib
import stat
import tempfile

from d09_wire import canonical, digest, validate


def secure(path, directory=False):
    path = pathlib.Path(path)
    for parent in reversed(path.parents):
        st = parent.lstat()
        if not stat.S_ISDIR(st.st_mode) or st.st_uid != 0 or st.st_mode & 0o022:
            raise PermissionError('unprotected ancestry')
    flags = os.O_RDONLY | os.O_NOFOLLOW | (os.O_DIRECTORY if directory else 0)
    fd = os.open(path, flags)
    st = os.fstat(fd)
    if st.st_uid != 0 or st.st_mode & 0o022 or (not directory and (not stat.S_ISREG(st.st_mode) or st.st_nlink != 1)):
        os.close(fd)
        raise PermissionError('unprotected object')
    return fd


def read(path):
    fd = secure(path)
    with os.fdopen(fd, 'rb') as source:
        return source.read()


def identity(fd):
    st = os.fstat(fd)
    info = pathlib.Path('/proc/self/fdinfo/%d' % fd).read_text()
    mount = next(line.split()[1] for line in info.splitlines() if line.startswith('mnt_id:'))
    return (st.st_dev, st.st_ino, st.st_uid, st.st_gid, st.st_mode, st.st_nlink, mount)


def sync_dir(path):
    fd = secure(path, True)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def atomic(path, raw, mode=0o600):
    path = pathlib.Path(path)
    parent = secure(path.parent, True)
    name = '.d09-' + os.urandom(16).hex()
    fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode, dir_fd=parent)
    try:
        with os.fdopen(fd, 'wb') as dest:
            dest.write(raw)
            dest.flush()
            os.fsync(dest.fileno())
        os.rename(name, path.name, src_dir_fd=parent, dst_dir_fd=parent)
        os.fsync(parent)
    finally:
        # An uncertain publication is evidence, never silently removed.
        os.close(parent)


def initial(binding):
    return {'sequence': 0, 'receipt': None, 'requests': {}, 'inbox': [],
            'consumed': [], 'epochs': [binding['admission_epoch_id']],
            'grants': [], 'epoch': binding['admission_epoch_id'],
            'transaction_id': binding['transaction_id'], 'intent': None,
            'execution': None, 'readmissions': [], 'journal': [], 'intents': [],
            'notice_grant': None, 'execution_grant': None, 'prerequisite': None}


class ContinuityError(Exception):
    pass


class Store:
    def __init__(self, root, binding, admitted=False):
        self.root, self.binding = pathlib.Path(root), binding
        self.fd = secure(self.root, True)
        self.identity = identity(self.fd)
        self.head_fd = secure(self.root / 'ledger.json')
        self.head_identity = identity(self.head_fd)
        self.raw = read(self.root / 'ledger.json')
        import json
        self.value = json.loads(self.raw)
        self.anchor = digest(self.raw) if admitted else None
        self.check_chain()

    def check_chain(self):
        v = self.value
        if v['transaction_id'] != self.binding['transaction_id']:
            raise ContinuityError('target index')
        previous = None
        previous_intent = None
        for seq, hashed in enumerate(v['journal'], 1):
            import json
            raw = read(self.root / ('receipt-%016d.json' % seq))
            r = json.loads(raw)
            validate('receipt', r)
            if digest(raw) != hashed or r['sequence'] != seq or r['previous_receipt_digest'] != previous:
                raise ContinuityError('journal chain')
            intent_raw = read(self.root / ('intent-%016d.json' % seq))
            intent = json.loads(intent_raw)
            if digest(intent_raw) != v['intents'][seq - 1] or intent['sequence'] != seq or intent['receipt_digest'] != hashed or intent['previous_intent_digest'] != previous_intent:
                raise ContinuityError('intent chain')
            previous_intent = digest(intent_raw)
            previous = hashed
        if v['sequence'] != len(v['journal']) or len(v['intents']) != len(v['journal']) or (v['receipt'] and digest(canonical(v['receipt'])) != previous):
            raise ContinuityError('head')
        for entry in v['requests'].values():
            req, a = entry['request'], entry['acceptance']
            validate('submit_request', req)
            validate('acceptance', a)
            if digest(canonical(req)) != a['request_digest'] or a['accepted_sequence'] > v['sequence']:
                raise ContinuityError('acceptance')

    def check(self):
        for path, expected, directory in ((self.root, self.identity, True),
                                           (self.root / 'ledger.json', self.head_identity, False)):
            fd = secure(path, directory)
            try:
                if identity(fd) != expected:
                    self.anchor = None
            finally:
                os.close(fd)
        if self.anchor is None or digest(read(self.root / 'ledger.json')) != self.anchor:
            self.anchor = None
            raise ContinuityError('owner continuity lost')
        self.check_chain()

    def commit(self, value, receipt):
        self.check()
        value = copy.deepcopy(value)
        receipt = copy.deepcopy(receipt)
        receipt['sequence'] = self.value['sequence'] + 1
        if receipt['sequence'] > 9007199254740991:
            raise OverflowError('SEQUENCE_EXHAUSTED')
        receipt['previous_receipt_digest'] = self.value['journal'][-1] if self.value['journal'] else None
        validate('receipt', receipt)
        path = self.root / ('receipt-%016d.json' % receipt['sequence'])
        intent_path = self.root / ('intent-%016d.json' % receipt['sequence'])
        if path.exists() or intent_path.exists():
            # Crash after record publication before head is an uncommitted tail.
            # Preserve it and require external continuity resolution.
            self.anchor = None
            raise ContinuityError('uncommitted tail')
        raw = canonical(receipt)
        intent = canonical(dict(sequence=receipt['sequence'], receipt_digest=digest(raw),
                                previous_intent_digest=self.value['intents'][-1] if self.value['intents'] else None,
                                transaction_id=value['transaction_id'], intent=value['intent'],
                                execution=value['execution'], consumed=value['consumed']))
        atomic(intent_path, intent)
        atomic(path, raw)
        value['journal'].append(digest(raw))
        value['intents'].append(digest(intent))
        value['sequence'], value['receipt'] = receipt['sequence'], receipt
        raw = canonical(value)
        try:
            atomic(self.root / 'ledger.json', raw)
        except BaseException:
            self.anchor = None
            raise
        self.value, self.raw, self.anchor = value, raw, digest(raw)
        os.close(self.head_fd)
        self.head_fd = secure(self.root / 'ledger.json')
        self.head_identity = identity(self.head_fd)
        return receipt

    def commit_prerequisite(self, record):
        """Grant-A consumption before any D09 reservation; never invent a receipt.

        This lives in the same protected, live-anchored head as the later grant-B
        transaction. Owner loss still requires external resolution, even at zero.
        """
        self.check()
        value = copy.deepcopy(self.value)
        if value['sequence'] != 0 or value['receipt'] is not None or any(
                value[k] for k in ('requests', 'inbox', 'journal', 'intents', 'readmissions')):
            raise ContinuityError('prerequisite activation requires an empty target')
        previous = value.get('prerequisite')
        if previous is None:
            if record['state'] != 'START_INTENT' or record['grant_digest'] in value['grants']:
                raise ValueError('prerequisite grant already consumed')
            value['grants'].append(record['grant_digest'])
        elif previous['state'] != 'START_INTENT' or record['state'] not in ('STARTED', 'START_UNCERTAIN') or any(
                previous[k] != record[k] for k in ('grant_digest', 'owner_incarnation', 'boot_id', 'backend_sha256')):
            raise ValueError('invalid prerequisite transition')
        value['prerequisite'] = copy.deepcopy(record)
        raw = canonical(value)
        try:
            atomic(self.root / 'ledger.json', raw)
        except BaseException:
            self.anchor = None
            raise
        self.value, self.raw, self.anchor = value, raw, digest(raw)
        os.close(self.head_fd)
        self.head_fd = secure(self.root / 'ledger.json')
        self.head_identity = identity(self.head_fd)
