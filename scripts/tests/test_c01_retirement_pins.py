"""Descriptor/pidfd mechanism tests; full cgroup proof is the real PID1 fixture."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from c01_access_kernel import Cohort
import c01_access_kernel as kernel


class RetirementPins(unittest.TestCase):
    def test_missing_runtime_view_requires_actual_pinned_task_exit(self):
        child=subprocess.Popen(['/usr/bin/sleep','30'])
        try:
            item=kernel.process(child.pid)
            with patch.object(kernel,'live_view_evidence',side_effect=FileNotFoundError('missing view')):
                with self.assertRaisesRegex(ValueError,'without task retirement'):
                    kernel.view_evidence(item,None)
            def exit_while_inspecting(*args):
                child.terminate();child.wait(timeout=5)
                raise FileNotFoundError('retired procfs')
            with patch.object(kernel,'live_view_evidence',side_effect=exit_while_inspecting):
                result=kernel.view_evidence(item,None)
                self.assertTrue(result['retired_pidfd'])
                self.assertEqual(result['start'],item['start'])
        finally:
            if child.poll() is None:child.kill();child.wait()

    def test_unlinked_directory_does_not_retire_a_live_captured_process(self):
        with tempfile.TemporaryDirectory() as temporary:
            path=Path(temporary)/'cohort'
            path.mkdir()
            child=subprocess.Popen(['/usr/bin/sleep','30'])
            group=Cohort.__new__(Cohort)
            group.path=path
            group.fd=os.open(path,os.O_PATH|os.O_DIRECTORY)
            pidfd=os.pidfd_open(child.pid)
            group.pidfds={child.pid:pidfd}
            group.spec={'members':{str(child.pid):'mechanism-test'}}
            try:
                path.rmdir()
                self.assertTrue(group.unlinked())
                self.assertFalse(group.retired())
                child.terminate(); child.wait(timeout=5)
                self.assertTrue(group.retired())
                group.pidfds={}
                self.assertFalse(group.retired(), 'missing captured kernel references must refuse')
            finally:
                if child.poll() is None: child.kill(); child.wait()
                os.close(pidfd);os.close(group.fd)

    def test_missing_locator_is_not_deletion_of_the_retained_object(self):
        with tempfile.TemporaryDirectory() as temporary:
            path=Path(temporary)/'cohort';path.mkdir()
            group=Cohort.__new__(Cohort);group.path=path
            group.fd=os.open(path,os.O_PATH|os.O_DIRECTORY)
            try:
                path.rename(Path(temporary)/'elsewhere')
                self.assertFalse(path.exists())
                self.assertFalse(group.unlinked())
            finally: os.close(group.fd)
