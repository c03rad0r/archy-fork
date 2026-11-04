"""Live root supervisor lease; pin source listeners through complete retirement."""
import array
import json
import os
import select
import socket
import struct
import time

from c01_network_owner import CONFIG,CONTROL,Policy,canonical,exact,protected_read,digest,process,require_main
from c01_endpoints import source_addresses


class NetworkLease:
    def __init__(self, manager_uid=None, runtime_uid=None):
        self.channel=socket.socket(socket.AF_UNIX,socket.SOCK_SEQPACKET|socket.SOCK_CLOEXEC)
        self.pidfd=None;self.listeners=[];self.policy=None;self.management=None;self.required_targets={}
        try:
            self.policy=Policy();self.policy_digest=self.policy.sha
            policy=self.policy.value
            if manager_uid is not None:
                route=self.policy.routes.get('management')
                if route is None or route['target_uid']!=manager_uid:raise ValueError('network manager appointment')
            if runtime_uid is not None and any(r['target_uid']!=runtime_uid for r in policy['routes'] if r['target']=='runtime'):
                raise ValueError('network runtime appointment')
            self.channel.settimeout(3);self.channel.connect(str(CONTROL))
            pid,uid,gid=struct.unpack('3i',self.channel.getsockopt(socket.SOL_SOCKET,socket.SO_PEERCRED,12))
            if (uid,gid)!=(0,0) or process(pid)['group']!='/system.slice/archipelago-c01-network.service':raise PermissionError('network owner identity')
            self.owner= require_main(pid,'archipelago-c01-network.service','/system.slice/archipelago-c01-network.service')
            self.pidfd=self.channel.getsockopt(socket.SOL_SOCKET,77);os.set_inheritable(self.pidfd,False)
            request={'method':'lease','policy_sha256':self.policy_digest,'nonce':os.urandom(32).hex()}
            self.expiry=0;self.start_deadline=time.clock_gettime_ns(time.CLOCK_BOOTTIME)+3_000_000_000
            self.channel.sendall(canonical(request))
            raw,anc,flags,_=self.channel.recvmsg(8193,socket.CMSG_SPACE(64*4),socket.MSG_CMSG_CLOEXEC)
            unexpected=False
            for level,kind,data in anc:
                if (level,kind)==(socket.SOL_SOCKET,socket.SCM_RIGHTS):
                    fds=array.array('i');fds.frombytes(data[:len(data)-len(data)%4]);self.listeners.extend(fds)
                else:unexpected=True
            routes=[(route,address) for route in policy['routes'] for address in source_addresses(route)]
            if unexpected or flags & ~socket.MSG_CMSG_CLOEXEC or len(raw)>8192 or json.loads(raw,object_pairs_hook=exact)!=request or len(self.listeners)!=len(routes):raise ValueError('network lease binding/rights')
            for fd,(route,address) in zip(self.listeners,routes):
                with socket.socket(fileno=os.dup(fd)) as listener:
                    kind=socket.SOCK_STREAM if route['protocol']=='tcp' else socket.SOCK_DGRAM
                    if listener.getsockopt(socket.SOL_SOCKET,socket.SO_TYPE)!=kind or listener.getsockname()!=(address,route['port']):raise ValueError('network listener capability')
                    with self.policy.socket(route['source'],kind) as probe:
                        if listener.getsockopt(socket.SOL_SOCKET,71,8)!=probe.getsockopt(socket.SOL_SOCKET,71,8):raise ValueError('network source namespace')
                    if kind==socket.SOCK_STREAM and not listener.getsockopt(socket.SOL_SOCKET,socket.SO_ACCEPTCONN):raise ValueError('network ingress not listening')
            self.channel.setblocking(False);self.check()
        except BaseException:self.close();raise
    def check(self):
        if self.pidfd is None or select.select([self.pidfd],[],[],0)[0]:raise ValueError('network capability lifetime lost')
        for _ in range(16):
            if not select.select([self.channel],[],[],0)[0]:break
            raw,anc,flags,_=self.channel.recvmsg(257,0)
            if anc or flags or not 0<len(raw)<=256:raise ValueError('network renewal framing/lifetime lost')
            value=json.loads(raw,object_pairs_hook=exact)
            if set(value)!={'alive_until_boottime_ns'}:raise ValueError('network renewal schema')
            expiry=value['alive_until_boottime_ns']
            if type(expiry) is not int or expiry<self.expiry:raise ValueError('network renewal regressed')
            self.expiry=expiry
        stamp=time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        if self.expiry:
            if not stamp<self.expiry<=stamp+3_000_000_000:raise ValueError('network owner progress expired')
        elif stamp>=self.start_deadline:raise ValueError('network initial progress absent')
        if process(self.owner['pid'])!=self.owner:raise ValueError('network owner identity changed')
        self.policy.check()
        for name,(pidfd,expected) in self.required_targets.items():
            if select.select([pidfd],[],[],0)[0] or canonical(process(expected['pid']))!=canonical(expected):
                raise ValueError('required network producer lifetime lost: '+name)
    def require_targets(self,names):
        for name in names:
            if name not in self.policy.routes:raise ValueError('required named route absent')
            if name in self.required_targets:continue
            status=self.request({'method':'inspect','name':name})
            if set(status)!={'policy_sha256','name','generation','producer'} or status['name']!=name:
                raise ValueError('required named producer reply binding')
            producer=status.get('producer')
            if type(producer) is not dict or type(producer.get('pid')) is not int:raise ValueError('required named producer absent')
            fd=os.pidfd_open(producer['pid'])
            try:
                if select.select([fd],[],[],0)[0] or canonical(process(producer['pid']))!=canonical(producer):
                    raise ValueError('required named producer changed')
                self.required_targets[name]=(fd,producer)
            except BaseException:os.close(fd);raise
        self.check()
    def request(self, body):
        self.check()
        with socket.socket(socket.AF_UNIX,socket.SOCK_SEQPACKET|socket.SOCK_CLOEXEC) as channel:
            channel.settimeout(3);channel.connect(str(CONTROL))
            if struct.unpack('3i',channel.getsockopt(socket.SOL_SOCKET,socket.SO_PEERCRED,12))!=(self.owner['pid'],0,0):raise ValueError('network owner replaced')
            channel.sendall(canonical({'policy_sha256':self.policy_digest,**body}))
            raw,anc,flags,_=channel.recvmsg(8193,0)
            if anc or flags or not 0<len(raw)<=8192:raise ValueError('network reply framing')
            reply=json.loads(raw,object_pairs_hook=exact)
            if reply.get('policy_sha256')!=self.policy_digest:raise ValueError('network reply policy')
        self.check()
        return reply
    def register_management(self, pid, fd):
        if self.management is not None:raise ValueError('management already registered')
        status=self.request({'method':'inspect','name':'management'})
        if status.get('producer') is not None:raise ValueError('previous management producer active')
        reply=self.request({'method':'register','name':'management','pid':pid,'fd':fd,'previous':status['generation']})
        if set(reply)!={'registered','policy_sha256','generation'} or reply['registered']!='management':raise ValueError('management registration reply')
        self.management=reply['generation']
    def close(self):
        self.channel.close()
        for fd,_ in self.required_targets.values():os.close(fd)
        self.required_targets={}
        for fd in self.listeners:os.close(fd)
        self.listeners=[]
        if self.pidfd is not None:os.close(self.pidfd);self.pidfd=None
        if self.policy is not None:self.policy.close();self.policy=None
