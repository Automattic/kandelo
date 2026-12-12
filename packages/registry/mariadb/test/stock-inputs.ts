import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  stageMariaDbStockSources, useDeterministicMariaDbDumpDnsFixture,
} from "../../../../images/vfs/scripts/mariadb-test-source-copy";
import { ensureSourceExtract } from "../../../../images/vfs/scripts/source-extract-helper";

const repoRoot = fileURLToPath(new URL("../../../..", import.meta.url));
const fixturePatches = [
  "0001-main-mysqldump-separate-output-streams.patch",
  "0002-main-mysql-upgrade-compare-bootstrap-accounts.patch",
  "0003-main-stat-tables-check-bootstrap-estimate.patch",
  "0004-main-log-slow-check-bootstrap-accounts.patch",
  "0005-main-upgrade-mdev-19650-check-account-identities.patch",
].map(name => fileURLToPath(new URL("./patches/" + name, import.meta.url)));

function prepareMariaDbStockSources(scratch: string) {
  const source = ensureSourceExtract("mariadb", repoRoot);
  const fixtures = join(scratch, "mysql-test");
  stageMariaDbStockSources(join(source, "mysql-test"), fixtures);
  execFileSync("git", ["apply", "--whitespace=nowarn", ...fixturePatches], {
    cwd: fixtures,
    env: { ...process.env, GIT_CEILING_DIRECTORIES: scratch },
  });
  const dumpFixture = join(fixtures, "main", "mysqldump.test");
  writeFileSync(dumpFixture, useDeterministicMariaDbDumpDnsFixture(readFileSync(dumpFixture)));
  return { fixtures, charsets: join(source, "sql/share/charsets") };
}

export function prepareMariaDbStockImage(imagePath: string, scratch: string): string {
  const { fixtures, charsets } = prepareMariaDbStockSources(scratch);
  const builder = process.env.WASM_POSIX_XTASK_BIN;
  const host = builder ? "" : /^host: (.+)$/m.exec(execFileSync("rustc", ["-vV"], { encoding: "utf8" }))?.[1];
  if (!builder && !host) throw new Error("rustc did not report its host target");
  const output = join(scratch, "stock-mariadb.kandelo-disk");
  // This boot has both the complete upstream source tree and writable space
  // for the suite's logs, server data and temporary tables.
  const env = { ...process.env };
  delete env.SOURCE_DATE_EPOCH;
  execFileSync(builder ?? "cargo", [
    ...(builder ? [] : ["run", "--locked", "--quiet", "--release", "-p", "xtask", "--target", host!, "--"]),
    "vfs-image", "build", "images/vfs/manifests/products/mariadb-stock-test.kandelo-manifest",
    "images/rootfs", "--base", imagePath, "--product-overlay", "--compress",
    "--max-size", String(2 * 1024 ** 3),
    "--artifact", "mtr=" + fixtures, "--artifact", "mtr-charsets=" + charsets, "-o", output,
  ], { cwd: repoRoot, stdio: "inherit", env });
  return output;
}
