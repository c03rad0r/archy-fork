"""Finite, authenticated, additions-only legacy runtime prerequisites.

Not a general package updater. The signed application transaction remains
separate from this irreversible Debian transaction. No failed apply retries.
"""
import contextlib
import datetime
import email.utils
import fcntl
import hashlib
import json
import lzma
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import time

SCRIPTS = Path('/opt/archipelago/scripts')
BUNDLE = SCRIPTS / 'runtime-prerequisites'
ROOT = Path('/var/lib/archipelago-runtime-prerequisites')
PUBLIC = Path('/var/lib/archipelago-public-transactions')
ROOTS = ['python3-gi', 'gir1.2-glib-2.0', 'ffmpeg', 'python3-apt']
ENV = dict(PATH='/usr/sbin:/usr/bin:/sbin:/bin', HOME='/nonexistent', LC_ALL='C',
           DEBIAN_FRONTEND='noninteractive', NEEDRESTART_MODE='l')
INVENTORY = '${binary:Package}\t${Version}\t${Architecture}\t${db:Status-Abbrev}\n'


def require(ok, message):
    if not ok:
        raise ValueError(message)


def protected(path):
    for p in [path, *path.parents]:
        st = p.lstat()
        require(not p.is_symlink() and st.st_uid == 0 and not st.st_mode & 0o022,
                'unprotected prerequisite path: ' + str(p))
    return path


def read(path):
    protected(path)
    with path.open('rb') as stream:
        return stream.read()


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def command(argv, **kwargs):
    return subprocess.check_output(argv, env=ENV, cwd='/', text=True, timeout=120, **kwargs)


def atomic(path, document):
    protected(path.parent)
    temp = path.with_name('.new-' + os.urandom(12).hex())
    with temp.open('xb') as stream:
        os.fchmod(stream.fileno(), 0o644)
        stream.write(json.dumps(document, sort_keys=True).encode())
        stream.flush(); os.fsync(stream.fileno())
    os.replace(temp, path)
    fd = os.open(path.parent, os.O_DIRECTORY)
    try: os.fsync(fd)
    finally: os.close(fd)


def public_owner():
    # Reuse the exact legacy owner's no-follow tree identity and manifest verifier.
    ns = {'__name__': 'prerequisite_public_owner'}
    for name in ('public_update_prepare.py', 'public_update_runtime.py', 'public_update_worker.py'):
        exec(compile(read(SCRIPTS / name), name, 'exec'), ns)
    return ns


def transaction(owner, required_id=None, committed=True, verify_scripts=True):
    tx, state = owner['current']()
    require(state and (required_id is None or state['id'] == required_id), 'different/missing application transaction')
    require(re.fullmatch('[0-9a-f]{32}', state['id']), 'invalid transaction identity')
    require(state['phase'] == 'committed' if committed else state['phase'] in ('installing', 'verifying', 'committed'),
            'application transaction not eligible')
    require(not state.get('recovery_requested') and not state.get('failure'), 'application recovery/failure')
    require(state.get('runtime_requested') and state.get('runtime'), 'authenticated runtime required')
    raw = owner['secure_read'](tx / 'signed-manifest.json')
    owner['authenticate'](raw)
    manifest = json.loads(raw)
    require(manifest.get('application_update') == owner['RUNTIME_POLICY'], 'runtime signature policy')
    require(manifest['version'] == state['new_version'], 'release version binding')
    if verify_scripts:
        require(owner['runtime_identity'](SCRIPTS) == state['runtime']['scripts']['new'], 'signed script tree changed')
    if committed and verify_scripts:
        require(owner['digest_file'](owner['BINARY']) == state['new']['binary'], 'installed binary differs')
    return tx, state, sha(raw)


def validate_plan(plan):
    require(type(plan.get('version')) is int and plan['version'] in (1,2,3), 'plan version')
    fields={'version','architecture','roots','repositories','packages'}
    fields |= {'before_sha256'} if plan['version']==1 else {'baseline_policy','qualified_before_sha256'}
    if plan['version']==3:fields.add('archive_policy')
    require(set(plan)==fields, 'plan fields')
    if plan['version']>=2:require(plan['baseline_policy']=='additions-only-compatible','baseline policy')
    if plan['version']==3:
        policy=plan['archive_policy']
        require(set(policy)=={'version','mode','qualified_at'} and type(policy['version']) is int and policy['version']==1 and policy['mode']=='release-authenticated-debian-snapshot','archive policy')
        qualification_time(policy['qualified_at'])
    require(plan['architecture'] in ('amd64', 'arm64'), 'plan architecture')
    require(plan['roots'] == ROOTS, 'fixed prerequisite roots')
    require(re.fullmatch('[0-9a-f]{64}', plan['before_sha256'] if plan['version']==1 else plan['qualified_before_sha256']), 'baseline digest')
    require(0 < len(plan['packages']) <= 256, 'package closure size')
    names = set()
    for p in plan['packages']:
        require(set(p) == {'name','version','architecture','pocket','filename','sha256','size'}, 'package fields')
        require(re.fullmatch('[a-z0-9][a-z0-9+.-]+', p['name']) and p['name'] not in names, 'package name/duplicate')
        names.add(p['name'])
        require(p['architecture'] in (plan['architecture'], 'all'), 'package architecture')
        require(isinstance(p['version'], str) and re.fullmatch('[A-Za-z0-9.+:~_-]+', p['version']), 'package version')
        require(re.fullmatch('[0-9a-f]{64}', p['sha256']) and type(p['size']) is int and 0 < p['size'] < 512*1024**2, 'package hash/size')
        require(p['pocket'] in ('trixie','trixie-updates','trixie-security'), 'Debian pocket')
        require(p['filename'].startswith('pool/') and not any(x in ('','..','.') for x in p['filename'].split('/')), 'archive path')
    require(0 < len(plan['repositories']) <= 3, 'repository count')
    pockets=set()
    for repo in plan['repositories']:
        require(set(repo)=={'pocket','inrelease_sha256','indexes'}, 'repository fields')
        require(repo['pocket'] in ('trixie','trixie-updates','trixie-security') and repo['pocket'] not in pockets, 'repository pocket')
        pockets.add(repo['pocket'])
        require(re.fullmatch('[0-9a-f]{64}',repo['inrelease_sha256']), 'InRelease hash')
        require(0<len(repo['indexes'])<=4, 'index count')
        for index in repo['indexes']:
            require(set(index)=={'path','sha256','size'}, 'index fields')
            require(re.fullmatch('main/binary-'+plan['architecture']+'/Packages(?:\\.xz)?',index['path']), 'index path')
            require(re.fullmatch('[0-9a-f]{64}',index['sha256']) and type(index['size']) is int and 0<index['size']<128*1024**2, 'index identity')
    require(all(p['pocket'] in pockets for p in plan['packages']), 'missing repository')
    return plan


def qualification_time(value):
    require(isinstance(value,str) and re.fullmatch('[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z',value),'canonical qualification timestamp')
    return datetime.datetime.strptime(value,'%Y-%m-%dT%H:%M:%SZ').replace(tzinfo=datetime.timezone.utc)


def historical_validity(plan, fields, now=None):
    qualified=qualification_time(plan['archive_policy']['qualified_at'])
    now=datetime.datetime.now(datetime.timezone.utc) if now is None else now
    require(qualified<=now,'future qualification timestamp')
    def date(field):
        parsed=email.utils.parsedate_to_datetime(fields[field])
        require(parsed is not None and parsed.tzinfo is not None,'authenticated metadata date timezone')
        return parsed
    require(date('Date')<=qualified,'repository date after qualification')
    if 'Valid-Until' in fields:
        require(qualified<=date('Valid-Until'),'repository expired at qualification')


def plan_identity(plan):
    return sha(json.dumps(plan,sort_keys=True,separators=(',',':')).encode())


def verify_debian(plan, work):
    from os_update_repository import paragraphs, KEYRING
    metadata={}
    wanted={(p["pocket"],p["name"],p["version"],p["architecture"]) for p in plan["packages"]}
    for repo in plan['repositories']:
        directory=BUNDLE/'mirror'/repo['pocket']/'dists'/repo['pocket']
        release=directory/'InRelease'
        require(sha(read(release))==repo['inrelease_sha256'], 'InRelease changed')
        verified=work/(repo['pocket']+'-verified-release')
        protected(Path('/usr/bin/sqv'))
        args=['/usr/bin/sqv','--keyring',KEYRING,'--output',str(verified)]
        if plan['version']==3:args += ['--not-after',plan['archive_policy']['qualified_at']]
        command(args+['--cleartext',str(release)])
        fields=paragraphs(read(verified))[0]
        if plan['version']==3:historical_validity(plan,fields)
        require(fields.get('Origin')=='Debian' and fields.get('Codename')==repo['pocket'], 'Debian release identity')
        sums={row.split()[2]:(row.split()[0],int(row.split()[1])) for row in fields['SHA256'].splitlines() if row.strip()}
        for index in repo['indexes']:
            require(sums.get(index['path'])==(index['sha256'],index['size']), 'Release/index chain')
            raw=read(directory/index['path'])
            require(len(raw)==index['size'] and sha(raw)==index['sha256'], 'index hash')
            if index['path'].endswith('.xz'): raw=lzma.decompress(raw,memlimit=256*1024**2)
            # Stream paragraphs rather than retaining the entire Debian index.
            for block in raw.split(b'\n\n'):
                parsed=paragraphs(block)
                if not parsed:continue
                item=parsed[0]
                key=(repo['pocket'],item.get('Package'),item.get('Version'),item.get('Architecture'))
                if key not in wanted:continue
                require(key not in metadata or metadata[key]==item,'ambiguous package metadata')
                metadata[key]=item
    for p in plan['packages']:
        item=metadata.get((p['pocket'],p['name'],p['version'],p['architecture']),{})
        require((item.get('SHA256'),item.get('Size'),item.get('Filename'))==(p['sha256'],str(p['size']),p['filename']), 'Packages/archive chain')
        raw=read(BUNDLE/'mirror'/p['pocket']/p['filename'])
        require(len(raw)==p['size'] and sha(raw)==p['sha256'], 'archive hash')
    atomic(work/'archive-authentication.json',dict(plan_sha256=plan_identity(plan),policy=plan.get('archive_policy'),verified=True))


def configure(plan, work, status_file=None):
    from os_update_repository import KEYRING
    for name in ('empty','lists','lists/partial','archives','archives/partial'):
        (work/name).mkdir(mode=0o755,exist_ok=True)
    sources=''.join('deb [signed-by='+KEYRING+'] file:'+str(BUNDLE/'mirror'/r['pocket'])+' '+r['pocket']+' main\n' for r in plan['repositories'])
    (work/'sources.list').write_text(sources)
    cfg={'Dir::Etc::main':'-', 'Dir::Etc::parts':str(work/'empty'), 'Dir::Etc::sourcelist':str(work/'sources.list'),
         'Dir::Etc::sourceparts':str(work/'empty'),'Dir::Etc::preferences':'-', 'Dir::Etc::preferencesparts':str(work/'empty'),
         'Dir::Etc::trusted':'-', 'Dir::Etc::trustedparts':str(work/'empty'),'Dir::State::lists':str(work/'lists'),
         'Dir::Cache::archives':str(work/'archives'),'Dir::Cache::pkgcache':'','Dir::Cache::srcpkgcache':'',
         'APT::Architecture':plan['architecture'],'APT::Sandbox::User':'root','APT::Get::AllowUnauthenticated':'false',
         'Acquire::AllowInsecureRepositories':'false','Acquire::Check-Valid-Until':'true','Acquire::Check-Date':'true',
         'Acquire::Languages':'none','APT::Get::AutomaticRemove':'false','APT::Install-Recommends':'false','APT::Install-Suggests':'false'}
    if plan['version']==3:
        proof=json.loads(read(work/'archive-authentication.json'))
        require(proof==dict(plan_sha256=plan_identity(plan),policy=plan['archive_policy'],verified=True),'historical archive authentication required')
        # Explicit release snapshot policy, never current repository freshness.
        # Date, signature and current crypto/keyring checks remain in force.
        cfg['Acquire::Check-Valid-Until']='false'
    if status_file is not None:cfg['Dir::State::status']=str(status_file)
    (work/'apt.conf').write_text('\n'.join(k+' '+json.dumps(v)+';' for k,v in cfg.items())+'\nDPkg::Options { "--force-confold"; };\n')
    subprocess.check_output(['/usr/bin/apt-get','update'], env=dict(ENV,APT_CONFIG=str(work/'apt.conf')), cwd='/', timeout=120)
    return work/'apt.conf'


def mark_additions(cache, plan):
    import apt_pkg
    wanted={p['name']:p['version'] for p in plan['packages']}
    require(set(ROOTS)<=set(wanted),'signed root minima absent')
    for name,version in wanted.items():
        package=cache[name]
        if package.is_installed:
            require(plan['version']>=2,'existing package upgrade refused: '+name)
            if name in ROOTS:
                require(apt_pkg.version_compare(package.installed.version,version)>=0,'installed root requires upgrade: '+name)
            continue
        candidates=[v for v in package.versions if v.version==version]
        require(len(candidates)==1,'exact candidate unavailable: '+name)
        package.candidate=candidates[0]
    marked=wanted if plan['version']==1 else ROOTS
    for name in marked:
        if not cache[name].is_installed:
            cache[name].mark_install(auto_fix=True,auto_inst=True,from_user=True)
    changes={}
    for p in cache.get_changes():
        require(not p.marked_delete and not p.is_installed, 'solver changed existing package')
        require(wanted.get(p.name.split(':')[0])==p.candidate.version,'addition outside signed closure')
        changes[p.name.split(':')[0]]=p.candidate.version
    require((plan['version']>=2 or changes==wanted) and cache.broken_count==0, 'locked solver differs from authenticated additions')
    return changes


def probe():
    # Match the protected distro interpreter/module/typelib paths used by C01.
    arch={'x86_64':'x86_64-linux-gnu','aarch64':'aarch64-linux-gnu'}[platform.machine()]
    for path in ('/usr/lib/'+arch+'/libpython3.13.so.1.0','/usr/lib/python3.13','/usr/lib/python3/dist-packages/gi','/usr/lib/'+arch+'/girepository-1.0','/usr/bin/ffmpeg','/usr/bin/ffprobe'):
        protected(Path(path).resolve(strict=True))
    command(['/usr/bin/python3','-I','-c',"import importlib.util,sys; p='/usr/lib/python3/dist-packages/gi/__init__.py'; s=importlib.util.spec_from_file_location('gi',p,submodule_search_locations=['/usr/lib/python3/dist-packages/gi']); m=importlib.util.module_from_spec(s);sys.modules['gi']=m;s.loader.exec_module(m);m.require_version('Gio','2.0');m.require_version('GLib','2.0');from gi.repository import Gio,GLib;assert Gio.NetworkMonitor.get_default() is not None"])
    for binary in ('ffmpeg','ffprobe'): command(['/usr/bin/'+binary,'-version'])
    command(['/usr/bin/python3','-I','-B','-c','import apt,apt_pkg; assert apt_pkg.VERSION'])
    return True


def root_versions(plan):
    minima={p['name']:p['version'] for p in plan['packages'] if p['name'] in ROOTS}
    require(set(minima)==set(ROOTS),'signed root minima absent')
    for name,version in minima.items():
        actual=command(['/usr/bin/dpkg-query','-W','-f=${db:Status-Abbrev}\t${Version}',name])
        require(actual.startswith('ii \t'),'prerequisite not installed: '+name)
        command(['/usr/bin/dpkg','--compare-versions',actual.split('\t')[1],'ge',version])


def bootstrap_apt(plan, work):
    """Load authenticated Debian python3-apt without running package scripts."""
    import importlib
    import tarfile
    row=next(p for p in plan['packages'] if p['name']=='python3-apt')
    archive=BUNDLE/'mirror'/row['pocket']/row['filename']
    require(sha(read(archive))==row['sha256'],'bootstrap archive changed')
    target=work/'bootstrap'
    target.mkdir(mode=0o755)
    prefix='usr/lib/python3/dist-packages/'
    count=total=0
    proc=subprocess.Popen(['/usr/bin/dpkg-deb','--fsys-tarfile',str(archive)],stdout=subprocess.PIPE,stderr=subprocess.PIPE,env=ENV,cwd='/')
    try:
        with tarfile.open(fileobj=proc.stdout,mode='r|') as stream:
            for member in stream:
                name=member.name.removeprefix('./')
                require(not name.startswith('/') and '..' not in name.split('/'),'bootstrap archive path escape')
                if not name.startswith(prefix):continue
                relative=name[len(prefix):]
                if not relative:continue
                first=relative.split('/')[0]
                if first not in ('apt','aptsources') and not re.fullmatch('apt_(pkg|inst)(?:[.][A-Za-z0-9_-]+)*[.]so',first):continue
                require(member.isdir() or member.isreg(),'bootstrap links/devices forbidden')
                dest=target/relative
                count+=1;total+=member.size
                require(count<=2000 and total<=64*1024**2,'bootstrap extraction bound')
                if member.isdir():dest.mkdir(parents=True,exist_ok=True,mode=0o755)
                else:
                    dest.parent.mkdir(parents=True,exist_ok=True,mode=0o755)
                    with dest.open('xb') as output:
                        raw=stream.extractfile(member).read(member.size+1)
                        require(len(raw)==member.size,'bootstrap member size')
                        output.write(raw);os.fchmod(output.fileno(),0o644)
        require(proc.wait(timeout=30)==0,'bootstrap archive unpack failed')
    finally:
        if proc.poll() is None:proc.kill();proc.wait()
    protected(target)
    # Use only this verified module tree; never cwd/PYTHONPATH or user site.
    sys.path.insert(0,str(target))
    importlib.invalidate_caches()
    for name in ('apt_pkg','apt_inst','apt'):
        module=importlib.import_module(name)
        require(Path(module.__file__).is_relative_to(target),'unexpected bootstrap import')
        protected(Path(module.__file__))


def inventory():
    return command(['/usr/bin/dpkg-query','-W','-f='+INVENTORY]).encode()


@contextlib.contextmanager
def committed_owner_lock(owner, txid, timeout=900):
    """Wait for this application's commit and the release of its owner lock."""
    deadline = time.monotonic() + timeout
    with contextlib.ExitStack() as held:
        while True:
            _, state = owner['current']()
            require(state and state['id'] == txid and
                    state['phase'] in ('installing', 'verifying', 'committed') and
                    not state.get('failure') and not state.get('recovery_requested'),
                    'application rolled back, replaced or under recovery')
            if state['phase'] == 'committed':
                try:
                    held.enter_context(owner['owner_lock']())
                except BlockingIOError:
                    pass
                else:
                    break
            remaining = deadline - time.monotonic()
            require(remaining > 0, 'timed out waiting for committed application owner')
            time.sleep(min(2, remaining))
        # The caller reauthenticates the transaction under the acquired lock.
        yield


def run(txid):
    owner=public_owner()
    work=ROOT/txid
    work.mkdir(mode=0o755,exist_ok=True);protected(work)
    lock=os.open(work/'lock',os.O_RDWR|os.O_CREAT|os.O_NOFOLLOW,0o600)
    protected(work/'lock')
    owns_lock=False
    may_write=False
    try:
        fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        owns_lock=True
        status=work/'status.json'
        if status.exists():
            previous=json.loads(read(status))
            require(previous['phase']=='complete', 'prior prerequisite attempt requires reconciliation; no retry')
            transaction(owner,txid);probe()
            return
        may_write=True
        atomic(status,dict(phase='waiting-for-commit',transaction=txid))
        with committed_owner_lock(owner, txid):
            _,state,manifest=transaction(owner,txid)
            plan=validate_plan(json.loads(read(BUNDLE/'plan.json')))
            require(plan['architecture']=={'x86_64':'amd64','aarch64':'arm64'}[platform.machine()], 'host architecture')
            try:root_versions(plan);probe()
            except (OSError,ValueError,subprocess.SubprocessError):pass
            else:
                atomic(status,dict(phase='complete',transaction=txid,manifest_sha256=manifest,package_changes=False));return
            admitted_inventory=sha(inventory())
            if plan['version']==1:require(admitted_inventory==plan['before_sha256'], 'unsupported package baseline')
            verify_debian(plan,work)
            bootstrap_apt(plan,work)
            from os_update_lock import PackageLease
            config=configure(plan,work)
            with PackageLease(config,select=lambda cache:mark_additions(cache,plan)) as lease:
                require(sha(inventory())==admitted_inventory, 'package inventory changed under lock')
                transaction(owner,txid)
                expected=[dict(operation='Inst',name=p.name.split(':')[0],version=p.candidate.version) for p in lease.cache.get_changes()]
                lease.plan(expected)
                # Write-ahead boundary: any interruption from here is terminal
                # until explicit reconciliation. Never reinstall on next boot.
                atomic(status,dict(phase='applying',transaction=txid,manifest_sha256=manifest,plan_sha256=sha(read(BUNDLE/'plan.json')),before_sha256=admitted_inventory,additions=expected))
                lease.install()
            root_versions(plan);probe()
            atomic(status,dict(phase='complete',transaction=txid,manifest_sha256=manifest,package_changes=True,after_sha256=sha(inventory())))
    except Exception as error:
        if not owns_lock or not may_write:raise
        status=work/'status.json'
        prior=json.loads(read(status)) if status.exists() else {}
        atomic(status,dict(phase='reconciliation-required' if prior.get('phase')=='applying' else 'blocked',transaction=txid,previous_phase=prior.get('phase'),error=str(error)))
        raise
    finally:os.close(lock)


def require_no_transaction_history():
    require(not os.path.lexists(PUBLIC/'current'),'public pointer exists without transaction')
    require(not os.path.lexists(Path('/etc/archipelago/public-update-runtime.json')),'managed runtime marker without transaction')
    for root in (PUBLIC,ROOT):
        if root.exists():
            protected(root)
            require(not any(p.is_dir() or p.is_symlink() for p in root.iterdir()),'orphan transaction history requires reconciliation')


def clean_fresh_prerequisites():
    """Read-only installed capability check, never unsigned-plan authority."""
    require_no_transaction_history()
    for name in ROOTS:
        actual=command(['/usr/bin/dpkg-query','-W','-f=${db:Status-Abbrev}',name])
        require(actual=='ii ','fresh prerequisite not installed: '+name)
    probe()
    return dict(required=False,phase='not-required',fresh_prerequisites_present=True)


def activate():
    if not (BUNDLE/'plan.json').exists():
        return  # No admitted bundle, including unchanged historical payloads.
    owner=public_owner()
    _,existing=owner['current']()
    if existing is None:
        clean_fresh_prerequisites();return
    _,state,_=transaction(owner,committed=False)
    txid=state['id']
    work=ROOT/txid
    if (work/'status.json').exists():
        return  # Durable outcome is observed, never silently retried.
    # Named transient unit provides one concurrent finite attempt. No timer,
    # daemon restart policy or implicit package retry is introduced.
    command(['/usr/bin/systemd-run','--no-block','--unit=archipelago-prerequisites-'+txid,
             '--property=Type=oneshot','--property=TimeoutStartSec=1800','--property=Restart=no',
             '--property=UMask=0022','--property=CPUQuota=100%','--property=MemoryMax=512M',
             '--property=Environment=PYTHONDONTWRITEBYTECODE=1',
             '/usr/bin/python3','-I','-B',str(SCRIPTS/'runtime_prerequisites.py'),'run',txid])


def status(owner=None):
    owner=public_owner() if owner is None else owner
    tx,state=owner['current']()
    if not state:
        require_no_transaction_history()
        if not (BUNDLE/'plan.json').exists():return dict(required=False,phase='not-required')
        return clean_fresh_prerequisites()
    txid=state['id']
    require(re.fullmatch('[0-9a-f]{32}',txid),'invalid transaction identity')
    path=ROOT/txid/'status.json'
    if (state['phase']=='committed' and not state.get('runtime_requested')
            and not state.get('runtime') and not (BUNDLE/'plan.json').exists() and not path.exists()):
        return dict(required=False,phase='not-required',transaction=txid)
    if state['phase'] in ('restored','aborted'):
        # Application rollback cannot undo a Debian apply. Preserve that
        # independent journal truth without requiring the rolled-back code to
        # match the candidate runtime snapshot.
        if not (BUNDLE/'plan.json').exists() and not path.exists():
            return dict(required=False,phase='not-required',transaction=txid,application_phase=state['phase'])
        prior=json.loads(read(path)) if path.exists() else {}
        require(not prior or prior.get('transaction')==txid,'prerequisite status identity')
        package_phase=prior.get('phase','not-started')
        phase='reconciliation-required' if package_phase in ('applying','reconciliation-required') else 'blocked'
        return dict(required=True,phase=phase,transaction=txid,application_phase=state['phase'],
                    package_phase=package_phase,error='application rolled back; retained prerequisite outcome requires review')
    transaction(owner,txid,committed=state['phase']=='committed',verify_scripts=False)
    snapshot=tx/'new-runtime/scripts/runtime-prerequisites/plan.json'
    if not snapshot.exists():
        require(not (BUNDLE/'plan.json').exists(),'unbound prerequisite bundle')
        return dict(required=False,phase='not-required',transaction=txid)
    require(read(snapshot)==read(BUNDLE/'plan.json'),'prerequisite plan differs from committed snapshot')
    path=ROOT/txid/'status.json'
    if not path.exists():return dict(required=True,phase='pending',transaction=txid)
    result=json.loads(read(path))
    require(result['transaction']==txid,'prerequisite status identity')
    phase=result['phase']
    if phase in ('applying','waiting-for-commit'):
        active=command(['/usr/bin/systemctl','show','archipelago-prerequisites-'+txid+'.service','-p','ActiveState','--value']).strip()
        if active not in ('active','activating'):
            phase='reconciliation-required' if phase=='applying' else 'blocked'
    if phase=='waiting-for-commit':phase='pending'
    if phase=='complete':
        require(state['phase']=='committed','prerequisites completed for uncommitted application')
        require(result.get('manifest_sha256')==sha(owner['secure_read'](tx/'signed-manifest.json')),'status release binding')
    return dict(result,required=True,phase=phase)


def main():
    require(os.getuid()==0 and os.geteuid()==0,'root prerequisite owner required')
    os.environ.clear();os.environ.update(ENV)
    sys.dont_write_bytecode=True
    protected(SCRIPTS);protected(SCRIPTS/'runtime_prerequisites.py')
    sys.path[:]=[str(SCRIPTS)]+[p for p in sys.path if p.startswith('/usr/lib/')]
    if sys.argv[1:]==['status']:
        print(json.dumps(status(),sort_keys=True));return
    protected(ROOT.parent);ROOT.mkdir(mode=0o755,exist_ok=True);protected(ROOT)
    try:
        if sys.argv[1:]==['activate']:activate()
        elif len(sys.argv)==3 and sys.argv[1]=='run' and re.fullmatch('[0-9a-f]{32}',sys.argv[2]):run(sys.argv[2])
        else:raise ValueError('fixed prerequisite operation required')
    except Exception as error:
        atomic(ROOT/'admission-error.json',dict(error=str(error),operation=sys.argv[1],time=int(time.time())))
        raise


if __name__=='__main__':main()
