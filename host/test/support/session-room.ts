import { MessageChannel } from "node:worker_threads";
import { vi } from "vitest";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer, type AllNodeOptions, type SpawnOptions, internals, nodeOptions } from "../../src/owner/node/computer";

/** A disk with what the C library looks for, and nothing else. */
export async function smallImage(): Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  for (const dir of ["/etc", "/tmp", "/root"]) fs.mkdir(dir, 0o755);
  fs.writeFile("/etc/hosts", new TextEncoder().encode("127.0.0.1 localhost\n"), 0o644);
  return fs.saveImage();
}

export interface Run { exitCode: number; stdout: string; stderr: string }

/** Link a running computer to the host of a session. Resolves with its address. */
export async function link(host: NodeComputer, joiner: NodeComputer, maxPayload = 65507): Promise<string> {
  const { port1, port2 } = new MessageChannel();
  const joined = internals(joiner).joinRemoteNetwork({ port: port2, maxPayload, maxControlBytes: 65536 });
  await internals(host).attachRemotePeer({ port: port1, maxPayload, maxControlBytes: 65536 });
  return joined;
}

/**
 * Several computers, each with a kernel of its own, in one session. Computer
 * `n` has the address 10.89.0.(n+1); computer 0 hosts.
 */
export class SessionRoom {
  readonly hosts: NodeComputer[] = [];
  readonly #outputs: { stdout: string; stderr: string }[] = [];

  static async open(count: number, options: AllNodeOptions = {}): Promise<SessionRoom> {
    const room = new SessionRoom();
    const image = await smallImage();
    for (let number = 0; number < count; number++) {
      const output = { stdout: "", stderr: "" };
      const host = new NodeComputer(...nodeOptions({ maxProgramMemoryBytes: 256 * 1024 * 1024, ...options,
        onStdout: (_pid, bytes) => { output.stdout += new TextDecoder().decode(bytes); },
        onStderr: (_pid, bytes) => { output.stderr += new TextDecoder().decode(bytes); },
      }));
      room.hosts.push(host);
      room.#outputs.push(output);
      await host.start({ from: image.slice() });
      if (number === 0) await internals(host).hostRemoteNetwork();
      else await link(room.hosts[0]!, host);
    }
    return room;
  }

  address(computer: number): string { return `10.89.0.${computer + 1}`; }

  /** Run a program and collect what its computer prints meanwhile. */
  async run(computer: number, program: ArrayBuffer, argv: string[], options?: SpawnOptions): Promise<Run> {
    const output = this.#outputs[computer]!;
    output.stdout = output.stderr = "";
    const { exit } = await internals(this.hosts[computer]!).spawn(program, argv, options);
    return { exitCode: await exit, ...output };
  }

  /** Resolves once every computer knows that `computer` has this port. */
  async whenBound(computer: number, kind: "bindings" | "tcpListeners", port: number): Promise<void> {
    const address = this.address(computer);
    for (const host of this.hosts) {
      await vi.waitFor(async () => {
        const known = (await internals(host).remoteNetworkSnapshot())[kind];
        if (!known.some((entry) => entry.address === address && entry.port === port)) {
          throw new Error(`port ${port} of ${address} is not known`);
        }
      }, { timeout: 10_000 });
    }
  }

  async close(): Promise<void> { await Promise.all(this.hosts.map((host) => host.destroy())); }
}
