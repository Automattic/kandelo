export const MARIADB_TEST_ROOT = "/var/lib/kandelo-tests/mariadb";
export const MARIADB_TEST_SOCKET = "/run/mysqld/mysql.sock";
export const MARIADB_TEST_IMAGE_URL = "/mariadb-test.kandelo-disk";

export function mariaDbTestEnvironment(port: number): string[] {
  const vardir = `${MARIADB_TEST_ROOT}/var`;
  const mysqlExecutable = "/usr/bin/mariadb";
  const client = (name: string) => `/usr/bin/${name} --defaults-file=${vardir}/my.cnf`;
  return [
    "HOME=/tmp", "PATH=/usr/bin:/bin", "TMPDIR=/tmp",
    `MYSQL_TEST_DIR=${MARIADB_TEST_ROOT}`,
    `MYSQLTEST_VARDIR=${vardir}`,
    `MYSQLTEST_REAL_VARDIR=${vardir}`,
    `MYSQL_TMP_DIR=${vardir}/tmp`,
    `MYSQLD_DATADIR=${vardir}/mysqld.1/data`,
    `MASTER_MYPORT=${port}`, `MASTER_MYPORT1=${port}`,
    `MASTER_MYSOCK=${MARIADB_TEST_SOCKET}`,
    "MYSQLD=/usr/sbin/mariadbd",
    `MYSQLD_CMD=/usr/sbin/mariadbd --no-defaults --datadir=${vardir}/mysqld.1/data`,
    "MYSQLD_BOOTSTRAP_CMD=/usr/sbin/mariadbd --no-defaults --bootstrap",
    `MYSQL=${mysqlExecutable} --no-defaults --protocol=tcp --host=127.0.0.1 --port=${port} --user=root`,
    `EXE_MYSQL=${mysqlExecutable}`,
    `MYSQLADMIN=${client("mariadb-admin")}`,
    `MYSQL_BINLOG=${client("mariadb-binlog")} --local-load=${vardir}/tmp`,
    `MYSQL_CHECK=${client("mariadb-check")}`,
    `MYSQL_DUMP=${client("mariadb-dump")} --defaults-group-suffix=.1`,
    `MYSQL_SHOW=${client("mariadb-show")}`,
    `MYSQL_SLAP=${client("mariadb-slap")}`,
    `MYSQL_UPGRADE=${client("mariadb-upgrade")}`,
    `MYSQL_TEST=${client("mysqltest")}`,
    "MYSQL_MY_PRINT_DEFAULTS=/usr/bin/my_print_defaults",
    "MYSQL_TZINFO_TO_SQL=/usr/bin/mariadb-tzinfo-to-sql",
    "MTR_PERL=/usr/bin/perl",
    "MYSQL_BINDIR=/usr/bin", "MYSQL_SHAREDIR=/usr/share", "MYSQL_LIBDIR=/usr/lib",
  ];
}
