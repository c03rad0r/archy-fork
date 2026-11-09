"""Packaged Espressif CLI: no system Python or first-use package install required."""
import sys
import esptool
from esptool.loader import StubFlasher


def self_test():
    # Debian's stripped package omitted this blob; validate the actual bundled
    # resources before accepting a flash job, without opening a serial port.
    stub = StubFlasher('ESP32-S3')
    if not stub.text or not stub.text_start or not stub.entry:
        raise RuntimeError('ESP32-S3 flashing stub is incomplete')
    print(f'archy-esptool {esptool.__version__}: ESP32-S3 stub ready')


if __name__ == '__main__':
    if sys.argv[1:] == ['--archy-uf2-self-test']:
        import json
        import radio_uf2
        radio_uf2.validate_board_info(b'Board-ID: WisBlock-RAK4631-Board\nSoftDevice: S140 6.1.1\n')
        print(json.dumps({'contract': 1, 'board': 'rak4631', 'format': 'uf2'}))
        sys.exit(0)
    if sys.argv[1:2] in (['--archy-uf2-owned'], ['--archy-uf2']):
        from radio_uf2 import main
        main(sys.argv[1:])
        sys.exit(0)
    if sys.argv[1:2] == ['--archy-owned']:
        from archy_owned_serial import install
        install(sys.argv[2])
        sys.argv = [sys.argv[0], *sys.argv[3:]]
    if sys.argv[1:] == ['--archy-self-test']:
        self_test()
    else:
        esptool._main()
