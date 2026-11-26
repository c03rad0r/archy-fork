"""Pure owner contract checks; never invokes host apt/systemd or package writes."""
import copy
import importlib.util
from pathlib import Path
import types
import sys
sys.modules.setdefault("apt_pkg",types.SimpleNamespace(version_compare=lambda a,b:(a>b)-(a<b)))
import unittest
from unittest.mock import patch

spec=importlib.util.spec_from_file_location('prereq',Path(__file__).parents[1]/'scripts/runtime_prerequisites.py')
m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)


def plan():
    return dict(version=1,architecture='amd64',before_sha256='a'*64,roots=m.ROOTS.copy(),repositories=[dict(pocket='trixie',inrelease_sha256='b'*64,indexes=[dict(path='main/binary-amd64/Packages.xz',sha256='c'*64,size=123)])],packages=[dict(name=n,version='1.0',architecture='amd64',pocket='trixie',filename='pool/main/a/a.deb',sha256='d'*64,size=10) for n in m.ROOTS])


class Package:
    def __init__(self,name,installed=False):
        self.name=name;self.is_installed=installed;self.versions=[types.SimpleNamespace(version='1.0')];self.candidate=self.versions[0];self.marked_delete=False;self.marked=False;self.installed=types.SimpleNamespace(version='1.0')
    def mark_install(self,**kwargs):self.marked=True


class Cache(dict):
    broken_count=0
    def get_changes(self):return [p for p in self.values() if p.marked]


class Contracts(unittest.TestCase):
    def test_valid_exact_plan(self):self.assertEqual(m.validate_plan(plan())['architecture'],'amd64')
    def test_injection_unknown_roots_duplicates_and_paths_refused(self):
        mutations=[lambda p:p.update(arbitrary_apt=['install']),lambda p:p['roots'].append('curl'),lambda p:p['packages'].append(p['packages'][0]),lambda p:p['packages'][0].update(filename='pool/../../etc/shadow'),lambda p:p['packages'][0].update(version='1;touch /tmp/x'),lambda p:p['repositories'][0]['indexes'][0].update(path='../../Packages'),lambda p:p.update(version=True)]
        for mutation in mutations:
            p=plan();mutation(p)
            with self.subTest(p=p),self.assertRaises(ValueError):m.validate_plan(p)
    def test_additions_only(self):
        c=Cache({n:Package(n) for n in m.ROOTS});m.mark_additions(c,plan())
        self.assertEqual(len(c.get_changes()),4)
    def test_existing_package_upgrade_refused(self):
        c=Cache({n:Package(n) for n in m.ROOTS});c[m.ROOTS[0]].is_installed=True
        with self.assertRaisesRegex(ValueError,'upgrade refused'):m.mark_additions(c,plan())
    def test_solver_extra_and_removal_refused(self):
        for installed,delete in [(False,False),(True,False),(False,True)]:
            c=Cache({n:Package(n) for n in m.ROOTS});p=Package('foreign',installed);p.marked=True;p.marked_delete=delete;c['foreign']=p
            with self.assertRaises(ValueError):m.mark_additions(c,plan())
    def test_interrupted_state_never_activated_again(self):
        owner={"current":lambda:(None,{"id":"a"*32,"phase":"committed"})}
        with patch.object(m,'public_owner',return_value=owner),patch.object(m,'transaction',return_value=(None,{'id':'a'*32},'')),patch.object(Path,'exists',return_value=True),patch.object(m,'command') as command:
            m.activate();command.assert_not_called()
    def test_activation_has_no_timer_enable_or_restart(self):
        with patch.object(m,'public_owner',return_value={'current':lambda:(None,{'id':'a'*32,'phase':'committed'})}),patch.object(m,'transaction',return_value=(None,{'id':'a'*32},'')),patch.object(Path,'exists',side_effect=[True,False]),patch.object(m,'command') as command:
            m.activate();args=command.call_args[0][0]
            self.assertIn('--property=Restart=no',args);self.assertIn('--no-block',args)
            self.assertNotIn('enable',args);self.assertFalse(any('doctor' in x for x in args))
    def test_compatible_subset_and_unrelated_package(self):
        p=plan();p.update(version=2,baseline_policy='additions-only-compatible',qualified_before_sha256=p.pop('before_sha256'))
        c=Cache({n:Package(n) for n in m.ROOTS});c[m.ROOTS[0]].is_installed=True;c['unrelated']=Package('unrelated',True)
        self.assertEqual(len(m.mark_additions(c,p)),3)
        c[m.ROOTS[0]].installed.version='0.1'
        with self.assertRaisesRegex(ValueError,'requires upgrade'):m.mark_additions(c,p)
    def test_lock_contention_preserves_other_worker_journal(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d,patch.object(m,'ROOT',Path(d)),patch.object(m,'public_owner',return_value={}),patch.object(m,'protected'),patch.object(m.fcntl,'flock',side_effect=BlockingIOError),patch.object(m,'atomic') as write:
            with self.assertRaises(BlockingIOError):m.run('a'*32)
            write.assert_not_called()
    def test_prior_reconciliation_is_not_rewritten(self):
        import tempfile
        import json
        with tempfile.TemporaryDirectory() as d:
            root=Path(d);work=root/('a'*32);work.mkdir();status=work/'status.json';status.write_text(json.dumps({'phase':'reconciliation-required'}))
            with patch.object(m,'ROOT',root),patch.object(m,'public_owner',return_value={}),patch.object(m,'protected'),patch.object(m,'atomic') as write:
                with self.assertRaisesRegex(ValueError,'no retry'):m.run('a'*32)
                write.assert_not_called()
    def test_rollback_without_bundle_or_package_journal_is_not_required(self):
        owner={'current':lambda:(Path('/private'),{'id':'a'*32,'phase':'restored'})}
        with patch.object(Path,'exists',return_value=False):
            self.assertEqual(m.status(owner)['phase'],'not-required')
    def test_rollback_preserves_interrupted_and_complete_package_truth(self):
        import json
        owner={'current':lambda:(Path('/private'),{'id':'a'*32,'phase':'restored'})}
        for package_phase,expected in [('applying','reconciliation-required'),('reconciliation-required','reconciliation-required'),('complete','blocked')]:
            with patch.object(Path,'exists',return_value=True),patch.object(m,'read',return_value=json.dumps({'transaction':'a'*32,'phase':package_phase}).encode()):
                result=m.status(owner);self.assertEqual(result['phase'],expected);self.assertEqual(result['package_phase'],package_phase)
    def test_historical_snapshot_is_explicit_and_temporally_bound(self):
        p=plan();p.update(version=3,baseline_policy='additions-only-compatible',qualified_before_sha256=p.pop('before_sha256'),archive_policy=dict(version=1,mode='release-authenticated-debian-snapshot',qualified_at='2026-11-18T18:00:00Z'))
        m.validate_plan(p)
        fields={'Date':'Tue, 17 Nov 2026 18:00:00 UTC','Valid-Until':'Tue, 24 Nov 2026 18:00:00 UTC'}
        # Archived metadata remains proof after expiry; current repository mode
        # is not used and no weakening applies to older plan versions.
        m.historical_validity(p,fields,now=m.qualification_time('2027-01-01T00:00:00Z'))
        for when,changed in [('2026-11-17T00:00:00Z',fields),('2027-01-01T00:00:00Z',dict(fields,**{'Date':'Thu, 19 Nov 2026 00:00:00 UTC'})),('2027-01-01T00:00:00Z',dict(fields,**{'Valid-Until':'Wed, 18 Nov 2026 17:00:00 UTC'}))]:
            with self.assertRaises(ValueError):m.historical_validity(p,changed,now=m.qualification_time(when))
        tampered=copy.deepcopy(p);tampered['archive_policy']['mode']='ignore-expiry'
        with self.assertRaises(ValueError):m.validate_plan(tampered)
        old=copy.deepcopy(p);old['version']=2
        with self.assertRaises(ValueError):m.validate_plan(old)
    def test_snapshot_configuration_requires_matching_authenticated_receipt(self):
        import tempfile,json
        p=plan();p.update(version=3,baseline_policy='additions-only-compatible',qualified_before_sha256=p.pop('before_sha256'),archive_policy=dict(version=1,mode='release-authenticated-debian-snapshot',qualified_at='2026-11-18T18:00:00Z'))
        fake=types.SimpleNamespace(KEYRING='/fixed/keyring')
        with tempfile.TemporaryDirectory() as d,patch.dict(sys.modules,{'os_update_repository':fake}),patch.object(m,'read',return_value=json.dumps({'plan_sha256':'0'*64,'policy':p['archive_policy'],'verified':True}).encode()),patch.object(m.subprocess,'check_output') as apt:
            with self.assertRaisesRegex(ValueError,'authentication required'):m.configure(p,Path(d))
            apt.assert_not_called()
    def test_historical_application_only_commit_without_bundle_is_not_required(self):
        owner={'current':lambda:(Path('/private'),{'id':'a'*32,'phase':'committed','runtime_requested':False})}
        with patch.object(Path,'exists',return_value=False):
            self.assertEqual(m.status(owner)['phase'],'not-required')
        with patch.object(Path,'exists',return_value=True):
            with self.assertRaisesRegex(ValueError,'authenticated runtime required'):m.status(owner)
    def test_clean_fresh_probe_never_uses_plan_or_mutates(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            with patch.object(m,'PUBLIC',Path(d)/'public'),patch.object(m,'ROOT',Path(d)/'prereq'),patch.object(m.os.path,'lexists',return_value=False),patch.object(m,'command',return_value='ii '),patch.object(m,'probe',return_value=True),patch.object(m,'atomic') as write:
                self.assertTrue(m.clean_fresh_prerequisites()['fresh_prerequisites_present']);write.assert_not_called()
                with patch.object(m,'command',return_value='un '):
                    with self.assertRaisesRegex(ValueError,'not installed'):m.clean_fresh_prerequisites()
    def test_orphan_history_cannot_be_treated_as_fresh(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            root=Path(d);(root/('a'*32)).mkdir()
            with patch.object(m,'PUBLIC',root),patch.object(m,'ROOT',root/'unused'),patch.object(m.os.path,'lexists',return_value=False),patch.object(m,'protected'),patch.object(m,'probe') as probe:
                with self.assertRaisesRegex(ValueError,'orphan'):m.clean_fresh_prerequisites()
                probe.assert_not_called()
    def test_rollback_state_refused_before_authentication(self):
        o={'current':lambda:(None,{'id':'a'*32,'phase':'restored'})}
        with self.assertRaisesRegex(ValueError,'not eligible'):m.transaction(o,committed=False)


if __name__=='__main__':unittest.main()
