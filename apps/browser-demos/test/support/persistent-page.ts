import { test as base } from "../../playwright-test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { browserProfileLaunchOptions } from "../../playwright-storage";

export const test = base.extend<{ nativeDeviceScaleFactor: number | undefined }>({
  nativeDeviceScaleFactor: [undefined, { option: true }],
  context: async ({ playwright, browserName, launchOptions, channel, headless,
    contextOptions, baseURL, viewport, deviceScaleFactor, permissions,
    serviceWorkers, extraHTTPHeaders, proxy, nativeDeviceScaleFactor }, use) => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-computer-library-"));
    try {
      const options = browserProfileLaunchOptions(browserName, directory, launchOptions);
      const args = browserName === "chromium" && nativeDeviceScaleFactor !== undefined
        ? [...(options.args ?? []), `--force-device-scale-factor=${nativeDeviceScaleFactor}`]
        : options.args;
      const context = await playwright[browserName].launchPersistentContext(directory, {
        // Why: real computer boot opens its storage-backed computer library;
        // WebKit's ephemeral context rejects native OPFS getDirectory(). Keep
        // the resolved test.use emulation/options when using that real profile.
        ...options, channel, headless, args,
        ...contextOptions, baseURL, viewport, deviceScaleFactor, permissions,
        serviceWorkers, extraHTTPHeaders, proxy,
      });
      try { await use(context); }
      finally { await context.close(); }
    } finally { rmSync(directory, { recursive: true, force: true }); }
  },
});
