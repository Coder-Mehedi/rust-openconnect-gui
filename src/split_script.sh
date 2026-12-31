# Per-VPN DNS, run as root by openconnect after vpnc-script has set up $TUNDEV.
# Embedded by src/split.rs, which strips comment lines and passes the rest in
# --script. In: OCGUI_HOSTS (hostnames), OCGUI_DNS (the VPN's DNS servers), RC.
#
# Only OCGUI_HOSTS are looked up through this VPN; other names keep using the
# normal DNS. Addresses are looked up in the background because openconnect
# passes no traffic until this script returns.
PATH="/usr/sbin:/usr/bin:/sbin:/bin:$PATH"
OS=$(uname -s)
MARK='# rust-openconnect-gui'

add_route() {
    case "$OS/$1" in
        Darwin/*:*) route -n add -inet6 -host "$1" -interface "$TUNDEV" ;;
        Darwin/*) route -n add -host "$1" -interface "$TUNDEV" ;;
        *:*) ip -6 route append "$1/128" dev "$TUNDEV" ;;
        *) ip -4 route append "$1/32" dev "$TUNDEV" ;;
    esac >/dev/null 2>&1
}

other_route() {
    [ "$OS" = Darwin ] && return 1
    ip route show "$1" 2>/dev/null | grep -v "dev $TUNDEV " | grep -q .
}

lookup() {
    if [ "$OS" = Darwin ]; then
        dscacheutil -q host -a name "$1" | awk '/^ip(v6)?_address:/ { print $2 }'
    else
        resolvectl query --legend=no -i "$TUNDEV" "$1" 2>/dev/null | tr -s ' \t' '\n' |
            grep -E '^([0-9]+\.){3}[0-9]+$|^[0-9a-f]*:[0-9a-f:]*:[0-9a-f:.]*$'
    fi
}

set_dns() {
    if [ "$OS" = Darwin ]; then
        mkdir -p /etc/resolver
        for h in $OCGUI_HOSTS; do
            { echo "$MARK"; for s in $OCGUI_DNS; do echo "nameserver $s"; done; } > "/etc/resolver/$h"
        done
        dscacheutil -flushcache
        killall -HUP mDNSResponder 2>/dev/null
        return 0
    fi
    resolvectl default-route "$TUNDEV" false &&
        resolvectl domain "$TUNDEV" $(for h in $OCGUI_HOSTS; do printf '~%s ' "$h"; done) &&
        resolvectl dns "$TUNDEV" $OCGUI_DNS
}

route_hosts() {
    for h in $OCGUI_HOSTS; do
        n=0
        found=
        while [ -z "$found" ] && [ $n -lt 10 ]; do
            sleep 1
            n=$((n + 1))
            if [ "$OS" != Darwin ] && ! ip link show "$TUNDEV" >/dev/null 2>&1; then
                exit 0
            fi
            found=$(lookup "$h")
        done
        if [ -z "$found" ]; then
            echo "split tunnel: failed to look up $h with the VPN DNS"
            continue
        fi
        for a in $found; do
            case "$a" in
                *:*) [ -n "$INTERNAL_IP6_ADDRESS$INTERNAL_IP6_NETMASK" ] || continue ;;
            esac
            if other_route "$a"; then
                echo "split tunnel: error: $h ($a) is already routed through another connection"
                continue
            fi
            add_route "$a"
            echo "split tunnel: $h -> $a (VPN DNS)"
        done
    done
}

case "$reason" in
    connect)
        if [ -z "$(echo $OCGUI_DNS)" ]; then
            echo "split tunnel: error: this VPN did not provide a DNS server; cannot look up: $OCGUI_HOSTS"
        else
            for s in $OCGUI_DNS; do add_route "$s"; done
            if set_dns; then
                route_hosts &
            else
                echo "split tunnel: error: could not set the VPN DNS (is systemd-resolved running?)"
            fi
        fi
        ;;
    disconnect)
        if [ "$OS" = Darwin ]; then
            for h in $OCGUI_HOSTS; do
                grep -qxF "$MARK" "/etc/resolver/$h" 2>/dev/null && rm -f "/etc/resolver/$h"
            done
        fi
        ;;
esac
exit $RC
