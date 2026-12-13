#!/usr/bin/env tsx
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join, resolve } from "node:path";
import { chromium, type BrowserContext } from "playwright";

import { ViteStartupOutput } from "./vite-startup-output";

const REPO_ROOT = resolve(new URL(".", import.meta.url).pathname, "..");
const BROWSER_DIR = resolve(REPO_ROOT, "apps/browser-demos");
const VFS_IMAGE = resolve(REPO_ROOT, process.env.SQLITE_TEST_VFS_OUT || "apps/browser-demos/public/sqlite-test.kandelo-disk");
const VITE_HOST = "127.0.0.1";
const VITE_BASE_PORT = Number(process.env.SQLITE_TEST_VITE_PORT ?? 5200);
const SQLITE_TEST_UID = Number(process.env.SQLITE_TEST_UID ?? 1000);
const SQLITE_TEST_GID = Number(process.env.SQLITE_TEST_GID ?? 1000);

interface BrowserArtifact {
  path: string;
  base64: string;
}

interface BrowserSqliteResult {
  test: string;
  exitCode: number;
  stdout: string;
  stderr: string;
  error?: string;
  durationMs: number;
  artifacts?: BrowserArtifact[];
}

interface BrowserArtifactSnapshot {
  durationMs: number;
  artifacts?: BrowserArtifact[];
}

function isPortAvailable(port: number): Promise<boolean> {
  return new Promise((resolvePromise) => {
    const server = createServer();
    server.once("error", () => resolvePromise(false));
    server.once("listening", () => {
      server.close(() => resolvePromise(true));
    });
    server.listen(port, VITE_HOST);
  });
}

async function findVitePort(): Promise<number> {
  for (let port = VITE_BASE_PORT; port < VITE_BASE_PORT + 50; port++) {
    if (await isPortAvailable(port)) return port;
  }
  throw new Error(`No available Vite port found starting at ${VITE_BASE_PORT}`);
}

async function startViteServer(port: number, cacheDir: string): Promise<ChildProcess> {
  return new Promise((resolvePromise, reject) => {
    const proc = spawn(
      "npx",
      [
        "vite",
        "--config", resolve(BROWSER_DIR, "vite.config.ts"),
        "--host", VITE_HOST,
        "--port", String(port),
        "--strictPort",
      ],
      {
        cwd: BROWSER_DIR,
        stdio: ["ignore", "pipe", "pipe"],
        env: {
          ...process.env,
          KANDELO_BROWSER_DEMO_INPUTS: "",
          KANDELO_BROWSER_TEST_NO_HMR: "1",
          KANDELO_BROWSER_TEST_VITE_CACHE_DIR: cacheDir,
        },
      },
    );
    let started = false;
    const startupOutput = new ViteStartupOutput();
    const timeout = setTimeout(() => {
      if (!started) {
        proc.kill();
        reject(new Error("Vite server did not start within 30s"));
      }
    }, 30_000);
    proc.stdout!.on("data", (data: Buffer) => {
      const text = data.toString();
      process.stderr.write(`[vite] ${text}`);
      if (!started && startupOutput.push(text)) {
        started = true;
        clearTimeout(timeout);
        setTimeout(() => resolvePromise(proc), 500);
      }
    });
    proc.stderr!.on("data", (data: Buffer) => process.stderr.write(`[vite] ${data}`));
    proc.on("exit", (code) => {
      if (!started) {
        clearTimeout(timeout);
        reject(new Error(`Vite exited with code ${code}`));
      }
    });
  });
}

function writeArtifacts(resultsDir: string, artifacts: BrowserArtifact[] | undefined): void {
  if (!resultsDir || !artifacts) return;
  mkdirSync(resultsDir, { recursive: true });
  for (const artifact of artifacts) {
    const basename = artifact.path.split("/").pop();
    if (!basename) continue;
    writeFileSync(resolve(resultsDir, basename), Buffer.from(artifact.base64, "base64"));
  }
}

function inferDisplayName(command: string[]): string {
  const tests = command.filter((arg) => arg.endsWith(".test"));
  if (tests.length > 0) return tests[tests.length - 1];
  return command.join(" ");
}

function writeDirectOutcomeArtifacts(resultsDir: string, command: string[], stdout: string, stderr: string): boolean {
  if (!resultsDir) return true;
  mkdirSync(resultsDir, { recursive: true });
  const stdoutPath = resolve(resultsDir, "runner.stdout");
  const stderrPath = resolve(resultsDir, "runner.stderr");
  const dbPath = resolve(resultsDir, "testrunner.db");
  writeFileSync(stdoutPath, stdout);
  writeFileSync(stderrPath, stderr);
  const sourceArgs = existsSync(dbPath)
    ? ["--db", dbPath]
    : ["--stdout-file", stdoutPath, "--display-name", inferDisplayName(command)];
  const outcome = spawnSync(
    "python3",
    [
      resolve(REPO_ROOT, "scripts/sqlite-case-outcomes.py"),
      ...sourceArgs,
      "--results-dir", resultsDir,
      "--host", "browser",
    ],
    { cwd: REPO_ROOT, stdio: "inherit" },
  );
  if (outcome.status !== 0) {
    console.error(`[sqlite-outcomes] case outcome extraction failed with status ${outcome.status}`);
  }
  return outcome.status === 0;
}

async function main() {
  const argv = process.argv.slice(2);
  let timeoutMs = 600_000;
  let resultsDir = "";
  const command: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--timeout-ms") {
      timeoutMs = Number(argv[++i]);
    } else if (argv[i] === "--results-dir") {
      resultsDir = resolve(argv[++i]);
    } else {
      command.push(argv[i]);
    }
  }
  if (command.length === 0) {
    console.error("Usage: browser-sqlite-official-runner.ts [--timeout-ms N] testfixture-argv...");
    process.exit(1);
  }

  if (!existsSync(VFS_IMAGE) || process.env.SQLITE_OFFICIAL_REBUILD_VFS === "1") {
    await new Promise<void>((resolveDone, reject) => {
      const proc = spawn("bash", [resolve(REPO_ROOT, "images/vfs/scripts/build-sqlite-test-vfs-image.sh")], {
        cwd: REPO_ROOT,
        stdio: "inherit",
        env: { ...process.env, SQLITE_TEST_VFS_OUT: VFS_IMAGE },
      });
      proc.on("exit", (code) => code === 0 ? resolveDone() : reject(new Error(`VFS build exited ${code}`)));
    });
  }

  const fixtureImage = readFileSync(VFS_IMAGE);
  // SQLite cohorts can run concurrently and can share an installed node_modules.
  // Vite replaces its optimized dependency directory. Give each run its own.
  const scratchRoot = resolve(REPO_ROOT, ".scratch");
  mkdirSync(scratchRoot, { recursive: true });
  const runDirectory = mkdtempSync(join(scratchRoot, "sqlite-browser-"));
  let vite: ChildProcess | null = null;
  let context: BrowserContext | null = null;
  let latestArtifacts: BrowserArtifact[] | undefined;
  try {
    const vitePort = await findVitePort();
    vite = await startViteServer(vitePort, join(runDirectory, "vite-cache"));
    // Use a disposable on-disk profile so large SQLite sorts have disk-backed OPFS.
    context = await chromium.launchPersistentContext(join(runDirectory, "profile"), { args: ["--enable-features=SharedArrayBuffer"] });
    const page = context.pages()[0] ?? await context.newPage();
    // The VFS builder supplies this product, outside Vite's production
    // public snapshot. Serve the exact product bytes for this test run.
    await page.route(`http://${VITE_HOST}:${vitePort}/sqlite-test.kandelo-disk`, route =>
      route.fulfill({ body: fixtureImage, contentType: "application/octet-stream" }),
    );
    await page.exposeFunction("__sqliteArtifactSnapshot", (snapshot: BrowserArtifactSnapshot) => {
      if (snapshot.artifacts?.length) latestArtifacts = snapshot.artifacts;
    });
    page.on("console", (msg) => {
      if (msg.text().startsWith("[sqlite-progress]") || msg.text().startsWith("[sqlite-storage]")) {
        console.error(`[browser] ${msg.text()}`);
      } else if (msg.type() === "error" || msg.type() === "warning") {
        console.error(`[browser:${msg.type()}] ${msg.text()}`);
      }
    });
    page.on("pageerror", (err) => {
      console.error(`[browser:pageerror] ${err.stack || err.message}`);
    });
    page.on("crash", () => {
      console.error("[browser:crash] page crashed");
    });
    page.on("close", () => {
      console.error("[browser:close] page closed");
    });
    page.on("framenavigated", (frame) => {
      if (frame === page.mainFrame()) {
        console.error(`[browser:navigation] ${frame.url()}`);
      }
    });
    page.on("requestfailed", (request) => {
      const failure = request.failure();
      console.error(`[browser:requestfailed] ${request.url()} ${failure?.errorText ?? ""}`);
    });
    await page.goto(`http://${VITE_HOST}:${vitePort}/pages/sqlite-test/`);
    await page.waitForFunction(() => (window as any).__sqliteTestReady === true, {}, { timeout: 180_000 });
    let result: BrowserSqliteResult;
    try {
      result = await page.evaluate(
        ({ command, timeoutMs, uid, gid }) => (window as any).__runSqliteCommand(command, timeoutMs, { uid, gid, fileBacked: true }),
        { command, timeoutMs, uid: SQLITE_TEST_UID, gid: SQLITE_TEST_GID },
      );
    } catch (err) {
      writeArtifacts(resultsDir, latestArtifacts);
      throw err;
    }
    if (!result.artifacts && latestArtifacts) result.artifacts = latestArtifacts;
    writeArtifacts(resultsDir, result.artifacts);
    const outcomesOk = writeDirectOutcomeArtifacts(resultsDir, command, result.stdout, result.stderr);
    if (result.stdout) process.stdout.write(result.stdout);
    if (result.stderr) process.stderr.write(result.stderr);
    if (result.error) process.stderr.write(`${result.error}\n`);
    process.exitCode = result.exitCode === 0 && outcomesOk ? 0 : 1;
    return;
  } finally {
    await context?.close().catch(() => {});
    if (vite) {
      vite.kill();
      await new Promise<void>((resolveDone) => {
        vite!.on("exit", () => resolveDone());
        setTimeout(resolveDone, 2000);
      });
    }
    rmSync(runDirectory, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error(err?.stack || err?.message || String(err));
  process.exit(1);
});
