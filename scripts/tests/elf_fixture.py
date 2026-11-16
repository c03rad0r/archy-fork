"""Non-executable ELF headers for byte-admission tests, never runtime acceptance."""
import os


def elf_fixture(target=None):
    target = os.uname().machine if target is None else target
    data = bytearray(64)
    data[:7] = b'\x7fELF\x02\x01\x01'
    data[16:18] = (3).to_bytes(2, 'little')
    data[18:20] = {'x86_64': 62, 'aarch64': 183}[target].to_bytes(2, 'little')
    data[20] = 1
    data[52] = 64
    return bytes(data)
