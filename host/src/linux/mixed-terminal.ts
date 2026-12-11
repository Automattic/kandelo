// SPDX-License-Identifier: GPL-2.0-or-later

import type { KernelHandle, Pty, PtyOptions, Subprocess } from "unkernel/node";
import type { LinuxProcess } from "./engine";
import type { OpenRequest } from "./protocol";

/** Keep a real controlling terminal while redirecting one stream through a private FIFO. */
export async function spawnMixedTerminal(
  vm: KernelHandle, request: OpenRequest, options: PtyOptions, pipeInput: boolean,
): Promise<LinuxProcess> {
  const [file, ...args] = request.argv;
  const setup = await vm.exec("sh", ["-c",
    'dir=$(mktemp -d /tmp/linux-run.XXXXXXXX) || exit; ' +
    'if mkfifo "$dir/stream"; then printf "%s" "$dir"; else rmdir "$dir"; exit 1; fi',
  ], options);
  const directory = setup.stdout;
  if (setup.exitCode !== 0 || !/^\/tmp\/linux-run\.[A-Za-z0-9]{8}$/.test(directory)) {
    throw new Error("could not set up the Linux terminal's pipe");
  }
  const fifo = directory + "/stream";
  const cleanup = () => vm.exec("rm", ["-rf", "--", directory], {
    user: options.user,
    timeout: 5_000,
  }).catch(() => {});
  const [terminal, relay] = await Promise.allSettled([
    vm.spawn("sh", ["-c",
      pipeInput ? 'fifo=$1; shift; exec "$@" < "$fifo"' : 'fifo=$1; shift; exec "$@" > "$fifo"',
      "linux-run", fifo, file, ...args,
    ], options),
    vm.spawn("sh", ["-c",
      pipeInput ? 'exec cat > "$1"' : 'exec cat "$1"',
      "linux-run", fifo,
    ], { user: options.user, timeout: options.timeout, signal: options.signal, pty: false }),
  ]);
  if (terminal.status === "rejected" || relay.status === "rejected") {
    await Promise.allSettled([
      terminal.status === "fulfilled" && terminal.value.close(),
      relay.status === "fulfilled" && relay.value.close(),
    ]);
    await cleanup();
    if (terminal.status === "rejected") throw terminal.reason;
    throw relay.status === "rejected" ? relay.reason : new Error("could not open Linux pipe");
  }
  const pty: Pty = terminal.value;
  const pipe: Subprocess = relay.value;
  const writer = pipe.stdin.getWriter();
  const discarded = pipeInput ? Promise.allSettled([pipe.stdout.cancel(), pipe.stderr.cancel()]) :
    Promise.allSettled([writer.close(), pipe.stderr.cancel()]);
  let eof: Promise<void> | undefined;
  return {
    stdout: pipeInput ? pty.output : pipe.stdout,
    stderr: pipeInput ? undefined : pty.output,
    ended: pty.ended,
    write: (bytes) => pipeInput ? writer.write(bytes) : pty.write(bytes),
    writeTerminal: pipeInput ? (bytes) => pty.write(bytes) : undefined,
    eof: () => pipeInput ? eof ??= writer.close() : Promise.resolve(),
    resize: ({ cols, rows, xpixel, ypixel }) => pty.resize(cols, rows, xpixel, ypixel),
    kill: (signal) => pty.kill(signal),
    async close() {
      await Promise.allSettled([pty.close(), pipe.close()]);
      await discarded;
      await cleanup();
    },
  };
}
