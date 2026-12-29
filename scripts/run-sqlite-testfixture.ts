import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { NodeKernelHost } from "../host/node/src/node-kernel-host";

const sqliteUid = 1000;
const sqliteGid = 1000;
const sqliteTempDir = "/var/tmp/sqlite";

async function main(): Promise<number> {
  const [source, library, testfixture, test] = process.argv.slice(2);
  if (!source || !library || !testfixture || !test) {
    throw new Error("Usage: run-sqlite-testfixture.ts SOURCE TCL_LIBRARY TESTFIXTURE TEST");
  }
  // Large sort cases spill multiple gigabytes. Give SQLite a private
  // disk-backed temporary directory while test DBs stay in guest /tmp.
  const spill = mkdtempSync(join(tmpdir(), "kandelo-sqlite-"));
  const host = new NodeKernelHost({
    rootfsImage: "default",
    offlineEgressLink: true,
    extraMounts: [
      { mountPoint: "/sqlite", hostPath: source, readonly: true },
      { mountPoint: "/tcl", hostPath: library, readonly: true },
      { mountPoint: sqliteTempDir, hostPath: spill, uid: sqliteUid, gid: sqliteGid },
    ],
    onStdout: (_pid, bytes) => { process.stdout.write(bytes); },
    onStderr: (_pid, bytes) => { process.stderr.write(bytes); },
  });
  try {
    await host.init();
    // Tcl uses its executable path to launch more testfixture processes.
    const guestExecutable = "/tmp/testfixture";
    await host.writeFileToVfs(guestExecutable, new Uint8Array(readFileSync(testfixture)), 0o555);
    // Keep the test databases and journals on the fresh guest filesystem.
    const { exit } = await host.spawnFromVfs(guestExecutable, [guestExecutable, `/sqlite/test/${test}`], {
      cwd: "/tmp",
      uid: sqliteUid,
      gid: sqliteGid,
      env: ["HOME=/home/maker", "TCL_LIBRARY=/tcl", "PATH=/usr/bin:/bin", "TMPDIR=/tmp",
        `SQLITE_TMPDIR=${sqliteTempDir}`],
    });
    return await exit;
  } finally {
    await host.destroy();
    rmSync(spill, { recursive: true, force: true });
  }
}

main().then(
  code => { process.exitCode = code; },
  error => {
    console.error(error);
    process.exitCode = 125;
  },
);
