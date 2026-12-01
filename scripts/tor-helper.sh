#!/bin/bash
# tor-helper.sh — Privileged Tor operations for the Archipelago backend.
# Runs as root via systemd (archipelago-tor-helper.service), triggered by
# a path unit watching /var/lib/archipelago/tor-config/tor-action.
#
# The backend writes a JSON action file, the path unit triggers this script.
# This avoids calling sudo from within a NoNewPrivileges=yes service.
set -euo pipefail

ACTION_FILE="/var/lib/archipelago/tor-config/tor-action"
TORRC_STAGED="/var/lib/archipelago/tor-config/torrc.staged"
RESULT_FILE="/var/lib/archipelago/tor-config/tor-result"
HOSTNAMES_DIR="/var/lib/archipelago/tor-hostnames"

log() { echo "[tor-helper] $*"; }

write_result() {
  echo "$1" > "$RESULT_FILE"
  chown archipelago:archipelago "$RESULT_FILE" 2>/dev/null || true
}

sync_hostnames() {
  mkdir -p "$HOSTNAMES_DIR"
  # Clear stale copies first
  rm -f "$HOSTNAMES_DIR"/* 2>/dev/null || true
  # Prefer /var/lib/tor (system Tor, authoritative) over /var/lib/archipelago/tor
  # Only copy from secondary if not already found in primary
  for base in /var/lib/tor /var/lib/archipelago/tor; do
    for dir in "$base"/hidden_service_*; do
      [ -d "$dir" ] || continue
      svc=$(basename "$dir" | sed 's/^hidden_service_//')
      echo "$svc" | grep -q '_old_' && continue
      # Skip if already synced from a higher-priority location
      [ -f "${HOSTNAMES_DIR}/${svc}" ] && continue
      if [ -f "$dir/hostname" ]; then
        cp "$dir/hostname" "${HOSTNAMES_DIR}/${svc}"
        log "Synced hostname: $svc ($base)"
      fi
    done
  done
  chown -R archipelago:archipelago "$HOSTNAMES_DIR" 2>/dev/null || true
}

# ─── Main ─────────────────────────────────────────────────────────

if [ ! -f "$ACTION_FILE" ]; then
  log "No action file found"
  exit 0
fi

ACTION=$(cat "$ACTION_FILE")
rm -f "$ACTION_FILE"

ACTION_TYPE=$(echo "$ACTION" | python3 -c "import sys,json; print(json.load(sys.stdin).get('action',''))" 2>/dev/null || echo "")

# Restart the daemon that actually serves, and report whether it really came up.
#
# Why the dashboard's "Restart Tor" button did nothing on 2026-08-09, in order
# of importance — note it was NOT wrong-unit targeting: `systemctl restart tor`
# does propagate to tor@default (measured on austin-sapien, MainPID changed).
#
#   1. RESET-FAILED WAS MISSING. Once tor@default has failed enough times
#      systemd latches "Start request repeated too quickly" and refuses to start
#      it at all; a plain restart is then a no-op no matter which unit you name.
#      All three broken nodes were in exactly that state.
#   2. THE RESULT WAS ALWAYS {"ok":true}. This branch waited up to 30s for SOCKS
#      and then ignored the outcome; the `restart` branch slept 3s and claimed
#      success. So the UI reported "restarted" over a dead daemon.
#   3. The underlying torrc was unbindable, so every restart failed anyway —
#      fixed separately in the torrc generator.
#
# tor@default is targeted explicitly because it is the unit that carries the
# state worth resetting; single-instance installs have only `tor`, hence the
# detection and fallback.
#
# Returns 0 only when SOCKS answers. Callers must not report success without it.
restart_tor_daemon() {
  local unit=tor
  if systemctl list-unit-files 'tor@*.service' 2>/dev/null | grep -q 'tor@'; then
    unit=tor@default
  fi
  systemctl reset-failed "$unit" 2>/dev/null || true
  if ! systemctl restart "$unit" 2>/dev/null; then
    if [ "$unit" != tor ]; then
      log "restart of $unit failed — falling back to tor.service"
      systemctl reset-failed tor 2>/dev/null || true
      systemctl restart tor 2>/dev/null || true
    fi
  fi
  log "Restarted $unit"

  local i
  for i in $(seq 1 30); do
    if timeout 1 bash -c 'echo > /dev/tcp/127.0.0.1/9050' 2>/dev/null; then
      log "Tor SOCKS answering after ${i}s"
      return 0
    fi
    sleep 1
  done
  log "ERROR: Tor SOCKS not answering 30s after restarting $unit"
  return 1
}

case "$ACTION_TYPE" in
  retire-app-route)
    if /usr/bin/python3 -I - "$ACTION" <<'PY'
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import stat
import subprocess
import sys
import tempfile

request = json.loads(sys.argv[1])
name = request["name"]
if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,63}", name) or name == "archipelago":
    raise ValueError("invalid app route")
directory = Path("/etc/tor")
path = directory / "torrc"
if directory.lstat().st_uid != 0 or directory.is_symlink() or directory.stat().st_mode & 0o022:
    raise ValueError("unsafe Tor configuration directory")

def read_live():
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as f:
        st = os.fstat(f.fileno())
        if (not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_mode & 0o7022
                or st.st_uid not in (0, pwd.getpwnam("debian-tor").pw_uid)):
            raise ValueError("unsafe live Tor configuration")
        raw = f.read(65537)
        if len(raw) > 65536: raise ValueError("Tor configuration exceeds size limit")
        return raw, st

original, meta = read_live()
def digest(raw): return hashlib.sha256(raw).hexdigest()
if digest(original) != request["original_sha256"]:
    raise ValueError("live Tor routes have changed")
lines = original.decode("utf-8").splitlines(keepends=True)
marker = "# Archipelago app route " + name
marks = [i for i,s in enumerate(lines) if s.startswith(marker+" ")]
service_dir = re.compile(r"HiddenServiceDir\s+\S+/hidden_service_" + re.escape(name) + r"/?", re.I)
dirs = [i for i,s in enumerate(lines) if service_dir.fullmatch(s.strip())]
if not marks and not dirs:
    updated = original
else:
    if len(marks) != 1 or dirs != [marks[0]+1]: raise ValueError("ambiguous or unmarked Tor route")
    start = marks[0]
    end = start+2
    while end<len(lines) and lines[end].strip():
        row = re.fullmatch(r"HiddenServicePort ([0-9]+) 127\.0\.0\.[12]:([0-9]+)", lines[end].strip())
        if not row or not all(0<int(p)<=65535 for p in row.groups()):
            raise ValueError("custom directive in app route")
        end+=1
    if end==start+2: raise ValueError("missing Tor route ports")
    fingerprint = digest("".join(lines[start+1:end]).rstrip("\n").encode())
    if lines[start].rstrip() != marker + " " + fingerprint:
        raise ValueError("installer-marked Tor route has been edited")
    for line in lines[end:]:
        words=line.strip().split()
        key=words[0].lower() if words else ""
        if key=="hiddenservicedir": break
        if key.startswith("hiddenservice"): raise ValueError("extended Tor service")
    if end < len(lines):
        end += 1
    elif start > 0 and lines[start-1] == "\n":
        start -= 1
    updated="".join(lines[:start]+lines[end:]).encode()
if digest(updated) != request["updated_sha256"]: raise ValueError("Tor retirement candidate differs")

def replace(expected, raw):
    fd, candidate = tempfile.mkstemp(dir=directory, prefix=".managed-route-")
    try:
        with os.fdopen(fd, "wb") as f:
            os.fchown(f.fileno(),meta.st_uid,meta.st_gid)
            os.fchmod(f.fileno(),stat.S_IMODE(meta.st_mode))
            f.write(raw)
            f.flush()
            os.fsync(f.fileno())
        subprocess.run(["/usr/sbin/runuser","-u","debian-tor","--","/usr/sbin/tor","--verify-config","-f",candidate], check=True, timeout=20)
        if read_live()[0] != expected: raise ValueError("Tor configuration changed during retirement")
        os.replace(candidate,path)
        parent=os.open(directory,os.O_DIRECTORY|os.O_RDONLY)
        try: os.fsync(parent)
        finally: os.close(parent)
    finally:
        Path(candidate).unlink(missing_ok=True)

unit = "tor@default.service"
if subprocess.run(["systemctl","show","-p","LoadState","--value",unit],capture_output=True,text=True,check=True).stdout.strip()=="not-found":
    unit = "tor.service"
active = subprocess.run(["systemctl","is-active","--quiet",unit]).returncode==0
if original != updated: replace(original,updated)
if active:
    try:
        subprocess.run(["systemctl","reload",unit],check=True,timeout=25)
        subprocess.run(["systemctl","is-active","--quiet",unit],check=True,timeout=5)
    except Exception:
        if original != updated:
            replace(updated,original)
            subprocess.run(["systemctl","reload",unit],check=True,timeout=25)
        raise
PY
    then
      write_result '{"ok":true}'
    else
      write_result '{"ok":false,"error":"Could not retire the managed Tor route; inspect tor-helper journal"}'
      exit 1
    fi
    ;;

  write-torrc-and-restart)
    if [ ! -f "$TORRC_STAGED" ]; then
      log "ERROR: No staged torrc at $TORRC_STAGED"
      write_result '{"ok":false,"error":"No staged torrc"}'
      exit 1
    fi
    cp "$TORRC_STAGED" /etc/tor/torrc
    chown debian-tor:debian-tor /etc/tor/torrc 2>/dev/null || true
    log "torrc updated from staged file"

    if restart_tor_daemon; then
      sync_hostnames
      write_result '{"ok":true}'
    else
      # Never claim success on a dead daemon: the caller surfaces this straight
      # to the operator, and a false "restarted" is how an outage stays hidden.
      sync_hostnames
      write_result '{"ok":false,"error":"Tor restarted but SOCKS never came up on 127.0.0.1:9050 — check journalctl -u tor@default"}'
      exit 1
    fi
    ;;

  restart)
    if restart_tor_daemon; then
      sync_hostnames
      write_result '{"ok":true}'
    else
      sync_hostnames
      write_result '{"ok":false,"error":"Tor restarted but SOCKS never came up on 127.0.0.1:9050 — check journalctl -u tor@default"}'
      exit 1
    fi
    ;;

  delete-service)
    NAME=$(echo "$ACTION" | python3 -c "import sys,json; print(json.load(sys.stdin).get('name',''))" 2>/dev/null || echo "")
    if [ -z "$NAME" ]; then
      write_result '{"ok":false,"error":"Missing service name"}'
      exit 1
    fi
    if ! echo "$NAME" | grep -qE '^[a-zA-Z0-9_-]+$'; then
      write_result '{"ok":false,"error":"Invalid service name"}'
      exit 1
    fi
    rm -rf "/var/lib/tor/hidden_service_${NAME}" 2>/dev/null || true
    rm -rf "/var/lib/archipelago/tor/hidden_service_${NAME}" 2>/dev/null || true
    rm -f "${HOSTNAMES_DIR}/${NAME}" 2>/dev/null || true
    log "Deleted hidden service: $NAME"
    write_result '{"ok":true}'
    ;;

  rename-service)
    NAME=$(echo "$ACTION" | python3 -c "import sys,json; print(json.load(sys.stdin).get('name',''))" 2>/dev/null || echo "")
    TIMESTAMP=$(echo "$ACTION" | python3 -c "import sys,json; print(json.load(sys.stdin).get('timestamp',''))" 2>/dev/null || echo "")
    if [ -z "$NAME" ] || [ -z "$TIMESTAMP" ]; then
      write_result '{"ok":false,"error":"Missing service name or timestamp"}'
      exit 1
    fi
    if ! echo "$NAME" | grep -qE '^[a-zA-Z0-9_-]+$'; then
      write_result '{"ok":false,"error":"Invalid service name"}'
      exit 1
    fi
    if ! echo "$TIMESTAMP" | grep -qE '^[0-9]+$'; then
      write_result '{"ok":false,"error":"Invalid timestamp"}'
      exit 1
    fi
    OLD_SUFFIX="${NAME}_old_${TIMESTAMP}"
    for base in /var/lib/tor /var/lib/archipelago/tor; do
      SRC="${base}/hidden_service_${NAME}"
      DST="${base}/hidden_service_${OLD_SUFFIX}"
      if [ -d "$SRC" ]; then
        mv "$SRC" "$DST"
        log "Renamed $SRC -> $DST"
      fi
    done
    rm -f "${HOSTNAMES_DIR}/${NAME}" 2>/dev/null || true
    write_result '{"ok":true}'
    ;;

  sync-hostnames)
    sync_hostnames
    write_result '{"ok":true}'
    ;;

  poweroff)
    # Schedule through PID1 so normal graceful service/container stops run.
    # The short delay leaves time for the request acknowledgement to arrive.
    if systemctl --no-ask-password --when=+5s poweroff; then
      write_result '{"ok":true,"shutdown_requested":true}'
      log "System shutdown requested"
    else
      write_result '{"ok":false,"error":"System shutdown request failed"}'
      exit 1
    fi
    ;;

  reboot)
    write_result '{"ok":true}'
    log "System reboot initiated"
    sleep 1
    systemctl reboot
    ;;

  *)
    log "Unknown action: $ACTION_TYPE"
    write_result '{"ok":false,"error":"Unknown action"}'
    exit 1
    ;;
esac
