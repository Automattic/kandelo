import { configDefaults, defineConfig } from "vitest/config";
import { fileURLToPath } from "node:url";
import { dirname, resolve } from "node:path";
import { ensureBindings } from "./scripts/ensure-bindings.mjs";

ensureBindings();

const __dirname = dirname(fileURLToPath(import.meta.url));
const viteUrlStub = resolve(__dirname, "test/fixtures/vite-url-stub.ts");

/**
 * Resolve the Vite-specific `?url` / `?worker&url` imports (and the
 * `@kernel-wasm` alias) to a plain string stub so vitest can load
 * modules that originate from the browser demos (e.g. BrowserComputer)
 * without spinning up a real Vite environment. Tests that need a real
 * Worker stub `globalThis.Worker` directly.
 */
export default defineConfig({
  resolve: {
    alias: {
      "@host": resolve(__dirname, "src"),
    },
  },
  plugins: [
    {
      name: "vitest-stub-vite-url-imports",
      enforce: "pre",
      resolveId(source: string) {
        if (source === "@kernel-wasm" || source === "@kernel-wasm?url") {
          return viteUrlStub;
        }
        if (source.endsWith("?url") || source.endsWith("?worker&url")) {
          return viteUrlStub;
        }
        return null;
      },
    },
  ],
  test: {
    include: [
      "test/**/*.test.ts",
      "../web-libs/**/*.test.ts",
      "../packages/registry/*/test/**/*.test.ts",
      "../tests/package-system/**/*.test.ts",
      "../examples/dlopen/**/*.test.ts",
      "../scripts/**/*.test.mjs",
    ],
    // check-pages-vfs-product-registry.test.mjs and vfs-product-catalog.test.mjs
    // use node's built-in `node:test` runner, not vitest's `describe`/`it`.
    // Their `test()` calls schedule against node:test's own runner on import,
    // so vitest collects zero suites from them and reports the file as a
    // failed "no test suite found" run regardless of whether the underlying
    // assertions pass. They are unrelated to this suite; exclude them here
    // rather than have the broad scripts/**/*.test.mjs glob swallow them.
    exclude: [
      ...configDefaults.exclude,
      "../scripts/check-pages-vfs-product-registry.test.mjs",
      "../scripts/vfs-product-catalog.test.mjs",
    ],
    // Tests that need no build, or build their own programs, need neither
    // (source-tests and libc-shared-programs in scripts/ci-pr-check.sh).
    globalSetup: process.env.KANDELO_TEST_SETUP === "none"
      ? [] : ["test/global-setup.ts", "test/shared-memory-tool-setup.ts"],
    // The default reporter counts a file that never loaded as a failed file,
    // and reports a zero-test run as a pass. The suite-health line keeps
    // "did not run" apart from "ran and failed", so a green or "nothing new
    // failed" run is not mistaken for coverage. Why it exists in detail:
    // test/support/suite-health-reporter.ts.
    reporters: ["default", "./test/support/suite-health-reporter.ts"],
    // Keep test files in child processes. The suite itself starts many
    // worker_threads and large shared Wasm memories; nesting that work inside
    // Vitest's thread pool has historically made task reporting unreliable
    // under GitHub runner contention.
    pool: "forks",
    // The SDK lowers exceptions and setjmp to modern wasm-EH
    // (`-wasm-use-legacy-eh=false`), so every guest built from it needs
    // V8's exnref support. The conformance runners pass this flag on
    // their own node invocations; vitest workers default to an empty
    // execArgv and must be given it explicitly.
    execArgv: ["--experimental-wasm-exnref"],
    // Fork-heavy files launch their own process workers. Keep local runs
    // parallel, but serialize CI files so guest timeouts measure the runtime
    // behavior under test instead of runner oversubscription.
    // Guest helpers enforce their own 30-second execution deadline after
    // artifact resolution and host startup. Leave room for that setup and
    // for the test to receive the helper's result or explicit timeout.
    testTimeout: 45_000,
    teardownTimeout: 60_000,
    // Vitest 4 removed poolOptions.forks.maxForks; maxWorkers is the current
    // top-level equivalent.
    maxWorkers: process.env.CI ? 1 : 4,
  },
});
