import { expect, test } from "../playwright-test";
import { test as persistentTest } from "./support/persistent-page";
import { ABI_VERSION } from "../../../host/src/generated/abi";
import { appUrl, gotoMachine, waitForMachineBootInput } from "./support/kandelo-machine";
import { configureNewComputer, currentComputerMetadata } from "./support/computer-library";

persistentTest("Kandelo dock defaults to full width", async ({ page }) => {
  await gotoMachine(page, "shell");

  // WHY: a brand-new origin reloads once after its service worker first takes
  // control. This test must also pass alone, without another test priming it.
  await expect(page.getByRole("navigation", { name: "Kandelo tools" }))
    .toHaveClass(/\bkdock-full-width\b/, { timeout: 30_000 });
  await expect(page.getByRole("button", { name: "Use compact dock" }))
    .toHaveAttribute("aria-pressed", "true");
  await expect(page.locator(".kdocked-app"))
    .toHaveClass(/\bis-dock-full-width\b/);
});

persistentTest("Kandelo Library creates a local computer with the chosen image and profile", async ({ page }) => {
  test.setTimeout(360_000);
  await gotoMachine(page, "shell");
  await waitForMachineBootInput(page);

  await configureNewComputer(page, "node", "Node.js");
  await page.getByRole("button", { name: "Create and boot", exact: true }).click();
  await expect
    .poll(async () => (await currentComputerMetadata(page)).profileId, {
      timeout: 120_000,
    })
    .toBe("node");
  const url = new URL(page.url());
  expect(url.searchParams.get("computer")).toMatch(/^[0-9a-f-]{36}$/);
  expect(url.searchParams.get("vfs")).toBeNull();
  expect(url.searchParams.get("profile")).toBeNull();
  const computer = await currentComputerMetadata(page);
  expect(computer.title).toBe("Node.js");
  const image = computer.descriptor.mounts.find(mount => mount.path === "/")?.ref;
  expect(image).toContain("/shell.kandelo-disk");
  expect(image).not.toContain("#");
  expect(image).not.toContain("%23");
  expect(url.searchParams.get("demo")).toBeNull();
  await waitForMachineBootInput(page);
  await expect(
    page.getByRole("button", {
      name: /^Current computer: Node\.js · Temporary, Running$/,
    }),
  ).toBeVisible({ timeout: 30_000 });
});

test("Kandelo URL helper preserves a selected VFS image URL", async ({ page }) => {
  await gotoMachine(page, "shell");

  const result = await page.evaluate(async (abiVersion) => {
    const {
      descriptorWithVfsImageUrl,
      galleryItemUrl,
      readKandeloBootQuery,
      vfsImageUrlFromDescriptor,
    } = await import("/pages/kandelo/url-state.ts");
    const vfsImageUrl = "https://cdn.example.invalid/site.kandelo-disk";
    const descriptor = {
      version: 1,
      id: "shell",
      title: "Shell",
      base: `kandelo:shell@abi${abiVersion}`,
      runtime: {
        arch: "wasm32",
        kernel: "kernel@local",
        memoryPages: 2048,
        features: ["shared-array-buffer", "pty"],
        time: "real",
      },
      packages: [],
      mounts: [
        { path: "/", source: "image", ref: "shell.vfs@local", readonly: false },
      ],
      boot: { argv: ["bash", "-l", "-i"], cwd: "/home", env: {} },
      caps: { network: false },
    };
    const withRelativeVfs = descriptorWithVfsImageUrl(descriptor, "images/site.kandelo-disk");
    const href = galleryItemUrl({
      id: "site",
      title: "Site",
      summary: "Third-party VFS image",
      base: `kandelo:shell@abi${abiVersion}`,
      packages: [],
      bootCommand: ["bash", "-l", "-i"],
      vfsImageUrl,
      accent: "#2f6f73",
      glyph: "st",
      estimatedUrlBytes: 120,
    }, "https://kandelo.dev/?demo=shell");
    const fragmentImage =
      "https%3A%2F%2Fcdn.example.invalid%2Fsite.kandelo-disk%23doom";
    return {
      href,
      parsed: readKandeloBootQuery("?demo=site&vfs=https%3A%2F%2Fcdn.example.invalid%2Fsite.kandelo-disk"),
      // `&profile=` is the ONLY channel now: a fragment on the image URL is
      // never read as a profile id, whether or not `&profile=` is also
      // present.
      singleChannel: {
        queryWithFragmentPresent: readKandeloBootQuery(
          `?vfs=${fragmentImage}&profile=shell`,
        ),
        fragmentAloneIsNotAProfile: readKandeloBootQuery(`?vfs=${fragmentImage}`),
      },
      localRefUrl: vfsImageUrlFromDescriptor(descriptor),
      relativeRefUrl: vfsImageUrlFromDescriptor(withRelativeVfs),
      expectedRelativeRefUrl: new URL("images/site.kandelo-disk", window.location.href).href,
    };
  }, ABI_VERSION);

  const url = new URL(result.href);
  // Launching from a legacy `?demo=` link strips the dead parameter and writes
  // the profile the image declares instead.
  expect(url.searchParams.get("profile")).toBe("site");
  expect(url.searchParams.get("demo")).toBeNull();
  expect(url.searchParams.get("vfs")).toBe("https://cdn.example.invalid/site.kandelo-disk");
  // The app never stamps a fragment on an image URL it generates.
  expect(url.searchParams.get("vfs")).not.toContain("#");
  expect(url.searchParams.get("vfs")).not.toContain("%23");
  // A surviving `?demo=` in the wild is IGNORED, not rejected: the link still
  // resolves its image and boots that image's declared default profile.
  expect(result.parsed).toEqual({
    vfsImageUrl: "https://cdn.example.invalid/site.kandelo-disk",
    profileId: null,
  });
  expect(result.singleChannel).toEqual({
    // `&profile=` is read regardless of what fragment the image URL happens
    // to carry.
    queryWithFragmentPresent: { vfsImageUrl: "https://cdn.example.invalid/site.kandelo-disk#doom", profileId: "shell" },
    // With no `&profile=`, the image URL's `#doom` fragment is NOT read as a
    // profile id: this is the one boot machine loses if it only carries a
    // fragment, by design.
    fragmentAloneIsNotAProfile: { vfsImageUrl: "https://cdn.example.invalid/site.kandelo-disk#doom", profileId: null },
  });
  expect(result.localRefUrl).toBeNull();
  expect(result.relativeRefUrl).toBe(result.expectedRelativeRefUrl);
});

test("Kandelo identifies a built-in VFS image only by its exact source", async ({ page }) => {
  await gotoMachine(page, "shell");

  const result = await page.evaluate(async () => {
    const { matchTrustedVfsSourceId } = await import("/pages/kandelo/url-state.ts");
    const baseHref = "https://kandelo.example/app/";
    const candidates = [
      {
        id: "alpha",
        resolveVfsImageUrl: () => "./images/alpha.kandelo-disk",
      },
      {
        id: "beta",
        resolveVfsImageUrl: async () =>
          "https://cdn.example.invalid/beta.kandelo-disk",
      },
    ] as const;

    return {
      exact: await matchTrustedVfsSourceId(
        "https://cdn.example.invalid/beta.kandelo-disk#beta",
        candidates,
        baseHref,
      ),
      fragmentDoesNotChangeSource: await matchTrustedVfsSourceId(
        "https://kandelo.example/app/images/alpha.kandelo-disk#beta",
        candidates,
        baseHref,
      ),
      relativeSource: await matchTrustedVfsSourceId(
        "https://kandelo.example/app/images/alpha.kandelo-disk",
        candidates,
        baseHref,
      ),
      unmatched: await matchTrustedVfsSourceId(
        "https://cdn.example.invalid/other.kandelo-disk",
        candidates,
        baseHref,
      ),
      ambiguousSource: await matchTrustedVfsSourceId(
        "https://cdn.example.invalid/shared.kandelo-disk#shell",
        [
          { id: "shell", resolveVfsImageUrl: () => "https://cdn.example.invalid/shared.kandelo-disk" },
          { id: "doom", resolveVfsImageUrl: () => "https://cdn.example.invalid/shared.kandelo-disk" },
        ] as const,
        baseHref,
      ),
      failedResolver: await matchTrustedVfsSourceId(
        "https://cdn.example.invalid/missing.kandelo-disk#missing",
        [{
          id: "missing",
          resolveVfsImageUrl: () => Promise.reject(new Error("not built")),
        }] as const,
        baseHref,
      ),
      duplicateIds: await matchTrustedVfsSourceId(
        "https://cdn.example.invalid/one.kandelo-disk#same",
        [
          { id: "same", resolveVfsImageUrl: () => "https://cdn.example.invalid/one.kandelo-disk" },
          { id: "same", resolveVfsImageUrl: () => "https://cdn.example.invalid/two.kandelo-disk" },
        ] as const,
        baseHref,
      ),
      invalidProtocol: await matchTrustedVfsSourceId(
        "file:///tmp/alpha.kandelo-disk#alpha",
        candidates,
        baseHref,
      ),
    };
  });

  expect(result).toEqual({
    exact: "beta",
    fragmentDoesNotChangeSource: "alpha",
    relativeSource: "alpha",
    unmatched: null,
    ambiguousSource: null,
    failedResolver: null,
    duplicateIds: null,
    invalidProtocol: null,
  });
});

test("Kandelo service worker app probe does not capture the shell page client", async ({ page }) => {
  await gotoMachine(page, "shell");

  await installDummyAppBridge(page);
  await page.evaluate(async () => {
    const response = await fetch("/app/", { cache: "no-store" });
    await response.text();
  });

  await page.goto(appUrl("/?vfs=https%3A%2F%2Fcdn.example.invalid%2Fshell.kandelo-disk"), {
    waitUntil: "domcontentloaded",
  });

  const url = new URL(page.url());
  expect(url.pathname).toBe("/");
  expect(url.searchParams.get("vfs")).toBe("https://cdn.example.invalid/shell.kandelo-disk");
});

async function installDummyAppBridge(page: import("@playwright/test").Page): Promise<void> {
  await page.evaluate(async () => {
    if (!("serviceWorker" in navigator)) {
      throw new Error("Service workers unavailable");
    }

    await navigator.serviceWorker.register("/service-worker.js", {
      scope: "/",
      updateViaCache: "none",
    });
    await navigator.serviceWorker.ready;
    const controller = navigator.serviceWorker.controller ?? await new Promise<ServiceWorker>((resolve, reject) => {
      const timeout = window.setTimeout(() => {
        navigator.serviceWorker.removeEventListener("controllerchange", onControllerChange);
        reject(new Error("Timed out waiting for service worker control"));
      }, 10_000);
      const onControllerChange = () => {
        const next = navigator.serviceWorker.controller;
        if (!next) return;
        window.clearTimeout(timeout);
        navigator.serviceWorker.removeEventListener("controllerchange", onControllerChange);
        resolve(next);
      };
      navigator.serviceWorker.addEventListener("controllerchange", onControllerChange);
    });

    const bridge = new MessageChannel();
    bridge.port1.onmessage = (event) => {
      const msg = event.data;
      if (msg?.type !== "http-request") return;
      bridge.port1.postMessage({
        type: "http-response",
        requestId: msg.requestId,
        status: 200,
        headers: { "Content-Type": "text/html; charset=utf-8" },
        body: new TextEncoder().encode("<!doctype html><title>Dummy app</title>"),
      });
    };
    bridge.port1.start();

    const reply = new MessageChannel();
    await new Promise<void>((resolve) => {
      reply.port1.onmessage = () => resolve();
      controller.postMessage(
        {
          type: "init-bridge",
          appPrefix: "/app/",
          sessionId: crypto.randomUUID(),
        },
        [bridge.port2, reply.port2],
      );
    });
  });
}
