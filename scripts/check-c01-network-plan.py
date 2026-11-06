#!/usr/bin/python3
"""Non-admitting endpoint-policy preflight; see c01_network_plan."""
import runpy
from pathlib import Path
runpy.run_path(str(Path(__file__).with_name('c01_network_plan.py')),run_name='__main__')
