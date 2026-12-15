#!/bin/sh
# Install the throng Economic Node on an OpenWrt router.
#   sh install.sh /tmp/throng-economy [/tmp/secrets.env]
# Installs the binary, a config home, crond ticks every 15 minutes, a boot
# tick (procd, no respawn: each tick runs and exits) and the LAN status
# endpoint http://<router>/cgi-bin/economy.
set -e
BIN_SRC="${1:?usage: install.sh <throng-economy binary> [secrets.env]}"
SECRETS_SRC="$2"
HOME_DIR=/etc/throng-economy
EVERY="${THRONG_ECONOMY_EVERY_MIN:-15}"

# HTTPS goes through curl (the binary carries no TLS stack).
if ! command -v curl >/dev/null 2>&1; then
	if command -v apk >/dev/null 2>&1; then
		apk update && apk add curl ca-bundle
	else
		opkg update && opkg install curl ca-bundle
	fi
fi

# busybox on OpenWrt has no `install`
cp "$BIN_SRC" /usr/bin/throng-economy.new
chmod 0755 /usr/bin/throng-economy.new
mv /usr/bin/throng-economy.new /usr/bin/throng-economy
mkdir -p "$HOME_DIR"
chmod 700 "$HOME_DIR"
# THRONG_ECONOMY_WALLET: payout wallet on Base; THRONG_ECONOMY_IDENTITY: the
# company name it acts as; THRONG_ECONOMY_POSTAL: postal address for email.
# Seed capital (policy.seed_capital_usd, default 0) is set by the owner in
# economy.toml only.
[ -f "$HOME_DIR/economy.toml" ] || /usr/bin/throng-economy --home "$HOME_DIR" init ${THRONG_ECONOMY_WALLET:+--wallet "$THRONG_ECONOMY_WALLET"} ${THRONG_ECONOMY_IDENTITY:+--identity "$THRONG_ECONOMY_IDENTITY"} ${THRONG_ECONOMY_POSTAL:+--postal-address "$THRONG_ECONOMY_POSTAL"}
# The executor (jobs to throng-router's control API on this router). Set
# THRONG_ECONOMY_ROUTER_URL (e.g. http://127.0.0.1:7788) to add it to a home
# that has none; without it, jobs only go to jobs.jsonl.
if [ -n "$THRONG_ECONOMY_ROUTER_URL" ] && ! grep -q '^\[executor\]' "$HOME_DIR/economy.toml"; then
	cat >> "$HOME_DIR/economy.toml" <<EXEC

[executor]
router_url = "$THRONG_ECONOMY_ROUTER_URL"
token_file = "${THRONG_ECONOMY_ROUTER_TOKEN:-/etc/throng/api_token}"
EXEC
fi
umask 077
touch "$HOME_DIR/secrets.env"
chmod 600 "$HOME_DIR/secrets.env"
if [ -n "$SECRETS_SRC" ]; then
	cat "$SECRETS_SRC" > "$HOME_DIR/secrets.env"
fi
umask 022

CMD="/usr/bin/throng-economy --home $HOME_DIR --env-file $HOME_DIR/secrets.env tick"
touch /etc/crontabs/root
grep -v 'throng-economy' /etc/crontabs/root > /tmp/crontab.$$ || true
echo "*/$EVERY * * * * $CMD >/dev/null 2>&1" >> /tmp/crontab.$$
mv /tmp/crontab.$$ /etc/crontabs/root
/etc/init.d/cron enable
/etc/init.d/cron restart

cat > /etc/init.d/throng-economy <<INIT
#!/bin/sh /etc/rc.common
# One tick at boot (catch up after power loss), never respawned. crond runs the rest.
START=99
USE_PROCD=1
start_service() {
	procd_open_instance
	procd_set_param command $CMD
	procd_close_instance
}
INIT
chmod 0755 /etc/init.d/throng-economy
/etc/init.d/throng-economy enable

mkdir -p /www/cgi-bin
cat > /www/cgi-bin/economy <<CGI
#!/bin/sh
exec /usr/bin/throng-economy --home $HOME_DIR cgi
CGI
chmod 0755 /www/cgi-bin/economy

echo "installed: ticks every $EVERY min via crond; status at http://<router-lan-ip>/cgi-bin/economy"
echo "actions log: throng-economy --home $HOME_DIR actions; emergency stop: throng-economy --home $HOME_DIR stop"
