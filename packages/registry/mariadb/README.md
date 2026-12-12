# MariaDB

The wasm32 and wasm64 binaries use `/usr` as the guest installation prefix and `/var/lib/mysql` as the default data directory. Directory options such as `--basedir` and `--datadir` can override the defaults. The cross build remaps source filenames in diagnostics to `/usr/src/kandelo-build/mariadb`.

Performance Schema is linked into the server. The package also ships upstream
`mysql_performance_tables.sql`. Fresh MariaDB, LAMP, and MariaDB test images load
it after the system table definitions and before the initial system table data.

The port matches the SQL declaration and implementation of the replication
wait callback. The shared declaration preserves InnoDB lock-wait reporting
when binary logging is enabled. See the [signature patch](patches/007-wasm-deadlock-wait-signature.patch).

The stock test runner applies portable assertions to its private copy of
the upstream suite. The [dump fixture](test/patches/0001-main-mysqldump-separate-output-streams.patch)
compares dump output and diagnostics in a fixed order. The
[upgrade fixture](test/patches/0002-main-mysql-upgrade-compare-bootstrap-accounts.patch)
compares the actual account identities and roles before and after upgrade.
The [statistics fixture](test/patches/0003-main-stat-tables-check-bootstrap-estimate.patch)
checks the optimizer estimate against the actual bootstrap account count.

`ANALYZE FORMAT=JSON` measures query execution with MariaDB's monotonic interval
timer on Kandelo. The [timer patch](patches/011-query-analysis-interval-timer.patch)
covers WebAssembly targets, which do not expose a CPU cycle counter.
