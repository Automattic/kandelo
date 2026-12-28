import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { createInterface as readLines } from "node:readline";
import { createInterface } from "node:readline/promises";
import { resolve } from "node:path";
import { prepareRuntimeMetadataXtask } from "../package-runtime-file";
import type { WorkerDebugTarget, DebugEvent } from "./node-worker-debugger";

export interface RustDebugCallbacks {
  ready(target: WorkerDebugTarget): Promise<void>;
  event(target: WorkerDebugTarget, event: DebugEvent): Promise<void>;
  retired(target: WorkerDebugTarget): void;
}

interface SourceLocation { file: string; line: number; column: number }
interface Found {
  name: string | null;
  location: SourceLocation | null;
  /** The logical frames, innermost first; the last is the engine frame's own. */
  frames: { name: string | null; location: SourceLocation; inlined: boolean }[];
}

/** Ask `cargo xtask debug-lines` about the program's debug map. */
async function readDebugLines(program: string, breakpoint: string) {
  const repository = resolve(import.meta.dirname, "../..");
  const child = spawn(prepareRuntimeMetadataXtask(repository), ["debug-lines", program, breakpoint],
    { stdio: ["pipe", "pipe", "inherit"] });
  const lines = readLines({ input: child.stdout })[Symbol.asyncIterator]();
  // It answers in order, so each question takes the next line.
  const answer = async () => {
    const line = await lines.next();
    if (line.done) throw new Error("cannot read the program's debug information");
    return JSON.parse(line.value);
  };
  child.stdin.on("error", () => {}); // The missing answer says it.
  return {
    locations: await answer() as (SourceLocation & { pc: number })[],
    at(pc: number): Promise<Found | null> {
      child.stdin.write(`${pc}\n`);
      return answer();
    },
    close() { child.stdin.end(); },
  };
}

/** Source-level commands shared by the Node and Chromium worker transports. */
export async function createRustDebugSession(program: string, bytes: Uint8Array, breakpoint: string,
  commands: string[] | undefined, stop: () => void) {
  const debug = await readDebugLines(program, breakpoint);
  const { locations } = debug;
  const expected = createHash("sha256").update(bytes).digest("hex");
  const modules = new Set<string>();
  const identities = new Map<string, Promise<void>>();
  const installed = new Set<string>();
  const urls = new Set<string>();
  let wasHit = false;
  // `depth` is how many logical frames the step started in. Inlined code
  // adds frames without an engine call, so deeper means inside a call to
  // step over.
  let stepping: { target: string; source?: SourceLocation | null; depth: number; count: number } | undefined;
  const terminal = commands ? undefined : createInterface({ input: process.stdin, output: process.stderr });
  const log = (text: string) => process.stderr.write(text + "\n");
  const sourceText = (source?: SourceLocation | null) => source ? `${JSON.stringify(source.file)}:${source.line}:${source.column}` : "<unmapped instruction>";
  async function install(target: WorkerDebugTarget, url: string) {
    const key = `${target.id}:${url}`;
    if (installed.has(key)) return;
    installed.add(key);
    for (const location of locations) await target.send("Debugger.setBreakpointByUrl", { url, lineNumber: 0, columnNumber: location.pc });
  }
  /** The function and source of the innermost logical frame at `pc`. */
  const innermost = (found: Found | null, fallback: string) => {
    const frame = found?.frames[0];
    return `${JSON.stringify(frame?.name ?? found?.name ?? fallback)} ${sourceText(frame?.location ?? found?.location)}`;
  };
  async function prompt(target: WorkerDebugTarget, frames: any[], source?: SourceLocation | null, depth = 1): Promise<void> {
    for (;;) {
      const command = commands ? commands.shift() ?? "continue" : (await terminal!.question("rust-debug> ")).trim();
      if (command === "where" || command === "bt") {
        for (const frame of frames) {
          const known = modules.has(`${target.id}:${frame.location.scriptId}`);
          const found = known ? await debug.at(frame.location.columnNumber) : null;
          // Inlined functions first, each marked; then the engine frame.
          for (const logical of found?.frames ?? []) {
            if (logical.inlined) log(`  ${JSON.stringify(logical.name ?? "<inlined>")} ${sourceText(logical.location)} (inlined)`);
          }
          const own = found?.frames.at(-1)?.location ?? found?.location;
          log(`  ${JSON.stringify(found?.name ?? frame.functionName)} ${sourceText(own)}`);
        }
      } else if (command === "next" || command === "n") {
        stepping = { target: target.id, source, depth, count: 1 };
        await target.send("Debugger.stepOver"); return;
      } else if (command === "continue" || command === "c") {
        stepping = undefined; await target.send("Debugger.resume"); return;
      } else if (command === "quit" || command === "q") {
        stop(); return;
      } else log("commands: next (n), continue (c), where (bt), quit (q)");
    }
  }
  const callbacks: RustDebugCallbacks = {
    retired: target => {
      const prefix = `${target.id}:`;
      for (const key of modules) if (key.startsWith(prefix)) modules.delete(key);
      for (const key of installed) if (key.startsWith(prefix)) installed.delete(key);
      for (const key of identities.keys()) if (key.startsWith(prefix)) identities.delete(key);
      if (stepping?.target === target.id) stepping = undefined;
    },
    ready: async target => { for (const url of urls) await install(target, url); },
    event: async (target, event) => {
      const params = event.params;
      if (event.method === "Debugger.scriptParsed" && params.scriptLanguage === "WebAssembly") {
        if (params.length !== bytes.length) return;
        const identity = (async () => {
          const result = await target.send<{ bytecode?: string }>("Debugger.getScriptSource", { scriptId: params.scriptId });
          if (createHash("sha256").update(Buffer.from(result.bytecode ?? "", "base64")).digest("hex") === expected) {
            modules.add(`${target.id}:${params.scriptId}`); urls.add(params.url);
            await install(target, params.url);
          }
        })();
        identities.set(`${target.id}:${params.scriptId}`, identity);
        await identity;
      } else if (event.method === "Debugger.paused") {
        const frame = params.callFrames[0];
        await identities.get(`${target.id}:${frame.location.scriptId}`);
        const known = modules.has(`${target.id}:${frame.location.scriptId}`);
        const found = known ? await debug.at(frame.location.columnNumber) : null;
        const hit = known && params.hitBreakpoints?.length > 0;
        if (hit) wasHit = true;
        const depth = found?.frames.length || 1;
        if (stepping?.target === target.id && !hit) {
          const a = stepping.source, b = found?.location;
          if (!b || depth > stepping.depth || (a?.file === b.file && a.line === b.line && a.column === b.column)) {
            if (++stepping.count > 4096) throw new Error("source step exceeded 4096 instructions");
            await target.send("Debugger.stepOver"); return;
          }
          stepping = undefined;
        } else if (!hit) { await target.send("Debugger.resume"); return; }
        log(`paused worker ${target.id}: ${innermost(found, frame.functionName)}`);
        await prompt(target, params.callFrames, found?.location, depth);
      }
    },
  };
  return {
    callbacks, expected, locations,
    get wasHit() { return wasHit; },
    close() { terminal?.close(); debug.close(); },
  };
}
