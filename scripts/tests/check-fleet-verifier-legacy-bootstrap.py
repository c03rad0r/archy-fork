#!/usr/bin/env python3
"""Explicit root-only disposable .26 apply/rollback test with a pinned real verifier.

Only a fresh temporary directory under /var/lib is mutated; no live service or
installed runtime is touched. --binary must match the reviewed native pin.
"""
import sys,subprocess,json,tempfile,os,shutil,hashlib
from pathlib import Path
assert os.geteuid()==0
import argparse
p=argparse.ArgumentParser(description=__doc__);p.add_argument('--binary',type=Path,required=True);a=p.parse_args()
root=Path(__file__).resolve().parents[2]
sys.path[:0]=[str(root/'scripts/tests'),str(root/'scripts')]
from test_public_update_runtime import RuntimeTransaction
from image_verifier_inputs import validate,require_root_custody
original_tempdir=tempfile.tempdir;tempfile.tempdir='/var/lib'
f=RuntimeTransaction();f.setUp();f.root.chmod(0o755);f.dest.chmod(0o755)
try:
 ns=f.ns; ref='1e13f59e96532acd5719c03c05e79d88ad2569b3'
 old=subprocess.check_output(['git','-c','safe.directory='+str(root),'-C',str(root),'show',ref+':scripts/public_update_runtime.py'],text=True)
 exec(compile(old,'exact-26-runtime','exec'),ns)
 worker=subprocess.check_output(['git','-c','safe.directory='+str(root),'-C',str(root),'show',ref+':scripts/public_update_worker.py'],text=True)
 exec(compile(worker,'exact-26-worker','exec'),ns)
 ns['FRONTEND']=f.dest/'web-ui'
 import pwd
 legacy_uid=pwd.getpwnam('archipelago').pw_uid
 os.chown(f.dest,legacy_uid,legacy_uid)
 sentinel=f.dest/'operator-data';sentinel.write_bytes(b'preserve operator ownership');os.chown(sentinel,legacy_uid,legacy_uid)
 try: require_root_custody(f.dest)
 except ValueError: pass
 else: raise AssertionError('legacy app-owned prefix must be refused before custody')
 # Exact .26 run_transaction invokes this before preparing/installing runtime.
 ns['custody_frontend_parent']()
 assert f.dest.stat().st_uid==0 and sentinel.stat().st_uid==legacy_uid
 mappings={}
 for name,(_,relative,kind,required) in ns['RUNTIME_OBJECTS'].items():
  target=f.dest/('old26-'+name);mappings[name]=(str(target),relative,kind,required)
  if required and relative:
   incoming=f.payload/relative;incoming.parent.mkdir(parents=True,exist_ok=True)
   if kind=='directory':incoming.mkdir(exist_ok=True)
   elif not incoming.exists():incoming.write_bytes(b'fixture')
 ns['RUNTIME_OBJECTS']=mappings;ns['RUNTIME_RECORD']=Path(mappings['managed'][0])
 dest=Path(mappings['scripts'][0]);dest.mkdir();(dest/'old-marker').write_bytes(b'preserve previous scripts')
 binary=f.payload/'scripts/cosign-native.sh';key=f.payload/'scripts/cosign.pub'
 shutil.copyfile(a.binary,binary)
 shutil.copyfile(root/'scripts/cosign.pub',key);binary.chmod(0o644);key.chmod(0o644)
 state=ns['runtime_prepare'](f.tx,f.state);ns['runtime_replace'](f.tx,state,'new')
 installed=dest/'cosign-native.sh';pub=dest/'cosign.pub'
 validate(installed,pub,{'x86_64':'amd64','aarch64':'arm64'}[os.uname().machine]);require_root_custody(installed);require_root_custody(pub)
 assert installed.stat().st_uid==0 and installed.stat().st_mode&0o777==0o755
 assert pub.stat().st_uid==0 and pub.stat().st_mode&0o777==0o644
 for path in (dest,installed,pub):
  assert subprocess.run(['runuser','-u','nobody','--','test','-w',str(path)]).returncode!=0
 version=subprocess.check_output(['runuser','-u','nobody','--',str(installed),'version','--json'],text=True)
 digest=hashlib.sha256(installed.read_bytes()).hexdigest()
 ns['runtime_replace'](f.tx,state,'old')
 assert not installed.exists() and not pub.exists()
 assert (dest/'old-marker').read_bytes()==b'preserve previous scripts'
 print(json.dumps({'old_source':ref,'real_verifier_sha256':digest,'native_execution_as_unprivileged_account':json.loads(version),'initial_prefix_owned_by_legacy_service_uid':legacy_uid,'pre_custody_verifier_check':'refused','exact26_existing_custody_operation':'passed; only code prefix ownership changed','operator_data_ownership_preserved':sentinel.stat().st_uid==legacy_uid,'root_custody_all_ancestors':True,'unprivileged_write_to_binary_key_and_directory':'denied','apply_and_rollback':'pass','rollback_restored_exact_old_directory_and_removed_new_trust_files':True,'production_host_paths_modified':False},indent=2))
finally:
 f.doCleanups();tempfile.tempdir=original_tempdir
