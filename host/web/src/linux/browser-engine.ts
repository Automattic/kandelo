// SPDX-License-Identifier: GPL-2.0-or-later

import { prepareBrowserDistroImage } from "./browser-distro-image";
import type { LinuxEngine } from "../../../src/linux/engine";
import { startKernel } from "../../../src/linux/unkernel";

export function browserLinuxEngine(webSdkUrl?: string): LinuxEngine {
  function platformProblem(): string | undefined {
    if (!globalThis.crossOriginIsolated) return "Linux needs a cross-origin isolated browser page";
    if (typeof WebAssembly !== "object") return "WebAssembly is unavailable";
    if (typeof BigInt !== "function") return "BigInt is unavailable";
    if (!("Suspending" in WebAssembly) || !("promising" in WebAssembly)) {
      return "WebAssembly JavaScript promise integration (JSPI) is unavailable";
    }
  }

  return {
    unavailableReason: () => webSdkUrl ? platformProblem() : "the browser host has not configured a Linux SDK URL",
    async boot(distro, signal, progress, network, openDisk) {
      if (!webSdkUrl) throw new Error("the browser host has not configured a Linux SDK URL");
      const reason = platformProblem();
      if (reason) throw new Error(reason);
      // Resolve the published module with its own sibling worker and WASM
      // assets. Importing by runtime URL keeps them out of production builds.
      const sdk: typeof import("unkernel/web") = await import(/* @vite-ignore */ webSdkUrl);
      signal.throwIfAborted();
      const support = await sdk.checkSupport();
      if (!support.ok) throw new Error(support.problems.join("; "));
      signal.throwIfAborted();
      progress(`Opening the ${distro.name} disk in your Kandelo home`);
      const image = await prepareBrowserDistroImage(distro, signal, progress);
      const releaseImage = () => {
        if (image !== distro.image) URL.revokeObjectURL(image);
      };
      try {
        const vm = await startKernel(sdk, distro, image, signal, network, openDisk,
          () => sdk.loadKernelModule(sdk.bundledKernelUrl, { signal }));
        void vm.exited.then(releaseImage, releaseImage);
        return vm;
      } catch (error) {
        releaseImage();
        throw error;
      }
    },
  };
}
