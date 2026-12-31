import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { persistentBaseFixture, PERSISTENT_BOOTSTRAP_CERTIFICATE_URL } from "../../../host/test/fixtures/persistent-base-image";
import { BROWSER_MITM_CA_BUNDLE_PATH } from "../../../host/src/networking/browser-mitm-ca-env";
import { opfsTest as test } from "./support/opfs-page";

const repository = resolve(import.meta.dirname, "../../..");

for (const bootstrapSource of ["resident", "deferred"] as const) {
  test(`host-staged ${bootstrapSource} certificate files remain writable and preserve journaled siblings across boot`, async ({ page, baseURL }) => {
    test.setTimeout(180_000);
    const temporary = mkdtempSync(join(tmpdir(), "kandelo-browser-bootstrap-files-"));
    try {
      const fixture = await persistentBaseFixture(temporary, undefined, bootstrapSource);
      let oldCertificateFetches = 0;
      await page.route(PERSISTENT_BOOTSTRAP_CERTIFICATE_URL, route => { oldCertificateFetches++; return route.abort(); });
      const imageUrl = new URL("/bootstrap-files.img", baseURL).href;
      const kernelUrl = new URL("/bootstrap-files-kernel.wasm", baseURL).href;
      await page.route(imageUrl, route => route.fulfill({ body: readFileSync(fixture.path) }));
      const kernel = readFileSync(resolveBinary("kernel.wasm"));
      await page.route(kernelUrl, route => route.fulfill({ body: kernel }));
      await page.goto(new URL("/trap-signal-test.html", baseURL).href);
      const result = await page.evaluate(async parameters => {
        const { BrowserComputer, internals } = await import(parameters.moduleUrl) as typeof import("../../../host/src/owner/browser/computer");
        const root = await navigator.storage.getDirectory();
        const name = `bootstrap-files-${crypto.randomUUID()}`;
        const directory = await root.getDirectoryHandle(name, { create: true });
        let active: InstanceType<typeof BrowserComputer> | undefined;
        let clean = false;
        let inputClosed = false;
        try {
          const base = await directory.getFileHandle("base", { create: true });
          const response = await fetch(parameters.imageUrl);
          if (!response.ok || response.body === null) throw new Error("base download failed");
          await response.body.pipeTo(await base.createWritable());
          inputClosed = true;
          const kernelWasm = await (await fetch(parameters.kernelUrl)).arrayBuffer();
          const lengths: number[] = [];
          const marker = "/etc/ssl/certs/guest-owned-marker";
          for (let phase = 0; phase < 3; phase++) {
            active = new BrowserComputer({ maxProgramMemoryBytes: 64 * 1024 * 1024 }, { kernelMaxPages: 3072, memoryProfile: "constrained" });
            await active.start({
              from: { file: base },
              kernel: kernelWasm,
              savedComputer: { name, mustExist: phase !== 0 },
            });
            const certificate = new TextDecoder().decode((await active.readFileFromVfs(parameters.caPath)) ?? new Uint8Array());
            if (!certificate.startsWith("-----BEGIN CERTIFICATE-----")) throw new Error("boot certificate is missing");
            lengths.push(certificate.length);
            if (phase !== 0) {
              const content = new TextDecoder().decode((await active.readFileFromVfs(marker)) ?? new Uint8Array());
              if (content !== String(phase - 1)) throw new Error("guest sibling did not recover");
            }
            if (phase !== 2) {
              await active.writeFileToVfs(parameters.caPath, new TextEncoder().encode(certificate + "\n"));
              await active.writeFileToVfs(marker, new TextEncoder().encode(String(phase)));
            }
            await active.destroy();
            clean = !internals(active).hasUnconfirmedKernelQuiescence() && active.getPersistenceShutdownFailure() === null;
            if (!clean) throw new Error("bootstrap file storage did not close");
            active = undefined;
          }
          return { lengths };
        } finally {
          if (active !== undefined) {
            await active.destroy();
            clean = !internals(active).hasUnconfirmedKernelQuiescence() && active.getPersistenceShutdownFailure() === null;
          }
          if (clean && inputClosed) {
            const overlay = await root.getDirectoryHandle("kandelo-persistent-overlay", { create: true });
            for await (const filename of overlay.keys()) {
              if (filename.startsWith(name + ".")) await overlay.removeEntry(filename, { recursive: true });
            }
            await root.removeEntry(name, { recursive: true });
          }
        }
      }, { moduleUrl: new URL(`/@fs/${resolve(repository, "host/src/owner/browser/computer.ts")}`, baseURL).href,
        imageUrl, kernelUrl, caPath: BROWSER_MITM_CA_BUNDLE_PATH });
      expect(result.lengths).toHaveLength(3);
      expect(result.lengths.every(length => length > 0 && length < 65536)).toBe(true);
      expect(oldCertificateFetches).toBe(0);
    } finally { rmSync(temporary, { recursive: true, force: true }); }
  });
}
