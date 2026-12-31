import { expect, test } from "../playwright-test";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(__dirname, "../../..");
const browserKernelModulePath = resolve(
  repoRoot,
  "host/src/owner/browser/computer.ts",
);
// The Rust image writer. Its wasm arrives as bytes from Node, the shape the
// program fixtures already use; the bridge no longer imports node builtins,
// so a page can transform it like any other module.
const imageFsModulePath = resolve(
  repoRoot,
  "images/vfs/lib/kandelo-image-fs.ts",
);
const imageModuleWasmPath = resolve(
  repoRoot,
  "local-binaries/kandelo_image_module32.wasm",
);
const forkExecWasmPath = resolve(
  repoRoot,
  "local-binaries/programs/wasm32/fork-exec.wasm",
);
const execChildWasmPath = resolve(
  repoRoot,
  "local-binaries/programs/wasm32/exec-child.wasm",
);
const CHURN_ITERATIONS = 100;

test("a fork waits for the memory of the child before it, and no longer", async ({
  page,
  baseURL,
  browserName,
}) => {
  test.setTimeout(180_000);
  const churn = compileSdkFixture(
    new URL("../../../host/test/fixtures/fork-churn.c", import.meta.url), [], { forkInstrument: true },
  );
  try {
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const result = await page.evaluate(async ({ url, program, image, maxProcessMemoryBytes }) => {
      const { BrowserComputer } = await import(/* @vite-ignore */ url);
      const decoder = new TextDecoder();
      const output = { stdout: "", stderr: "" };
      const kernel = new BrowserComputer({
        onStdout: (_pid: number, data: Uint8Array) => { output.stdout += decoder.decode(data); },
        onStderr: (_pid: number, data: Uint8Array) => { output.stderr += decoder.decode(data); },
      }, {
        maxProcessMemoryBytes,
      });
      try {
        await kernel.start({ from: new Uint8Array(image) });
        return { exitCode: await (await kernel.spawn(new Uint8Array(program).buffer, ["fork-churn"])).exit, ...output };
      } finally {
        await kernel.destroy();
      }
    }, {
      url: new URL(`/@fs/${browserKernelModulePath}`, baseURL).href,
      program: Array.from(readFileSync(churn.programPath)),
      image: Array.from(await KandeloImageFs.create().saveImage()),
      // The parent and one child of 512 pages each. On WebKit another Worker
      // makes the child's memory, and the copy for it takes room as well.
      maxProcessMemoryBytes: (browserName === "webkit" ? 3 : 2) * 512 * 65536,
    });
    expect(result).toEqual({ exitCode: 0, stdout: "FORK_CHURN_PASS forks=32\n", stderr: "" });
  } finally {
    churn.cleanup();
  }
});

for (const maximumPages of [4096, 16384]) {
test(`browser retires exact-fenced process memory across repeated fork and exec with ${maximumPages} pages`, async ({
  page,
  baseURL,
}) => {
  test.setTimeout(180_000);
  expect(baseURL).toBeTruthy();

  const runtimeErrors: string[] = [];
  page.on("console", (message) => {
    if (
      message.type() === "error"
      && !message.text().startsWith("Failed to load resource:")
    ) {
      runtimeErrors.push(message.text());
    }
  });
  page.on("pageerror", (error) => runtimeErrors.push(error.message));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);

  const result = await page.evaluate(
    async ({
      churnIterations,
      maximumPages,
      browserKernelUrl,
      imageFsModuleUrl,
      imageModuleBytes,
      forkExecBytes,
      execChildBytes,
    }) => {
      const { BrowserComputer } = await import(
        /* @vite-ignore */ browserKernelUrl
      );
      const { KandeloImageFs } = await import(
        /* @vite-ignore */ imageFsModuleUrl
      );
      const decoder = new TextDecoder();
      let stdout = "";
      let stderr = "";
      const diagnostics: Array<{ source: string; message: string }> = [];
      const kernel = new BrowserComputer({
        maxWorkers: 4,
        maxProgramMemoryBytes: maximumPages * 64 * 1024,
        onStdout: (_pid: number, data: Uint8Array) => {
          stdout += decoder.decode(data);
        },
        onStderr: (_pid: number, data: Uint8Array) => {
          stderr += decoder.decode(data);
        },
        onHostDiagnostic: (diagnostic: {
          source: string;
          message: string;
        }) => diagnostics.push(diagnostic),
      }, {
        kernelMaxPages: maximumPages === 4096 ? 12288 : 16384,
        // The SDK's fallback brk base makes each fixture address space about
        // 17 MiB. This budget fits the legitimate concurrent parent,
        // pre-exec child, and replacement, but not twelve quarantined exec
        // generations. Passing proves that exact retirement releases host
        // allocation authority; it intentionally makes no GC/RSS claim.
        maxProcessMemoryBytes: 64 * 1024 * 1024,
      });

      try {
        const imageOwner = KandeloImageFs.create(new Uint8Array(imageModuleBytes));
        imageOwner.mkdir("/bin", 0o755);
        imageOwner.createFileWithOwner(
          "/bin/exec-child",
          0o755,
          0,
          0,
          new Uint8Array(execChildBytes),
        );
        await kernel.start({ from: await imageOwner.saveImage() });

        const exitCodes: number[] = [];
        for (let iteration = 0; iteration < churnIterations; iteration += 1) {
          exitCodes.push(await (await kernel.spawn(
            new Uint8Array(forkExecBytes).buffer,
            ["fork-exec"],
          )).exit);
        }
        return { exitCodes, stdout, stderr, diagnostics };
      } finally {
        await kernel.destroy();
      }
    },
    {
      churnIterations: CHURN_ITERATIONS,
      maximumPages,
      browserKernelUrl: new URL(
        `/@fs/${browserKernelModulePath}`,
        baseURL,
      ).href,
      imageFsModuleUrl: new URL(`/@fs/${imageFsModulePath}`, baseURL).href,
      imageModuleBytes: Array.from(readFileSync(imageModuleWasmPath)),
      forkExecBytes: Array.from(readFileSync(forkExecWasmPath)),
      execChildBytes: Array.from(readFileSync(execChildWasmPath)),
    },
  );

  expect(result.exitCodes, runtimeErrors.join("\n")).toEqual(
    Array.from({ length: CHURN_ITERATIONS }, () => 0),
  );
  expect(result.stdout.match(/child exited with 42/g)).toHaveLength(
    CHURN_ITERATIONS,
  );
  expect(result.stderr).toBe("");
  expect(result.diagnostics).toEqual([]);
  expect(runtimeErrors).toEqual([]);
});
}
