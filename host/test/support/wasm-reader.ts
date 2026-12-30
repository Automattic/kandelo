import type { LoaderVersion } from "../../src/program/program-extensions";
import { decodeLibraryFacts, type LibraryFacts } from "../../src/program/library-facts";
import { bindProgramFacts, decodeProgramFacts, type LibraryRead, type ProgramFacts } from "../../src/program/program-facts";
import { kernelWasmReader } from "./syscall-submit-module";

const reader = await kernelWasmReader();

/** What the kernel's reader says of a program. */
export const readProgramFacts = (bytes: Uint8Array): ProgramFacts =>
  decodeProgramFacts(reader.program(Uint8Array.from(bytes).buffer));

/** What the kernel's reader says of a library, for tests that load one without
 * a kernel Worker. */
export const readLibraryFile = (bytes: Uint8Array, loader: LoaderVersion = 3): LibraryRead =>
  reader.library(bytes, loader);

/** Compile a program file and give the module its facts, as a kernel worker
 * does. */
export function readProgram(bytes: Uint8Array<ArrayBuffer>): WebAssembly.Module {
  const module = new WebAssembly.Module(bytes);
  bindProgramFacts(module, reader.program(bytes.buffer));
  return module;
}

export const readLibrary = (bytes: Uint8Array): LibraryFacts => decodeLibraryFacts(readLibraryFile(bytes).facts);
