#!/usr/bin/env python3
"""Archive the obsolete datadir config within the existing runtime namespace.

Never overwrite a backup or follow a config symlink. No host privilege is used.
Exit 2 means an existing file was archived; 0 means there was no stale file.
"""
import ctypes
import errno
import os
import secrets
import stat
import sys


def archive(directory):
    try:
        parent = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    except FileNotFoundError:
        return False
    try:
        try:
            info = os.stat("bitcoin.conf", dir_fd=parent, follow_symlinks=False)
        except FileNotFoundError:
            return False
        if not stat.S_ISREG(info.st_mode):
            raise ValueError("bitcoin.conf must be a regular file; preserved unchanged")
        backup = ("bitcoin.conf.disabled-" + secrets.token_hex(16)).encode()
        rename = ctypes.CDLL(None, use_errno=True).renameat2
        rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
        rename.restype = ctypes.c_int
        # RENAME_NOREPLACE is atomic and retains the original inode, ownership,
        # mode and bytes. Even a concurrent replacement is never dereferenced.
        if rename(parent, b"bitcoin.conf", parent, backup, 1):
            error = ctypes.get_errno()
            if error == errno.EEXIST:
                raise FileExistsError("backup collision; original config preserved")
            raise OSError(error, os.strerror(error))
        os.fsync(parent)
        return True
    finally:
        os.close(parent)


if __name__ == "__main__":
    try:
        sys.exit(2 if archive(sys.argv[1]) else 0)
    except Exception as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
