#!/usr/bin/python3
"""Fresh private VM setup; retained separately from bootstrap/OTA effects."""
from pathlib import Path
import runpy
import subprocess

root = Path('/opt/ota-source/tests/regression')
runpy.run_path(str(root / 'os-ota-installed-prepare.py'), run_name='__main__')
runpy.run_path(str(root / 'os-ota-installed-baseline.py'), run_name='__main__')
subprocess.run(['apt-get', '-y', '--no-install-recommends', 'install', 'gcc', 'libc6-dev', 'python3-apt'], check=True)
