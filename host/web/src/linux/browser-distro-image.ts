// SPDX-License-Identifier: GPL-2.0-or-later

import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import type { LinuxDistro } from "../../../src/linux/engine";

/**
 * Preserve the SDK's lazy HTTP transport when the host supports byte ranges.
 * A host returning the complete image to a range request can supply the same
 * transport through a browser-owned Blob URL after the bytes are verified.
 * The caller owns any returned Blob URL for the lifetime of the Linux VM.
 */
export async function prepareBrowserDistroImage(
  distro: LinuxDistro,
  signal: AbortSignal,
  progress: (text: string) => void,
): Promise<string> {
  const response = await fetch(distro.image, {
    headers: { Range: "bytes=0-0" },
    cache: "no-cache",
    signal,
  });

  if (response.status === 206) {
    await response.body?.cancel();
    if (response.headers.get("Content-Range") !== `bytes 0-0/${distro.size}`) {
      throw new Error(`${distro.name} disk returned a range with an unexpected size`);
    }
    return distro.image;
  }
  if (response.status !== 200 || response.body === null) {
    await response.body?.cancel();
    throw new Error(`${distro.name} disk download returned HTTP ${response.status}`);
  }

  progress(`Downloading the ${distro.name} disk for local reads`);
  const hash = sha256.create();
  let received = 0;
  const verified = response.body.pipeThrough(new TransformStream<Uint8Array, Uint8Array>({
    transform(bytes, controller) {
      received += bytes.byteLength;
      if (received > distro.size) throw new Error(`${distro.name} disk exceeds its declared size`);
      hash.update(bytes);
      controller.enqueue(bytes);
    },
    flush() {
      if (received !== distro.size || bytesToHex(hash.digest()) !== distro.sha256) {
        throw new Error(`${distro.name} disk download differs from its declared identity`);
      }
    },
  }), { signal });
  const blob = await new Response(verified).blob();
  signal.throwIfAborted();
  return URL.createObjectURL(blob);
}
