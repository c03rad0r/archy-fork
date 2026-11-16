#!/bin/bash
# Ensure /sbin and /usr/sbin are in PATH (needed for reboot, shutdown, etc.)
case ":$PATH:" in
    *:/sbin:*) ;; *) export PATH="$PATH:/sbin:/usr/sbin" ;;
esac
if [ -t 0 ] && [ -z "$ARCHIPELAGO_WELCOMED" ]; then
    export ARCHIPELAGO_WELCOMED=1

    # Wait for network (DHCP may not be ready yet on first boot).
    # The address shown must be one a LAN user can actually reach: the
    # default route's source address. `hostname -I` lists addresses in
    # interface order, so a node with WireGuard up advertised 10.44.0.1 —
    # its own tunnel address, present on EVERY node — as its "web ui",
    # which is unreachable off-tunnel and actively misleading after a
    # move to a new network (framework-pt, 2026-08-15).
    IP=""
    for i in 1 2 3 4 5; do
        IP=$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.*src \([0-9.]*\).*/\1/p' | head -n1)
        # Offline LAN (no default route): first address that is not a
        # tunnel (10.44/16 WireGuard), CGNAT (100.64/10 Tailscale), or
        # loopback one.
        [ -n "$IP" ] || IP=$(hostname -I 2>/dev/null | tr ' ' '\n' \
            | grep -vE '^(10\.44\.|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.|127\.)' | head -n1)
        [ -n "$IP" ] || IP=$(hostname -I 2>/dev/null | awk '{print $1}')
        [ -n "$IP" ] && break
        sleep 2
    done

    O='\033[38;5;208m'
    OD='\033[38;5;130m'
    W='\033[1;37m'
    N='\033[0m'

    # Seven-bit lettering survives Linux VT font/Unicode state after Xorg.
    clear
    printf '  %b%s%b\n' "$O" ' #  ##   ## # # ### ##  ### #    #   ##  #' "$N"
    printf '  %b%s%b\n' "$O" '# # # # #   # #  #  # # #   #   # # #   # #' "$N"
    printf '  %b%s%b\n' "$O" '### ##  #   ###  #  ##  ##  #   ### # # # #' "$N"
    printf '  %b%s%b\n' "$O" '# # # # #   # #  #  #   #   #   # # # # # #' "$N"
    printf '  %b%s%b\n' "$O" '# # # #  ## # # ### #   ### ### # #  ##  #' "$N"
    echo -e "  ${OD}bitcoin node os${N}"
    if [ -n "$IP" ]; then
        echo -e "  ${W}web ui    http://$IP${N}"
        # The mDNS name survives any DHCP change — it is the address to
        # give people for a headless box that moves between networks.
        if systemctl is-active avahi-daemon >/dev/null 2>&1; then
            echo -e "  ${W}          http://$(hostname).local${N}"
        fi
        OWNER=$(cat /etc/archipelago/owner-account 2>/dev/null || true)
        if [ -n "$OWNER" ]; then
            echo -e "  ${OD}ssh       ${OWNER}@$IP (manage access in Settings)${N}"
        fi
    else
        echo -e "  ${OD}Waiting for network...${N}"
    fi
    if [ -b /dev/mapper/archipelago-data ] || [ -b /dev/mapper/archipelago_crypt ]; then
        echo -e "  ${OD}storage   LUKS2 encrypted${N}"
    fi
    # The kiosk's Xorg runs on vt1 (see archipelago-kiosk-launcher: "Xorg :0
    # vt1"), so Ctrl+Alt+F1 IS the kiosk and a terminal is on another VT (F2,
    # where systemd auto-spawns a getty). The old hints had these backwards —
    # they sent you to an empty black VT7 and there was no way back to the kiosk.
    if systemctl is-active archipelago-kiosk.service >/dev/null 2>&1; then
        echo -e "  ${OD}display   Kiosk active (Ctrl+Alt+F2 for terminal)${N}"
    else
        echo -e "  ${OD}display   Console (kiosk is not running)${N}"
    fi
    echo ""
fi
