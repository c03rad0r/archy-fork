#!/bin/sh
# Qortal Core entrypoint: materialise the API key, refuse unsafe settings,
# then exec the JVM.
set -eu
cd /qortal

if [ ! -w /qortal ]; then
    echo "ERROR: /qortal is not writable by uid:gid $(id -u):$(id -g)" >&2
    ls -ld /qortal >&2 || true
    exit 70
fi
[ -f settings.json ] || printf '{}\n' > settings.json

# Behind the app gate every remote request reaches Core from loopback, so
# localAuthBypassEnabled would hand admin API access to anyone who can reach
# the port. Refuse to start rather than run that way.
if grep -Eq '"localAuthBypassEnabled"[[:space:]]*:[[:space:]]*true' settings.json; then
    echo "ERROR: localAuthBypassEnabled must stay false on Archipelago (the app gate proxies from loopback)" >&2
    exit 78
fi

# API key from the orchestrator-generated secret. Core reads apikey.txt
# verbatim, so it must be written without a trailing newline.
if [ -n "${QORTAL_API_KEY:-}" ]; then
    umask 077
    printf '%s' "$QORTAL_API_KEY" > apikey.txt
fi

# shellcheck disable=SC2086
exec java ${QORTAL_JVM_ARGS:--XX:MaxRAMPercentage=50 -XX:+UseG1GC -Xss1024k} \
    -Djava.net.preferIPv4Stack=false \
    -jar /usr/local/qortal/qortal.jar /qortal/settings.json
