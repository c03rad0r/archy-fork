#!/usr/bin/env python3
"""Fail-closed automation contract around upstream's interactive RNode tool.

Never infer success from prose or graceful_exit(0). Verification runs in a
fresh process and inspects the EEPROM signature and firmware hashes actually
read by upstream. Legacy human-facing arguments remain available.
"""
import contextlib
import json
import os
import re
import stat
import subprocess
import sys


def serial_target(path):
    target = os.path.realpath(path)
    if not re.fullmatch(r"/dev/tty(?:USB|ACM)[0-9]+", target):
        raise ValueError("Expected a USB serial tty")
    if not stat.S_ISCHR(os.stat(target).st_mode):
        raise ValueError("Serial target is not a character device")
    return target


def verified_state(node, board):
    if node is None or node.detected is not True or node.provisioned is not True:
        raise ValueError("RNode did not respond or EEPROM is not provisioned; reset/reconnect and retry")
    if node.signature_valid is not True:
        raise ValueError("RNode EEPROM signature is not valid")
    if node.product != {"heltecv3": 0xC1, "heltecv4": 0xC3}[board]:
        raise ValueError("Provisioned board does not match selected model")
    actual, target = node.firmware_hash, node.firmware_hash_target
    if not isinstance(actual, bytes) or len(actual) != 32 or not any(actual):
        raise ValueError("RNode did not report a valid firmware hash")
    if actual != target:
        raise ValueError("Running firmware does not match provisioned firmware hash")
    if not isinstance(node.version, str) or not re.fullmatch(r"[0-9]+\.[0-9]+", node.version):
        raise ValueError("Missing firmware version")
    return {"firmware": node.version, "sha256": actual.hex(), "signature_valid": True}


def invoke(upstream, args):
    sys.argv = ["archy-rnodeconf", *args]
    try:
        upstream.main()
        return 0
    except SystemExit as exc:
        return 0 if exc.code is None else exc.code


def install(upstream, path):
    # Upstream imports subprocess.call locally. Observe the actual writer's
    # return, not a stale success line from its initial device inspection.
    original = subprocess.call
    writes = []

    def call(args, *pos, **kw):
        result = original(args, *pos, **kw)
        if isinstance(args, (list, tuple)) and any(a in ("write_flash", "write-flash") for a in args):
            writes.append(result)
        return result

    subprocess.call = call
    try:
        code = invoke(upstream, ["--autoinstall", path])
    finally:
        subprocess.call = original
    if code != 0 or not writes or any(result != 0 for result in writes):
        raise ValueError("RNode installation did not complete a successful firmware write")


def main():
    args = sys.argv[1:]
    if args == ["--archy-capabilities"]:
        print('{"contract":1}')
        return
    from RNS.Utilities import rnodeconf as upstream
    if len(args) == 2 and args[0] == "--archy-install":
        install(upstream, serial_target(args[1]))
    elif len(args) == 4 and args[0] == "--archy-verify":
        _, path, board, nonce = args
        path = serial_target(path)
        if board not in ("heltecv3", "heltecv4") or not re.fullmatch(r"[a-f0-9]{32}", nonce):
            raise ValueError("Invalid verification request")
        # Only the contract goes to stdout. Upstream output cannot manufacture
        # evidence, and this process has no previous install/probe state.
        nodes = []
        original = upstream.RNode
        def new_node(*pos, **kw):
            node = original(*pos, **kw)
            nodes.append(node)
            return node
        upstream.RNode = new_node
        with contextlib.redirect_stdout(sys.stderr):
            code = invoke(upstream, ["--info", path])
        if code != 0:
            raise ValueError("RNode verification tool failed")
        result = verified_state(nodes[-1] if nodes else None, board)
        print(json.dumps({"contract": 1, "nonce": nonce, "path": path, "board": board, **result}))
    else:
        raise SystemExit(invoke(upstream, args))


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print(f"RNode operation failed: {exc}", file=sys.stderr)
        sys.exit(1)
