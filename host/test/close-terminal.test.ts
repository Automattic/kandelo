import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { resolveBinary } from "../src/shared/binary-resolver";

const read = (path: string) => new Uint8Array(readFileSync(resolveBinary(path)));
const type = new TextEncoder(), text = new TextDecoder();

// As on macOS, the BSDs and Linux. The owner closes the terminal, the kernel
// tells the shell, and the shell tells its jobs.
it.each([
  { how: "closed", status: 129, left: ["disowned", "nohup"] },
  { how: "left with exit", status: 0, left: ["background", "disowned", "nohup"] },
])("a terminal that is $how", async ({ how, status, left }) => {
  const image = KandeloImageFs.create();
  image.loadImage(read("programs/rootfs.kandelo-disk"));
  image.writeFile("/usr/bin/bash", read("programs/bash/bash.wasm"), 0o755);
  for (const name of ["sleep", "nohup"]) image.writeFile(`/usr/bin/${name}`, read("programs/coreutils/coreutils.wasm"), 0o755);
  const host = new NodeComputer();
  await host.start({ from: await image.saveImage(), kernel: Uint8Array.from(read("kernel.wasm")).buffer });
  try {
    const { pid, exit } = await host.spawn("/usr/bin/bash", ["bash", "--noprofile", "--norc", "-i"], {
      pty: true, uid: 1000, gid: 1000, cwd: "/tmp", env: ["HOME=/tmp", "PATH=/usr/bin:/bin", "PS1=ready> ", "TERM=dumb"],
    });
    let output = "";
    host.onPtyOutput(pid, (bytes) => { output += text.decode(bytes); });
    await expect.poll(() => output, { timeout: 20_000 }).toContain("ready> ");
    const names: Record<string, string> = { 1001: "background", 1002: "nohup", 1003: "disowned", 1004: "foreground" };
    const running = async () => (await internals(host).enumProcs())
      .flatMap(({ cmdline }) => names[/^sleep (\d+)/.exec(cmdline)?.[1] ?? ""] ?? []).sort();
    host.ptyWrite(pid, type.encode("sleep 1001 &\nnohup sleep 1002 >/dev/null 2>&1 &\nsleep 1003 & disown\n"));
    await expect.poll(running, { timeout: 20_000 }).toEqual(["background", "disowned", "nohup"]);
    if (how === "closed") {
      host.ptyWrite(pid, type.encode("sleep 1004\n"));
      await expect.poll(running, { timeout: 20_000 }).toContain("foreground");
      host.ptyClose(pid);
    } else {
      host.ptyWrite(pid, type.encode("exit\n"));
    }
    expect(await exit).toBe(status);
    await expect.poll(running, { timeout: 10_000 }).toEqual(left);
  } finally {
    await host.destroy();
  }
}, 90_000);
