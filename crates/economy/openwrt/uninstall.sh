#!/bin/sh
# Remove the node's scheduler entries, boot tick, endpoint and binary.
# Keeps /etc/throng-economy (the ledger and the actions log).
grep -v 'throng-economy' /etc/crontabs/root > /tmp/crontab.$$ 2>/dev/null && mv /tmp/crontab.$$ /etc/crontabs/root
/etc/init.d/cron restart 2>/dev/null
[ -x /etc/init.d/throng-economy ] && /etc/init.d/throng-economy disable
rm -f /etc/init.d/throng-economy /www/cgi-bin/economy /usr/bin/throng-economy
echo "removed; ledger kept in /etc/throng-economy"
