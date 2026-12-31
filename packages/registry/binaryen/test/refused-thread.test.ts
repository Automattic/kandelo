/**
 * wasm-opt goes on with one thread when it cannot have more
 * (patches/0001-end-threads-without-the-pool-lock.patch).
 * [RUNTIME-WORKAROUND: BINARYEN-THREAD-POOL-DEADLOCK] It hung before.
 */
import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { internals, NodeComputer } from "../../../../host/src/owner/node/computer";
import { resolveBinary } from "../../../../host/src/shared/binary-resolver";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";

/** `(module (func (export "f") (result i32) (i32.add (i32.const 1) (i32.const 2))))` */
const INPUT = Uint8Array.of(
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f, 0x03, 0x02, 0x01, 0x00,
  0x07, 0x05, 0x01, 0x01, 0x66, 0x00, 0x00, 0x0a, 0x09, 0x01, 0x07, 0x00, 0x41, 0x01, 0x41, 0x02, 0x6a, 0x0b,
);

/** What wasm-opt makes of INPUT with `threads` threads, if it may have them. */
async function optimize(threads: number, maxProgramMemoryBytes?: number) {
  const fs = KandeloImageFs.create();
  for (const path of ["/bin", "/work"]) fs.mkdir(path, 0o755);
  fs.writeFile("/bin/wasm-opt", new Uint8Array(readFileSync(resolveBinary("programs/wasm-opt.wasm"))), 0o755);
  fs.writeFile("/work/in.wasm", INPUT, 0o644);
  let output = "";
  const add = (_pid: number, data: Uint8Array) => { output += new TextDecoder().decode(data); };
  const host = new NodeComputer({ maxProgramMemoryBytes, onStdout: add, onStderr: add });
  try {
    await host.start({
      from: await fs.saveImage(),
      kernel: Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer,
    });
    const { exit } = await host.spawn("/bin/wasm-opt", ["wasm-opt", "/work/in.wasm", "-O2", "-o", "/work/out.wasm"], {
      env: [`BINARYEN_CORES=${threads}`], cwd: "/work",
    });
    expect({ status: await exit, output }).toEqual({ status: 0, output: "" });
    return await internals(host).readFileFromVfs("/work/out.wasm");
  } finally {
    await host.destroy();
  }
}

// Each thread wants 8 MiB for its stack, so with these limits wasm-opt gets the
// first ones and is refused a later one.
it.each([32, 50, 68])("wasm-opt goes on when a thread is refused: %s MiB", async (size) => {
  expect(await optimize(8, size * 1024 * 1024)).toEqual(await optimize(1));
}, 30_000);
