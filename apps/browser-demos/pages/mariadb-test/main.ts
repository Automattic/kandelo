/**
 * MariaDB mysql-test browser runner — boots a service-demo VFS image
 * with dinit bringing up:
 *
 *   mariadb-bootstrap (scripted, oneshot) → mariadb (process)
 *
 * Once port 3306 is listening, the page runs setup SQL via mysqltest
 * and exposes window.__runMariadbTest() for Playwright. Each test
 * invocation is a transient spawn of the product-owned `/usr/bin/mysqltest`;
 * those processes are not part of the dinit service tree.
 *
 * Process layout once boot completes (all IDs are kernel-assigned):
 *   dinit (--container)
 *   mariadb-bootstrap (exits cleanly after SQL drained)
 *   mariadb (daemon, port 3306)
 *   mysqltest (transient, one per __runMariadbTest call)
 */
import { BrowserKernel } from "@host/browser-kernel-host";
import kernelWasmUrl from "@kernel-wasm?url";
import {
  MARIADB_TEST_IMAGE_URL, MARIADB_TEST_ROOT, MARIADB_TEST_SOCKET, mariaDbTestEnvironment,
} from "../../../../packages/registry/mariadb/test/environment";
import productCatalog from "../../../../images/vfs/products/generated/catalog.json";
import { MARIADB_GID, MARIADB_UID } from "../../lib/init/mariadb-image-layout";
import {
  hostMountSpecFromProductMounts,
  type VfsMountIntentV1,
} from "../../../../host/src/vfs/product-mount-contract";

const MYSQL_PORT = 3306;
const MARIADB_PRODUCT = productCatalog.products.find(
  ({ manifest }) => manifest.id === "test-mariadb",
);
if (MARIADB_PRODUCT === undefined) {
  throw new Error("test-mariadb is absent from the canonical VFS product catalog");
}
const MARIADB_BOOT = MARIADB_PRODUCT.manifest.boot;
const MARIADB_MOUNTS = hostMountSpecFromProductMounts(
  MARIADB_PRODUCT.manifest.mounts as VfsMountIntentV1[],
);

const MARIADB_TEST_VFS_IMPORTERS = {
  ...import.meta.glob("../../../../local-binaries/programs/wasm32/mariadb-test.kandelo-disk", {
    query: "?url",
    import: "default",
  }),
  ...import.meta.glob("../../../../binaries/programs/wasm32/mariadb-test.kandelo-disk", {
    query: "?url",
    import: "default",
  }),
} as Record<string, () => Promise<string>>;

async function mariadbTestVfsUrl(): Promise<string> {
  if (new URLSearchParams(location.search).has("prepared-image")) {
    return MARIADB_TEST_IMAGE_URL;
  }
  for (const importer of Object.values(MARIADB_TEST_VFS_IMPORTERS)) {
    return importer();
  }
  throw new Error(
    "mariadb-test.kandelo-disk is not built. Run: bash images/vfs/scripts/build-mariadb-test-vfs-image.sh",
  );
}

interface TestResult {
  exitCode: number;
  durationMs: number;
  stderr: string;
  resetFailed?: true;
}

declare global {
  interface Window {
    __mariadbTestReady: boolean;
    __runMariadbTest: (testName: string, timeoutMs?: number) => Promise<TestResult>;
  }
}

const statusEl = document.getElementById("status")!;
const logEl = document.getElementById("log")!;
const decoder = new TextDecoder();

function appendLog(text: string, cls?: string) {
  const span = document.createElement("span");
  if (cls) span.className = cls;
  span.textContent = text;
  logEl.appendChild(span);
  logEl.scrollTop = logEl.scrollHeight;
}

let kernel: BrowserKernel | null = null;
let testStderr = "";

async function runMysqlTestCommand(
  testName: string,
  testFile: string,
  timeoutMs: number,
): Promise<TestResult> {
  if (!kernel) {
    throw new Error("Kernel is not initialized");
  }

  const start = performance.now();
  testStderr = "";

  const argv = [
    "mysqltest", "--no-defaults",
    "--host=127.0.0.1", "--port=3306",
    "--user=root", "--database=test",
    `--test-file=${testFile}`,
    `--basedir=${MARIADB_TEST_ROOT}`,
    "--tmpdir=/tmp",
    "--silent",
    "--protocol=tcp",
    `--socket=${MARIADB_TEST_SOCKET}`,
  ];

  try {
    const exitCode = await Promise.race([
      kernel.spawnFromVfs("/usr/bin/mysqltest", argv, {
        env: mariaDbTestEnvironment(MYSQL_PORT),
        cwd: MARIADB_TEST_ROOT,
        // The upstream client copies table files that the server later opens.
        uid: MARIADB_UID,
        gid: MARIADB_GID,
      }).then(({ exit }) => exit),
      new Promise<number>((_, reject) =>
        setTimeout(() => reject(new Error("TIMEOUT")), timeoutMs),
      ),
    ]);

    return {
      exitCode,
      durationMs: Math.round(performance.now() - start),
      stderr: testStderr.slice(-2000),
    };
  } catch (e: any) {
    return {
      exitCode: -1,
      durationMs: Math.round(performance.now() - start),
      stderr: e.message === "TIMEOUT" ? "TIMEOUT" : e.message,
    };
  }
}

async function init() {
  statusEl.textContent = "Loading resources...";

  const fetchKernel = async () => {
    const response = await fetch(kernelWasmUrl, { cache: "no-store", credentials: "omit" });
    if (!response.ok) throw new Error(`kernel fetch failed: ${response.status}`);
    return response.arrayBuffer();
  };
  const fetchImage = async () => {
    const url = await mariadbTestVfsUrl();
    const response = await fetch(url);
    if (!response.ok) {
      throw new Error(`Failed to load VFS image from ${url} (${response.status}). Run: ./run.sh build mariadb-test`);
    }
    return response;
  };

  const parameters = new URLSearchParams(location.search);
  if (parameters.has("prepared-image") && parameters.has("stock")) {
    const { runMariadbStock } = await import("./stock");
    window.__runMariadbStock = async (names, listOnly) => {
      statusEl.textContent = listOnly ? "Listing stock MariaDB cases" : "Running stock MariaDB suite";
      const [kernelBytes, response] = await Promise.all([fetchKernel(), fetchImage()]);
      const code = await runMariadbStock(kernelBytes, response, names, listOnly);
      statusEl.textContent = `Stock MariaDB suite exited with code ${code}`;
      return code;
    };
    window.__mariadbTestReady = true;
    statusEl.textContent = "Ready for stock MariaDB test commands";
    return;
  }

  const [kernelBytes, vfsImageBuf] = await Promise.all([
    fetchKernel(),
    fetchImage().then(response => response.arrayBuffer()),
  ]);

  const vfsImage = new Uint8Array(vfsImageBuf);

  appendLog(
    `Loaded: kernel ${(kernelBytes.byteLength / 1024).toFixed(0)}KB, ` +
    `VFS image ${(vfsImage.byteLength / (1024 * 1024)).toFixed(1)}MB\n`,
    "info",
  );

  statusEl.textContent = "Booting MariaDB via dinit...";
  appendLog("Booting MariaDB via dinit...\n", "info");

  let portReadyResolve: (() => void) | null = null;
  const portReady = new Promise<void>((resolve) => { portReadyResolve = resolve; });

  kernel = new BrowserKernel({
    kernelOwnedFs: true,
    maxTotalProcessMemoryBytes: 12 * 1024 ** 3,
    onStdout: (_data) => {
      // Server stdout — mostly noise, ignore for tests.
    },
    onStderr: (data) => {
      testStderr += decoder.decode(data);
    },
    onListenTcp: (_pid, _fd, port) => {
      appendLog(`service listening on :${port}\n`, "info");
      if (port === MYSQL_PORT) portReadyResolve?.();
    },
  });

  const { exit } = await kernel.boot({
    kernelWasm: kernelBytes,
    vfsImage,
    lazyUrlBase: import.meta.env.BASE_URL,
    rootfsMountSpec: MARIADB_MOUNTS,
    argv: [...MARIADB_BOOT.argv],
    env: Object.entries(MARIADB_BOOT.env).map(
      ([name, value]) => `${name}=${value}`,
    ),
    cwd: MARIADB_BOOT.cwd,
    uid: MARIADB_BOOT.uid,
    gid: MARIADB_BOOT.gid,
  });

  // Surface dinit exit if it ever happens — should not while tests run.
  exit.then((code) => {
    appendLog(`\ndinit exited with code ${code}\n`, "info");
    statusEl.textContent = `dinit exited with code ${code}`;
  });

  await portReady;
  appendLog("Server ready on port 3306.\n", "info");

  // Setup SQL needs a brief retry — port-bind happens before
  // the server's accept loop is fully ready.
  statusEl.textContent = "Running setup SQL...";
  let setupResult: TestResult | null = null;
  for (let attempt = 1; attempt <= 5; attempt++) {
    setupResult = await runMysqlTestCommand("__setup", "/var/lib/kandelo-tests/mariadb/main/__setup.test", 30000);
    if (setupResult.exitCode === 0) break;
    appendLog(`Setup attempt ${attempt} failed (exit ${setupResult.exitCode}); retrying...\n`, "info");
    await new Promise((r) => setTimeout(r, 1000));
  }
  if (!setupResult || setupResult.exitCode !== 0) {
    throw new Error(
      `MariaDB setup failed: ${setupResult?.stderr ?? "no result"}`,
    );
  } else {
    appendLog("Setup SQL complete.\n", "info");
  }

  window.__runMariadbTest = async (testName: string, timeoutMs = 60000): Promise<TestResult> => {
    const resetResult = await runMysqlTestCommand("__reset", "/var/lib/kandelo-tests/mariadb/main/__reset.test", 15000);
    if (resetResult.exitCode !== 0) {
      return { ...resetResult, resetFailed: true };
    }
    const testFile = `/var/lib/kandelo-tests/mariadb/main/${testName}.test`;
    return runMysqlTestCommand(testName, testFile, timeoutMs);
  };

  window.__mariadbTestReady = true;
  statusEl.textContent = "Ready — waiting for test commands";
  appendLog("Test runner ready.\n", "info");
}

init().catch((err) => {
  statusEl.textContent = `Error: ${err.message}`;
  appendLog(`Error: ${err.message}\n`, "error");
  console.error("MariaDB test runner init failed:", err);
});
