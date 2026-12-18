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
 * copying. The bytes are never written after the image is created; no guest
 * can reach this buffer.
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

/** Whether a structured-clone payload carries program bytes. */
export function isProgramBytes(value: unknown): value is ProgramBytes {
  return value instanceof ArrayBuffer
    || (typeof SharedArrayBuffer !== "undefined" && value instanceof SharedArrayBuffer);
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
