# MariaDB

The wasm32 and wasm64 binaries use `/usr` as the guest installation prefix and `/var/lib/mysql` as the default data directory. Directory options such as `--basedir` and `--datadir` can override the defaults. The cross build remaps source filenames in diagnostics to `/usr/src/kandelo-build/mariadb`.

Performance Schema is linked into the server. The package also ships upstream
`mysql_performance_tables.sql`. Fresh MariaDB, LAMP, and MariaDB test images load
it after the system table definitions and before the initial system table data.

The port matches the SQL declaration and implementation of the replication
wait callback. The shared declaration preserves InnoDB lock-wait reporting
when binary logging is enabled. See the [signature patch](patches/007-wasm-deadlock-wait-signature.patch).
