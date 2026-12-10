export const MARIADB_TEST_ROOT = "/var/lib/kandelo-tests/mariadb";
export const MARIADB_TEST_SOCKET = "/run/mysqld/mysql.sock";
export const MARIADB_TEST_IMAGE_URL = "/mariadb-test.kandelo-disk";

export function mariaDbTestEnvironment(port: number): string[] {
  const vardir = `${MARIADB_TEST_ROOT}/var`;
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
    `MYSQL=/usr/bin/mariadb --no-defaults --protocol=tcp --host=127.0.0.1 --port=${port} --user=root`,
    "MTR_PERL=/usr/bin/perl",
    "MYSQL_BINDIR=/usr/bin", "MYSQL_SHAREDIR=/usr/share", "MYSQL_LIBDIR=/usr/lib",
  ];
}
