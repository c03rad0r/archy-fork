# Refuse to start a portal on the management bridge, even if UCI looks right.
set -eu
safe_config() {
    [ -f "$1" ] && awk '
        tolower($1) == "gatewayinterface" {
            count++
            if (NF != 2 || $2 != "br-tollgate") bad=1
        }
        # OpenWrt 25.12.5 emits both its fixed GatewayInterface and the
        # lower-case UCI gatewayinterface. Every occurrence must name the
        # same dedicated bridge; zero or any conflicting value is unsafe.
        END { exit (count < 1 || bad) }
    ' "$1"
}
cleanup() {
    /etc/init.d/nodogsplash stop
    /etc/init.d/nodogsplash disable
}
trap 'cleanup' EXIT
. /lib/functions.sh
. /lib/functions/network.sh
. /etc/init.d/nodogsplash
config_load nodogsplash
check_instance() {
    config_get_bool enabled "$1" enabled 0
    [ "$enabled" = 0 ] && return 0
    [ "$1" = main ] || { echo 'Unexpected enabled NoDogSplash instance' >&2; return 1; }
}
config_foreach check_instance nodogsplash
[ "$(uci get nodogsplash.main.enabled)" = 1 ]
[ "$(uci get nodogsplash.main.gatewayinterface)" = br-tollgate ]
mkdir -p /tmp/etc
# Use the installed package's own renderer. Unsupported versions fail closed.
generate_uci_config main
safe_config /tmp/etc/nodogsplash_main.conf
/etc/init.d/nodogsplash restart

# Inspect the configuration actually passed to every running NDS process.
verified=0
for attempt in 1 2 3 4 5; do
    count=0
    for proc in /proc/[0-9]*; do
        [ "$(readlink "$proc/exe" 2>/dev/null || true)" = /usr/bin/nodogsplash ] || continue
        count=$((count + 1))
        config=$(tr '\000' '\n' < "$proc/cmdline" | awk '
            last == "-c" { n++; path=$0 }
            { last=$0 }
            END { if (n != 1) exit 1; print path }
        ')
        [ "$config" = /tmp/etc/nodogsplash_main.conf ]
        safe_config "$config"
    done
    if [ "$count" = 1 ]; then verified=1; break; fi
    [ "$count" = 0 ] || { echo 'Unexpected NoDogSplash process count' >&2; exit 1; }
    sleep 1
done
[ "$verified" = 1 ] || { echo 'NoDogSplash did not start with the verified portal configuration' >&2; exit 1; }
/etc/init.d/nodogsplash enable
trap - EXIT
