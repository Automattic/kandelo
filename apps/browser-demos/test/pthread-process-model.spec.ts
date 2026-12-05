import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import {
  PTHREAD_LIBRARY,
  PTHREAD_PROGRAM,
  pthreadProcessImage,
} from "../../../host/test/support/pthread-process-image";

const probes = [
  {
    source: "pthread-dlopen",
    argument: PTHREAD_LIBRARY,
    pty: false,
    stdout: "loader call\npthread dlopen PASS\n",
  },
  {
    source: "pthread-fork-stdout",
    argument: "pty",
    pty: true,
    stdout: "pthread fork child=500\npthread fork PASS\n",
  },
] as const;

for (const probe of probes) {
  test(`${probe.source} in ordinary and grouped processes`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const image = await pthreadProcessImage(probe.source, true);
    const modulePath = fileURLToPath(new URL(
      "../../../host/src/browser-kernel-host.ts", import.meta.url,
    ));
    await page.goto("/trap-signal-test.html");
    const results = await page.evaluate(async ({ moduleUrl, image, path, argument, pty }) => {
      const { BrowserKernel } = await import(/* @vite-ignore */ moduleUrl);
      const decoder = new TextDecoder();
      let stdout = "", stderr = "";
      const diagnostics: string[] = [];
      const host = new BrowserKernel({
        maxMemoryPages: 2048,
        kernelMaxPages: 1024,
        experimentalMemoryGroup: { maximumPages: 2048 },
        onStdout: (bytes: Uint8Array) => { stdout += decoder.decode(bytes); },
        onStderr: (bytes: Uint8Array) => { stderr += decoder.decode(bytes); },
        onHostDiagnostic: (event: { message: string }) => diagnostics.push(event.message),
      });
      try {
        await host.initFromImage({ vfsImage: new Uint8Array(image) });
        const results = [];
        for (const executionBackend of ["ordinary", "memory-group"] as const) {
          stdout = "";
          stderr = "";
          diagnostics.length = 0;
          const { pid, exit } = await host.spawnFromVfs(path, [path, argument], {
            executionBackend, pty,
          });
          if (pty) {
            host.onPtyOutput(pid, (bytes: Uint8Array) => { stdout += decoder.decode(bytes); });
          }
          const status = await exit;
          if (pty) host.clearPtyOutput(pid);
          results.push({
            executionBackend, status, stdout: stdout.replaceAll("\r\n", "\n"),
            stderr, diagnostics: [...diagnostics],
          });
        }
        return results;
      } finally {
        await host.destroy();
      }
    }, {
      moduleUrl: new URL(`/@fs${modulePath}`, baseURL!).href,
      image: Array.from(image),
      path: PTHREAD_PROGRAM,
      argument: probe.argument,
      pty: probe.pty,
    });
    expect(results).toEqual(["ordinary", "memory-group"].map(executionBackend => ({
      executionBackend, status: 0, stdout: probe.stdout, stderr: "", diagnostics: [],
    })));
  });
}
