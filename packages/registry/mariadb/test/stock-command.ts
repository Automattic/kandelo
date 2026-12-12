export const MARIADB_STOCK_SUITE = "/usr/share/mysql-test";
const stockTempDir = "/var/tmp";
export const MARIADB_STOCK_VARDIR = stockTempDir + "/mtr-guest";

export function mariaDbStockCommand(names: readonly string[], listOnly = false) {
  for (const name of names) {
    if (!/^(?:main\.)?[A-Za-z0-9_][A-Za-z0-9_-]*$/.test(name)) {
      throw new Error("Invalid main-suite MariaDB case name: " + name);
    }
  }

  return {
    executable: "/usr/bin/perl",
    argv: [
      "perl", MARIADB_STOCK_SUITE + "/mysql-test-run.pl", "--parallel=1", "--suite=main",
      "--vardir=" + MARIADB_STOCK_VARDIR, "--client-bindir=/usr/bin",
      "--mysqld=--lc-messages-dir=/usr/share/mariadb", "--force", "--max-test-fail=0",
      ...(listOnly ? ["--dry-run"] : []), ...names,
    ],
    options: {
      cwd: MARIADB_STOCK_SUITE,
      uid: 1000,
      gid: 1000,
      env: ["PATH=/usr/bin:/bin:/usr/sbin", "HOME=/tmp", "TMPDIR=" + stockTempDir, "MTR_BINDIR=/usr"],
    },
  };
}
