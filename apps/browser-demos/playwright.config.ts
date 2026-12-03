import { defineConfig } from "@playwright/test";
import { lstatSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { playwrightTestIgnoreForEnvironment } from "./playwright-server-policy";
import { playwrightRun, playwrightPort } from "../../tests/playwright-run";
import { browserStorageHome } from "./playwright-storage";
import type { KandeloWorkerOptions } from "./playwright-test";

const silentAudio = process.env.KANDELO_PLAYWRIGHT_AUDIBLE_AUDIO !== "1";

const __dirname = dirname(fileURLToPath(import.meta.url));
const run = playwrightRun(__dirname);
const port = await playwrightPort(process.env.KANDELO_PLAYWRIGHT_PORT);
// Specs and nested tools must observe the port selected by this config.
process.env.KANDELO_PLAYWRIGHT_PORT = String(port);
const protectedBrowserBaseUrl = protectedLoopbackBaseUrl(
  process.env.KANDELO_ABI_STAGING_BROWSER_BASE_URL,
);
const assembledSiteRoot = exactAssembledSiteRoot(
  process.env.KANDELO_ABI_STAGING_ASSEMBLED_SITE_ROOT,
);
if (protectedBrowserBaseUrl !== undefined && assembledSiteRoot !== undefined) {
  throw new Error(
    "assembled-site preview cannot use an external browser base URL",
  );
}
const serveSealedDist = process.env.KANDELO_PLAYWRIGHT_SERVE_DIST === "1";
const scopedDeploymentsRun =
  process.env.KANDELO_SCOPED_DEPLOYMENT_SOURCE_ONLY_ROOT !== undefined;
const effectiveViteMode =
  serveSealedDist || assembledSiteRoot !== undefined
    ? "production"
    : "development";
const webServerEnvironment = playwrightWebServerEnvironment(
  process.env,
);
if (assembledSiteRoot !== undefined) {
  webServerEnvironment.VITE_BASE = "/kandelo/";
}
const viteModeArgument = effectiveViteMode === "production"
  ? " --mode production"
  : "";

const browserEnvironmentKeys = [
  "CI",
  "DEBUG",
  "DISPLAY",
  "FORCE_COLOR",
  "GITHUB_ACTIONS",
  "HOME",
  "HTTP_PROXY",
  "HTTPS_PROXY",
  "KANDELO_PLAYWRIGHT_PORT",
  "LANG",
  "LC_ALL",
  "LOGNAME",
  "NO_COLOR",
  "NO_PROXY",
  "PATH",
  "PLAYWRIGHT_BROWSERS_PATH",
  "PWDEBUG",
  "SHELL",
  "TEMP",
  "TMP",
  "TMPDIR",
  "TZ",
  "USER",
  "WAYLAND_DISPLAY",
  "XAUTHORITY",
  "XDG_CACHE_HOME",
  "XDG_CONFIG_HOME",
  "XDG_RUNTIME_DIR",
  "http_proxy",
  "https_proxy",
  "no_proxy",
];

function playwrightWebServerEnvironment(
  parentEnvironment: Readonly<Record<string, string | undefined>>,
): Record<string, string> {
  const childEnvironment: Record<string, string> = {};
  for (const [key, value] of Object.entries(parentEnvironment)) {
    if (value !== undefined && key !== "KANDELO_BROWSER_TEST_NO_HMR") {
      childEnvironment[key] = value;
    }
  }
  childEnvironment.KANDELO_BROWSER_TEST_NO_HMR = "1";
  childEnvironment.KANDELO_BROWSER_TEST_PREPARE_LAZY_ASSETS = "1";
  return childEnvironment;
}

const browserLaunchEnv: Record<string, string> = {};
for (const key of browserEnvironmentKeys) {
  const value = process.env[key];
  if (value !== undefined) {
    browserLaunchEnv[key] = value;
  }
}

// TEMPORARY WORKAROUND: remove once the pinned Playwright bundles Firefox
// 158 or later. The bundled version is the "firefox" entry's
// "browserVersion" in node_modules/playwright-core/browsers.json (153.0 with
// Playwright 1.62.1).
//
// macOS 27 protects ~/Library/Application Support/Firefox (the installed
// Firefox's app-data directory) behind Full Disk Access. Playwright's bundled
// Firefox resolves that same directory despite -profile, so from a terminal
// or agent without Full Disk Access every launch hangs or fails with "Could
// not find profile folder". A fresh, empty CoreFoundation home keeps that
// lookup inside a directory the test run owns.
// Upstream: https://github.com/microsoft/playwright/issues/42768 and
// Mozilla's fix https://phabricator.services.mozilla.com/D326501.
//
// To remove: delete firefoxLaunchEnv and the firefox project's
// launchOptions, then on macOS, from a process without Full Disk Access,
// confirm test/coi.spec.ts and test/opfs-*.spec.ts pass with
// --project=firefox.
const firefoxLaunchEnv: Record<string, string> =
  process.platform === "darwin"
    ? {
        ...browserLaunchEnv,
        CFFIXED_USER_HOME: browserStorageHome("firefox"),
      }
    : browserLaunchEnv;

const sharedLaunchArgs =
  protectedBrowserBaseUrl === undefined
    ? []
    : ["--proxy-bypass-list=<-loopback>"];

// Chromium lets an origin with a history of audible playback (its Media
// Engagement Index) start Web Audio without a user gesture. Playwright's
// contexts share that history within one browser process, so after a test
// plays sound, a later test on the same origin could find audio already
// running, depending on which worker ran what first. Tests that assert the
// no-gesture state (kandelo-audio-toast) need the policy a first-time
// visitor gets, so turn off the engagement bypass for the test browser.
//
// Chromium also replaces host ICE candidates with mDNS names, which headless
// test contexts cannot resolve, so a loopback WebRTC link between two
// contexts never connects unless that is disabled too. Chromium honors only
// one --disable-features switch, so both features share it. Local peer specs
// also grant microphone permission in every context, exposing the loopback
// interface without capturing media. This permits loopback candidates but
// does not force ICE to select one; peers still need a viable route.
const chromiumLaunchArgs = [
  ...sharedLaunchArgs,
  // Mute the browser's physical output; keep Web Audio processing and
  // autoplay policy intact so audio behavior still gets tested.
  ...(silentAudio ? ["--mute-audio"] : []),
  "--disable-features=MediaEngagementBypassAutoplayPolicies,WebRtcHideLocalIpsWithMdns",
  "--allow-loopback-in-peer-connection",
];

export default defineConfig<{}, KandeloWorkerOptions>({
  ...run,
  globalSetup: join(__dirname, "playwright-storage-setup.ts"),
  testDir: join(__dirname, "test"),
  testMatch: "*.spec.ts",
  // The assembled-site and exact-product proofs read protected handoffs during
  // module initialization. Ordinary browser suites have no such inputs; their
  // dedicated gates supply them and must remain their sole callers.
  testIgnore: playwrightTestIgnoreForEnvironment(process.env, process.argv),
  timeout: 120_000,
  workers: process.env.CI ? 1 : undefined,
  use: {
    silentAudio,
    baseURL:
      protectedBrowserBaseUrl === undefined
        ? `http://127.0.0.1:${port}${assembledSiteRoot === undefined ? "" : "/kandelo/"}`
      : protectedBrowserBaseUrl,
    // VFS product images are already zstd-compressed. Vite preview otherwise
    // dynamically gzips them and switches to chunked transfer, unlike the
    // content-length-bearing static Pages objects this gate models.
    extraHTTPHeaders:
      assembledSiteRoot === undefined
        ? undefined
        : { "Accept-Encoding": "identity" },
    // Nix dev-shell build/linker paths are for toolchain commands, not
    // downloaded Playwright browser binaries. WebKitGTK reads more host
    // environment than Chromium/Firefox and can crash before navigation.
    launchOptions: {
      env: browserLaunchEnv,
      args: sharedLaunchArgs.length > 0 ? sharedLaunchArgs : undefined,
    },
    proxy:
      protectedBrowserBaseUrl === undefined
      ? undefined
      : { server: new URL(protectedBrowserBaseUrl).origin },
    screenshot:
      protectedBrowserBaseUrl === undefined ? "only-on-failure" : "off",
    trace:
      protectedBrowserBaseUrl === undefined && process.env.CI
      ? "retain-on-failure"
      : "off",
  },
  webServer:
    protectedBrowserBaseUrl === undefined && !scopedDeploymentsRun
    ? {
          command:
            serveSealedDist || assembledSiteRoot !== undefined
              ? assembledSiteRoot === undefined
        ? `npx vite preview${viteModeArgument} --config ${join(__dirname, "vite.config.ts")} --host 127.0.0.1 --port ${port} --strictPort`
                : exactAssembledPreviewCommand(assembledSiteRoot, port)
        : `npx vite${viteModeArgument} --config ${join(__dirname, "vite.config.ts")} --host 127.0.0.1 --port ${port} --strictPort`,
      port,
      env: webServerEnvironment,
      reuseExistingServer: false,
      timeout: 180_000,
    }
    : undefined,
  projects: [
    {
      name: "chromium",
      // Use the `chromium` channel (new headless mode) instead of
      // the default chromium-headless-shell. New-headless supports
      // WebGL2 on transferred OffscreenCanvases inside Web Workers,
      // which the modeset KMS pane relies on; the legacy headless
      // shell silently returns null for getContext("webgl2") on the
      // worker side.
      use: {
        browserName: "chromium",
        channel: "chromium",
        launchOptions: {
          env: browserLaunchEnv,
          args: chromiumLaunchArgs,
          ignoreDefaultArgs: silentAudio ? undefined : ["--mute-audio"],
        },
      },
    },
    {
      name: "firefox",
      use: {
        browserName: "firefox",
        launchOptions: {
          env: firefoxLaunchEnv,
          firefoxUserPrefs: silentAudio ? { "media.volume_scale": "0.0" } : {},
          args: sharedLaunchArgs.length > 0 ? sharedLaunchArgs : undefined,
        },
      },
    },
    {
      name: "webkit",
      use: {
        browserName: "webkit",
        launchOptions: {
          env: process.platform === "darwin"
            ? { ...browserLaunchEnv, CFFIXED_USER_HOME: browserStorageHome("webkit") }
            : browserLaunchEnv,
          args: sharedLaunchArgs.length > 0 ? sharedLaunchArgs : undefined,
        },
      },
    },
  ],
});

function protectedLoopbackBaseUrl(
  value: string | undefined,
): string | undefined {
  if (value === undefined) return undefined;
  const parsed = new URL(value);
  if (
    parsed.protocol !== "http:" ||
    parsed.hostname !== "127.0.0.1" ||
    parsed.username !== "" ||
    parsed.password !== "" ||
    parsed.search !== "" ||
    parsed.hash !== "" ||
    parsed.pathname !== "/"
  ) {
    throw new Error(
      "KANDELO_ABI_STAGING_BROWSER_BASE_URL must be one protected loopback origin",
    );
  }
  return parsed.href;
}

function exactAssembledSiteRoot(value: string | undefined): string | undefined {
  if (value === undefined) return undefined;
  if (value === "" || resolve(value) !== value) {
    throw new Error(
      "KANDELO_ABI_STAGING_ASSEMBLED_SITE_ROOT must be an absolute path",
    );
  }
  const metadata = lstatSync(value);
  if (!metadata.isDirectory() || metadata.isSymbolicLink()) {
    throw new Error(
      "KANDELO_ABI_STAGING_ASSEMBLED_SITE_ROOT must be a direct directory",
    );
  }
  return value;
}

function shellWord(value: string): string {
  return `'${value.replaceAll("'", `'\\''`)}'`;
}

function exactAssembledPreviewCommand(
  root: string,
  previewPort: number,
): string {
  const viteModule = pathToFileURL(
    join(__dirname, "node_modules/vite/dist/node/index.js"),
  ).href;
  const source = `
import { preview } from ${JSON.stringify(viteModule)};
await preview({
  base: "/kandelo/",
  build: { outDir: ${JSON.stringify(root)} },
  configFile: false,
  preview: {
    headers: {
      "Cross-Origin-Embedder-Policy": "require-corp",
      "Cross-Origin-Opener-Policy": "same-origin",
      "Cross-Origin-Resource-Policy": "same-origin",
    },
    host: "127.0.0.1",
    port: ${previewPort},
    strictPort: true,
  },
});
`;
  return `node --input-type=module -e ${shellWord(source)}`;
}
