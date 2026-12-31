#!/bin/sh
# Runs the end-to-end test of two simultaneous connections, and of the per-VPN
# DNS script, without root, a VPN server or touching any real connection: it all
# happens in private user/mount/process/network namespaces (Linux only) where
# sudo, openconnect and resolvectl are replaced by stand-ins.
set -eu
cd "$(dirname "$0")/.."

if [ -z "${OCGUI_TEST_NS:-}" ]; then
    OCGUI_TEST_BIN=$(cargo test --no-run --message-format=short 2>&1 | sed -n 's/.*(\(.*\))$/\1/p' | tail -1)
    [ -x "$OCGUI_TEST_BIN" ] || { echo "test binary not found" >&2; exit 1; }
    export OCGUI_TEST_BIN OCGUI_TEST_NS=1
    exec unshare -rmnp --fork --mount-proc "$0"
fi

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
export HOME="$T" XDG_STATE_HOME="$T/state" XDG_CONFIG_HOME="$T/config"
mount -t tmpfs tmpfs /run
mkdir -p /run/systemd/resolve

# sudo: drop the options, run the command as a child, like the real one.
cat > "$T/sudo" <<'X'
#!/bin/sh
while case "$1" in -*) true ;; *) false ;; esac; do shift; done
"$@"
X
# openconnect: check the password, report a connection, wait for SIGINT.
cat > "$T/openconnect" <<'X'
#!/bin/bash
trap 'echo "logout"; exit 0' INT
read -r pw; [ "$pw" = secret ] || exit 1
echo "CSTP connected. DPD 30"
# Forks constantly, as a stricter version of openconnect running its scripts.
while :; do sleep 0.05; done
X
# resolvectl: record settings, answer queries.
cat > "$T/resolvectl" <<X
#!/bin/sh
echo "\$*" >> "$T/resolvectl.log"
[ "\$1" != query ] || case "\$5" in
    git.corp.example) echo "git.corp.example: 10.9.9.9    -- link: tun7" ;;
    taken.corp.example) echo "taken.corp.example: 10.8.8.8   -- link: tun7" ;;
esac
X
chmod +x "$T/sudo" "$T/openconnect" "$T/resolvectl"
for b in sudo openconnect resolvectl; do mount --bind "$T/$b" "/usr/bin/$b"; done

"$OCGUI_TEST_BIN" --ignored --exact vpn::tests::two_vpns_at_once

echo "== per-VPN DNS script, with the real vpnc-script"
ip link set lo up
for i in tun7 tun8 eth9; do ip link add "$i" type dummy; done
ip addr add 192.0.2.10/24 dev eth9; ip link set eth9 up; ip link set tun8 up
ip route add default via 192.0.2.1
ip route add 10.8.8.8 dev tun8
OCGUI_SCRIPT_OUT="$T/script" "$OCGUI_TEST_BIN" --ignored --exact split::tests::write_script >/dev/null
run() {
    env reason="$1" TUNDEV=tun7 VPNGATEWAY=203.0.113.5 VPNPID=1 INTERNAL_IP4_ADDRESS=10.50.0.2 \
        INTERNAL_IP4_NETMASK=255.255.255.0 INTERNAL_IP4_NETADDR=10.50.0.0 INTERNAL_IP4_NETMASKLEN=24 \
        INTERNAL_IP4_DNS="10.50.0.53" /bin/sh -c "$(cat "$T/script")"
}
run connect > "$T/out" 2>&1
sleep 3
cat "$T/out"; ip route; cat "$T/resolvectl.log"
fail() { echo "FAIL: $*" >&2; exit 1; }
want() { grep -qF -- "$2" "$1" || fail "expected: $2"; }
ip route > "$T/routes"
want "$T/routes" "default via 192.0.2.1 dev eth9"
want "$T/routes" "10.50.0.53 dev tun7"
want "$T/routes" "172.20.0.0/16 dev tun7"
want "$T/routes" "10.9.9.9 dev tun7"
grep -q "10.50.0.0/24" "$T/routes" && fail "the VPN's address pool must not be routed"
grep -q "10.8.8.8 dev tun7" "$T/routes" && fail "took over another connection's route"
want "$T/out" "already routed through another connection"
want "$T/resolvectl.log" "domain tun7 ~git.corp.example ~taken.corp.example"
want "$T/resolvectl.log" "dns tun7 10.50.0.53"
run disconnect
ip route | grep -q tun7 && fail "routes left after disconnect"
ip route | grep -q "default via 192.0.2.1 dev eth9" || fail "default route lost"

echo "== full tunnel (tun8) next to a split tunnel (tun7), in both orders"
goes() { ip route get "$1" | grep -q "dev $2 " || fail "$3: $1 should use $2: $(ip route get "$1")"; }
full() {
    env reason="$1" TUNDEV=tun8 VPNGATEWAY=203.0.113.9 VPNPID=2 INTERNAL_IP4_ADDRESS=10.60.0.2 \
        INTERNAL_IP4_DNS=10.60.0.53 "$(ls /etc/vpnc/vpnc-script /usr/share/vpnc-scripts/vpnc-script 2>/dev/null | head -1)"
}
# The script takes the device down; a real one disappears, a dummy must return.
up() { ip link set "$1" up; }
# Both ways a system can have its default route: with and without a metric.
for metric in "" "metric 600"; do
    ip route flush table main
    ip route add 192.0.2.0/24 dev eth9
    ip route add default via 192.0.2.1 $metric

    up tun7; run connect >/dev/null 2>&1; sleep 3; up tun8; full connect
    goes 198.51.100.1 tun8 "split first"; goes 172.20.1.1 tun7 "split first"; goes 10.9.9.9 tun7 "split first"
    goes 203.0.113.5 eth9 "split first"; goes 203.0.113.9 eth9 "split first"
    full disconnect
    goes 198.51.100.1 eth9 "full gone"; goes 172.20.1.1 tun7 "full gone"
    up tun8; full connect; run disconnect
    goes 198.51.100.1 tun8 "split gone"; goes 172.20.1.1 tun8 "split gone"; goes 203.0.113.9 eth9 "split gone"
    full disconnect

    up tun8; full connect; up tun7; run connect >/dev/null 2>&1; sleep 3
    goes 198.51.100.1 tun8 "full first"; goes 172.20.1.1 tun7 "full first"; goes 10.9.9.9 tun7 "full first"
    goes 203.0.113.5 tun8 "full first"; goes 203.0.113.9 eth9 "full first"
    full disconnect
    goes 198.51.100.1 eth9 "full gone"; goes 203.0.113.5 eth9 "full gone"; goes 172.20.1.1 tun7 "full gone"
    run disconnect
    goes 198.51.100.1 eth9 "all gone"
done
echo "all passed"
