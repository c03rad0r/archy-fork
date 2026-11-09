# Executed on the router before either package can install/start NoDogSplash.
set -eu
mkdir -p /etc/config
if [ -f /etc/config/nodogsplash ]; then
    backup=$(mktemp /etc/config/.archy-nodogsplash-backup.XXXXXX)
    cp -p /etc/config/nodogsplash "$backup"
fi
touch /etc/config/nodogsplash
. /lib/functions.sh
config_load nodogsplash
disable_instance() {
    uci set "nodogsplash.$1.enabled=0"
    uci set "nodogsplash.$1.fwhook_enabled=0"
}
config_foreach disable_instance nodogsplash
uci set nodogsplash.main=nodogsplash
uci set nodogsplash.main.enabled=0
uci set nodogsplash.main.fwhook_enabled=0
uci set nodogsplash.main.gatewayinterface=br-tollgate
uci commit nodogsplash
if [ -x /etc/init.d/nodogsplash ]; then
    /etc/init.d/nodogsplash stop
    /etc/init.d/nodogsplash disable
fi
