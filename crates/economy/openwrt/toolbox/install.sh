#!/bin/sh
# throng toolbox, credential broker and toolbox worker on OpenWrt x86_64/aarch64 (25.12, apk).
# Idempotent. Run as root from this directory (Containerfile, browse.py, browse-server.py, capcheck.py,
# toolbox-info.sh, firewall.sh next to it):
#
#   sh install.sh [--invite <thr1...>] [--image-tag 0.5.7] [--worker-mem 2048] [--worker-cpus 4]
#
# What it sets up (nothing else):
#   - podman + crun + netavark (nftables), storage under /srv/containers, a fixed user namespace
#     (container root = host ids 200000+, never host root)
#   - the `throng` container network (bridge thr0, 10.89.0.0/24) as fw4 zone `ctr`: internet only;
#     private, loopback, link-local, CGNAT and the router's own addresses refused, except the swarm
#     port (7787) and the broker (7790) on the bridge address
#   - the toolbox image localhost/throng-toolbox:<tag> (+ :latest)
#   - root-owned helpers in /usr/libexec/throng-toolbox (capcheck.py, browse-server.py, firewall.sh)
#   - procd services: throng-broker (root, the credential broker), throng-browser (the router's
#     browse tool, 127.0.0.1:7791), throng-toolbox-worker (`throng worker` in the toolbox, joined to
#     the local coordinator with --invite on first start). /usr/bin/throng must be the node build
#     (`throng` from throng-node-<target>.tar.gz; the release CLI has no `worker` from 0.6.0).
# Secrets for the broker go in /etc/throng-broker/secrets.env (0600) by the owner; this script never
# writes or prints a secret.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
TAG=0.5.7
INVITE=""
WMEM=2048
WCPUS=4
while [ $# -gt 0 ]; do
	case "$1" in
	--invite) INVITE="$2"; shift 2 ;;
	--image-tag) TAG="$2"; shift 2 ;;
	--worker-mem) WMEM="$2"; shift 2 ;;
	--worker-cpus) WCPUS="$2"; shift 2 ;;
	*) echo "unknown option $1"; exit 2 ;;
	esac
done
# /usr/bin/throng must be the node build: from 0.6.0 the release CLI has no `throng worker`, and the
# toolbox worker service below would restart it forever. Checked before anything changes on the router.
# THRONG_NODE_BIN checks another file (scripts/install-sh.test.mjs).
NODE_BIN=${THRONG_NODE_BIN:-/usr/bin/throng}
if ! "$NODE_BIN" worker --help >/dev/null 2>&1; then
	echo "install.sh: $NODE_BIN has no 'throng worker'. Install the node build first: throng from throng-node-<target>.tar.gz on the release page (the release CLI leaves it out from 0.6.0)." >&2
	exit 1
fi
IMG=localhost/throng-toolbox:$TAG
UIDMAP=0:200000:65536
W=201000 # the container user w (uid 1000) as the host sees it

echo "== packages"
apk add -q podman crun conmon netavark aardvark-dns catatonit fuse-overlayfs kmod-veth kmod-br-netfilter shadow-newuidmap git git-http curl ca-bundle >/dev/null
sed -i 's#^graphroot = .*#graphroot = "/srv/containers/storage"#' /etc/containers/storage.conf
grep -q '^firewall_driver' /etc/containers/containers.conf || sed -i '/^network_backend = /a firewall_driver = "nftables"' /etc/containers/containers.conf
grep -q '^containers:' /etc/subuid 2>/dev/null || { echo containers:200000:2000000 >> /etc/subuid; echo containers:200000:2000000 >> /etc/subgid; }
mkdir -p /srv/containers/storage /srv/containers/tmp /srv/throng-toolbox/data /srv/throng-toolbox/worker /srv/throng-capabilities/run /usr/libexec/throng-toolbox /etc/throng-broker /srv/throng-broker
chmod 700 /etc/throng-broker /srv/throng-broker

echo "== helpers (root owned, read-only to containers)"
for f in capcheck.py browse-server.py firewall.sh; do cp "$HERE/$f" /usr/libexec/throng-toolbox/$f; chmod 755 /usr/libexec/throng-toolbox/$f; done
printf '[safe]\n\tdirectory = *\n' > /usr/libexec/throng-toolbox/gitconfig # workspaces are owned by host users
chmod 644 /usr/libexec/throng-toolbox/gitconfig
chown -R root:root /usr/libexec/throng-toolbox

echo "== swap (containers and builds slow down instead of being OOM-killed)"
SWAP_MB=${SWAP_MB:-6144}
if ! grep -q /srv/swapfile /proc/swaps; then
	[ -f /srv/swapfile ] || { dd if=/dev/zero of=/srv/swapfile bs=1M count=$SWAP_MB 2>/dev/null; chmod 600 /srv/swapfile; mkswap /srv/swapfile >/dev/null; }
	swapon -p 1 /srv/swapfile
fi
grep -q swapfile /etc/rc.local || sed -i 's#^exit 0#[ -f /srv/swapfile ] \&\& swapon -p 1 /srv/swapfile\nexit 0#' /etc/rc.local
apk add -q zram-swap >/dev/null 2>&1 && /etc/init.d/zram enable >/dev/null 2>&1 && /etc/init.d/zram start >/dev/null 2>&1 || true

echo "== network and firewall"
sh /usr/libexec/throng-toolbox/firewall.sh 7787
uci -q delete firewall.ctr_broker || true
uci set firewall.ctr_broker=rule
uci set firewall.ctr_broker.name=ctr-broker
uci set firewall.ctr_broker.src=ctr
uci set firewall.ctr_broker.proto=tcp
uci set firewall.ctr_broker.dest_ip=10.89.0.1
uci set firewall.ctr_broker.dest_port=7790
uci set firewall.ctr_broker.target=ACCEPT
uci commit firewall
/etc/init.d/firewall reload >/dev/null 2>&1

echo "== image $IMG"
if ! podman image exists "$IMG"; then
	mkdir -p /srv/containers/build/toolbox
	cp "$HERE/Containerfile" "$HERE/browse.py" "$HERE/toolbox-info.sh" /srv/containers/build/toolbox/
	(cd /srv/containers/build/toolbox && TMPDIR=/srv/containers/tmp nice -n 10 podman build --network throng --dns 9.9.9.9 -t "$IMG" .)
fi
podman tag "$IMG" localhost/throng-toolbox:latest

echo "== capability library"
if [ ! -d /srv/throng-capabilities/library/.git ]; then
	mkdir -p /srv/throng-capabilities/library
	git -C /srv/throng-capabilities/library init -q
	echo '{}' > /srv/throng-capabilities/library/active.json
	git -C /srv/throng-capabilities/library -c user.name=throng -c user.email=capabilities@throng.local add -A
	git -C /srv/throng-capabilities/library -c user.name=throng -c user.email=capabilities@throng.local commit -q -m "capability library"
fi
chown -R root:root /srv/throng-capabilities/library
chmod -R go-w /srv/throng-capabilities/library

echo "== broker clients"
[ -f /etc/throng-broker/secrets.env ] || { touch /etc/throng-broker/secrets.env; chmod 600 /etc/throng-broker/secrets.env; }
[ -f /etc/throng-broker/broker.toml ] || cat > /etc/throng-broker/broker.toml <<EOF
listen = ["127.0.0.1:7790", "10.89.0.1:7790"]
log_file = "/srv/throng-broker/calls.jsonl"
economy_home = "/etc/throng-economy"
EOF
if [ ! -f /etc/throng-economy/broker.token ]; then
	throng-economy broker add-client executor --scopes github,git,vercel,gmail.read,gmail.send,vault --out /etc/throng-economy/broker.token
fi
if [ ! -f /etc/throng-broker/agent.token ]; then
	throng-economy broker add-client agent --scopes github,git,vercel,gmail.read,vault --out /etc/throng-broker/agent.token
	chown $W:$W /etc/throng-broker/agent.token
fi
chmod 711 /etc/throng-broker

ARGS="--network throng --dns 9.9.9.9 --dns 1.1.1.1 --uidmap $UIDMAP --gidmap $UIDMAP"

cat > /etc/init.d/throng-broker <<EOF
#!/bin/sh /etc/rc.common
# throng credential broker (root): makes GitHub/Vercel/Gmail calls for throng's agents; never hands out secrets.
START=97
STOP=5
USE_PROCD=1
start_service() {
	procd_open_instance
	procd_set_param command /usr/bin/throng-economy broker serve --dir /etc/throng-broker
	procd_set_param respawn 3600 5 5
	procd_set_param stdout 1
	procd_set_param stderr 1
	procd_close_instance
}
EOF

cat > /etc/init.d/throng-browser <<EOF
#!/bin/sh /etc/rc.common
# The router's browse tool: headless Chromium in the toolbox, on 127.0.0.1:7791 only.
START=98
STOP=6
USE_PROCD=1
start_service() {
	procd_open_instance
	procd_set_param command /usr/bin/podman run --rm --replace --name throng-browser $ARGS --memory 1024m --memory-swap 2048m --cpus 2 --pids-limit 512 -p 127.0.0.1:7791:7791 -v /usr/libexec/throng-toolbox/browse-server.py:/opt/browse-server.py:ro localhost/throng-toolbox:latest python3 /opt/browse-server.py
	procd_set_param respawn 3600 10 0
	procd_set_param stdout 1
	procd_set_param stderr 1
	procd_close_instance
}
stop_service() {
	/usr/bin/podman stop -t 5 throng-browser >/dev/null 2>&1
}
EOF

mkdir -p /srv/throng-toolbox/worker/state /srv/throng-toolbox/worker/data
[ -n "$INVITE" ] && { printf '%s' "$INVITE" > /srv/throng-toolbox/worker/invite; chmod 600 /srv/throng-toolbox/worker/invite; }
chown -R $W:$W /srv/throng-toolbox/worker /srv/throng-toolbox/data
cat > /etc/init.d/throng-toolbox-worker <<EOF
#!/bin/sh /etc/rc.common
# throng worker in the toolbox (Python, Node, Rust, Chromium), joined to the local coordinator.
# Unprivileged in its container; reads the strategy workspaces and the capability library read-only.
START=98
STOP=7
USE_PROCD=1
start_service() {
	procd_open_instance
	procd_set_param command /usr/bin/podman run --rm --replace --name throng-toolbox-worker $ARGS --memory ${WMEM}m --memory-swap $((WMEM * 2))m --cpus $WCPUS --pids-limit 2048 -e CARGO_BUILD_JOBS=2 -e MAKEFLAGS=-j2 \\
		-v /srv/throng-toolbox/worker:/home/w/.throng-worker -v /usr/bin/throng:/usr/local/bin/throng:ro \\
		-v /srv/throng-economy/workspace:/srv/throng-economy/workspace:ro -v /srv/throng-capabilities/library:/capabilities:ro \\
		-v /etc/throng-broker/agent.token:/run/throng/broker-token:ro -e THRONG_BROKER_URL=http://10.89.0.1:7790 -e THRONG_BROKER_TOKEN_FILE=/run/throng/broker-token \\
		-v /usr/libexec/throng-toolbox/gitconfig:/etc/gitconfig:ro \\
		localhost/throng-toolbox:latest sh -c 'J=""; [ -s /home/w/.throng-worker/invite ] && [ -z "\$(ls -A /home/w/.throng-worker/state 2>/dev/null)" ] && J="--join \$(cat /home/w/.throng-worker/invite)"; exec throng worker --name skynet-toolbox --state /home/w/.throng-worker/state --data-dir /home/w/.throng-worker/data --slots 2 \$J'
	procd_set_param respawn 3600 10 0
	procd_set_param stdout 1
	procd_set_param stderr 1
	procd_close_instance
}
stop_service() {
	/usr/bin/podman stop -t 10 throng-toolbox-worker >/dev/null 2>&1
}
EOF
chmod 755 /etc/init.d/throng-broker /etc/init.d/throng-browser /etc/init.d/throng-toolbox-worker
for s in throng-broker throng-browser throng-toolbox-worker; do /etc/init.d/$s enable; /etc/init.d/$s restart; done
echo "== done"
echo "toolbox: $(podman run --rm $ARGS $IMG toolbox-info | tr '\n' ';' | cut -c1-300)"
