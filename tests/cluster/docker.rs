// The fake daemon persists inspect objects between real Docker CLI invocations.
// Its unrelated object has a similar name but no matching run labels.
pub const CLI: &str = r#"#!/usr/bin/python3
import sys, os, json, pathlib
root=pathlib.Path(__file__).parent
args=sys.argv[1:]
assert args[:2]==['--host','unix:///var/run/docker.sock']
assert 'DOCKER_HOST' not in os.environ and 'COMPOSE_FILE' not in os.environ
assert not any(k.startswith('PG') for k in os.environ)
args=args[2:]
case=(root/'case').read_text()
if args[:2]==['compose','version']:
    print('5.8.1')
    sys.exit()
if args[0]=='info':
    print('daemon /tmp')
    sys.exit()
ref='postgres@sha256:'+'1'*64
image='sha256:'+'2'*64
if args[:2]==['image','inspect']:
    assert args[-1]==ref
    print(json.dumps(dict(Id=image,RepoDigests=[ref],Config=dict(Env=['PG_MAJOR=18','PG_VERSION=18.7-1','PGDATA=/var/lib/postgresql/18/docker'],Volumes={'/var/lib/postgresql':{}}))))
    sys.exit()
path=root/'state'
objects=json.loads(path.read_text()) if path.exists() else {}
def save():
    path.write_text(json.dumps(objects))
def out(v):
    print(json.dumps(v))
def signal(stage):
    if case=='cancel-'+stage:
        os.kill(os.getppid(),15)
        import time
        time.sleep(10)
if args[0]=='compose':
    with (root/'allocations').open('a') as f: print(args[8],file=f)
    if (root/'forbid-allocation').exists(): sys.exit(9)
    assert args[1:7]==['--project-directory','.','--env-file','/dev/null','-f','compose.json']
    assert args[9:]==['create','--no-build','--no-recreate','--pull','never','pg']
    name=args[8]
    file=pathlib.Path('compose.json').read_text()
    assert pathlib.Path('pass').read_text().strip() not in file
    pg=json.loads(file)['services']['pg']
    assert pg['pull_policy']=='never' and 'build' not in pg
    assert pg['ports']==[dict(target=5432,host_ip='127.0.0.1',protocol='tcp')]
    assert pg['image']==ref
    labels=pg['labels']
    labels['com.docker.compose.project']=name
    objects['network']=dict(Labels=labels,Name=name+'-net',Id='3'*64,Driver='bridge',Scope='local',Containers={})
    save()
    signal('network')
    objects['volume']=dict(Labels=labels,Name=name+'-data',CreatedAt='today',Driver='local',Mountpoint='/tmp/fake')
    save()
    signal('volume')
    if case in ('partial','fail-cleanup'):
        sys.exit(7)
    mounts=[dict(Type='volume',Name=name+'-data',Destination='/var/lib/postgresql',RW=True)]+[dict(Type='bind',Source=str(pathlib.Path(f).absolute()),Destination='/run/lab.'+f,RW=False) for f in ('pass','pgpass','socket')]
    if case=='wrong-mount':
        mounts[0]['Name']='unrelated'
    cfg=dict(Labels={**labels,'com.docker.compose.service':'pg'},Image=ref,Env=['PGDATA=/var/lib/postgresql/18/docker'])
    host=dict(PortBindings={'5432/tcp':[dict(HostIp='127.0.0.1',HostPort='')]},NetworkMode=name+'-net',Memory=4294967296,NanoCpus=2000000000,ShmSize=134217728,LogConfig={'Type':'none'})
    objects['container']=dict(Name='/'+name+'-pg',Id='4'*64,Image=image if case!='wrong-image' else 'sha256:'+'9'*64,Config=cfg,Mounts=mounts,HostConfig=host,State=dict(Status='created',Running=False,Pid=0),RestartCount=0)
    save()
    signal('container')
    sys.exit()
kind,action=args[:2]
obj=objects.get(kind)
def audit(event):
    with (root/'calls').open('a') as f: print(event,file=f)
if action=='ls':
    if '-aq' in args: sys.exit()
    if '--no-trunc' in args:
        print(obj['Id'])
        sys.exit()
    if obj:
        print(obj['Name'].strip('/'))
    elif '--format' in args:
        print('etlpg-unrelated-pg')
elif action=='inspect':
    assert obj and args[-1]==obj['Name'].strip('/')
    out(obj)
elif action=='start':
    assert kind=='container' and args[-1]=='4'*64
    net=objects['network']
    net['Containers']={'4'*64:dict(EndpointID='5'*64)}
    obj['State']=dict(Running=True,Status='running',Pid=12345,StartedAt='today')
    obj['NetworkSettings']=dict(Networks={net['Name']:dict(NetworkID=net['Id'],EndpointID='5'*64,IPAddress='172.31.0.2')},Ports={'5432/tcp':[dict(HostIp='127.0.0.1',HostPort=(root/'port').read_text())]})
    save()
    signal('started')
elif action=='stop':
    audit('stop')
    if case in ('fail-stop','offline-fail-stop'): sys.exit(1)
    assert kind=='container' and args[-1]=='4'*64
    objects['network']['Containers']={}
    obj['State']=dict(Status='exited',Running=False,Pid=0,StartedAt='today')
    save()
elif action=='rm':
    audit('rm '+kind)
    assert obj and args[-1]==(obj['Name'] if kind=='volume' else obj['Id'])
    if case=='fail-cleanup': sys.exit(1)
    del objects[kind]
    save()
elif kind=='exec':
    assert '4'*64 in args
    if any(s.endswith('/psql') for s in args):
        audit('psql')
        assert all(a in args for a in ('-X','-w','ON_ERROR_STOP=1'))
        sql=args[args.index('-c')+1]
        assert sql.startswith('BEGIN READ ONLY') and sql.endswith('COMMIT;')
        assert "pg_catalog.pg_read_file('postmaster.pid', 0, 8192)" in sql
        assert 'extract(epoch from pg_postmaster_start_time()) * 1000000' in sql
        secret=pathlib.Path('pass').read_text().strip()
        assert all(secret not in a for a in args)
        host=args[args.index('-h')+1]
        if host=='/var/run/postgresql':
            assert args[1:3]==['--user','postgres']
            audit('private')
            if case=='between': (root/'system').write_text('444')
            if case=='offline-fail-stop' and not (root/'once').exists():
                (root/'once').touch()
            if case=='before-stop' and (root/'calls').read_text().count('private')==2:
                (root/'started').write_text('1235')
            if case=='denied': sys.exit(1)
            row=json.loads((root/'server').read_text())
            if case=='missing': del row['proof']
            if case=='truncated': row['proof']['pidfile_epoch_s']=None
            if case=='first-pid': row['proof']['pid']+=1
            if case=='first-line3': row['proof']['pidfile_epoch_s']+=1
            if case=='release-us' and (root/'calls').read_text().count('private')==2:
                row['proof']['start_epoch_us']+=1
            print(json.dumps(row),flush=True)
            if case=='first-line3': sys.exit(1)
        else:
            assert host=='/run/lab.socket' and '-i' in args and args[-2:]==['-f','-']
            assert 'PGREQUIREAUTH=scram-sha-256' in args and 'PGPASSFILE=/run/lab.pgpass' in args
            if case=='libpq':
                # Translate only the test mount namespace. Use the real client's
                # argv and the production Docker exec authentication settings.
                exe=(root/'psql').read_text()
                env=dict(args[i+1].split('=',1) for i,a in enumerate(args) if a=='--env')
                env['PGPASSFILE']=str(pathlib.Path('pgpass').absolute())
                argv=args[args.index('/usr/lib/postgresql/18/bin/psql')+1:]
                argv[argv.index('-h')+1]=str(pathlib.Path('socket').absolute())
                os.execve(exe,[exe]+argv,env)
            import socket
            sock=socket.socket(socket.AF_UNIX)
            sock.settimeout(4)
            sock.connect('socket/.s.PGSQL.5432')
            # Only the test peer speaks this marker protocol. N alone never
            # carries an authenticated response or an identity.
            sock.sendall(bytes([0,0,0,8,4,210,22,47]))
            if sock.recv(1)!=b'N': sys.exit(1)
            sock.sendall(b'test-client')
            line=sock.makefile().readline()
            if not line.startswith('verified '): sys.exit(1)
            audit('host')
            row=json.loads(line[9:])
            if case=='handoff-us' and (root/'calls').read_text().count('host')==2:
                row['proof']['start_epoch_us']+=1
            if (root/'pressure.toml').exists() and (root/'calls').read_text().count('host')==2:
                import fcntl
                # A blocking writer cannot complete: the client waits for the
                # relay and a full stdout pipe before reading the load script.
                for fd in [0,1]: fcntl.fcntl(fd,fcntl.F_SETPIPE_SZ,4096)
                print(json.dumps(row),flush=True)
                assert sys.stdin.readline()=='BEGIN;\n'
                sock.sendall(b'Q'*(192*1024))
                assert sock.makefile('rb').read(192*1024)==b'R'*(192*1024)
                sys.stdout.write('committed:'+'0'*(128*1024))
                sys.stdout.flush()
                size=0
                for line in sys.stdin:
                    size+=len(line)
                    if line.startswith("SELECT 'committed:"): break
                assert size>100000
                print('42',flush=True)
                assert sys.stdin.readline()=='VACUUM (ANALYZE) public.fixture;\n'
                audit('pressure-vacuum')
                sys.exit(3)
            print(json.dumps(row),flush=True)
            if sys.stdin.read()=='\\q\n': audit('handoff')
    elif args[-1]=='/proc/net/tcp': print(' 0: 00000000:1538 88888888:0000 01')
    elif case=='wait': print('waiting')
    elif case=='offline-fail-stop' and (root/'once').exists() and not (root/'skipped').exists():
        (root/'skipped').touch()
        sys.exit(1)
    elif case=='unproven': sys.exit(1)
    else:
        started=(root/'started').read_text() if (root/'started').exists() else '1234'
        print((root/'system').read_text()+'\n'+started+'\n1234567\n/usr/lib/postgresql/18/bin')
else:
    raise Exception(args[0])
"#;
