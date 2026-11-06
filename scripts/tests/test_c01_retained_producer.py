import hashlib,json,os,sqlite3,subprocess,sys,tempfile,unittest
from pathlib import Path
from unittest.mock import patch
sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
import c01_retained_producer as retained

class RetainedTests(unittest.TestCase):
    def selector(self):
        return dict(kind='retained-container-v1',unit='archipelago-retained-fixture-'+('a'*64)+'.service',
                    container_id='a'*64,image_id='b'*64,config_sha256='c'*64,
                    scope_kind='bound-libpod-scope',payload_principal=[1000,1000])
    def test_exact_id_scope_and_keeper_unit_cannot_be_selected_by_name_only(self):
        value=self.selector();group=retained.PREFIX+'/app.slice/'+value['unit']
        retained.validate(value,group)
        self.assertEqual(retained.payload_group(value,group),retained.PREFIX+'/user.slice/libpod-'+value['container_id']+'.scope/container')
        for change in ({'container_id':'d'*64},{'unit':'other.service'},{'scope_kind':'historical-pid-scope'},
                       {'payload_principal':[0,0]},{'command':['podman','run']}):
            with self.subTest(change=change),self.assertRaises(ValueError):retained.validate({**value,**change},group)
    def test_complete_config_and_running_state_are_required(self):
        value=self.selector()
        config=dict(rootfsImageID=value['image_id'],cgroupsMode='enabled',cgroupParent='user.slice',environment=['PRIVATE_FIXTURE=original'])
        value['config_sha256']=hashlib.sha256(json.dumps(config,sort_keys=True,separators=(',',':'),ensure_ascii=False).encode()).hexdigest()
        with tempfile.TemporaryDirectory() as directory:
            path=Path(directory)/'db.sql';db=sqlite3.connect(path)
            db.execute('CREATE TABLE ContainerConfig (ID TEXT, JSON TEXT)');db.execute('CREATE TABLE ContainerState (ID TEXT, JSON TEXT)')
            db.execute('INSERT INTO ContainerConfig VALUES (?,?)',(value['container_id'],json.dumps(config)))
            db.execute('INSERT INTO ContainerState VALUES (?,?)',(value['container_id'],json.dumps({'state':3,'pid':os.getpid()})));db.commit()
            with patch.object(retained,'DATABASE','file:'+str(path)+'?mode=ro'):
                self.assertEqual(retained.stored(value),os.getpid())
                config['environment']=['PRIVATE_FIXTURE=changed']
                db.execute('UPDATE ContainerConfig SET JSON=?',(json.dumps(config),));db.commit()
                with self.assertRaisesRegex(ValueError,'config/image'):retained.stored(value)
            db.close()
    def test_node_labels_are_data_but_unit_and_container_remain_exact(self):
        value=self.selector();value['unit']='archipelago-retained-node-a-'+value['container_id']+'.service'
        group=retained.PREFIX+'/app.slice/'+value['unit'];retained.validate(value,group)
        for label in ('../node','-node','node-','a'*65):
            invalid={**value,'unit':'archipelago-retained-'+label+'-'+value['container_id']+'.service'}
            with self.subTest(label=label),self.assertRaises(ValueError):
                retained.validate(invalid,retained.PREFIX+'/app.slice/'+invalid['unit'])
    def test_keeper_death_revokes_even_with_a_live_socket_owner(self):
        keeper=subprocess.Popen(['sleep','30'])
        guard=retained.Guard.__new__(retained.Guard);guard.fds=[]
        try:
            first=guard.hold(os.pidfd_open(keeper.pid));second=guard.hold(os.pidfd_open(os.getpid()))
            guard.processes=[{'pid':keeper.pid},{'pid':os.getpid()}]
            guard.namespace_bindings=[{'pidfd':first,'values':{}},{'pidfd':second,'values':{}}]
            guard.process=lambda pid:{'pid':pid};guard.next_check=float('inf')
            guard.check();keeper.terminate();keeper.wait()
            with self.assertRaisesRegex(ValueError,'lifetime lost'):guard.check()
        finally:
            if keeper.poll() is None:keeper.kill();keeper.wait()
            guard.close()

if __name__=='__main__':unittest.main()
