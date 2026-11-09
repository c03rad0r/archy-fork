"""Lock only the old image password, preserving owner passwords and SSH keys.

The shadow-utils password lock covers the read/compare/replace transaction.
Production has no path argument or environment override. Tests call migrate()
against disposable files; they never invoke run().
"""
import ctypes
import fcntl
import hmac
import os
from pathlib import Path
import re
import stat
import uuid


def require(value, message):
    if not value:
        raise ValueError(message)


def is_image_password(value):
    # Both original image builders used SHA512-crypt, with a fresh or fixed
    # salt. Never reinterpret locked passwords, empty entries or other formats.
    if not re.fullmatch(rb'\$6\$[./a-zA-Z0-9]{1,16}\$[./a-zA-Z0-9]{86}', value):
        return False
    crypt = ctypes.CDLL('libcrypt.so.1', use_errno=True).crypt
    crypt.argtypes = [ctypes.c_char_p, ctypes.c_char_p]
    crypt.restype = ctypes.c_char_p
    result = crypt(b'archipelago', value)
    require(result is not None and not result.startswith(b'*'), 'image password comparison unavailable')
    return hmac.compare_digest(result, value)


def migrate(directory):
    directory = Path(directory)
    uid = os.geteuid()
    def checked(fd, directory=False):
        meta = os.fstat(fd)
        require((stat.S_ISDIR(meta.st_mode) if directory else stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1)
                and meta.st_uid == uid and not meta.st_mode & 0o022, 'unsafe login migration object')
        return meta
    parent = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    lock = source = target = None
    temporary = '.archipelago-shadow-' + uuid.uuid4().hex
    try:
        checked(parent, directory=True)
        lock = os.open('.pwd.lock', os.O_WRONLY | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC,
                       0o600, dir_fd=parent)
        checked(lock)
        # lckpwdf()/shadow-utils use a POSIX record lock on this same file.
        # A busy password change is retried at next startup, never overwritten.
        fcntl.lockf(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        source = os.open('shadow', os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=parent)
        before = checked(source)
        raw = os.read(source, 1024 * 1024 + 1)
        require(len(raw) <= 1024 * 1024 and raw.endswith(b'\n'), 'invalid shadow file')
        output, changed, seen = [], [], set()
        for line in raw.splitlines(keepends=True):
            parts = line.rstrip(b'\n').split(b':')
            if parts[0] in (b'root', b'archipelago'):
                require(len(parts) == 9 and parts[0] not in seen, 'invalid login account record')
                seen.add(parts[0])
                if is_image_password(parts[1]):
                    parts[1] = b'!' + parts[1]
                    line = b':'.join(parts) + b'\n'
                    changed.append(parts[0].decode())
            output.append(line)
        require(seen == {b'root', b'archipelago'}, 'image login account missing')
        if not changed:
            return []
        target = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
                         0o600, dir_fd=parent)
        os.fchown(target, before.st_uid, before.st_gid)
        os.fchmod(target, stat.S_IMODE(before.st_mode))
        for name in os.listxattr(source):
            os.setxattr(target, name, os.getxattr(source, name))
        payload = b''.join(output)
        require(os.write(target, payload) == len(payload), 'short login migration write')
        os.fsync(target)
        after = os.stat('shadow', dir_fd=parent, follow_symlinks=False)
        require((after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns) ==
                (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns, before.st_ctime_ns),
                'shadow changed outside password lock')
        os.rename(temporary, 'shadow', src_dir_fd=parent, dst_dir_fd=parent)
        os.fsync(parent)
        return changed
    finally:
        if target is not None:
            os.close(target)
            try:
                os.unlink(temporary, dir_fd=parent)
            except FileNotFoundError:
                pass
        if source is not None:
            os.close(source)
        if lock is not None:
            os.close(lock)
        os.close(parent)


def run():
    require(os.getresuid() == (0, 0, 0), 'login migration requires root')
    # Only an installed ISO node has this marker. Developer hosts and disposable
    # startup fixtures must never acquire an account migration as a side effect.
    marker = Path('/opt/archipelago/rootfs-identity-stripped')
    if not marker.exists():
        return
    # Older installers chowned this informational marker to the interactive
    # user. Its content is never executed or treated as account authority.
    require(stat.S_ISREG(marker.lstat().st_mode), 'invalid image marker')
    for account in migrate('/etc'):
        print('Locked legacy image password for ' + account, flush=True)


if __name__ == '__main__':
    run()
