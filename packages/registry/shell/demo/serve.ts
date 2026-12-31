/**
 * serve.ts — Run dash shell on the kandelo.
 *
 * Supports three modes:
 *   1. Command: npx tsx packages/registry/shell/demo/serve.ts -c "echo hello"
 *   2. Piped:   echo "echo hello" | npx tsx packages/registry/shell/demo/serve.ts
 *   3. Script:  npx tsx packages/registry/shell/demo/serve.ts script.sh
 *
 * Build dash first:
 *   bash packages/registry/dash/build-dash.sh
 */

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { DEVICE_GROUPS } from "../../../../host/src/owner/computer";
import { NodeComputer } from "../../../../host/src/owner/node/computer";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";

const repoRoot = resolve(import.meta.dirname, "../../../..");

function loadBytes(path: string): ArrayBuffer {
  const buf = readFileSync(path);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

/** Read all of stdin (for piped mode). */
function readStdin(): Promise<Buffer> {
  return new Promise((resolve) => {
    if (process.stdin.isTTY) {
      resolve(Buffer.alloc(0));
      return;
    }
    const chunks: Buffer[] = [];
    process.stdin.on("data", (chunk) => chunks.push(chunk));
    process.stdin.on("end", () => resolve(Buffer.concat(chunks)));
    process.stdin.resume();
  });
}

async function runPartialShell(args: string[], stdin: Buffer): Promise<number> {
  const partial = resolve(repoRoot, "local-binaries/partial");
  const manifest = JSON.parse(readFileSync(resolve(partial, "partial.json"), "utf8"));
  const file = manifest.file;
  if (manifest.schema !== 1 || manifest.image !== "shell" ||
      (file !== "shell-partial.kandelo-disk" && file !== "shell-partial.vfs.zst") ||
      !Array.isArray(manifest.packages)) {
    throw new Error("Run ./run.sh partial shell with the packages you want to use.");
  }
  const image = readFileSync(resolve(partial, file));
  if (createHash("sha256").update(image).digest("hex") !== manifest.sha256) {
    throw new Error("The partial shell image changed while opening it. Retry the command.");
  }
  const host = new NodeComputer({
    maxWorkers: 8,
    onStdout: (_pid, data) => process.stdout.write(data),
    onStderr: (_pid, data) => process.stderr.write(data),
  }, {
    linux: manifest.packages.includes("linux-run") ? {} : undefined,
  });
  await host.start({ from: image });
  try {
    const process = await host.spawn("/bin/bash", ["bash", ...args], {
      uid: 1000,
      gid: 1000,
      // Input, sound and screen, as `login` gives them to maker.
      groups: Object.values(DEVICE_GROUPS),
      env: ["HOME=/home/maker", "PATH=/usr/local/bin:/usr/bin:/bin", "TMPDIR=/tmp", "TERM=dumb"],
      cwd: "/home/maker",
      stdin,
    });
    return await process.exit;
  } finally {
    await host.destroy();
  }
}

async function main() {
  const args = process.argv.slice(2);
  if (args[0] === "--partial") {
    process.exitCode = await runPartialShell(args.slice(1), await readStdin());
    return;
  }
  const dashBinary = tryResolveBinary("programs/dash.wasm");
  if (!dashBinary) {
    console.error(
      "dash.wasm not found. Run: ./run.sh build dash",
    );
    process.exit(1);
  }

  const dashArgv = ["dash", ...args];

  // Read piped stdin if available
  const stdinData = await readStdin();

  const programBytes = loadBytes(dashBinary);

  const host = new NodeComputer({
    maxWorkers: 8,
    onStdout: (_pid, data) => process.stdout.write(data),
    onStderr: (_pid, data) => process.stderr.write(data),
  });

  await host.start({ from: "host" });

  const exitCode = await (await host.spawn(programBytes, dashArgv, {
    env: [
      "HOME=/tmp",
      "PATH=/usr/local/bin:/usr/bin:/bin",
      "TMPDIR=/tmp",
      "TERM=dumb",
    ],
    cwd: "/",
    stdin: stdinData.length > 0 ? new Uint8Array(stdinData) : undefined,
  })).exit;

  await host.destroy().catch(() => {});
  process.exit(exitCode);
}

main().catch((err) => {
  console.error("Fatal error:", err);
  process.exit(1);
});
