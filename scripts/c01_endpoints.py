"""Finite native loopback interfaces. A URL override is never rewritten here.

The table is an interface inventory, not evidence a service is installed/ready.
App-port policies additionally require a root-qualified manifest projection.
"""
NATIVE = {
    'management': ('host', 'managed', 'tcp', 5678),
    'kiosk-http': ('runtime', 'host', 'tcp', 80),
    'kiosk-https': ('runtime', 'host', 'tcp', 443),
    'bitcoin-rpc': ('managed', 'runtime', 'tcp', 8332),
    'lnd-rest': ('managed', 'runtime', 'tcp', 18080),
    'lnd-grpc': ('managed', 'runtime', 'tcp', 10009),
    'dwn': ('managed', 'runtime', 'tcp', 3100),
    'tor-socks': ('managed', 'host', 'tcp', 9050),
    'fips-dns': ('managed', 'host', 'udp', 5354),
    'indeehub': ('managed', 'runtime', 'tcp', 7778),
    'ollama': ('managed', 'runtime', 'tcp', 11434),
    'routstr': ('managed', 'runtime', 'tcp', 8200),
    'fedimint': ('managed', 'runtime', 'tcp', 8175),
    'searxng': ('managed', 'runtime', 'tcp', 8888),
}
NATIVE_APPS={'bitcoin-rpc':{'bitcoin-core','bitcoin-knots'},'lnd-rest':{'lnd'},'lnd-grpc':{'lnd'},
    'dwn':{'dwn'},'indeehub':{'indeedhub-api'},'ollama':{'ollama'},'routstr':{'routstr'},
    'fedimint':{'fedimint'},'searxng':{'searxng'}}


def source_addresses(route):
    return route.get('source_addresses',['127.0.0.1'])


def target_address(route):
    return route.get('target_address','127.0.0.1')


def validate_route(route, manifests, runtime=None, address_version=1):
    import re
    fields={'name','source','target','protocol','port','app_id','projection_sha256','target_cgroup','target_uid'}
    if address_version==3:fields.update(('source_addresses','target_address'))
    elif address_version!=1:raise ValueError('endpoint address schema version')
    if type(route) is not dict or set(route)!=fields:
        raise ValueError('endpoint exact fields')
    name=route['name']
    if address_version==3:
        addresses=route['source_addresses']
        allowed=('127.0.0.1','127.0.0.2')
        if (type(addresses) is not list or not 1<=len(addresses)<=2 or
            any(type(a) is not str or a not in allowed for a in addresses) or len(set(addresses))!=len(addresses) or
            type(route['target_address']) is not str or route['target_address'] not in allowed):
            raise ValueError('only explicitly appointed local loopback addresses are supported')
        if name in NATIVE and addresses!=['127.0.0.1']:
            raise ValueError('native client interface address changed')
        if route['target']!='runtime' and route['target_address']!='127.0.0.1':
            raise ValueError('host/management native endpoint address changed')
    if name in NATIVE:
        if tuple(route[k] for k in ('source','target','protocol','port'))!=NATIVE[name]:
            raise ValueError('native endpoint interface changed')
        if name in NATIVE_APPS and route['app_id'] not in NATIVE_APPS[name]:raise ValueError('native endpoint application differs')
    else:
        if not re.fullmatch(r'app/[a-z0-9][a-z0-9-]{0,63}/(?:tcp|udp)/[0-9]{1,5}/(?:host|managed)',name):
            raise ValueError('unknown endpoint name')
        _,app,protocol,port,source=name.split('/')
        if (route['app_id'],route['protocol'],route['port'],route['source'],route['target'])!=(app,protocol,int(port),source,'runtime'):
            raise ValueError('manifest endpoint identity')
    if type(route['port']) is not int or not 1<=route['port']<=65535 or type(route['target_uid']) is not int or route['target_uid']<0:
        raise ValueError('endpoint numeric bounds')
    kiosk_web = name in ('kiosk-http', 'kiosk-https')
    if route['source']==route['target'] or (route['source'] not in ('host','managed') and not kiosk_web) or route['target'] not in ('host','managed','runtime'):
        raise ValueError('endpoint realm')
    if kiosk_web:
        if runtime is None or route['target_uid'] != 0 or route['target_cgroup'] != '/system.slice/nginx.service':
            raise ValueError('kiosk web requires appointed runtime and root nginx producer')
    if route['target']=='runtime':
        doc=manifests.get(route['projection_sha256'])
        if not doc or doc['app_id']!=route['app_id'] or [route['protocol'],route['port']] not in doc['loopback_ports']:
            raise ValueError('endpoint not in qualified manifest/config projection')
        if runtime is None or route['target_uid']!=runtime['runtime_uid'] or not route['target_cgroup'].startswith(runtime['user_cgroup'].rstrip('/')+'/'):
            raise ValueError('runtime endpoint principal/hierarchy')
        if route['target_cgroup'] != doc['target_cgroup']:
            raise ValueError('runtime endpoint differs from qualified producer')
    elif route['app_id'] is not None or route['projection_sha256'] is not None:
        raise ValueError('non-runtime route has application projection')
    elif route['name']=='management':
        if route['target_cgroup']!='/system.slice/archipelago.service/c01-application' or route['target_uid']==0:
            raise ValueError('management listener appointment')
    elif not route['target_cgroup'].startswith('/system.slice/'):
        raise ValueError('host service hierarchy')
    if name=='tor-socks' and route['target_cgroup'].split('/')[-1] not in ('tor.service','tor@default.service'):
        raise ValueError('Tor service identity')
    if name=='fips-dns' and route['target_cgroup']!='/system.slice/archipelago-fips.service':raise ValueError('FIPS service identity')
    if not re.fullmatch(r'/[A-Za-z0-9_.@/-]{1,240}',route['target_cgroup']) or '..' in route['target_cgroup'].split('/'):
        raise ValueError('endpoint cgroup path')
    return route
