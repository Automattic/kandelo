import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { build as viteBuild, createServer, loadConfigFromFile, preview as vitePreview, type Plugin } from "vite";

const appRoot = dirname(fileURLToPath(import.meta.url));
const configFile = join(appRoot, "vite.config.ts");
const rejectedBases = [
  "",
  "a/",
  "./",
  "../a/",
  "/a",
  "//a/",
  "https://example/a/",
  "/a//b/",
  "/a/./",
  "/a/../b/",
  "/a/%2e/",
  "/a/%2E%2E/b/",
  "/a/%252e%252e/b/",
  "/a/%2f/b/",
  "/a/%5c/b/",
  "/a\\b/",
  "/a/?q=1",
  "/a/#x",
  "/a/\0/",
];

function loadedPlugins(value: unknown): Plugin[] {
  const config = value as { config?: { plugins?: unknown[] } };
  return (config.config?.plugins ?? []).flat(Infinity) as Plugin[];
}

async function invokePluginHook<K extends "configResolved" | "resolveId" | "transformIndexHtml">(
  plugin: Plugin,
  name: K,
  ...arguments_: unknown[]
): Promise<unknown> {
  if (name === "transformIndexHtml") {
    const hook = plugin.transformIndexHtml;
    const handler = typeof hook === "function" ? hook : hook?.handler;
    if (handler) return await handler.apply({} as never, arguments_ as never);
  } else if (name === "resolveId") {
    const hook = plugin.resolveId;
    const handler = typeof hook === "function" ? hook : hook?.handler;
    if (handler) return await handler.apply({} as never, arguments_ as never);
  } else {
    const hook = plugin.configResolved;
    const handler = typeof hook === "function" ? hook : hook?.handler;
    if (handler) return await handler.apply({} as never, arguments_ as never);
  }
  throw new Error(`plugin ${plugin.name} lacks ${name}`);
}

async function withViteBase<T>(base: string, run: () => Promise<T>): Promise<T> {
  const savedEnvironment = process.env;
  try {
    // Assigning one process.env property truncates at NUL before Vite can
    // validate the raw input. A temporary plain environment preserves the
    // exact spelling exercised by the configuration boundary.
    process.env = { ...savedEnvironment, VITE_BASE: base };
    return await run();
  } finally {
    process.env = savedEnvironment;
  }
}

test("binary URL imports are external during the dependency scan", async () => {
  const loaded = await loadConfigFromFile(
    { command: "serve", mode: "development" },
    configFile,
    undefined,
    "silent",
  );
  assert.ok(loaded);
  const plugin = loadedPlugins(loaded).find(
    (candidate) => candidate.name === "resolve-binaries-alias",
  );
  assert.ok(plugin);
  const source = "@binaries/programs/wasm32/bash/bash.wasm?url";
  const resolved = await invokePluginHook(
    plugin,
    "resolveId",
    source,
    "/repo/apps/browser-demos/example.ts",
    { scan: true },
  );
  assert.deepEqual(resolved, { id: source, external: true });
});

test("browser test servers use the selected cache and disable hot updates", async () => {
  const savedNoHmr = process.env.KANDELO_BROWSER_TEST_NO_HMR;
  const savedCacheDir = process.env.KANDELO_BROWSER_TEST_VITE_CACHE_DIR;
  const cacheDir = mkdtempSync(join(tmpdir(), "kandelo-vite-test-deps-"));
  try {
    process.env.KANDELO_BROWSER_TEST_NO_HMR = "1";
    process.env.KANDELO_BROWSER_TEST_VITE_CACHE_DIR = cacheDir;
    const server = await createServer({
      configFile,
      logLevel: "silent",
      server: { middlewareMode: true, watch: null },
    });
    try {
      assert.equal(server.config.server.hmr, false);
      assert.equal(server.config.server.ws, false);
      assert.equal(server.config.optimizeDeps.noDiscovery, true);
      assert.equal(server.config.cacheDir, cacheDir);
      const client = await server.transformRequest("/@vite/client");
      assert.ok(client);
      assert.doesNotMatch(client.code, /transport\.connect\(createHMRHandler\(handleMessage\)\)/);
      assert.match(client.code, /export \{[^}]*\bupdateStyle\b/);
    } finally {
      await server.close();
    }
  } finally {
    rmSync(cacheDir, { recursive: true, force: true });
    if (savedNoHmr === undefined) delete process.env.KANDELO_BROWSER_TEST_NO_HMR;
    else process.env.KANDELO_BROWSER_TEST_NO_HMR = savedNoHmr;
    if (savedCacheDir === undefined) delete process.env.KANDELO_BROWSER_TEST_VITE_CACHE_DIR;
    else process.env.KANDELO_BROWSER_TEST_VITE_CACHE_DIR = savedCacheDir;
  }
});

test("an absolute /a/ prefix reaches Vite and generated browser HTML", async () => {
  await withViteBase("/a/", async () => {
    const loaded = await loadConfigFromFile(
      { command: "build", mode: "production" },
      configFile,
      undefined,
      "silent",
    );
    assert.ok(loaded);
    assert.equal(loaded.config.base, "/a/");

    const plugins = loadedPlugins(loaded);
    const resolvedConfig = {
      ...loaded.config,
      base: "/a/",
      command: "build",
    };
    let html = '<html><head></head><body><a href="/pages/kandelo/">Open</a></body></html>';
    for (const name of ["rewrite-nav-links", "inject-coi-service-worker"]) {
      const plugin = plugins.find((candidate) => candidate.name === name);
      assert.ok(plugin, name);
      await invokePluginHook(plugin, "configResolved", resolvedConfig);
      html = await invokePluginHook(plugin, "transformIndexHtml", html) as string;
    }

    assert.match(html, /src="\/a\/service-worker\.js"/u);
    assert.match(html, /href="\/a\/pages\/kandelo\/"/u);
  });
});

test("invalid deployment bases fail during config loading before output exists", async () => {
  const root = mkdtempSync(join(tmpdir(), "kandelo-deployment-base-config-"));
  try {
    for (const [index, base] of rejectedBases.entries()) {
      const output = join(root, `output-${index}`);
      await assert.rejects(
        withViteBase(base, async () => {
          await viteBuild({
            build: { outDir: output },
            configFile,
            logLevel: "silent",
            mode: "production",
          });
        }),
        /deployment base is invalid/iu,
        JSON.stringify(base),
      );
      assert.equal(existsSync(output), false, JSON.stringify(base));
    }
  } finally {
    rmSync(root, { force: true, recursive: true });
  }
});

test("Pages asset-group directory requires a private map", async () => {
  const savedEnvironment = process.env;
  try {
    process.env = {
      ...savedEnvironment,
      KANDELO_PAGES_VFS_ASSET_GROUP_DIR: "/private/tmp/vfs-group",
      VITE_BASE: "/a/",
    };
    delete process.env.KANDELO_PAGES_PRODUCT_MAP;
    await assert.rejects(
      loadConfigFromFile(
        { command: "build", mode: "production" },
        configFile,
        undefined,
        "silent",
      ),
      /requires KANDELO_PAGES_PRODUCT_MAP/,
    );
  } finally {
    process.env = savedEnvironment;
  }
});

test("preview retains the built worker's group cache version when overriding its proxy", async () => {
  const output = mkdtempSync(join(tmpdir(), "kandelo-preview-worker-"));
  const source = readFileSync(join(appRoot, "public/service-worker.js"), "utf8");
  const marker = "null /*__KANDELO_VFS_LAZY_CACHE_VERSION__*/";
  const workerPath = join(output, "service-worker.js");
  const firstVersion = "a".repeat(64);
  const nextVersion = "b".repeat(64);
  writeFileSync(join(output, "index.html"), "<!doctype html><title>Preview</title>");
  writeFileSync(workerPath, source.replace(marker, JSON.stringify(firstVersion)));
  try {
    await withViteBase("/preview/", async () => {
      const server = await vitePreview({
        configFile, root: appRoot, logLevel: "silent",
        build: { outDir: output },
        preview: { host: "127.0.0.1", port: 0, strictPort: true },
      });
      try {
        const address = server.httpServer.address();
        assert.ok(address && typeof address !== "string");
        const url = `http://127.0.0.1:${address.port}/preview/service-worker.js`;
        const response = await fetch(url);
        assert.equal(response.status, 200);
        assert.equal(response.headers.get("cache-control"), "no-store");
        const first = await response.text();
        assert.ok(first.includes(`var LAZY_ASSET_CACHE_VERSION = "${firstVersion}";`));
        const proxy = /var CORS_PROXY_CONFIG = ([^\n]+);/u.exec(first);
        assert.ok(proxy);
        assert.equal(JSON.parse(proxy[1]!).url, "/preview/__kandelo_cors_proxy?url=");

        // A second build at the same URL must change the worker bytes, so a
        // returning browser installs it and rotates only its own lazy cache.
        writeFileSync(workerPath, source.replace(marker, JSON.stringify(nextVersion)));
        const next = await (await fetch(url)).text();
        assert.ok(next.includes(`var LAZY_ASSET_CACHE_VERSION = "${nextVersion}";`));
        assert.notEqual(next, first);

        writeFileSync(workerPath, source);
        assert.ok((await (await fetch(url)).text()).includes(`var LAZY_ASSET_CACHE_VERSION = ${marker};`));
      } finally {
        await new Promise<void>((resolve, reject) => server.httpServer.close(error => error ? reject(error) : resolve()));
      }
    });
  } finally {
    rmSync(output, { recursive: true, force: true });
  }
});
