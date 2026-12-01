import { instrumentProgram, type ProgramForm } from "./memory-instrument.ts";

export interface ProgramRewriteRequest {
  instrumenter: WebAssembly.Module;
  program: ArrayBuffer;
  form: ProgramForm;
}

export type ProgramRewriteResponse =
  | { kind: "rewritten"; program: ArrayBuffer }
  | { kind: "failure"; detail: string };

export function rewriteProgramInWorker(request: ProgramRewriteRequest): ProgramRewriteResponse {
  try {
    const rewritten = instrumentProgram(request.instrumenter, new Uint8Array(request.program), request.form);
    return { kind: "rewritten", program: rewritten.buffer as ArrayBuffer };
  } catch (error) {
    return { kind: "failure", detail: error instanceof Error ? error.message : String(error) };
  }
}
