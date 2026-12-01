#!/bin/bash
# Create this device's own TLS keypair and SSH host keys on first boot.
#
# ── FAIL CLOSED — read this before changing anything below (audit F-03) ──
#
# The rootfs tar is byte-identical on every node flashed from one ISO, and the
# ISO is a published artefact. It therefore no longer carries any identity
# material: the rootfs Dockerfile in STEP 1 of this builder strips the SSH
# host keys, the TLS keypair and machine-id out of the shared image. THIS
# SCRIPT IS THE ONLY THING THAT CREATES THEM. That is deliberate.
#
# SINGLE PRODUCER. gen_tls() below is the only code anywhere in the ISO build
# that creates /etc/archipelago/ssl/archipelago.{key,crt}; gen_ssh() is the only
# code that creates /etc/ssh/ssh_host_*. The Dockerfile no longer bakes a
# keypair and the installer's old "ensure SSL cert exists" fallback is gone.
# That is the actual lesson of F-03: the bug was never "a second attempt to
# create a key exists", it was that failure was silent and the marker lied
# about it. A second producer is dangerous precisely because it has its own
# accounting — its own idea of success, its own (absent) retry policy, its own
# (absent) failure record. One producer means one place that can fail, one
# place that retries, one place that reports.
#
# FAIL CLOSED applies to SERVING: if generation fails, no key exists, so sshd
# and the nginx TLS listener refuse to start. They never come up on a
# placeholder, a zero-length file, or a key from anywhere else. gen_tls swaps
# into place only after openssl has parsed both halves back, so a truncated or
# corrupt artefact is never what a service reads.
#
# SELF-HEAL applies to RECOVERING, and it is a different thing: a failure must
# never dead-end the node. Three attempts with backoff inside the boot, then
# archipelago-first-boot-secrets.timer retries every 15 minutes, and every
# subsequent boot retries too — all because the marker is never written on
# failure. A transient cause that later clears (a full disk that gets freed, a
# pool that eventually seeds) repairs the node with nobody at a console. On
# success the script restarts whatever refused to start, so recovery is
# complete rather than pending-a-reboot.
#
# The only failure that survives all of that is a deterministic one — a missing
# generator binary — and the rootfs build asserts openssl and ssh-keygen are
# present and executable, so the build fails rather than the fleet.
#
# What this replaces was worse in every direction: log a warning, set the
# completion marker anyway, never retry, and run forever on the SSH host key and
# TLS private key that every downloader of the ISO also holds — undetectable
# host impersonation and transparent MITM of the web UI, on a node whose
# operator has no idea.
#
# Testability seam: FIRST_BOOT_SECRETS_ROOT prefixes every absolute path. It is
# unset in production — the expansion is empty and behaviour is identical to a
# script with the paths hard-coded — and set to a temp dir by
# tests/first-boot-secrets/run-tests.sh, which is what makes the fail-closed
# property assertable instead of merely claimed.
set -u

ROOT="${FIRST_BOOT_SECRETS_ROOT:-}"

# Waits between attempts at one generator. The attempt count is the number of
# entries; the wait after the final attempt is skipped, because a failed last
# attempt is terminal and there is nothing left to wait for. With the default
# 3-entry list that means 3 attempts at t=0s, t=2s and t=10s, and the trailing
# 20 is the ceiling that applies if the list is ever lengthened. Tests override
# this with zeros so the suite does not sleep.
BACKOFF="${FIRST_BOOT_SECRETS_BACKOFF:-2 8 20}"

LOG="$ROOT/var/log/archipelago-first-boot-secrets.log"
MARKER="$ROOT/var/lib/archipelago/.secrets-regenerated"
FAILED="$ROOT/var/lib/archipelago/first-boot-secrets.failed"
CONSOLE="$ROOT/dev/console"
SSL_DIR="$ROOT/etc/archipelago/ssl"
SSH_DIR="$ROOT/etc/ssh"

# Clock plausibility window. A node cannot legitimately believe it is running
# before this software existed, and one that thinks it is decades ahead is just
# as broken. Used to decide whether the clock can be trusted to date a
# certificate — see the CLOCK section below.
CLOCK_FLOOR_EPOCH=1767225600   # 2026-01-01T00:00:00Z
CLOCK_CEIL_EPOCH=2713910400    # 2056-01-01T00:00:00Z
# How far back to date notBefore, so ordinary skew between this node and a
# client cannot make a freshly minted cert "not yet valid".
BACKDATE_SECONDS=86400

mkdir -p "$ROOT/var/lib/archipelago" "$ROOT/var/log"
NODE_NAME=$(hostname 2>/dev/null || echo archipelago)

log() { echo "$(date): $*" >> "$LOG"; }

# Test seam, same idea as FIRST_BOOT_SECRETS_ROOT: unset in production this is
# the real clock. A wrong clock is the whole subject of the CLOCK section and
# cannot be exercised otherwise.
now_epoch() { echo "${FIRST_BOOT_SECRETS_NOW:-$(date -u +%s)}"; }

# A terminal failure must be impossible to miss: journal, console and stderr,
# on top of the durable on-disk record. Every channel is guarded so that a
# missing /dev/console (test root, or an early boot without one) cannot itself
# make the failure path fail.
shout() {
    log "$*"
    if command -v logger >/dev/null 2>&1; then
        logger -t archipelago-first-boot-secrets "$*" 2>/dev/null || true
    fi
    if [ -w "$CONSOLE" ]; then
        printf '%s\n' "$*" | tee -a "$CONSOLE" >/dev/null 2>&1 || true
    fi
    printf '%s\n' "$*" >&2
}

# retry <label> <command...> — run the command up to N times with backoff.
retry() {
    local label="$1"; shift
    local -a waits
    # shellcheck disable=SC2206
    waits=($BACKOFF)
    local n=${#waits[@]}
    local i=1
    while [ "$i" -le "$n" ]; do
        if "$@"; then
            [ "$i" -gt 1 ] && log "$label succeeded on attempt $i of $n"
            return 0
        fi
        log "$label attempt $i of $n failed"
        if [ "$i" -lt "$n" ]; then
            sleep "${waits[$((i-1))]}" 2>/dev/null || true
        fi
        i=$((i+1))
    done
    return 1
}

# ── CLOCK ────────────────────────────────────────────────────────────────
#
# The failure fail-closed cannot catch, because generation SUCCEEDS.
#
# This unit runs very early (DefaultDependencies=no, Before=ssh/nginx), long
# before chrony has corrected the clock. `openssl req -x509` stamps notBefore
# from whatever the clock says. On a node with a dead RTC or a flat CMOS
# battery — routine on cheap SBCs — that can be years off:
#   - clock ahead  -> notBefore in the future -> clients reject the cert as
#                     "not yet valid", which is a harder failure than the usual
#                     self-signed warning;
#   - clock behind -> notAfter already in the past once time syncs -> expired.
# Either way the old code would have set the completion marker and never
# revisited it: a node permanently serving a certificate nothing accepts.
#
# NOT fixed by ordering After=time-sync.target. This image syncs time with
# chrony (installed and enabled), and chrony-wait.service — the unit that is
# Before=time-sync.target — is NOT enabled, so that target is inert here and
# the ordering would buy nothing. Enabling chrony-wait to make it meaningful
# would stall boot behind NTP on a node with no network, and these nodes are
# routinely offline at first boot. Not deadlocking boot outranks cert-date
# elegance, so ordering is left alone.
#
# Fixed instead by two cheap, local rules:
#   1. Backdate notBefore by BACKDATE_SECONDS so ordinary skew between this
#      node and a client cannot invalidate a fresh cert. Costs nothing: a
#      self-signed cert's notBefore is not a security control here.
#   2. Refuse to BLESS a cert minted under an implausible clock. The keypair is
#      still installed (the node stays usable and sshd comes up), but the
#      completion marker is withheld, so the self-heal timer revisits it and
#      regenerates once chrony has fixed the clock.
#
# Anti-spin, which is the thing to get right: a date-driven regeneration only
# happens when the clock is CURRENTLY plausible. A node whose clock is still
# wrong re-checks and does nothing — it never mints a fresh bad cert every 15
# minutes. See needs_tls().
clock_plausible() {
    local now; now=$(now_epoch)
    [ "$now" -ge "$CLOCK_FLOOR_EPOCH" ] && [ "$now" -le "$CLOCK_CEIL_EPOCH" ]
}

# Epoch of a certificate's notBefore / notAfter, or empty if unreadable.
cert_date_epoch() {
    local crt="$1" field="$2" raw
    raw=$(openssl x509 -noout "-$field" -in "$crt" 2>/dev/null | cut -d= -f2-)
    [ -n "$raw" ] || return 1
    date -u -d "$raw" +%s 2>/dev/null
}

# Is the installed cert dated sanely relative to the clock we trust now?
cert_dates_ok() {
    local crt="$1" nb na now
    [ -s "$crt" ] || return 1
    nb=$(cert_date_epoch "$crt" startdate) || return 1
    na=$(cert_date_epoch "$crt" enddate) || return 1
    [ -n "$nb" ] && [ -n "$na" ] || return 1
    now=$(now_epoch)
    # Minted before this software existed -> the clock was wrong when it was made.
    [ "$nb" -ge "$CLOCK_FLOOR_EPOCH" ] || return 1
    # Not yet valid, or already expired, against the clock we trust.
    [ "$nb" -le "$now" ] || return 1
    [ "$na" -gt "$now" ] || return 1
    return 0
}

# Do the key and the cert actually belong together?
#
# Parsing each half back proves each is well-formed; it does NOT prove they are
# a pair. A key from one generation beside a cert from another passes both
# individual checks, gets blessed, and then nginx refuses to start with a
# confusing error at the exact moment the marker claims everything succeeded.
# Extracting the public key from each half and comparing closes that: a stale
# cert can never be paired with a fresh key.
#
# Extraction subsumes parsing, so this replaces the separate -noout parse
# checks rather than adding to them. Note the asymmetry in the flags: `pkey`
# needs -pubout WITHOUT -noout (which would suppress the very output we want),
# while `x509` needs -noout WITH -pubkey.
#
# Kept deliberately identical in intent to regenerate_tls_cert() in
# core/archipelago/src/api/rpc/system/handlers.rs, which performs the same
# comparison on the running node.
tls_pair_matches() {
    local key="$1" crt="$2" kp cp
    kp=$(openssl pkey -in "$key" -pubout 2>> "$LOG") || return 1
    cp=$(openssl x509 -in "$crt" -noout -pubkey 2>> "$LOG") || return 1
    [ -n "$kp" ] || return 1
    [ "$kp" = "$cp" ]
}

# THE SINGLE PRODUCER of this node's first-boot TLS keypair, WITHIN THE ISO
# BUILD. No other code in the ISO build creates
# /etc/archipelago/ssl/archipelago.{key,crt}. Do not add one here; add a caller
# of this instead. tests/first-boot-secrets/run-tests.sh case 6 fails the test
# suite if a second producer appears in this builder.
#
# There IS a second, sanctioned producer at runtime:
# regenerate_tls_cert() in core/archipelago/src/api/rpc/system/handlers.rs
# re-mints the cert after `server.set-name`, so the SAN matches the node's new
# hostname. It is deliberately separate rather than unified with this function:
# unifying would mean either shipping an ISO build script as a runtime
# dependency of the RPC layer, or making a rename shell out to a build
# artefact. Two careful producers beat either of those.
#
# So if you are here to delete a "duplicate" — don't. What matters is that both
# producers stay careful and stay in step: stage to .new siblings, parse both
# halves back, prove they are a matching pair, then swap. Both emit rsa:2048
# for a self-signed LAN cert; do not let the key size or algorithm drift apart
# in one of them.
#
# Fresh keypair with this device's hostname in the SAN (server.set-name
# regenerates again if the node is renamed later). Generated to .new, PARSED
# BACK, and only then swapped in — so nginx can never be handed a truncated,
# zero-length or half-written artefact, which is the "never serve with a bogus
# key" half of fail-closed.
gen_tls() {
    mkdir -p "$SSL_DIR" || return 1
    rm -f "$SSL_DIR/archipelago.key.new" "$SSL_DIR/archipelago.crt.new"

    # Backdate notBefore when this openssl can. -not_before/-not_after arrived
    # in OpenSSL 3.5; the rootfs is debian:trixie, which ships 3.5, but this is
    # probed rather than assumed — guessing wrong would make every attempt fail
    # and brick the node, which is precisely the outcome all of this exists to
    # avoid. Without the flags we simply do not backdate; the plausibility rule
    # below still catches the dangerous case.
    local -a dateargs=(-days 3650)
    if openssl req -help 2>&1 | grep -q -- '-not_before'; then
        local now nb na
        now=$(now_epoch)
        nb=$(date -u -d "@$((now - BACKDATE_SECONDS))" +%Y%m%d%H%M%SZ 2>/dev/null || echo "")
        na=$(date -u -d "@$((now + 3650 * 86400))" +%Y%m%d%H%M%SZ 2>/dev/null || echo "")
        if [ -n "$nb" ] && [ -n "$na" ]; then
            dateargs=(-not_before "$nb" -not_after "$na")
        fi
    fi

    if openssl req -x509 -nodes "${dateargs[@]}" -newkey rsa:2048 \
        -keyout "$SSL_DIR/archipelago.key.new" \
        -out "$SSL_DIR/archipelago.crt.new" \
        -subj "/C=XX/ST=Bitcoin/L=Node/O=Archipelago/CN=${NODE_NAME}" \
        -addext "subjectAltName=DNS:${NODE_NAME},DNS:${NODE_NAME}.local,DNS:archipelago,DNS:archipelago.local,DNS:localhost,IP:127.0.0.1" \
        >> "$LOG" 2>&1 \
        && [ -s "$SSL_DIR/archipelago.key.new" ] \
        && [ -s "$SSL_DIR/archipelago.crt.new" ] \
        && tls_pair_matches "$SSL_DIR/archipelago.key.new" "$SSL_DIR/archipelago.crt.new"; then
        chmod 600 "$SSL_DIR/archipelago.key.new"
        if getent passwd archipelago >/dev/null 2>&1; then
            chgrp "$(id -gn archipelago)" "$SSL_DIR/archipelago.key.new" || return 1
            chmod 640 "$SSL_DIR/archipelago.key.new" || return 1
        fi
        mv "$SSL_DIR/archipelago.key.new" "$SSL_DIR/archipelago.key" \
            && mv "$SSL_DIR/archipelago.crt.new" "$SSL_DIR/archipelago.crt" || return 1
        # Keep staged permissions: nginx and the app gate both read this leaf.
        return 0
    fi
    rm -f "$SSL_DIR/archipelago.key.new" "$SSL_DIR/archipelago.crt.new"
    return 1
}

# THE SINGLE PRODUCER of this node's SSH host keys. Same rule as gen_tls: no
# second producer anywhere, add a caller instead.
#
# Generates a full fresh set in staging, then swaps.
gen_ssh() {
    local staging
    staging=$(mktemp -d) || return 1
    mkdir -p "$staging/etc/ssh"
    if ssh-keygen -A -f "$staging" >> "$LOG" 2>&1 \
        && ls "$staging"/etc/ssh/ssh_host_*_key >/dev/null 2>&1; then
        mkdir -p "$SSH_DIR"
        rm -f "$SSH_DIR"/ssh_host_*
        mv "$staging"/etc/ssh/ssh_host_* "$SSH_DIR"/
        rm -rf "$staging"
        return 0
    fi
    rm -rf "$staging"
    return 1
}

# Hand the new material to whatever consumes it.
#
# Two different situations, and getting this wrong is what would turn the timer
# into theatre:
#   - First boot. We are ordered Before= these units, so they have not started
#     yet. try-reload-or-restart is a no-op on an inactive unit, which is
#     exactly right — they will start on their own moments later and read the
#     keys we just wrote.
#   - Self-heal, minutes or hours later. The unit already tried to start with no
#     key and is sitting in `failed`. try-reload-or-restart would be a no-op
#     there too, which would leave the node broken with valid keys on disk — the
#     recovery would be "complete" but the service still down. So a failed unit
#     is explicitly restarted.
# --no-block because on first boot we are inside a unit these services are
# ordered after; a blocking start could deadlock the boot transaction.
refresh_consumer() {
    local unit="$1"
    if systemctl is-failed --quiet "$unit" 2>/dev/null; then
        log "$unit is failed (it started without a key); restarting it"
        systemctl --no-block restart "$unit" >> "$LOG" 2>&1 || true
    else
        systemctl try-reload-or-restart "$unit" >> "$LOG" 2>&1 || true
    fi
}

# What needs generating right now?
#
# The marker means what it always meant: "this node has generated its own key
# material". Until it exists, whatever is on disk came from the shared image and
# MUST be replaced — that is F-03 and it outranks everything else here. Do not
# be tempted to make these functions purely content-based: a rootfs that still
# carried baked keys would then look "fine" and the fleet-shared key would
# survive first boot. That regression is caught by case 1, which prestages a
# baked key and asserts it was replaced.
needs_tls() {
    [ -f "$MARKER" ] || return 0
    [ -s "$SSL_DIR/archipelago.key" ] || return 0
    [ -s "$SSL_DIR/archipelago.crt" ] || return 0
    # Same pair check as before the swap, applied to what is actually installed.
    # A mismatched pair that reached disk some other way — an older build, a
    # half-finished manual edit — is repaired here instead of quietly breaking
    # nginx. One regeneration fixes it and the check then passes, so no spin.
    tls_pair_matches "$SSL_DIR/archipelago.key" "$SSL_DIR/archipelago.crt" || return 0
    # Bad dates are worth fixing ONLY when the clock can be trusted to do
    # better. This single condition is the entire anti-spin guard: a node whose
    # clock is still wrong re-checks and mints nothing.
    if clock_plausible && ! cert_dates_ok "$SSL_DIR/archipelago.crt"; then
        log "installed cert has implausible dates and the clock is now trustworthy; will regenerate"
        return 0
    fi
    return 1
}

needs_ssh() {
    [ -f "$MARKER" ] || return 0
    ls "$SSH_DIR"/ssh_host_*_key >/dev/null 2>&1 || return 0
    return 1
}

TLS_OK=1
SSH_OK=1

if needs_tls; then
    log "generating per-device TLS keypair"
    TLS_OK=0
    if retry "TLS keypair generation" gen_tls; then
        TLS_OK=1
        log "TLS keypair generated (CN=${NODE_NAME})"
        refresh_consumer nginx
    fi
fi

if needs_ssh; then
    log "generating per-device SSH host keys"
    SSH_OK=0
    if retry "SSH host key generation" gen_ssh; then
        SSH_OK=1
        log "SSH host keys generated"
        refresh_consumer ssh
    fi
fi

if [ "$TLS_OK" -eq 1 ] && [ "$SSH_OK" -eq 1 ]; then
    # The node now holds its own key material, so the marker goes down. It
    # means exactly what it has always meant — "generated locally, not the
    # image's" — and writing it here is what stops the next boot from
    # regenerating and churning the host key on every reboot.
    [ -f "$MARKER" ] || touch "$MARKER"

    # Separate question: can the clock that dated the cert be trusted? If not,
    # the material stays installed (the node is usable and sshd is up) but the
    # cert is flagged for regeneration once chrony fixes the clock. Silently
    # accepting it is how a node ends up permanently serving a cert nothing
    # accepts — generation SUCCEEDED, so fail-closed never sees it.
    if clock_plausible && cert_dates_ok "$SSL_DIR/archipelago.crt"; then
        # Clear any alarm left by an earlier run that failed and then recovered,
        # so a healthy node does not carry a stale record forever.
        rm -f "$FAILED"
        log "per-device secrets done"
        exit 0
    fi

    {
        echo "timestamp=$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date)"
        echo "failed=cert-dates"
        echo "tls_ok=1"
        echo "ssh_ok=1"
        echo "clock_epoch=$(now_epoch)"
        echo "clock_plausible=$(clock_plausible && echo yes || echo no)"
        echo "detail=key material is installed and the node is usable, but the certificate was dated by a clock outside the plausible window; it will be regenerated automatically once time syncs"
    } > "$FAILED"
    log "clock not trustworthy ($(now_epoch)); cert flagged for regeneration once time syncs"
    # Deliberately exit 0: nothing failed, the node is serving, and we are
    # waiting on NTP. Failing the unit here would cry wolf on every boot of an
    # offline node and bury the real failures.
    exit 0
fi

# Fail closed on serving, self-heal on recovering.
#
# Deliberately NO marker. Its absence is the entire retry mechanism:
# archipelago-first-boot-secrets.timer re-runs this in 15 minutes and every
# subsequent boot re-runs it too. This is a failure, not a dead end — do not
# "fix" it by writing the marker.
WHICH=""
[ "$TLS_OK" -eq 0 ] && WHICH="TLS"
[ "$SSH_OK" -eq 0 ] && WHICH="${WHICH:+$WHICH and }SSH"
{
    echo "timestamp=$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date)"
    echo "failed=$WHICH"
    echo "tls_ok=$TLS_OK"
    echo "ssh_ok=$SSH_OK"
    echo "detail=per-device secret generation failed after all retries; the completion marker was NOT set, so archipelago-first-boot-secrets.timer retries in 15 minutes and every subsequent boot retries too"
} > "$FAILED"
shout "ARCHIPELAGO: could not generate this device's $WHICH key material. The affected services will NOT start rather than run on a key we did not generate. Retrying automatically every 15 minutes and on every boot. Record: $FAILED  Log: $LOG"
exit 1
