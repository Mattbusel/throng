#!/bin/sh
# The toolbox containers' network (bridge thr0, 10.89.0.0/24) as its own fw4 zone `ctr`:
# outbound to the internet only. Private, loopback, link-local, CGNAT (Tailscale) and the router's own
# addresses are refused, except the swarm port (7787) the in-container worker dials. Idempotent.
set -e
SWARM_PORT=${1:-7787}
podman network exists throng 2>/dev/null || podman network create --disable-dns --interface-name thr0 --subnet 10.89.0.0/24 throng >/dev/null
uci -q delete firewall.ctr || true
uci -q delete firewall.ctr_wan || true
uci -q delete firewall.ctr_swarm || true
uci -q delete firewall.ctr_private || true
uci set firewall.ctr=zone
uci set firewall.ctr.name=ctr
uci add_list firewall.ctr.device=thr0
uci set firewall.ctr.input=REJECT
uci set firewall.ctr.output=ACCEPT
uci set firewall.ctr.forward=REJECT
uci set firewall.ctr_private=rule
uci set firewall.ctr_private.name=ctr-no-private
uci set firewall.ctr_private.src=ctr
uci set firewall.ctr_private.dest='*'
uci set firewall.ctr_private.family=ipv4
for n in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 169.254.0.0/16 127.0.0.0/8 224.0.0.0/4 0.0.0.0/8; do uci add_list firewall.ctr_private.dest_ip=$n; done
uci set firewall.ctr_private.target=REJECT
uci set firewall.ctr_wan=forwarding
uci set firewall.ctr_wan.src=ctr
uci set firewall.ctr_wan.dest=wan
uci set firewall.ctr_swarm=rule
uci set firewall.ctr_swarm.name=ctr-swarm-link
uci set firewall.ctr_swarm.src=ctr
uci set firewall.ctr_swarm.proto=tcp
uci set firewall.ctr_swarm.dest_port=$SWARM_PORT
uci set firewall.ctr_swarm.target=ACCEPT
uci commit firewall
/etc/init.d/firewall reload >/dev/null 2>&1
echo "zone ctr: thr0 -> wan only; private ranges refused; swarm port $SWARM_PORT open to containers"
