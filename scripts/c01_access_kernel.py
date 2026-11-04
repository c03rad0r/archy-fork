"""Kernel retirement and ongoing credential/view evidence for the access owner.

Only root-reviewed cgroup/inode inventories can be terminated. No kill-by-UID,
PID lookup followed by an unpinned signal, service discovery, or shell execution.
"""
import errno
import os
from pathlib import Path
import select
import stat
import time
import c01_network

from c01_access_policy import require, canonical, open_path, identity, protected, STATE, atomic

CGROUP = Path('/sys/fs/cgroup')


def now():
    return time.clock_gettime_ns(time.CLOCK_BOOTTIME)


def process(pid):
    root = Path('/proc') / str(pid)
    raw = (root / 'stat').read_text()
    start = int(raw[raw.rindex(')') + 2:].split()[19])
    status = dict(row.split(':', 1) for row in (root / 'status').read_text().splitlines() if ':' in row)
    group = (root / 'cgroup').read_text().splitlines()
    require(len(group) == 1 and group[0].startswith('0::/'), 'unified process hierarchy required')
    return {'pid': pid, 'ppid': int(status['PPid']), 'start': start, 'uids': list(map(int, status['Uid'].split())),
            'gids': list(map(int, status['Gid'].split())), 'groups': list(map(int, status['Groups'].split())),
            'caps': {key: int(status[key], 16) for key in ('CapEff', 'CapPrm', 'CapInh', 'CapAmb')},
            'nnp': int(status['NoNewPrivs']), 'group': str(CGROUP / group[0][3:].lstrip('/')),
            'namespaces': {kind: os.stat(root / 'ns' / kind).st_ino for kind in ('mnt', 'net', 'user')}}


def all_processes():
    for path in Path('/proc').iterdir():
        if path.name.isdecimal():
            try:
                yield process(int(path.name))
            except (FileNotFoundError, ProcessLookupError):
                continue


def members(path):
    result = set()
    directories = [path]
    while directories:
        directory = directories.pop()
        result.update(map(int, (directory / 'cgroup.procs').read_text().split()))
        require(len(result) <= 8192, 'retirement cohort task bound')
        directories.extend(p for p in directory.iterdir() if p.is_dir() and not p.is_symlink())
    return result


def enclosing_cohort(spec, runtime):
    """Only the original UID's exact slice may enclose a delegated old manager.

    Root owns the migration boundary; the reviewed PID/start inventory authorizes
    the entire slice, including any old sessions. Never infer a kill inventory.
    The coordinator must remove the emptied old slice before recreating it.
    """
    base = {'path', 'device', 'inode', 'members'}
    require(set(spec) in (base, base | {'replacement'}), 'cohort inventory schema')
    if 'replacement' not in spec:
        return False
    group = CGROUP / runtime['user_cgroup'].lstrip('/')
    require(spec['replacement'] == 'runtime-user-slice' and runtime['runtime_uid'] == 1000 and
            group == CGROUP / 'user.slice/user-1000.slice/user@1000.service' and
            canonical(spec['path']) == group.parent, 'unsupported enclosing cohort replacement')
    return True


def migration_boundary(path):
    protected(path, directory=True)
    # A delegated descendant cannot migrate out without write access to the
    # common ancestor's cgroup.procs. Pin every enclosing migration boundary.
    for directory in (path, *path.parents):
        if not directory.is_relative_to(CGROUP):
            break
        for name in ('cgroup.procs', 'cgroup.threads'):
            protected(directory / name)


def replacement_tree(spec, runtime):
    path = canonical(spec['path'])
    if not path.exists():
        return
    meta = path.lstat()
    require((meta.st_dev, meta.st_ino) != (spec['device'], spec['inode']),
            'legacy cgroup retirement not completed by original owner')
    group = CGROUP / runtime['user_cgroup'].lstrip('/')
    if enclosing_cohort(spec, runtime):
        migration_boundary(path)
        require(not (path / 'cgroup.procs').read_text().strip(), 'replacement slice has direct tasks')
        for child in path.iterdir():
            require(not child.is_symlink(), 'replacement slice alias')
            if child.is_dir():
                require(child == group, 'unapproved replacement slice subtree')
    else:
        require(path == group, 'unapproved legacy restart hierarchy reappeared')


class Cohort:
    def __init__(self, spec, runtime=None):
        enclosing = enclosing_cohort(spec, runtime or {})
        self.path = canonical(spec['path'])
        require(self.path.is_relative_to(CGROUP) and len(self.path.parts) >= 5,
                'cannot own a global hierarchy')
        require(not Path(process(os.getpid())['group']).is_relative_to(self.path), 'cannot retire own service')
        meta = protected(self.path, directory=True)
        if enclosing:
            migration_boundary(self.path)
        require((meta.st_dev, meta.st_ino) == (spec['device'], spec['inode']), 'cohort identity replaced')
        self.fd = open_path(self.path, True)
        self.kill_fd = self.events_fd = self.freeze_fd = None
        self.pidfds = {}
        self.spec = spec
        try:
            require((os.fstat(self.fd).st_dev, os.fstat(self.fd).st_ino) == (spec['device'], spec['inode']),
                    'opened cohort identity changed')
            self.kill_fd = os.open('cgroup.kill', os.O_WRONLY | os.O_CLOEXEC, dir_fd=self.fd)
            self.events_fd = os.open('cgroup.events', os.O_RDONLY | os.O_CLOEXEC, dir_fd=self.fd)
            self.freeze_fd = os.open('cgroup.freeze', os.O_WRONLY | os.O_CLOEXEC, dir_fd=self.fd)
            for fd in (self.kill_fd, self.freeze_fd):
                control = os.fstat(fd)
                require(control.st_uid == 0 and not control.st_mode & 0o022,
                        'mutable cohort retirement control')
            self.preflight()
        except BaseException:
            self.close()
            raise

    def write(self, fd, value):
        require((self.path.stat().st_dev, self.path.stat().st_ino) ==
                (self.spec['device'], self.spec['inode']), 'cohort locator changed')
        os.lseek(fd, 0, 0)
        require(os.write(fd, value) == len(value), 'cohort control write failed')

    def events(self):
        os.lseek(self.events_fd, 0, 0)
        raw = os.read(self.events_fd, 4096)
        require(len(raw) < 4096, 'cohort events bound')
        return dict(row.split() for row in raw.decode().splitlines())

    def freeze(self):
        self.write(self.freeze_fd, b'1')

    def preflight(self):
        expected = {int(pid): start for pid, start in self.spec['members'].items()}
        require(len(expected) == len(self.spec['members']) and members(self.path) == set(expected),
                'cohort membership differs from guarded inventory')
        for pid, start in expected.items():
            item = process(pid)
            require(item['start'] == start and Path(item['group']).is_relative_to(self.path),
                    'cohort preflight identity changed')

    def capture(self):
        require(self.events().get('frozen') == '1', 'cohort not frozen')
        expected = {int(pid): start for pid, start in self.spec['members'].items()}
        require(members(self.path) == set(expected), 'cohort membership differs from guarded inventory')
        evidence = []
        for pid, start in expected.items():
            fd = os.pidfd_open(pid)
            self.pidfds[pid] = fd
            item = process(pid)
            require(item['start'] == start and Path(item['group']).is_relative_to(self.path) and
                    not select.select([fd], [], [], 0)[0], 'old writer changed or exited during capture')
            evidence.append(item)
        return evidence

    def kill(self):
        # PID1 may complete the requested stop and remove the original group
        # before our explicit kill. Never address a replacement at that name.
        # An unlinked retained kernel directory PLUS every captured pidfd exit
        # is retirement evidence; a missing pathname alone is not.
        if self.retired():
            return
        try:
            self.write(self.kill_fd, b'1')
        except OSError:
            if not self.retired():
                raise

    def retired(self):
        # pidfd exit plus empty kernel hierarchy: no potentially signing task is
        # left. These are not our direct children; systemd/their parent reaps them.
        captured = len(self.pidfds) == len(self.spec['members'])
        exited = captured and all(select.select([fd], [], [], 0)[0] for fd in self.pidfds.values())
        if self.unlinked():
            return exited
        try:
            return self.events().get('populated') == '0' and exited
        except OSError:
            if self.unlinked():
                return exited
            raise

    def unlinked(self):
        # kernfs may retain a cached nonzero link count, or return ENODEV from
        # getattr/read after PID1 removes a cgroup. procfs's exact '(deleted)'
        # suffix on OUR still-open directory is kernel dentry evidence, unlike
        # absence of an unpinned pathname. Keep every pidfd until retirement too.
        try:
            if os.fstat(self.fd).st_nlink == 0:
                return True
        except OSError as error:
            if error.errno not in (errno.ENOENT, errno.ENODEV):
                raise
        return os.readlink(f'/proc/self/fd/{self.fd}') == str(self.path) + ' (deleted)'

    def close(self):
        for fd in [self.kill_fd, self.events_fd, self.freeze_fd, *self.pidfds.values(), self.fd]:
            if fd is not None:
                os.close(fd)
        self.kill_fd = self.events_fd = self.freeze_fd = self.fd = None
        self.pidfds = {}


def quarantine(policy, resume=False):
    """Move specifically inventoried copies; do not read, overwrite or erase keys.

    All old credential-bearing cohorts must already have exited. A successful
    rename is only disposition of this inode, never proof about unknown copies.
    Cross-filesystem moves refuse; the coordinator must provision same-filesystem
    private custody or resolve that case before authorizing a transition.
    """
    destination = STATE / 'quarantine'
    protected(destination, private=True, directory=True)
    evidence = []
    seen = set()
    for index, item in enumerate(policy.value['copies']):
        fields={'source', 'identity', 'disposition'}
        if policy.value['version']==3 and 'custody' in item:fields.add('custody')
        require(set(item) == fields and
                item['disposition'] in ('quarantine-known-copy', 'retained-exclusive-backing'),
                'unresolved/copied/external signing authority blocks admission')
        source = canonical(item['source'])
        require(source not in seen, 'duplicate signing-copy locator')
        seen.add(source)
        if resume and item['disposition']=='quarantine-known-copy':
            import c01_migration_layout
            target=c01_migration_layout.custody(policy,index,item)
            if not os.path.lexists(source):
                protected(target.parent,private=True,directory=True)
                fd=open_path(target)
                try:
                    meta=os.fstat(fd)
                    require(identity(meta)==item['identity'] and stat.S_ISREG(meta.st_mode) and meta.st_nlink==1,
                            'partial quarantine custody differs')
                finally:os.close(fd)
                evidence.append({'index':index,'operation':'quarantined-known-copy','identity':identity(meta)})
                continue
        fd = open_path(source)
        parent = open_path(source.parent, True)
        try:
            meta = os.fstat(fd)
            require(identity(meta) == item['identity'] and stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1,
                    'known signing-copy metadata/alias differs')
            if item['disposition'] == 'retained-exclusive-backing':
                allowed = [Path(policy.launch[k]) for k in ('manager_backing', 'authority_backing')]
                require(any(source.is_relative_to(root) for root in allowed), 'copy outside exclusive backing')
                for root in allowed:
                    protected(root.parent, private=True, directory=True)
                evidence.append({'index': index, 'operation': 'verified-exclusive-backing', 'identity': identity(meta)})
            else:
                require(os.stat(source.name, dir_fd=parent, follow_symlinks=False) == meta, 'copy locator changed')
                if policy.value['version']==3:
                    import c01_migration_layout
                    target=c01_migration_layout.custody(policy,index,item)
                else:target = destination / str(index)
                protected(target.parent,private=True,directory=True)
                require(target.parent.stat().st_dev==meta.st_dev,'quarantine requires same-filesystem private custody')
                require(not target.exists() and not target.is_symlink(), 'copy custody already exists')
                if policy.value['version']==3:
                    target_fd=c01_migration_layout.custody_directory(policy,index,item)
                    source_fd=c01_migration_layout.readable(source.parent)
                    try:
                        if c01_migration_layout.LIBC.renameat2(source_fd,os.fsencode(source.name),
                                target_fd,os.fsencode(target.name),1):
                            code=c01_migration_layout.ctypes.get_errno();raise OSError(code,os.strerror(code))
                        os.fsync(source_fd);os.fsync(target_fd)
                    finally:os.close(source_fd);os.close(target_fd)
                else:os.rename(source.name, target, src_dir_fd=parent)
                require(identity(target.lstat()) == item['identity'], 'copy custody differs')
                # Root-private ancestor is the access control; chmod does NOT
                # revoke old FDs or caches. Process retirement occurred first.
                evidence.append({'index': index, 'operation': 'quarantined-known-copy', 'identity': identity(meta)})
        finally:
            os.close(parent)
            os.close(fd)
    return evidence


def verify_copies(policy):
    for index, item in enumerate(policy.value['copies']):
        if item['disposition'] == 'quarantine-known-copy':
            require(not os.path.lexists(item['source']), 'legacy signing copy reappeared')
            if policy.value['version']==3:
                import c01_migration_layout
                path=c01_migration_layout.custody(policy,index,item)
            else:path = STATE / 'quarantine' / str(index)
            protected(path.parent, private=True, directory=True)
        else:
            require(item['disposition'] == 'retained-exclusive-backing', 'unresolved signing copy')
            path = Path(item['source'])
        fd = open_path(path)
        try:
            require(identity(os.fstat(fd)) == item['identity'] and os.fstat(fd).st_nlink == 1,
                    'signing-copy custody changed')
        finally:
            os.close(fd)


def verify_private(policy):
    for key in ('manager_backing', 'snapshot_backing', 'authority_backing'):
        root = Path(policy.launch[key])
        protected(root.parent, private=True, directory=True)
        fd = open_path(root, True)
        os.close(fd)
    verify_copies(policy)
    if policy.value['version']==3:
        import c01_migration_layout
        c01_migration_layout.verify_live(policy)


def view_evidence(item, policy):
    """A vanished procfs path is benign only with kernel proof of task exit."""
    try:pin=os.pidfd_open(item['pid'])
    except ProcessLookupError:
        require(not Path(f'/proc/{item["pid"]}').exists(),'runtime PID reused during inspection')
        return {'pid':item['pid'],'start':item['start'],'retired_before_pin':True}
    try:
        try:
            current=process(item['pid'])
            require(current['start']==item['start'],'runtime PID incarnation changed')
            return live_view_evidence(item,policy)
        except (FileNotFoundError,ProcessLookupError):
            require(bool(select.select([pin],[],[],0)[0]),'live runtime view disappeared without task retirement')
            return {'pid':item['pid'],'start':item['start'],'retired_pidfd':True}
    finally:os.close(pin)


def live_view_evidence(item, policy):
    """Check actual runtime worker/user-manager view, not mount config text.

    Nested rootless container namespaces are separately admitted only beneath the
    qualified user-manager hierarchy; their host authority is bounded by its
    original user namespace maps and protected namespace/IPC launch policy.
    """
    r = policy.runtime
    pid = item['pid']
    c01_network.require_private(pid, 'runtime')
    root = Path(f'/proc/{pid}/root')
    require(item['namespaces']['mnt'] != os.stat('/proc/self/ns/mnt').st_ino and
            item['namespaces']['net'] != os.stat('/proc/self/ns/net').st_ino,
            'runtime requires private mount AND routed private network namespace')
    home = os.stat(str(root) + r['home'])
    backing = os.stat(r['home_backing'])
    require((home.st_dev, home.st_ino) == (backing.st_dev, backing.st_ino), 'uncurated runtime home')
    # Inaccessible objects must be missing or a root-owned inaccessible mount.
    # Merely hiding environment variables or checking .ssh at startup is not enough.
    denied = ['/run/dbus/system_bus_socket', '/run/systemd/private', '/run/sudo',
              '/run/polkit-1', '/root', '/home/archipelago-admin',
              '/usr/bin/sudo', '/usr/bin/pkexec', '/usr/bin/su', '/usr/bin/doas',
              '/usr/bin/chsh', '/usr/bin/chfn', '/usr/bin/passwd', '/usr/bin/crontab', '/usr/bin/at']
    denied += r['private_parents']
    for text in denied:
        try:
            meta = os.stat(str(root) + text)
        except FileNotFoundError:
            continue
        require(meta.st_uid == 0 and stat.S_IMODE(meta.st_mode) == 0,
                'runtime privileged IPC/operator path exposed: ' + text)
    require(all(not os.path.lexists(str(root) + r['home'] + '/' + name)
                 for name in ('.ssh', '.gnupg', '.pki')), 'operator credential directory exposed')
    for text in ('/opt/archipelago', '/usr/local/bin'):
        require(os.statvfs(str(root) + text).f_flag & os.ST_RDONLY,
                'runtime retains a writable protected package view: ' + text)
    return {'pid': pid, 'start': item['start'], 'namespaces': item['namespaces'], 'home': [home.st_dev, home.st_ino]}


def verify_supervisor(item, policy):
    require(Path(item['group']) == Path(policy.value['supervisor_cgroup']) / 'supervisor' and
            item['uids'] == [0] * 4 and item['gids'] == [0] * 4 and item['nnp'] == 1,
            'supervisor must own the exact delegated lifetime with NNP')
    return c01_network.require_private(item['pid'], 'managed')


def verify_processes(policy, supervisor=None):
    r, v = policy.runtime, policy.value
    runtime_group = CGROUP / r['user_cgroup'].lstrip('/')
    observed = []
    host_userns = os.stat('/proc/self/ns/user').st_ino
    for item in all_processes():
        for role, account in v['accounts'].items():
            if account['uid'] not in item['uids']:
                continue
            if role == 'runtime' and item['uids'] != [account['uid']] * 4:
                # Rootless mappings require these two fixed setuid helpers. An
                # arbitrary root executable or changed argv cannot substitute:
                # inspect the actual executable inode and its unprivileged
                # parent, namespace and owned runtime hierarchy.
                executable = Path(os.readlink(f'/proc/{item["pid"]}/exe'))
                require(executable in (Path('/usr/bin/newuidmap'), Path('/usr/bin/newgidmap')),
                        'unapproved privileged runtime helper')
                protected(executable)
                require(str(executable) in policy.value['trees'], 'mapping helper not in reviewed policy inventory')
                parent = process(item['ppid'])
                require(parent['uids'] == [account['uid']] * 4 and not any(parent['caps'].values()) and
                        item['uids'] == [account['uid'], 0, 0, 0] and
                        item['gids'] == [account['gid']] * 4 and set(item['groups']) <= {account['gid']} and
                        item['namespaces'] == parent['namespaces'] and
                        Path(item['group']).is_relative_to(runtime_group) and
                        Path(parent['group']).is_relative_to(runtime_group), 'mapping helper provenance refused')
                view_evidence(parent, policy)
                continue
            require(item['uids'] == [account['uid']] * 4 and item['gids'] == [account['gid']] * 4 and
                    set(item['groups']) <= {account['gid']}, 'managed process retained credentials')
            group = Path(item['group'])
            if role == 'runtime':
                require(group.is_relative_to(runtime_group), 'runtime process outside exclusive user manager')
                if item['namespaces']['user'] == host_userns:
                    require(not any(item['caps'].values()), 'runtime retained host capabilities')
                    observed.append(view_evidence(item, policy))
            else:
                require(supervisor is not None and group.is_relative_to(Path(v['supervisor_cgroup'])) and
                        not any(item['caps'].values()) and item['nnp'] == 1,
                         'managed role lacks live exclusive supervisor ownership')
                c01_network.require_private(item['pid'], 'managed')
    return observed
