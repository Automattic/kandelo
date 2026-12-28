import type { LoaderVersion } from "../../src/program-extensions";
import { decodeLibraryFacts, type LibraryFacts } from "../../src/library-facts";
import type { LibraryRead } from "../../src/program-facts";
import { kernelWasmReader } from "./syscall-submit-module";

const reader = await kernelWasmReader();

/** What the kernel's reader says of a library, for tests that load one without
 * a kernel Worker. */
export const readLibraryFile = (bytes: Uint8Array, loader: LoaderVersion = 3): LibraryRead =>
  reader.library(bytes, loader);

export const readLibrary = (bytes: Uint8Array): LibraryFacts => decodeLibraryFacts(readLibraryFile(bytes).facts);
