#!/usr/bin/python3 -I
"""Single-use NTS recovery handoff for the protected C01 supervisor.

The root supervisor calls prepare() BEFORE starting the authority's challenge
exchange. Its dedicated child permanently drops to the authority's administrative
UID, creates the admin endpoint under that identity, then calls send_once().
Only an inherited in-memory observation is accepted; there is no saved-report,
JSON-input, command-line or raw-clock recovery path.

PlatformQualification is supervisor-supplied evidence, not something this module
can manufacture from a current clock read. The supervisor must qualify the actual
platform's suspend/clock behavior, protect this code and its policy, pin the child
executables, exclude old writers and own both processes for their whole lifetime.
This module does not install those controls or assert installed acceptance.
"""
from dataclasses import dataclass
import ctypes
import json
import os
from pathlib import Path
import select
import socket
import struct
import time

import c01_nts as nts

NANO = 1_000_000_000
IO_BUDGET_NS = 2 * NANO
PACKET_BYTES = 8192


@dataclass(frozen=True)
class Peer:
    pid: int
    uid: int
    gid: int


@dataclass(frozen=True)
class PlatformQualification:
    # Exact platform and evidence identity, supplied by protected provisioning.
    kernel_release: str
    clocksource: str
    evidence_sha256: str
    max_bracket_ns: int
    max_observation_error_ns: int
    max_elapsed_error_ppb: int

    def validate(self):
        nts.require(self.kernel_release == os.uname().release and
                    self.clocksource == clocksource(), 'recovery platform qualification mismatch')
        nts.require(type(self.evidence_sha256) is str and len(self.evidence_sha256) == 64 and
                    all(c in '0123456789abcdef' for c in self.evidence_sha256) and
                    self.evidence_sha256 != '0' * 64, 'missing platform qualification evidence')
        for value in (self.max_bracket_ns, self.max_observation_error_ns):
            nts.require(type(value) is int and 0 < value <= (2 ** 64 - 1) * NANO,
                        'invalid platform qualification bound')
        nts.require(type(self.max_elapsed_error_ppb) is int and
                    0 <= self.max_elapsed_error_ppb <= 2 ** 64 - 1,
                    'invalid qualified elapsed-time error bound')


def clocksource():
    return Path('/sys/devices/system/clocksource/clocksource0/current_clocksource').read_text().strip()


def boot_id():
    value = Path('/proc/sys/kernel/random/boot_id').read_text().strip().replace('-', '')
    nts.require(len(value) == 32 and all(c in '0123456789abcdef' for c in value) and
                value != '0' * 32, 'invalid recovery boot identity')
    return value


def duration(nanos):
    nts.require(type(nanos) is int and 0 <= nanos <= (2 ** 64 - 1) * NANO,
                'invalid recovery duration')
    return {'secs': nanos // NANO, 'nanos': nanos % NANO}


def binding_bytes(binding):
    nts.require(type(binding) is dict and set(binding) ==
                {'local_identity', 'incarnation', 'reader_schema', 'writer_schema'},
                'invalid recovery binding fields')
    for name in ('local_identity', 'incarnation'):
        value = binding[name]
        nts.require(type(value) is list and len(value) == 32 and
                    all(type(n) is int and 0 <= n <= 255 for n in value) and any(value),
                    'invalid recovery identity/incarnation')
    nts.require(type(binding['reader_schema']) is int and binding['reader_schema'] == 2 and
                type(binding['writer_schema']) is int and binding['writer_schema'] == 2,
                'unsupported recovery schema')
    # Freeze the supervisor input; later mutations of its dict cannot change it.
    return json.dumps(binding, separators=(',', ':'), sort_keys=True).encode('ascii')


def check_peer(channel, peer):
    nts.require(type(peer.pid) is int and peer.pid > 1 and peer.pid != os.getpid() and
                type(peer.uid) is int and peer.uid > 0 and
                type(peer.gid) is int and peer.gid > 0, 'invalid authority peer')
    nts.require(channel.family == socket.AF_UNIX and
                channel.getsockopt(socket.SOL_SOCKET, socket.SO_TYPE) == socket.SOCK_SEQPACKET,
                'recovery requires a Unix packet capability')
    actual = struct.unpack('3i', channel.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    nts.require(actual == (peer.pid, peer.uid, peer.gid), 'recovery authority peer mismatch')


def check_administrator(parent, peer):
    uid, gid = os.geteuid(), os.getegid()
    nts.require(uid != 0 and gid != 0 and os.getresuid() == (uid, uid, uid) and
                os.getresgid() == (gid, gid, gid) and set(os.getgroups()) <= {gid},
                'recovery administrator must permanently drop privileges')
    nts.require(peer.uid == uid and peer.gid == gid, 'recovery administrator principal mismatch')
    status = dict(line.split(':', 1) for line in Path('/proc/self/status').read_text().splitlines() if ':' in line)
    nts.require(status['NoNewPrivs'].strip() == '1' and
                all(int(status[name], 16) == 0 for name in ('CapEff', 'CapPrm', 'CapInh', 'CapAmb')),
                'recovery administrator retains elevation')
    nts.require(os.getppid() == parent and parent > 1, 'recovery supervisor is no longer the parent')
    parent_status = dict(line.split(':', 1) for line in Path(f'/proc/{parent}/status').read_text().splitlines() if ':' in line)
    nts.require(set(map(int, parent_status['Uid'].split())) == {0} and
                set(map(int, parent_status['Gid'].split())) == {0}, 'recovery supervisor is not root')
    # No process inspection of the inherited approval after privilege dropping.
    nts.require(ctypes.CDLL(None, use_errno=True).prctl(4, 0, 0, 0, 0) == 0,
                'recovery administrator inspection exclusion failed')


def wait_ready(channel, event, deadline):
    poller = select.poll()
    poller.register(channel, event)
    # A BOOTTIME deadline includes suspend; poll itself may use another clock.
    for _ in range(64):
        remaining = deadline - time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        nts.require(remaining > 0, 'recovery challenge deadline expired')
        ready = poller.poll(min(50, max(1, (remaining + 999_999) // 1_000_000)))
        nts.require(time.clock_gettime_ns(time.CLOCK_BOOTTIME) < deadline,
                    'recovery challenge deadline expired')
        if ready:
            nts.require(ready[0][1] & event and not ready[0][1] & (select.POLLERR | select.POLLNVAL),
                        'recovery challenge channel unavailable')
            return
    raise nts.Unavailable('recovery challenge wait exhausted')


class PreparedRecovery:
    """One launch's root-collected observation, inherited only by its admin child."""
    __slots__ = ('_observation', '_binding', '_qualification', '_domain', '_parent', '_used')

    def __init__(self, observation, binding, qualification, domain):
        self._observation = observation
        self._binding = binding
        self._qualification = qualification
        self._domain = domain
        self._parent = os.getpid()
        self._used = False

    def __reduce_ex__(self, protocol):
        raise TypeError('recovery approval must not be serialized')

    def send_once(self, channel, peer):
        """Send once and close. Delivery is not proof of authority acceptance."""
        # Failure, timeout, malformed challenge and uncertain send consume it too.
        try:
            nts.require(not self._used, 'recovery approval already consumed')
            self._used = True
            check_administrator(self._parent, peer)
            check_peer(channel, peer)
            self._qualification.validate()
            observation = self._observation
            deadline = observation.collected_at_ns + IO_BUDGET_NS
            nts.require(boot_id() == observation.boot_id and
                        observation.collected_at_ns <= time.clock_gettime_ns(time.CLOCK_BOOTTIME) < deadline,
                        'recovery observation is stale or from another boot')
            wait_ready(channel, select.POLLIN, deadline)
            challenge, ancillary, flags, _ = channel.recvmsg(32, 0, socket.MSG_DONTWAIT)
            nts.require(len(challenge) == 32 and not ancillary and not flags,
                        'invalid recovery challenge packet')
            # Keep the original authenticated UTC/BOOTTIME mapping. No raw-wall
            # substitution, watermark clamping or age-based reanchoring.
            packet = json.dumps({'version': 4, 'binding': json.loads(self._binding),
                'challenge': list(challenge), 'recovery': {
                    'domain': list(self._domain), 'boot_id': list(bytes.fromhex(observation.boot_id)),
                    'wall': duration(observation.utc_ns),
                    'monotonic': duration(observation.boottime_ns),
                    'max_bracket': duration(self._qualification.max_bracket_ns),
                    # collect() already includes its complete sampling span in
                    # this error. Retain it plus the measured elapsed-time model.
                    'uncertainty': duration(observation.observation_error_ns),
                    'max_elapsed_error_ppb': self._qualification.max_elapsed_error_ppb,
                }}, separators=(',', ':')).encode('ascii')
            nts.require(len(packet) <= PACKET_BYTES, 'oversized recovery authorization')
            wait_ready(channel, select.POLLOUT, deadline)
            nts.require(boot_id() == observation.boot_id, 'recovery boot changed before send')
            nts.require(time.clock_gettime_ns(time.CLOCK_BOOTTIME) < deadline,
                        'recovery challenge deadline expired')
            sent = channel.send(packet, socket.MSG_DONTWAIT | socket.MSG_NOSIGNAL)
            nts.require(sent == len(packet) and time.clock_gettime_ns(time.CLOCK_BOOTTIME) < deadline,
                        'recovery authorization delivery uncertain')
        finally:
            channel.close()


def prepare(policy, qualification, binding, domain):
    """Root-only live collection before launch; no deserialization/fallback input.

    domain is the independently qualified supervisor's clock incarnation, not a
    process ID, caller-selected request field, or a random domain generated here.
    A successful return does not attest old-writer exclusion or authorize launch.
    """
    nts.require(os.getresuid() == (0, 0, 0) and os.getresgid() == (0, 0, 0),
                'recovery preparation requires the root supervisor')
    qualification.validate()
    encoded = binding_bytes(binding)
    nts.require(type(domain) is bytes and len(domain) == 16 and any(domain),
                'missing qualified recovery domain')
    observation = nts.collect(policy)
    qualification.validate()
    nts.require(observation.boot_id == boot_id() and
                0 <= observation.sampling_bracket_ns <= qualification.max_bracket_ns and
                0 <= observation.observation_error_ns <= qualification.max_observation_error_ns and
                observation.collected_at_ns == observation.boottime_ns + observation.sampling_bracket_ns,
                'NTS observation exceeds platform qualification')
    duration(observation.utc_ns)
    duration(observation.boottime_ns)
    return PreparedRecovery(observation, encoded, qualification, domain)
