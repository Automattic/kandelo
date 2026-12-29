import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { appendFileSync, copyFileSync, existsSync, linkSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { NodeKernelHost } from "../host/node/src/node-kernel-host";
import { crossOriginIsolationHeaders, forceFreshDevWorkerResponses } from "../apps/browser-demos/vite/worker-isolation";
import { tryResolveBinary } from "../host/node/src/binary-resolver";
import { ensureDirRecursive, hasVfsErrorCode } from "../images/vfs/lib/image-helpers";
import { ERRNO } from "../host/src/generated/abi";
import { KandeloImageFs } from "../images/vfs/lib/kandelo-image-fs";
import { measureProgram, programOrder, type ProgramRun, type ProgramSample, type ProgramWorkload } from "./program-sample";

const repo = fileURLToPath(new URL("../", import.meta.url));
type BrowserRuntime = "chromium" | "firefox" | "webkit";
type Variant = { name: string; file: string };
type Workload = ProgramWorkload & { name: string; guestPath: string; fixtureDir?: string };
// xtask resolves the workload declarations and passes the execution request
// here because the real Kandelo hosts need JavaScript engine APIs.
type Request = {
  workloads: Workload[];
  variants: Variant[];
  out: string;
  packageMode: boolean;
  skipMissingFixtures: boolean;
  host: "node" | "browser";
  browserRuntime: BrowserRuntime;
  rounds: number;
  image: string | null;
  kernel: string | null;
  imageWriter: string | null;
};

function stageFixtures(fs: KandeloImageFs, local: string, guest: string) {
  ensureDirRecursive(fs, guest);
  for (const entry of readdirSync(local, { withFileTypes: true })) {
    const from = join(local, entry.name);
    const to = `${guest}/${entry.name}`;
    if (entry.isDirectory()) stageFixtures(fs, from, to);
    else if (entry.isFile()) fs.writeFile(to, readFileSync(from), 0o644 | (statSync(from).mode & 0o111));
    else throw new Error(`Benchmark fixtures require regular files: ${from}`);
  }
}

async function stageImage(base: Uint8Array, writer: Uint8Array, workload: Workload, variant: Variant) {
  const fs = KandeloImageFs.create(writer);
  fs.loadImage(base);
  if (workload.fixtureDir) stageFixtures(fs, workload.fixtureDir, "/fixtures");
  ensureDirRecursive(fs, dirname(workload.guestPath));
  try {
    fs.unlink(workload.guestPath);
  } catch (error) {
    if (!hasVfsErrorCode(error, ERRNO.ENOENT)) throw error;
  }
  fs.writeFile(workload.guestPath, readFileSync(variant.file), 0o755);
  return await fs.saveImage();
}

async function runBrowser(out: string, run: ProgramRun, browserRuntime: BrowserRuntime, kernel: string) {
  const { build, preview } = await import("vite");
  const root = join(repo, "benchmarks/browser/program");
  const site = join(out, "site");
  // Explicit boot inputs are served from the run directory. Resolve the host's
  // optional default artifact imports without selecting a different resolver tier.
  const artifacts = () => ({
    name: "program-benchmark-artifacts",
    resolveId(id: string) {
      if (id === "@kernel-wasm?url" || id === "@rootfs-vfs?url") return "\0" + id;
    },
    load(id: string) {
      if (id === "\0@kernel-wasm?url") return 'export default "./kernel.wasm"';
      if (id === "\0@rootfs-vfs?url") return 'export default "./image-0.kandelo-disk"';
    },
  });
  await build({
    configFile: false, root, publicDir: false, cacheDir: join(out, "vite-cache"),
    plugins: [artifacts()],
    worker: { format: "es", plugins: () => [artifacts()], rolldownOptions: { output: { codeSplitting: false } } },
    build: { outDir: site, target: "esnext", minify: false },
  });
  copyFileSync(kernel, join(site, "kernel.wasm"));
  for (const index of run.variants.keys()) {
    linkSync(join(out, `image-${index}.kandelo-disk`), join(site, `image-${index}.kandelo-disk`));
  }
  const server = await preview({
    configFile: false, root, build: { outDir: site },
    plugins: [forceFreshDevWorkerResponses()],
    preview: { host: "127.0.0.1", port: 0, headers: crossOriginIsolationHeaders },
  });
  try {
    const address = server.httpServer.address();
    if (!address || typeof address === "string") throw new Error("Browser benchmark server has no TCP address");
    const playwright = createRequire(join(repo, "apps/browser-demos/package.json")).resolve("@playwright/test/cli");
    writeFileSync(join(out, "run.json"), JSON.stringify({ ...run, browserRuntime }));
    const { stdout, stderr } = await promisify(execFile)(process.execPath, [
      playwright, "test", "--config", join(root, "playwright.config.ts"), "--reporter", "line",
    ], { env: {
      ...process.env, KANDELO_PROGRAM_PERF_OUT: out,
      KANDELO_PROGRAM_PERF_URL: `http://127.0.0.1:${address.port}`,
      KANDELO_PROGRAM_PERF_RESULTS: join(out, "playwright"),
    } }).catch(error => {
      writeFileSync(join(out, "playwright.log"), `${error.stdout ?? ""}\n${error.stderr ?? ""}`);
      const diagnostics = join(out, "browser-diagnostics.log");
      const detail = existsSync(diagnostics) ? ` and ${diagnostics}` : "";
      throw new Error(`Browser workload failed. See ${join(out, "playwright.log")}${detail}`);
    });
    writeFileSync(join(out, "playwright.log"), stdout + stderr);
  } finally {
    await server.close();
  }
}

function digest(path: string) {
  const data = readFileSync(path);
  return { path, sizeBytes: data.length, sha256: createHash("sha256").update(data).digest("hex") };
}

async function main() {
  const request: Request = JSON.parse(readFileSync(0, "utf8"));
  const { workloads, rounds, host, browserRuntime: runtime, skipMissingFixtures } = request;
  const out = resolve(request.out);
  const variants = request.variants.map(variant => ({ ...variant, file: resolve(variant.file) }));

  const writerPath = request.imageWriter ?? join(repo, "local-binaries/kandelo_image_module32.wasm");
  const missingWriter = request.imageWriter === null && !existsSync(writerPath);
  // A missing local writer is enough to skip. Avoid resolving package
  // artifacts in that case, which can provision the resolver on a fresh tree.
  const image = request.image
    ?? (request.packageMode && !missingWriter ? tryResolveBinary("programs/rootfs.kandelo-disk") : null);
  const kernel = request.kernel
    ?? (image && !missingWriter ? tryResolveBinary("kernel.wasm") : null);
  const missing = missingWriter ? "image writer Wasm" : !image ? "guest fixture image" : !kernel ? "kernel Wasm" : null;
  if (missing && skipMissingFixtures) {
    const result = { status: "skipped", reason: `missing ${missing}`, workloads: workloads.map(workload => workload.name) };
    writeFileSync(join(out, "summary.json"), JSON.stringify(result, null, 2) + "\n");
    console.log(`Skipping performance workloads: ${result.reason}`);
    return;
  }
  if (!image || !kernel || missing) {
    throw new Error(`Provide benchmark inputs with --image, --kernel, and --image-writer. Missing ${missing}`);
  }
  const base = readFileSync(image);
  const writer = readFileSync(writerPath);
  const kernelPath = resolve(kernel);
  const kernelBytes = Uint8Array.from(readFileSync(kernelPath));
  const inputs = { image: digest(resolve(image)), kernel: digest(kernelPath), imageWriter: digest(resolve(writerPath)),
    variants: variants.map(({ name, file }) => ({ name, ...digest(file) })) };

  console.log(`Performance output: ${out}`);
  for (const workload of workloads) {
    const dir = join(out, workload.name);
    mkdirSync(dir);
    if (workload.fixtureDir && !existsSync(workload.fixtureDir) && skipMissingFixtures) {
      const reason = `missing fixture directory ${workload.fixtureDir}`;
      writeFileSync(join(dir, "summary.json"), JSON.stringify({ status: "skipped", reason }, null, 2) + "\n");
      console.log(`Skipping ${workload.name}: ${reason}`);
      continue;
    }
    for (const [index, variant] of variants.entries()) {
      writeFileSync(join(dir, `image-${index}.kandelo-disk`), await stageImage(base, writer, workload, variant));
    }
    const images = variants.map((_, index) => join(dir, `image-${index}.kandelo-disk`));
    const samplesFile = join(dir, "samples.jsonl");
    let version = process.versions.node;
    if (host === "browser") {
      await runBrowser(dir, { workload, variants: variants.map(v => v.name), rounds }, runtime, kernelPath);
      version = JSON.parse(readFileSync(join(dir, "runtime.json"), "utf8")).version;
    } else {
      const staged = images.map(path => readFileSync(path));
      for (let round = 0; round < rounds; round++) {
        for (const [index, variant] of programOrder([...variants.entries()], round)) {
          const sample = await measureProgram(round, variant.name, workload, (stdout, stderr) => {
            const machine = new NodeKernelHost({
              rootfsImage: staged[index],
              onStdout: (_pid, data) => stdout(data), onStderr: (_pid, data) => stderr(data),
            });
            return {
              ready: machine.init(kernelBytes.slice().buffer),
              run: async () => (await machine.spawnFromVfs(workload.argv[0], workload.argv, {
                cwd: workload.cwd, env: ["PATH=/usr/bin:/bin", "HOME=/tmp", "LC_ALL=C"],
              })).exit,
              destroy: () => machine.destroy(),
            };
          });
          appendFileSync(samplesFile, JSON.stringify(sample) + "\n");
          if (sample.failure) throw new Error(`${variant.name}: ${sample.failure}. See ${samplesFile}`);
        }
      }
    }
    const samples: ProgramSample[] = readFileSync(samplesFile, "utf8").trimEnd().split("\n").map(line => JSON.parse(line));
    const summary = {
      workload, host, browserRuntime: host === "browser" ? runtime : undefined, runtimeVersion: version,
      engineVersion: host === "node" ? process.versions.v8 : undefined, platform: process.platform, arch: process.arch,
      rounds, inputs, stagedImages: images.map(digest),
      results: variants.map(({ name }) => {
        const times = samples.filter(sample => sample.variant === name).map(sample => sample.elapsedMs).sort((a, b) => a - b);
        if (times.length !== rounds) throw new Error(`Incomplete samples for ${name}`);
        return { variant: name, medianMs: (times[Math.floor((times.length - 1) / 2)] + times[Math.floor(times.length / 2)]) / 2 };
      }),
    };
    writeFileSync(join(dir, "summary.json"), JSON.stringify(summary, null, 2) + "\n");
    console.log(`${workload.name}: ${summary.results.map(result => `${result.variant} ${result.medianMs.toFixed(2)} ms`).join(", ")}`);
  }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
