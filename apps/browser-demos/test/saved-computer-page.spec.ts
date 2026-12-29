import { clickDockTool } from "./support/dock";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { zstdCompressSync } from "node:zlib";
import { expect, test, type BrowserContext, type Page, type PlaywrightWorkerArgs, type TestInfo } from "../playwright-test";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { tryResolveBinary } from "../../../host/node/src/binary-resolver";

const repoRoot = resolve(fileURLToPath(new URL(".", import.meta.url)), "../../..");
const imageModulePath = [
  resolve(repoRoot, "local-binaries/kandelo_image_module32.wasm"),
  resolve(repoRoot, "target/wasm32-unknown-unknown/release/kandelo_image_module.wasm"),
].find((path) => existsSync(path) && WebAssembly.Module.imports(new WebAssembly.Module(readFileSync(path))).length === 0) ?? null;
const fixturePath = resolve(repoRoot, "local-binaries/test-fixtures/wasm32/persistence-boot-counter.wasm");
const programPath = existsSync(fixturePath) ? fixturePath : null;
const fullBrowserProductsReady = [
  "programs/wasm32/bash/bash.wasm",
  "programs/wasm32/shell.kandelo-disk",
].every((path) => {
  try {
    return tryResolveBinary(path) !== null;
  } catch {
    return false;
  }
});

test.skip(imageModulePath === null || programPath === null, "image writer and boot-counter fixture are required");
test.skip(!fullBrowserProductsReady && process.env.KANDELO_TEST_PARTIAL_IMAGE !== "1", "complete browser package artifacts are required");

async function probeImage(): Promise<Uint8Array> {
  const filesystem = KandeloImageFs.create(new Uint8Array(readFileSync(imageModulePath!)));
  filesystem.mkdir("/etc", 0o755);
  filesystem.mkdir("/etc/kandelo", 0o755);
  filesystem.mkdir("/bin", 0o755);
  filesystem.writeFile("/state", new TextEncoder().encode("0"), 0o644);
  filesystem.writeFile("/bin/persistence-boot-counter", new Uint8Array(readFileSync(programPath!)), 0o755);
  filesystem.writeFile("/etc/kandelo/demo.json", new TextEncoder().encode(JSON.stringify({
    version: 1,
    defaultProfile: "probe",
    profiles: { probe: { identity: { title: "Persistence probe", summary: "Real page reboot test", accent: "#123456", glyph: "sh" } } },
  })), 0o644);
  filesystem.writeFile("/etc/kandelo/experimental-terminal-session.json", new TextEncoder().encode(JSON.stringify({
    kind: "kandelo-experimental-terminal-session",
    version: 1,
    initial: { path: "/bin/persistence-boot-counter", argv: ["persistence-boot-counter"], uid: 0, gid: 0 },
  })), 0o644);
  return filesystem.saveImage();
}

async function terminalText(page: Page): Promise<string> {
  return (await page.locator(".xterm-rows").allInnerTexts()).join("\n");
}

async function expectBootCount(page: Page, count: number, errors: string[], timeout = 120_000): Promise<void> {
  try {
    await expect.poll(async () => {
      if (errors.length > 0) throw new Error(errors.join("\n"));
      const viteError = page.locator("vite-error-overlay");
      if (await viteError.count()) {
        throw new Error(`Vite rejected the page: ${await viteError.first().innerText()}`);
      }
      const failure = await page.locator('.kdock-status-text[data-status="error"]').count();
      if (failure > 0) {
        const lines = await page.locator(".ksys-line").allInnerTexts();
        throw new Error(`machine boot failed:\n${lines.join("\n")}`);
      }
      return terminalText(page);
    }, { timeout }).toContain(`PERSISTENCE_BOOT_${count}`);
  } catch (error) {
    await clickDockTool(page, "Internals").catch(() => {});
    const lines = await page.locator(".ksys-line").allInnerTexts();
    const status = await page.locator(".kdock-status-text").allInnerTexts();
    throw new Error(`${String(error)}\nstatus: ${status.join(" | ")}\nboot log:\n${lines.join("\n")}`);
  }
}

/** Run `use` on the page of a saved computer made from a new image, in a browser profile of its own. */
async function onSavedComputer(
  { playwright, browserName, baseURL }: Pick<PlaywrightWorkerArgs, "playwright" | "browserName"> & { baseURL?: string },
  testInfo: TestInfo,
  sourceEncoding: "raw" | "zstd",
  use: (context: BrowserContext, pageUrl: string, imagePath: string) => Promise<void>,
): Promise<void> {
  const image = await probeImage();
  const fixtureDirectory = resolve(repoRoot, ".scratch");
  mkdirSync(fixtureDirectory, { recursive: true });
  const imagePath = resolve(fixtureDirectory, `persistence-page-probe-${crypto.randomUUID()}.kandelo-disk`);
  writeFileSync(imagePath, sourceEncoding === "zstd" ? zstdCompressSync(Buffer.from(image)) : image);
  const pageUrl = new URL("/", baseURL);
  pageUrl.searchParams.set("vfs", new URL(`/@fs/${imagePath}`, baseURL).href);
  pageUrl.searchParams.set("experimentalPersistence", `page-${crypto.randomUUID()}`);
  const projectUse = testInfo.project.use as {
    channel?: string;
    launchOptions?: Record<string, unknown>;
    proxy?: Record<string, unknown>;
    extraHTTPHeaders?: Record<string, string>;
  };
  const userDataDir = mkdtempSync(join(tmpdir(), "kandelo-persistence-page-"));
  try {
    const context = await playwright[browserName].launchPersistentContext(userDataDir, {
      channel: projectUse.channel,
      proxy: projectUse.proxy as never,
      extraHTTPHeaders: projectUse.extraHTTPHeaders,
      ...(projectUse.launchOptions ?? {}),
    });
    try {
      await context.addInitScript(() => { window.confirm = () => true; });
      await use(context, pageUrl.href, imagePath);
    } finally {
      await context.close();
    }
  } finally {
    rmSync(userDataDir, { recursive: true, force: true });
    rmSync(imagePath, { force: true });
  }
}

for (const sourceEncoding of ["raw", "zstd"] as const) {
  test(`Kandelo page restores a guest-written computer after reload from ${sourceEncoding}`, async ({ playwright, browserName, baseURL }, testInfo) => {
    test.setTimeout(180_000);
    await onSavedComputer({ playwright, browserName, baseURL }, testInfo, sourceEncoding, async (context, pageUrl, imagePath) => {
      const page = context.pages()[0] ?? await context.newPage();
      const pageErrors: string[] = [];
      page.on("pageerror", (error) => pageErrors.push(error.message));
      await page.goto(pageUrl, { waitUntil: "domcontentloaded" });
      await expectBootCount(page, 1, pageErrors);
      rmSync(imagePath);
      await page.addInitScript(() => {
        const original = File.prototype.arrayBuffer;
        File.prototype.arrayBuffer = function () {
          if (this.name.endsWith(".volume")) {
            throw new Error("the disk was loaded as one ArrayBuffer");
          }
          return original.call(this);
        };
      });
      await page.reload({ waitUntil: "domcontentloaded" });
      await expectBootCount(page, 2, pageErrors);

      const competitor = await context.newPage();
      await competitor.goto(pageUrl, { waitUntil: "domcontentloaded" });
      await expect(competitor.locator('.kdock-status-text[data-status="error"]')).toBeAttached({ timeout: 60_000 });
      await expect(competitor.locator(".ksys-line").last()).toContainText("already running in another tab");
      await competitor.close();
    });
  });
}

test("Kandelo page says that storage is short, and leads to the Library", async ({ playwright, browserName, baseURL }, testInfo) => {
  test.setTimeout(180_000);
  await onSavedComputer({ playwright, browserName, baseURL }, testInfo, "raw", async (context, pageUrl) => {
    const page = context.pages()[0] ?? await context.newPage();
    const worker = new URL(`/@fs/${resolve(repoRoot, "apps/browser-demos/test/fixtures/no-storage-left-worker.ts")}?worker_file&type=module`, baseURL).href;
    await page.addInitScript((replacement) => {
      const Native = window.Worker;
      window.Worker = class extends Native {
        constructor(url: string | URL, options?: WorkerOptions) {
          super(String(url).includes("browser-kernel-worker-entry") ? replacement : url, options);
        }
      };
    }, worker);
    const pageErrors: string[] = [];
    page.on("pageerror", (error) => pageErrors.push(error.message));
    await page.goto(pageUrl, { waitUntil: "domcontentloaded" });
    await expectBootCount(page, 1, pageErrors);
    const notice = page.getByTestId("disk-storage-notice");
    await expect(notice).toContainText("Storage is running low", { timeout: 30_000 });
    await testInfo.attach("notice", { contentType: "image/png", body: await page.screenshot() });
    await notice.getByRole("button", { name: "Open Library" }).click();
    await expect(page.getByRole("region", { name: "Computer library" })).toBeVisible();
    // Room again: the kernel asks every 30 seconds while it is short.
    await page.evaluate(() => new BroadcastChannel("kandelo-test-storage").postMessage(null));
    await expect(notice).toBeHidden({ timeout: 60_000 });
    expect(pageErrors).toEqual([]);
  });
});
