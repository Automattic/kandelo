import { expect, test } from "../playwright-test";
import { resolve } from "node:path";
import { createExecMemoryRefusalImage, EXEC_MEMORY_REFUSAL_LIMITS } from "../../../host/test/fixtures/exec-memory-refusal-image";

test("exec ENOMEM preserves PID and CLOEXEC descriptors and permits a later spawn", async ({ page, baseURL }, testInfo) => {
  expect(baseURL).toBeTruthy();
  const response = await page.goto("/trap-signal-test.html");
  expect(response?.ok()).toBe(true);
  const image = await createExecMemoryRefusalImage();
  const modulePath = resolve(import.meta.dirname, "../../../host/src/owner/browser/computer.ts");
  const result = await page.evaluate(async ({ moduleUrl, image, limits }) => {
    const { BrowserComputer, browserOptions } = await import(/* @vite-ignore */ moduleUrl);
    let stdout = "";
    let stderr = "";
    const decoder = new TextDecoder();
    const kernel = new BrowserComputer(...browserOptions({
      ...limits,
      onStdout: (_pid: number, bytes: Uint8Array) => { stdout += decoder.decode(bytes); },
      onStderr: (_pid: number, bytes: Uint8Array) => { stderr += decoder.decode(bytes); },
    }));
    try {
      await kernel.start({ from: new Uint8Array(image) });
      // Ordinary process output reaches these callbacks, as in the Node test.
      const process = await kernel.spawn("/bin/parent", ["/bin/parent"]);
      return { status: await process.exit, stdout, stderr };
    } finally {
      await kernel.destroy();
    }
  }, { moduleUrl: new URL(`/@fs/${modulePath}`, baseURL).href,
    image: Array.from(image), limits: EXEC_MEMORY_REFUSAL_LIMITS,
  });
  await testInfo.attach("guest-exec-refusal", { contentType: "application/json", body: JSON.stringify(result) });
  expect(result.status).toBe(0);
  expect(result.stdout).toContain("EXEC_REFUSAL_ERRNO=12");
  expect(result.stdout).toContain("EXEC_REFUSAL_OLD_IMAGE_AND_NEXT_LAUNCH_OK");
  expect(result.stderr).toBe("");
});
