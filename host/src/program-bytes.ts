/**
 * The bytes of a program image as the host passes them between workers.
 *
 * WHY: a process Worker and each of its thread Workers need the program's
 * bytes (artifact policy, thread patching, stack-capture metadata), and
 * `postMessage` copies an `ArrayBuffer` into every receiver. A 130 MB
 * program with 18 threads then costs over 2 GB per process, and a burst of
 * launches exhausts the engine's memory. The kernel worker therefore keeps
 * one `SharedArrayBuffer` per program image (see
 * `WasmModuleCache.sharedProgramImage`), which every Worker shares instead of
 * copying. Worker init messages accept only that image, so no launch path can
 * send a private copy. The bytes are never written after the image is created;
 * no guest can reach this buffer.
 *
 * Engines refuse shared buffers in a few APIs (`WebAssembly.compile`,
 * `crypto.subtle.digest`, and the JS API spec's `BufferSource`). Callers of
 * those take a private copy with `privateProgramBytes`.
 */
export type ProgramBytes = ArrayBuffer | SharedArrayBuffer;

export function isSharedProgramBytes(bytes: ProgramBytes): bytes is SharedArrayBuffer {
  return typeof SharedArrayBuffer !== "undefined" && bytes instanceof SharedArrayBuffer;
}

/** Bytes an API that refuses shared memory can take: the buffer itself
 * when it is private, otherwise a private copy. */
export function privateProgramBytes(bytes: ProgramBytes): ArrayBuffer {
  return isSharedProgramBytes(bytes) ? new Uint8Array(bytes).slice().buffer : bytes;
}

/**
 * Give back the memory of a buffer nothing reads again.
 *
 * WHY: an engine frees a dropped `ArrayBuffer` only when it collects garbage,
 * and a buffer adds little to the heap it watches. A heap snapshot of a
 * starting desktop held about 100 MB of private program copies. A transfer to
 * length 0 detaches the buffer, which frees its memory at once.
 */
export function releaseBytes(bytes: ArrayBuffer): void {
  bytes.transfer(0);
}

/** Decode text from a view that may lie in a shared image: browsers'
 * `TextDecoder.decode` refuses shared views, so those are copied first. */
export function decodeProgramText(decoder: TextDecoder, view: Uint8Array): string {
  return decoder.decode(
    typeof SharedArrayBuffer !== "undefined" && view.buffer instanceof SharedArrayBuffer
      ? view.slice()
      : view,
  );
}
