/usr/sbin/mariadbd --no-defaults --user=mysql --datadir=/var/lib/mysql --tmpdir=/var/tmp/mysql --default-storage-engine=Aria --key-buffer-size=1048576 --table-open-cache=10 --sort-buffer-size=262144 --bootstrap --skip-networking --log-warnings=0 --log-error=/var/log/mysql/bootstrap.log < /etc/mariadb/bootstrap.sql &
PID=$!
sleep 30
kill -TERM $PID 2>/dev/null
sleep 1
kill -KILL $PID 2>/dev/null
wait $PID 2>/dev/null || true
exit 0
