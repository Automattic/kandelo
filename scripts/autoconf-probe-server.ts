/**
 * Run autoconf test programs ("probes") on a booted Kandelo kernel.
 *
 * `xtask autoconf-probes` starts this server, then runs a package's configure
 * script with every `./conftest` execution routed to it. A cross build cannot
 * run its test programs, so autoconf and gnulib guess, and sdk/config.site
 * used to hold hand-written answers. Running each probe here measures the
 * answer on the real kernel, libc and canonical rootfs instead.
 *
 * One kernel serves every probe of a run; each probe is its own process in a
 * fresh directory under /tmp (tmpfs), running as the unprivileged maker user
 * like a guest build would. Configure's own fixtures (conftest.* files,
 * symlinks, hard links and confdefs.h, which some probes read) are recreated
 * there first, and files the probe creates are returned so configure can read
 * them. A probe that outlives its budget is killed with its descendants.
 *
 * Protocol: POST / with JSON
 *   { program, args, entries, env, stdin }  (bytes base64-encoded)
 * answers { status, stdout, stderr, files }. `entries` items are
 *   { kind: "dir"|"file"|"symlink"|"hardlink", name, mode?, data?, target? }.
 * The server prints "autoconf-probe-server listening <port>" when ready.
 */
import { createServer } from "node:http";
import { readFileSync } from "node:fs";
import { NodeKernelHost } from "../host/src/node-kernel-host";
import { resolveBinary, withProgramIndexFreshness } from "../host/src/binary-resolver";
import { prepareDefaultRunExampleRootfs } from "../examples/run-example-rootfs";

interface Entry {
  kind: "dir" | "file" | "symlink" | "hardlink";
  name: string;
  mode?: number;
  data?: string;
  target?: string;
}

interface ProbeRequest {
  program: string;
  args: string[];
  entries: Entry[];
  env: string[];
  stdin: string;
}

const wrapperPath = process.env.KANDELO_PROBE_WRAPPER;
if (!wrapperPath) throw new Error("KANDELO_PROBE_WRAPPER must name the compiled probe-wrap.wasm");
const timeoutMs = Number(process.env.KANDELO_PROBE_TIMEOUT_MS ?? 60_000);
const WRAPPER_IN_VFS = "/tmp/.autoconf-probe-wrap";
const PROBE_UID = 1000;
const PROBE_GID = 1000;

const { rootfs, kernel } = withProgramIndexFreshness(() => ({
  rootfs: prepareDefaultRunExampleRootfs(),
  kernel: readFileSync(resolveBinary("kernel.wasm")),
}));

let stdout: Buffer[] = [];
let stderr: Buffer[] = [];
const host = new NodeKernelHost({
  maxWorkers: 4,
  rootfsImage: rootfs.rootfsImage,
  onStdout: (_pid, data) => { stdout.push(Buffer.from(data)); },
  onStderr: (_pid, data) => { stderr.push(Buffer.from(data)); },
});
await host.init(kernel.buffer.slice(kernel.byteOffset, kernel.byteOffset + kernel.byteLength) as ArrayBuffer);
await host.writeFileToVfs(WRAPPER_IN_VFS, new Uint8Array(readFileSync(wrapperPath)), 0o755);

let nextId = 0;

async function runProbe(request: ProbeRequest) {
  const id = nextId++;
  const dir = `/tmp/probe-${id}`;
  stdout = [];
  stderr = [];
  // The wrapper rebuilds the fixture tree from this manifest. Blob files are
  // written by the host, so the wrapper copies them (as the probe user)
  // rather than renaming root-owned files out of the sticky /tmp.
  const manifest: string[] = [];
  let blobs = 0;
  const blob = async (base64: string) => {
    const path = `/tmp/.probe-${id}-blob-${blobs++}`;
    await host.writeFileToVfs(path, new Uint8Array(Buffer.from(base64, "base64")), 0o644);
    return path;
  };
  for (const entry of request.entries) {
    if (entry.kind === "dir") manifest.push(`d\t${entry.name}\t${entry.mode!.toString(8)}`);
    else if (entry.kind === "file") manifest.push(`f\t${entry.name}\t${entry.mode!.toString(8)}\t${await blob(entry.data!)}`);
    else if (entry.kind === "symlink") manifest.push(`l\t${entry.name}\t${entry.target}`);
    else manifest.push(`h\t${entry.name}\t${entry.target}`);
  }
  manifest.push(`f\tconftest\t755\t${await blob(request.program)}`);
  const manifestPath = `/tmp/.probe-${id}-manifest`;
  await host.writeFileToVfs(manifestPath, new TextEncoder().encode(manifest.join("\n") + "\n"));

  const { pid, exit } = await host.spawnFromVfs(
    WRAPPER_IN_VFS,
    ["probe-wrap", dir, manifestPath, "./conftest", ...request.args],
    {
      env: ["PATH=/usr/bin:/bin", "HOME=/home/maker", "TMPDIR=/tmp", ...request.env],
      cwd: "/tmp",
      uid: PROBE_UID,
      gid: PROBE_GID,
      stdin: new Uint8Array(Buffer.from(request.stdin, "base64")),
    },
  );
  let timer: NodeJS.Timeout | undefined;
  const expired = new Promise<null>((resolve) => { timer = setTimeout(() => resolve(null), timeoutMs); });
  let status = await Promise.race([exit, expired]);
  clearTimeout(timer);
  if (status === null) {
    // A probe that outlives its budget must not keep running in the shared
    // kernel: end it and every descendant, then report the timeout.
    const processes = await host.enumProcs();
    const family = new Set([pid]);
    for (let grew = true; grew;) {
      grew = false;
      for (const p of processes) {
        if (family.has(p.ppid) && !family.has(p.pid)) { family.add(p.pid); grew = true; }
      }
    }
    for (const member of family) await host.signalProcess(member, 9).catch(() => false);
    await Promise.race([exit, new Promise((resolve) => setTimeout(resolve, 5_000))]);
    stderr.push(Buffer.from(`autoconf-probe-server: probe timed out after ${timeoutMs} ms\n`));
    status = -1;
  }

  const sent = new Set(request.entries.map((entry) => entry.name));
  const files: Record<string, string> = {};
  for (const entry of (await host.readDirFromVfs(dir)) ?? []) {
    if ((entry.mode & 0o170000) !== 0o100000) continue;
    if (entry.name === "conftest" || sent.has(entry.name)) continue;
    const data = await host.readFileFromVfs(`${dir}/${entry.name}`).catch(() => null);
    if (data) files[entry.name] = Buffer.from(data).toString("base64");
  }
  return {
    status,
    stdout: Buffer.concat(stdout).toString("base64"),
    stderr: Buffer.concat(stderr).toString("base64"),
    files,
  };
}

// Probes share one kernel and its output callbacks, so they run one at a time.
let queue: Promise<unknown> = Promise.resolve();
const server = createServer((req, res) => {
  const chunks: Buffer[] = [];
  req.on("data", (chunk: Buffer) => chunks.push(chunk));
  req.on("end", () => {
    queue = queue.then(async () => {
      try {
        const answer = await runProbe(JSON.parse(Buffer.concat(chunks).toString("utf8")) as ProbeRequest);
        res.end(JSON.stringify(answer));
      } catch (error) {
        res.statusCode = 500;
        res.end(String(error));
      }
    });
  });
});
server.listen(0, "127.0.0.1", () => {
  const address = server.address();
  const port = typeof address === "object" && address ? address.port : 0;
  console.log(`autoconf-probe-server listening ${port}`);
});
