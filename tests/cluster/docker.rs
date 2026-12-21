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
    mounts=[dict(Type='volume',Name=name+'-data',Destination='/var/lib/postgresql',RW=True)]+[dict(Type='bind',Source=str(pathlib.Path(f).absolute()),Destination='/run/lab.'+f,RW=False) for f in ('pass','pgpass')]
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
    if case=='fail-stop': sys.exit(1)
    assert kind=='container' and args[-1]=='4'*64
    objects['network']['Containers']={}
    obj['State']=dict(Status='exited',Running=False,Pid=0)
    save()
elif action=='rm':
    assert obj and args[-1]==(obj['Name'] if kind=='volume' else obj['Id'])
    if case=='fail-cleanup': sys.exit(1)
    del objects[kind]
    save()
elif kind=='exec':
    assert '4'*64 in args
    if any(s.endswith('/psql') for s in args):
        assert all(a in args for a in ('-X','-w','ON_ERROR_STOP=1'))
        assert 'BEGIN READ ONLY' in args[-1]
        print((root/'server').read_text())
    elif args[-1]=='/proc/net/tcp': print(' 0: 00000000:1538 88888888:0000 01')
    elif case=='wait': print('waiting')
    else: print((root/'system').read_text()+'\n1234\n1234567\n/usr/lib/postgresql/18/bin')
else:
    raise Exception(args[0])
"#;
