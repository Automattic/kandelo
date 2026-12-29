// SPDX-License-Identifier: GPL-2.0-or-later

import { readFile } from "node:fs/promises";
import { BUILTIN_DISTROS, type LinuxEngine } from "../../../src/linux/engine";
import { startKernel } from "../../../src/linux/unkernel";

export const nodeLinuxEngine: LinuxEngine = {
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
    progress(`Opening the ${distro.name} disk in your Kandelo home`);
    return startKernel(sdk, distro, image, signal, network, openDisk,
      () => sdk.loadKernelModule(sdk.bundledKernelUrl, {
        signal, readFile: path => readFile(path instanceof URL ? path : new URL(path), { signal }),
      }));
  },
};
