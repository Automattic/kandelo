import { readImportedMemoryLimits } from "../../src/constants";
import type { ProgramBytes } from "../../src/program-bytes";

/** 8 for a program that imports a 64-bit memory, else 4. */
export const detectPtrWidth = (program: ProgramBytes): 4 | 8 =>
  ((readImportedMemoryLimits(program)?.flags ?? 0) & 0x04) !== 0 ? 8 : 4;
