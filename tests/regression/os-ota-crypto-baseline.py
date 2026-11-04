#!/usr/bin/env python3
"""Fresh real Debian baseline, without gcc/libc-dev altering the 14-upgrade set."""
from pathlib import Path
import runpy

root=Path('/opt/ota-source/tests/regression')
runpy.run_path(str(root/'os-ota-installed-prepare.py'),run_name='__main__')
runpy.run_path(str(root/'os-ota-installed-baseline.py'),run_name='__main__')
