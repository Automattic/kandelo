# mariadbd --bootstrap doesn't exit at stdin EOF in our wasm port.
# Background it, watch for the canonical "bootstrap done" marker (the
# `wordpress` database directory created by the LAST statement in
# bootstrap.sql), then kill mariadbd. Falls back to a 60s safety cap
# if the marker never lands. The shell remains the direct parent and waits
# after terminating mariadbd; the kernel's synthetic PID 1 has no reaper
# worker, while dinit is a separate ordinary user process.
#
# Polling the marker shaves ~30-50s off boot vs the previous fixed
# 60s sleep — that sleep was the dominant boot-time cost, since the
# rest of dinit's chain runs concurrently with bootstrap.
/usr/sbin/mariadbd --no-defaults --user=mysql --datadir=/var/lib/mysql --tmpdir=/var/tmp/mysql \
    --default-storage-engine=Aria --skip-grant-tables \
    --aria-log-file-size=16777216 \
    --aria-pagecache-buffer-size=1048576 \
    --innodb-log-file-size=16777216 \
    --innodb-log-buffer-size=1048576 \
    --innodb-buffer-pool-size=8388608 \
    --key-buffer-size=1048576 --table-open-cache=10 --sort-buffer-size=262144 \
    --bootstrap --skip-networking --log-warnings=0 \
    --log-error=/var/log/mysql/bootstrap.log < /etc/mariadb/bootstrap.sql &
PID=$!
i=0
while [ $i -lt 60 ]; do
    if [ -d /var/lib/mysql/wordpress ]; then
        # Marker present — give mariadbd a moment to flush its writes,
        # then tear it down. The persistent mariadb daemon will start
        # fresh on the populated /var/lib/mysql and serve normal requests.
        # In build-time preinstall this is the source of the runtime /var/lib/mysql
        # image, so prefer the old conservative bootstrap delay over
        # fast-but-dirty crash recovery on the next daemon start.
        sleep 60
        break
    fi
    sleep 1
    i=$((i + 1))
done
kill -TERM $PID 2>/dev/null
sleep 1
kill -KILL $PID 2>/dev/null
wait $PID 2>/dev/null || true
exit 0
