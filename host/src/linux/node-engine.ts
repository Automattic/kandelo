// SPDX-License-Identifier: GPL-2.0-or-later

import { readFile } from "node:fs/promises";
import { BUILTIN_DISTROS, type LinuxEngine } from "./engine";
import { kernelOptions, startKernel } from "./unkernel";

export const nodeLinuxEngine = createNodeLinuxEngine();

export function createNodeLinuxEngine(inline = false): LinuxEngine {
  return {
    async boot(distro, signal, progress, network, openDisk) {
      const sdk = await import("unkernel/node");
      signal.throwIfAborted();
      progress(`Preparing ${distro.name}`);
      const image = BUILTIN_DISTROS.includes(distro)
        ? await sdk.fetchDistro(distro.name, {
            releaseUrl: new URL(".", distro.image).href,
            signal,
          })
        : distro.image;
      signal.throwIfAborted();
      progress(openDisk ? `Opening the ${distro.name} disk in your Kandelo home` : `Starting ${distro.name}`);
      return startKernel(sdk, { ...kernelOptions(distro, image), worker: !inline }, signal, network,
        openDisk && {
          open: openDisk,
          module: () => sdk.loadKernelModule(sdk.bundledKernelUrl, {
            signal, readFile: path => readFile(path instanceof URL ? path : new URL(path), { signal }),
          }),
        });
    },
  };
}
