/**
 * sudo waits for its children with a flag that only Linux has, if
 * <sys/wait.h> defines it, and the kernel refuses that flag. Then sudo does
 * not hear of a child that stops: it says "waitpid: Invalid argument" and hangs.
 */
import { existsSync, readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { NodeComputer } from "../src/owner/node/computer";
import { tryResolveBinary } from "../src/shared/binary-resolver";

/** KANDELO_SUDO_IMAGE names another image with sudo, such as a partial shell. */
const image = process.env.KANDELO_SUDO_IMAGE ?? tryResolveBinary("programs/shell.kandelo-disk");

it.skipIf(!image || !existsSync(image))("sudo stops with the process that watches its command, and goes on with it", async () => {
  let out = "";
  const host = new NodeComputer({}, { onPtyOutput: (_pid, data) => { out += new TextDecoder().decode(data); } });
  await host.start({ from: new Uint8Array(readFileSync(image!)) });
  try {
    const { pid } = await host.spawn("/bin/login", ["login", "-p", "-f", "maker"], { pty: true, env: ["TERM=dumb"] });
    /** Type a line, and wait for what it leads to. */
    const type = async (line: string, until: RegExp) => {
      const from = out.length;
      host.ptyWrite(pid, new TextEncoder().encode(`${line}\n`));
      await expect.poll(() => out.slice(from), { timeout: 60_000 }).toMatch(until);
    };
    await expect.poll(() => out, { timeout: 60_000 }).toMatch(/\$ $/);
    // The parent of the command is the process that sudo has watch it. The command
    // ends only when that process tells it to go on. If it ended before, sudo could
    // report "Broken pipe", because it then tells a process that is gone.
    await type(`sudo sh -c 'trap "echo went on; exit 0" CONT; kill -STOP $PPID; while :; do sleep 1; done'`, /assword: $/);
    await type("kandelo", /Stopped[^]*\$ $/);
    await type("fg", /\$ $/);
    expect(out).toMatch(/^went on/m);
    await type(`echo status "$?" end`, /status 0 end/);
    expect(out).not.toContain("waitpid");
  } finally {
    await host.destroy();
  }
}, 240_000);
