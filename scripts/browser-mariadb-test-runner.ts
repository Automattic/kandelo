/**
 * Browser MariaDB test runner — executes mysql-test suite in headless Chromium.
 *
 * Launches a Vite dev server, opens the mariadb-test page (which boots
 * MariaDB via SystemInit), then runs each test via window.__runMariadbTest().
 *
 * Usage:
 *   npx tsx scripts/browser-mariadb-test-runner.ts [test1 test2 ...]
 *   npx tsx scripts/browser-mariadb-test-runner.ts --json
 */
import { chromium, type Browser, type Page, type BrowserContext } from "playwright";
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { execFileSync, spawn, type ChildProcess } from "node:child_process";

import { resolveBinary } from "../host/src/shared/binary-resolver";
import { MARIADB_TEST_IMAGE_URL } from "../packages/registry/mariadb/test/environment";
import { mariaDbStockCommand } from "../packages/registry/mariadb/test/stock-command";
import { ViteStartupOutput } from "./vite-startup-output";

const REPO_ROOT = resolve(new URL(".", import.meta.url).pathname, "..");
const BROWSER_DIR = resolve(REPO_ROOT, "apps/browser-demos");
// A fixed default port. --strictPort makes a taken port fail
// loudly instead of letting Vite move while page.goto keeps loading this
// port. Override with KANDELO_BROWSER_MARIADB_TEST_RUNNER_PORT.
const VITE_PORT = Number(
  process.env.KANDELO_BROWSER_MARIADB_TEST_RUNNER_PORT ?? 5198,
);
const VITE_ORIGIN = `http://127.0.0.1:${VITE_PORT}`;
const DEFAULT_TIMEOUT = 60_000;
const BOOT_TIMEOUT = 180_000; // MariaDB boot can take a while in browser

interface TestResult {
  test: string;
  status: "pass" | "fail" | "skip";
  time_ms: number;
  error?: string;
  stderr?: string;
  resetFailed?: true;
}

function ensureVfsProductCatalog(): void {
  const source = resolve(REPO_ROOT, "images/vfs/products");
  const catalog = resolve(source, "generated/catalog.json");
  if (existsSync(catalog)) return;

  const args = ["vfs", "products", "generate", "--source", source, "--out", catalog];
  // xtask uses its compile-time repository root for manifest validation.
  const options = { cwd: REPO_ROOT, stdio: "inherit" } as const;
  const host = /^host: (.+)$/m.exec(execFileSync("rustc", ["-vV"], { encoding: "utf8" }))?.[1];
  if (!host) throw new Error("rustc did not report its host target");
  execFileSync("cargo", ["run", "--locked", "--quiet", "-p", "xtask", "--target", host, "--", ...args], options);
}

let viteAlive = false;

async function startViteServer(): Promise<ChildProcess> {
  return new Promise((resolvePromise, reject) => {
    const proc = spawn(
      "npx",
      [
        "vite",
        "--config",
        resolve(BROWSER_DIR, "vite.config.ts"),
        "--host",
        "127.0.0.1",
        "--port",
        String(VITE_PORT),
        "--strictPort",
      ],
      {
        cwd: BROWSER_DIR,
        stdio: ["ignore", "pipe", "pipe"],
        env: { ...process.env },
      },
    );

    let started = false;
    let startupError = "";
    const startupOutput = new ViteStartupOutput();
    const timeout = setTimeout(() => {
      if (!started) {
        proc.kill();
        reject(new Error("Vite server did not start within 30s"));
      }
    }, 30_000);

    proc.stdout!.on("data", (data: Buffer) => {
      const text = data.toString();
      if (!started && startupOutput.push(text)) {
        started = true;
        viteAlive = true;
        clearTimeout(timeout);
        setTimeout(() => resolvePromise(proc), 500);
      }
    });

    proc.stderr!.on("data", (chunk: Buffer) => {
      if (!started) startupError = (startupError + chunk.toString().slice(-4000)).slice(-4000);
    });

    proc.on("exit", (code) => {
      viteAlive = false;
      if (!started) {
        clearTimeout(timeout);
        reject(new Error(`Vite exited with code ${code}: ${startupError.trim()}`));
      }
    });
  });
}

async function waitForMariadbReady(page: Page, stock = false): Promise<void> {
  await page.goto(`${VITE_ORIGIN}/pages/mariadb-test/?prepared-image${stock ? "&stock" : ""}`);
  await page.waitForFunction(
    () => (window as any).__mariadbTestReady === true,
    {},
    { timeout: BOOT_TIMEOUT },
  );
}

async function runTest(page: Page, testName: string, testTimeout: number): Promise<TestResult> {
  const start = performance.now();

  try {
    const result = await page.evaluate(
      async ({ name, timeout }) => {
        return await (window as any).__runMariadbTest(name, timeout);
      },
      { name: testName, timeout: testTimeout },
    );

    const elapsed = Math.round(performance.now() - start);
    if (result.resetFailed) {
      return {
        test: testName, status: "fail", time_ms: elapsed,
        error: `MariaDB reset failed: ${result.stderr}`, resetFailed: true,
      };
    }

    let status: "pass" | "fail" | "skip";
    if (result.exitCode === 0) status = "pass";
    else if (result.exitCode === 62) status = "skip";
    else status = "fail";

    return {
      test: testName,
      status,
      time_ms: elapsed,
      stderr: result.stderr || undefined,
      error: result.exitCode === -1 ? result.stderr : undefined,
    };
  } catch (err: any) {
    return {
      test: testName,
      status: "fail",
      time_ms: Math.round(performance.now() - start),
      error: err.message || String(err),
    };
  }
}

async function main() {
  const args = process.argv.slice(2);
  let testTimeout = DEFAULT_TIMEOUT;
  let jsonOutput = false;
  const stockMode = args[0] === "--stock";
  if (stockMode && !args[1]) throw new Error("The stock runner requires a private scratch directory");
  const stockScratch = stockMode ? resolve(args[1]) : undefined;
  const listOnly = stockMode && args[2] === "--list";
  const testNames = stockMode ? args.slice(listOnly ? 3 : 2) : [];
  if (stockMode) mariaDbStockCommand(testNames, listOnly);

  let batchSize = 0; // 0 = no batching

  for (let i = 0; !stockMode && i < args.length; i++) {
    if (args[i] === "--timeout" && args[i + 1]) {
      testTimeout = parseInt(args[i + 1], 10);
      i++;
    } else if (args[i] === "--json") {
      jsonOutput = true;
    } else if (args[i] === "--batch" && args[i + 1]) {
      batchSize = parseInt(args[i + 1], 10);
      i++;
    } else if (!args[i].startsWith("--")) {
      testNames.push(args[i]);
    }
  }

  if (!stockScratch && testNames.length === 0) {
    console.error("Usage: npx tsx scripts/browser-mariadb-test-runner.ts [--json] [--timeout <ms>] test1 test2 ...");
    process.exit(1);
  }

  if (!jsonOutput && !stockScratch) {
    console.error(`Running ${testNames.length} MariaDB test(s) in browser...`);
  }

  const imagePath = resolve(process.env.MARIADB_TEST_IMAGE
    || resolveBinary("programs/wasm32/mariadb-test.kandelo-disk"));
  let stockImage: string | undefined;
  if (stockScratch) {
    const { prepareMariaDbStockImage } = await import("../packages/registry/mariadb/test/stock-inputs");
    stockImage = prepareMariaDbStockImage(imagePath, stockScratch);
  }

  const imageResponse = stockImage === undefined
    ? { body: readFileSync(imagePath) }
    : { path: stockImage };
  let viteProc: ChildProcess | null = null;
  let browser: Browser | null = null;
  let context: BrowserContext | null = null;

  try {
    ensureVfsProductCatalog();
    viteProc = await startViteServer();
    if (!jsonOutput) {
      console.error("Vite server ready.");
    }

    const launch = { args: ["--enable-features=SharedArrayBuffer"] };
    if (stockScratch) {
      context = await chromium.launchPersistentContext(resolve(stockScratch, "chromium"), launch);
    } else {
      browser = await chromium.launch(launch);
      context = await browser.newContext();
    }

    // Binding the prepared disk on the test origin gives the page the same
    // image across resets and keeps the stock image outside Vite's public tree.
    await context.route(VITE_ORIGIN + MARIADB_TEST_IMAGE_URL, route =>
      route.fulfill({ ...imageResponse, contentType: "application/octet-stream" }),
    );
    const page = await context.newPage();

    // Forward browser console errors for debugging
    page.on("console", (msg) => {
      if (msg.type() === "error") {
        console.error(`[browser] ${msg.text()}`);
      }
    });

    if (stockScratch) {
      await page.exposeFunction("__mariadbStockLog", (stream: "stdout" | "stderr", message: string) => {
        process[stream].write(message);
      });
      await waitForMariadbReady(page, true);
      process.exitCode = await page.evaluate(
        ({ names, listOnly }) => window.__runMariadbStock(names, listOnly),
        { names: testNames, listOnly },
      );
      return;
    }

    // Navigate and wait for MariaDB to boot
    if (!jsonOutput) {
      console.error("Waiting for MariaDB to boot in browser...");
    }
    await waitForMariadbReady(page);
    if (!jsonOutput) {
      console.error("MariaDB ready. Running tests...\n");
    }

    // Run each test
    const results: TestResult[] = [];
    let testsSinceBoot = 0;
    for (let i = 0; i < testNames.length; i++) {
      // Batch reload: reload page every N tests to prevent state accumulation
      if (batchSize > 0 && testsSinceBoot >= batchSize) {
        if (!jsonOutput) {
          process.stderr.write(`  Batch reload (${batchSize} tests done)...\n`);
        }
        try {
          await waitForMariadbReady(page);
          testsSinceBoot = 0;
        } catch {
          // If reload fails, abort remaining
          for (let j = i; j < testNames.length; j++) {
            const r: TestResult = { test: testNames[j], status: "fail", time_ms: 0, error: "server crashed" };
            results.push(r);
            if (jsonOutput) console.log(JSON.stringify(r));
          }
          break;
        }
      }

      const testName = testNames[i];
      let result = await runTest(page, testName, testTimeout);
      if (result.resetFailed) {
        // The harness has not executed this case yet. A prior upstream case
        // can leave a database directory that SQL DROP cannot remove.
        console.error(`MariaDB reset blocked ${testName}; starting a fresh guest`);
        try {
          await waitForMariadbReady(page);
          testsSinceBoot = 0;
          result = await runTest(page, testName, testTimeout);
        } catch (error) {
          result.error += ` Restart failed: ${error instanceof Error ? error.message : String(error)}`;
        }
      }
      results.push(result);
      testsSinceBoot++;

      if (jsonOutput) {
        console.log(JSON.stringify(result));
      } else {
        const statusStr = result.error === "TIMEOUT"
          ? "TIME"
          : result.error
            ? "ERROR"
            : result.status === "pass"
              ? "PASS"
              : result.status === "skip"
                ? "SKIP"
                : `FAIL(${result.error || ""})`;
        process.stderr.write(
          `[${i + 1}/${testNames.length}] ${statusStr} ${testName} (${result.time_ms}ms)\n`,
        );
      }

      // Detect timeout/hang — reload immediately
      const isTimeout = result.error === "TIMEOUT" || result.time_ms > testTimeout * 1.3;
      let needsReload = isTimeout || result.resetFailed === true;

      if (!needsReload) {
        try {
          const ready = await page.evaluate(() => (window as any).__mariadbTestReady);
          if (!ready) needsReload = true;
        } catch {
          needsReload = true;
        }
      }

      if (needsReload) {
        if (!jsonOutput) {
          process.stderr.write("  Rebooting MariaDB...\n");
        }
        try {
          await waitForMariadbReady(page);
          testsSinceBoot = 0;
        } catch {
          for (let j = i + 1; j < testNames.length; j++) {
            const r: TestResult = { test: testNames[j], status: "fail", time_ms: 0, error: "server crashed" };
            results.push(r);
            if (jsonOutput) console.log(JSON.stringify(r));
          }
          break;
        }
      }
    }

    // Print summary
    if (!jsonOutput) {
      const pass = results.filter((r) => r.status === "pass").length;
      const fail = results.filter((r) => r.status === "fail").length;
      const skip = results.filter((r) => r.status === "skip").length;

      console.error(`\n===== Browser MariaDB Test Results =====`);
      console.error(`PASS:    ${pass}`);
      console.error(`FAIL:    ${fail}`);
      console.error(`SKIP:    ${skip}`);
      console.error(`TOTAL:   ${results.length}`);
    }
  } finally {
    try {
      if (browser) await browser.close();
      else if (context) await context.close();
    } finally {
      if (viteProc) {
        viteProc.kill();
        await new Promise<void>((r) => {
          viteProc!.on("exit", () => r());
          setTimeout(r, 2000);
        });
      }
    }
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
