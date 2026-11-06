"""Appointment refusal and owned-child lifetime tests; no host commands."""
import copy
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock, patch
sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
import c01_uplink as uplink


class UplinkTests(unittest.TestCase):
    def test_appointment_refuses_argv_host_dns_and_unbound_interface(self):
        value={'executable':'/usr/bin/pasta','sha256':'a'*64,
               'wan':['enp1s0','192.0.2.1','192.0.2.2'],'dns':['1.1.1.1']}
        self.assertEqual(uplink.validate(value),value)
        for change in ({'executable':'/bin/sh'}, {'argv':['--map-host-loopback','1.2.3.4']},
                       {'dns':['127.0.0.1']},{'dns':['192.168.1.1']},{'dns':[]},
                       {'wan':['x;command','192.0.2.1','192.0.2.2']},
                       {'wan':['eth0','127.0.0.1','192.0.2.2']}):
            with self.subTest(change=change),self.assertRaises((ValueError,TypeError)):
                uplink.validate({**copy.deepcopy(value),**change})

    def test_pidfd_loss_is_terminal_even_if_poll_has_not_reaped(self):
        owner=uplink.Uplink.__new__(uplink.Uplink)
        owner.child=Mock();owner.child.poll.return_value=None;owner.pidfd=10
        with patch.object(uplink.select,'select',return_value=([10],[],[])):
            with self.assertRaisesRegex(ValueError,'egress exited'):owner.alive()

    def test_close_reaps_before_namespace_unpin(self):
        owner=uplink.Uplink.__new__(uplink.Uplink)
        owner.child=Mock();owner.child.poll.return_value=None
        owner.pidfd=10;owner.exe=11;owner.mounted=True;owner.target=Path('/owned-ns');owner.created=[]
        order=[];owner.child.wait.side_effect=lambda **kw:order.append('reaped')
        with patch.object(uplink.os,'close'),patch.object(uplink.LIBC,'umount2',side_effect=lambda *args:order.append('unpin') or 0):
            owner.close()
        self.assertEqual(order,['reaped','unpin'])
        owner.child.terminate.assert_called_once()

    def test_live_pid_with_different_executable_is_not_the_appointed_producer(self):
        owner=uplink.Uplink.__new__(uplink.Uplink)
        owner.child=Mock(pid=321);owner.child.poll.return_value=None
        owner.pidfd=10;owner.exe_identity=(1,2,3,4,5)
        with patch.object(uplink.select,'select',return_value=([],[],[])),patch.object(uplink.os,'stat',return_value=Mock(st_dev=1,st_ino=9)):
            with self.assertRaisesRegex(ValueError,'executable changed'):owner.alive()


if __name__=='__main__':unittest.main()
