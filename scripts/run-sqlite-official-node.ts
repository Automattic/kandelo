import { setTimeout as delay } from "node:timers/promises";
import { resolve } from "node:path";
import { NodeKernelHost } from "../host/src/node-kernel-host";

const guestWorkdir = "/var/lib/kandelo-tests/sqlite";
const guestProgram = guestWorkdir + "/testfixture.wasm";

async function main(): Promise<number> {
  const [workdir, tclLibrary, timeLimit, ...args] = process.argv.slice(2);
  const timeoutMs = Number(timeLimit);
  if (!workdir || !tclLibrary || !args.length || !Number.isSafeInteger(timeoutMs)
      || timeoutMs <= 0 || timeoutMs > 0x7fff_ffff) {
    throw new Error("Usage: run-sqlite-official-node.ts WORKDIR TCL_LIBRARY TIMEOUT_MS TESTFIXTURE_ARG...");
  }

  const [uid, gid] = ["SQLITE_TEST_UID", "SQLITE_TEST_GID"].map(name => {
    const credential = process.env[name] || "1000";
    const value = Number(credential);
    if (!/^\d+$/.test(credential) || value > 0xffff_fffe) {
      throw new Error(`${name} must be a decimal integer from 0 to 4294967294`);
    }
    return value;
  });
  const privateWorkRoot = process.env.SQLITE_OFFICIAL_PRIVATE_WORK_ROOT;
  const ownsWorkdir = privateWorkRoot !== undefined && privateWorkRoot !== ""
    && resolve(workdir) === resolve(privateWorkRoot, "work");
  const host = new NodeKernelHost({
    rootfsImage: "default",
    offlineEgressLink: true,
    extraMounts: [
      { mountPoint: guestWorkdir, hostPath: workdir, uid, gid, exclusiveNativeWriters: ownsWorkdir },
      { mountPoint: "/tcl", hostPath: tclLibrary, readonly: true },
    ],
    onStdout: (_pid, bytes) => { process.stdout.write(bytes); },
    onStderr: (_pid, bytes) => { process.stderr.write(bytes); },
  });
  const abort = new AbortController();
  try {
    await host.init();
    const { exit } = await host.spawnFromVfs(guestProgram, [guestProgram, ...args], {
      cwd: guestWorkdir,
      uid,
      gid,
      env: ["HOME=/home/maker", "TCL_LIBRARY=/tcl", "TMPDIR=/tmp",
        `PATH=${guestWorkdir}:${process.env.KERNEL_PATH ?? "/usr/local/bin:/usr/bin:/bin"}`],
    });
    const code = await Promise.race([exit, delay(timeoutMs, null, { signal: abort.signal })]);
    if (code !== null) return code;
    console.error(`SQLite testrunner timed out after ${timeoutMs} ms`);
    return 124;
  } finally {
    abort.abort();
    await host.destroy();
  }
}

main().then(
  code => { process.exitCode = code; },
  error => { console.error(error); process.exitCode = 1; },
);
