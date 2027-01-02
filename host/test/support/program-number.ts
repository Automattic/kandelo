import { PROGRAM_CONTROL } from "../../src/generated/abi";

/** The number of a program that a test registers or ends by itself. No launch
 * gave it, and the kernel only notes in its log that it does not know it. */
export const PROGRAM = PROGRAM_CONTROL.kernel_programs;
