// Navigate a Playwright page to ONE curated Kandelo computer.
//
// The app used to accept `?demo=<id>`, where `<id>` was one of a dozen names
// the app itself held. That table is gone: a computer is now whatever an
// image's own `/etc/kandelo/demo.json` says it is, and a URL selects one with
// `?vfs=<image-url>` plus an optional `&profile=<id>`
// (docs/browser-support.md, "Selecting a computer").
//
// A spec therefore cannot name a computer in a URL without naming its image.
// This module closes that gap the same way the app's gallery does: the tracked
// `gallery-roster.json` says which PRODUCT owns a profile, and the in-app
// fixture `test/fixtures/vfs-product-images.ts` resolves that product's image
// URL through the same Vite specifiers `live-setup.ts` uses, so the resulting
// `?vfs=` URL is the one the loader recognizes as that product.

import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test, type FrameLocator, type Page } from "../../playwright-test";
import { parseGalleryRoster } from "../../../../web-libs/kandelo-session/src/gallery-roster";
import { readLocalSupportedSet } from "../../../../scripts/local-supported-set.mjs";

const here = dirname(fileURLToPath(import.meta.url));
type VfsProductImages = typeof import("../fixtures/vfs-product-images");

export const GALLERY_ROSTER = parseGalleryRoster(
  readFileSync(join(here, "../../pages/kandelo/gallery-roster.json"), "utf8"),
);

/**
 * The `[[products]]` ids packages/sets/local-supported.toml declares active.
 * `./run.sh setup` and `./run.sh local-build` build every one of them, so a
 * missing image for one of these is a build defect, not optional content.
 */
export const SUPPORTED_PRODUCT_IDS: ReadonlySet<string> = readLocalSupportedSet(
  readFileSync(join(here, "../../../../packages/sets/local-supported.toml"), "utf8"),
).activeProducts;

/** A page under the app, honouring an external deployment base URL. */
export const appUrl = (path: string): string => {
  const baseUrl = process.env.KANDELO_TEST_BASE_URL;
  return baseUrl ? new URL(path, baseUrl).href : path;
};

export function galleryProductForProfile(profileId: string): string {
  const entry = GALLERY_ROSTER.entries.find(
    (candidate) => candidate.profile === profileId,
  );
  if (entry === undefined) {
    throw new Error(
      `no gallery roster entry declares profile ${JSON.stringify(profileId)}`,
    );
  }
  return entry.product;
}

/**
 * The VFS image URL this deployment serves for a gallery product, resolved
 * inside the app so it is the exact string the app itself resolves.
 *
 * Cached per worker: the dev server's asset URLs are stable for a run, and
 * every resolution costs one throwaway page load.
 */
const imageUrlByProduct = new Map<string, Promise<string>>();

export async function vfsImageUrlForProduct(
  page: Page,
  productId: string,
): Promise<string> {
  const key = `${appUrl("/")}\0${productId}`;
  const cached = imageUrlByProduct.get(key);
  if (cached !== undefined) return cached;
  const resolved = resolveVfsImageUrl(page, productId);
  imageUrlByProduct.set(key, resolved);
  // A rejected promise must not be cached: the next spec in this worker
  // would inherit a failure that may have been this page's alone.
  resolved.catch(() => imageUrlByProduct.delete(key));
  return resolved;
}

async function resolveVfsImageUrl(
  page: Page,
  productId: string,
): Promise<string> {
  // Resolve on a throwaway page so the caller's page keeps a clean history:
  // several specs assert first-load behavior (the service worker's one-time
  // takeover reload, for instance) on the page they navigate themselves.
  const probe = await page.context().newPage();
  try {
    await probe.goto(appUrl("/trap-signal-test.html"), {
      waitUntil: "domcontentloaded",
    });
    const result = await probe.evaluate(async (id) => {
      // The browser resolves this server-root URL, while TypeScript checks
      // the real source module. Making the URL relative would resolve it
      // beneath the page instead of Vite's test-fixture endpoint.
      const fixtureUrl = "/test/fixtures/vfs-product-images.ts";
      const { vfsProductImageUrl, VfsProductImageNotBuiltError } =
        await import(fixtureUrl) as VfsProductImages;
      try {
        return { url: await vfsProductImageUrl(id), notBuilt: null };
      } catch (error) {
        if (error instanceof VfsProductImageNotBuiltError) {
          return { url: null, notBuilt: (error as Error).message };
        }
        throw error;
      }
    }, productId);
    if (result.url === null) {
      throw new VfsProductImageMissing(result.notBuilt ?? productId);
    }
    return new URL(result.url, probe.url()).href;
  } finally {
    await probe.close();
  }
}

/** This worktree has not materialized the product's image. */
export class VfsProductImageMissing extends Error {}

/** The partial image the run asked for has no such activity. */
class PartialImageLacksProfile extends Error {}

/**
 * The computer `profileId` in this worktree's partial image
 * (`./run.sh partial`), for a run that asks for it with
 * KANDELO_TEST_PARTIAL_IMAGE=1. Never chosen because the standard image is
 * missing: that is a failed build, and the test must say so.
 */
function partialComputerUrl(profileId: string): URL {
  const manifestPath = join(here, "../../../../local-binaries/partial/partial.json");
  if (!existsSync(manifestPath)) {
    throw new Error("KANDELO_TEST_PARTIAL_IMAGE=1, but no partial image is built. Run: ./run.sh partial <image> [package...]");
  }
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8")) as { image: string; activities: string[] };
  if (!manifest.activities.includes(profileId)) {
    throw new PartialImageLacksProfile(`the partial ${manifest.image} image has no ${profileId} activity`);
  }
  const url = new URL(appUrl("/"), "https://kandelo.invalid/");
  url.searchParams.set("vfs", "/@kandelo-partial/image.kandelo-disk");
  url.searchParams.set("profile", profileId);
  return url;
}

export interface ComputerUrlOptions {
  /** Extra page-level fragment, e.g. a `#k1=` boot link. */
  hash?: string;
  /** Extra query parameters appended after `?vfs=`/`&profile=`. */
  search?: Record<string, string>;
}

/**
 * Build the URL that boots `profileId`: `?vfs=<image>&profile=<id>`, the same
 * pair the gallery's Launch and Copy-link write.
 *
 * Both parts are always written, even for a profile inside the image a bare
 * page load would have picked anyway. Naming the image is what makes the URL
 * say which computer it boots without depending on the roster's current first
 * entry, and it is the form every shared link actually has.
 */
export async function computerUrl(
  page: Page,
  profileId: string,
  options: ComputerUrlOptions = {},
): Promise<string> {
  const preparedUrls = process.env.KANDELO_TEST_COMPUTER_URLS;
  let url: URL;
  if (preparedUrls !== undefined) {
    const prepared: unknown = JSON.parse(readFileSync(preparedUrls, "utf8"));
    if (typeof prepared !== "object" || prepared === null || Array.isArray(prepared)
      || !(profileId in prepared) || typeof (prepared as Record<string, unknown>)[profileId] !== "string") {
      throw new Error(`prepared computer URLs lack profile ${profileId}`);
    }
    url = new URL((prepared as Record<string, string>)[profileId]!);
    if (!/^https?:$/.test(url.protocol) || !url.searchParams.get("vfs")
      || url.searchParams.get("profile") !== profileId) {
      throw new Error(`invalid prepared computer URL for ${profileId}`);
    }
  } else if (process.env.KANDELO_TEST_PARTIAL_IMAGE === "1") {
    url = partialComputerUrl(profileId);
  } else {
    const productId = galleryProductForProfile(profileId);
    url = new URL(appUrl("/"), "https://kandelo.invalid/");
    url.searchParams.set("vfs", await vfsImageUrlForProduct(page, productId));
    url.searchParams.set("profile", profileId);
  }
  for (const [key, value] of Object.entries(options.search ?? {})) {
    url.searchParams.set(key, value);
  }
  if (options.hash !== undefined) url.hash = options.hash;
  return process.env.KANDELO_TEST_BASE_URL === undefined && preparedUrls === undefined
    ? `${url.pathname}${url.search}${url.hash}`
    : url.href;
}

/** Navigate to the computer `profileId` names. */
export async function gotoComputer(
  page: Page,
  profileId: string,
  options: ComputerUrlOptions = {},
): Promise<void> {
  await page.goto(await computerUrl(page, profileId, options), {
    waitUntil: "domcontentloaded",
  });
}

/** The dock mounts before the modal computer-switch overlay. A first click
 * can otherwise be lost when that overlay appears between pointer down/up.
 * Observe the actual boot and modal completion before using its controls. */
export async function waitForComputerBootInput(page: Page): Promise<void> {
  await expect(page.getByRole("button", { name: /^Current computer: .*, Running$/ }))
    .toBeVisible({ timeout: 180_000 });
  await expect(page.locator(".kmprogress-overlay")).toBeHidden({ timeout: 180_000 });
}

/**
 * Fail the test when Vite could not build the page. The overlay means a
 * module did not resolve, most often a `@binaries` import of a package output
 * that is not published. That is a build defect the spec must report, not a
 * reason to skip it.
 */
export async function expectNoViteErrorOverlay(page: Page): Promise<void> {
  const overlay = page.locator("vite-error-overlay");
  if ((await overlay.count()) === 0) return;
  const message = await overlay
    .locator(".message-body")
    .first()
    .textContent({ timeout: 1_000 })
    .catch(() => null);
  throw new Error(
    `Vite could not build the page: ${message?.trim() || "see its error overlay"}\n` +
      "If a binary is missing, the supported build did not publish it; run ./run.sh local-build.",
  );
}

/** Navigate to an app path and fail if Vite could not build it. */
export async function gotoApp(page: Page, path: string): Promise<void> {
  await page.goto(appUrl(path), { waitUntil: "domcontentloaded" });
  await page.waitForTimeout(2_000);
  await expectNoViteErrorOverlay(page);
}

/**
 * `gotoComputer`, but check that this worktree can serve the computer first.
 *
 * A computer whose product packages/sets/local-supported.toml declares is
 * something `./run.sh setup` builds, so a missing image fails the test with
 * the reason. The test is skipped only for a product outside that set, or when
 * the run asked for the partial image (KANDELO_TEST_PARTIAL_IMAGE=1) and that
 * image lacks the activity. A Vite build error always fails.
 */
export async function gotoComputerOrSkip(
  page: Page,
  profileId: string,
  options: ComputerUrlOptions = {},
): Promise<void> {
  let target: string;
  try {
    target = await computerUrl(page, profileId, options);
  } catch (error) {
    if (error instanceof PartialImageLacksProfile) {
      test.skip(true, error.message);
      return;
    }
    if (error instanceof VfsProductImageMissing) {
      const productId = galleryProductForProfile(profileId);
      if (SUPPORTED_PRODUCT_IDS.has(productId)) {
        throw new Error(
          `${profileId}: the supported build produces ${productId}, but its image ` +
            `is missing: ${error.message}\nRun ./run.sh local-build.`,
        );
      }
      test.skip(true, `${profileId}: optional product ${productId} is not built: ${error.message}`);
      return;
    }
    throw error;
  }
  await page.goto(target, { waitUntil: "domcontentloaded" });
  await page.waitForTimeout(2_000);
  await expectNoViteErrorOverlay(page);
}

/**
 * Locator for a computer's web-preview iframe.
 *
 * The pane title is the computer's own `identity.title` from its image's
 * `/etc/kandelo/demo.json`, so it names the computer rather than the transport
 * that happens to serve it.
 */
export function previewFrameSelector(title: string): string {
  return `iframe[title="${title}"]`;
}

export function previewFrame(page: Page, title: string): FrameLocator {
  return page.frameLocator(previewFrameSelector(title));
}

/**
 * The URL path prefix this computer's web preview is served under, read from
 * the iframe the app rendered.
 *
 * WHY THIS IS READ, NOT WRITTEN AS A CONSTANT: the service worker MINTS the
 * prefix per computer — `appPrefixForName()` in `public/service-worker.js`
 * returns `<scope>computer/<name>/` — so no literal is correct for more than
 * one computer. A literal is exactly what went stale when per-computer routing
 * moved the preview off the old shared `/app/` prefix and left six specs
 * waiting on an iframe that would never appear.
 *
 * Always ends in `/`, so `${prefix}wp-login.php` is a complete app path.
 */
export async function computerAppPrefix(
  page: Page,
  title: string,
  timeout = 180_000,
): Promise<string> {
  const iframe = await page.waitForSelector(previewFrameSelector(title), {
    timeout,
  });
  const src = await iframe.getAttribute("src");
  if (src === null || src === "" || src === "about:blank") {
    throw new Error(`web preview for ${title} has no src yet: ${src}`);
  }
  const { pathname } = new URL(src, page.url());
  return pathname.endsWith("/") ? pathname : `${pathname}/`;
}

/** Navigate inside a computer's web preview to one of its own app paths. */
export async function gotoInPreview(
  frame: FrameLocator,
  appPrefix: string,
  path: string,
  options?: { initiator: "document" },
): Promise<void> {
  const ownerLocator = frame.owner();
  const owner = await ownerLocator.elementHandle();
  if (owner === null) throw new Error("web preview iframe is unavailable");
  try {
    const destination = new URL(`${appPrefix}${path}`, ownerLocator.page().url());
    const content = await owner.contentFrame();
    if (content === null) throw new Error("web preview content frame is unavailable");
    if (options?.initiator === "document") {
      await Promise.all([
        ownerLocator.page().waitForEvent("framenavigated", {
          predicate: navigated => navigated === content && navigated.url() === destination.href,
        }),
        content.evaluate(url => location.assign(url), destination.href),
      ]);
    } else {
      await content.goto(destination.href, { waitUntil: "commit" });
    }
  } finally {
    await owner.dispose();
  }
}
