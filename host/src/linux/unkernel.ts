// SPDX-License-Identifier: GPL-2.0-or-later

import type { CreateKernelOptions, KernelHandle, WorkerOption } from "unkernel/node";
import type { LinuxBootNetwork, LinuxDistro, LinuxInstance, LinuxProcess, OpenLinuxDisk } from "./engine";
import { LinuxDataDisk } from "./disk";
import { Stdio } from "./protocol";
import { spawnMixedTerminal } from "./mixed-terminal";

export function kernelOptions(distro: LinuxDistro, image: string): CreateKernelOptions {
  return {
    distro: image,
    memoryMiB: distro.memoryMiB,
    memoryFallbackMiB: [],
    disks: [],
    // Omit net. The SDK defaults to no ethernet device.
  };
}

type KernelSdk = Pick<typeof import("unkernel/node"),
  "createKernel" | "bundledBoot" | "readKwsparse" | "FlushTracker" | "F_FLUSH">;

const SESSION_CA = [
  'set -eu',
  'bundle=/etc/ssl/certs/ca-certificates.crt',
  '[ -n "$1" ] || grep -qx "# BEGIN Kandelo Linux HTTPS" "$bundle" || exit 0',
  'tmp=$(mktemp "$bundle.linux-run.XXXXXX")',
  "trap 'rm -f \"$tmp\"' EXIT",
  "sed '/^# BEGIN Kandelo Linux HTTPS$/,/^# END Kandelo Linux HTTPS$/d' \"$bundle\" > \"$tmp\"",
  'if [ -n "$1" ]; then',
  '  printf "\n# BEGIN Kandelo Linux HTTPS\n%s\n# END Kandelo Linux HTTPS\n" "$1" >> "$tmp"',
  'fi',
  'chmod 0644 "$tmp"',
  'mv -f "$tmp" "$bundle"',
].join("\n");

export async function startKernel(
  sdk: KernelSdk, options: CreateKernelOptions & WorkerOption, signal: AbortSignal, network?: LinuxBootNetwork,
  persistence?: { open: OpenLinuxDisk; module(): Promise<WebAssembly.Module> },
): Promise<LinuxInstance> {
  let disk: LinuxDataDisk | undefined;
  let vm: KernelHandle | undefined;
  try {
    if (persistence) {
      const module = await persistence.module();
      signal.throwIfAborted();
      disk = await LinuxDataDisk.open(await persistence.open(), module, sdk, signal);
      options = { ...options, kernel: module, disks: [disk], worker: false };
    }
    vm = await sdk.createKernel({ ...options, net: network?.backend, signal });
    signal.throwIfAborted();
    if (disk) {
      const probe = await vm.exec("grep", ["-qx", "upper=data", "/run/kw-base"], { signal });
      if (probe.exitCode !== 0) throw new Error("Linux could not mount its saved data disk");
    }
    if (network || disk) {
      const ca = network ? await network.caCertificate() : "";
      const result = await vm.exec("sh", ["-c", SESSION_CA, "linux-run", ca], { user: 0, signal });
      if (result.exitCode !== 0) throw new Error("Could not update the Kandelo HTTPS certificate");
    }
    signal.throwIfAborted();
    return useKernel(vm, disk);
  } catch (error) {
    if (vm) await vm.stop().catch(() => {});
    await disk?.close().catch(() => {});
    throw error;
  }
}

function useKernel(vm: KernelHandle, disk?: LinuxDataDisk): LinuxInstance {
  const exited = vm.exited.finally(() => disk?.close());
  let stopping: Promise<void> | undefined;
  return {
    exited,
    persistent: Boolean(disk),
    stop: () => stopping ??= (async () => {
      try {
        if (disk) {
          // A block-device flush can occur while Linux still has filesystem
          // changes in memory. Wait for the guest's sync syscall first.
          const result = await vm.exec("sync", [], { user: 0, timeout: 8_000 });
          if (result.exitCode !== 0) throw new Error("Linux could not sync its filesystems before shutdown");
          await disk.flush();
        }
      } finally {
        await vm.stop();
        await exited;
      }
    })(),
    mount: (path, fs) => vm.mount(path, fs),
    async prepareHome(path, uid) {
      const owner = uid === 0 ? "0:0" : "1000:1000";
      const result = await vm.exec("sh", ["-c",
        'mkdir -p "$1" && chmod 0700 "$1" && chown "$2" "$1"', "linux-run", path, owner,
      ], { user: 0, timeout: 120_000 });
      if (result.exitCode !== 0) throw new Error("could not prepare a private Linux home");
    },
    async spawn(request, uid, signal): Promise<LinuxProcess> {
      const [file, ...args] = request.argv;
      const options = {
        user: uid === 0 ? 0 : 1000,
        cwd: request.cwd,
        env: request.home ? { ...request.env, HOME: request.home } : request.env,
        timeout: 120_000,
        signal,
      };
      if (request.version >= 2 && request.term) {
        const inputTerminal = request.stdin === Stdio.TERMINAL;
        const outputTerminal = request.stdout === Stdio.TERMINAL;
        if (inputTerminal !== outputTerminal) {
          return spawnMixedTerminal(vm, request, {
            ...options, ...request.size, term: request.term,
          }, !inputTerminal);
        }
      }
      if (request.stdin === Stdio.TERMINAL && request.stdout === Stdio.TERMINAL) {
        const pty = await vm.spawn(file, args, { ...options, ...request.size, term: request.term });
        return {
          stdout: pty.output,
          ended: pty.ended,
          write: (bytes) => pty.write(bytes),
          eof: async () => {},
          resize: ({ cols, rows, xpixel, ypixel }) => pty.resize(cols, rows, xpixel, ypixel),
          kill: (signal) => pty.kill(signal),
          close: () => pty.close(),
        };
      }
      const process = await vm.spawn(file, args, { ...options, pty: false });
      const input = process.stdin.getWriter();
      let eof: Promise<void> | undefined;
      return {
        stdout: process.stdout,
        stderr: process.stderr,
        ended: process.ended,
        write: (bytes) => input.write(bytes),
        eof: () => eof ??= input.close(),
        resize: () => {},
        kill: (signal) => process.kill(signal),
        close: () => process.close(),
      };
    },
  };
}
