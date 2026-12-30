/**
 * What a side module needs from the main program for its functions to be on
 * the stack of a guest-local continuation (an SDK fiber) that suspends.
 *
 * WHY TypeScript: linking hands a new instance the exports of another, which
 * only the engine's embedder can do. The two modules do the rest.
 */
import {
  CONTINUATION_LIBRARY_ACTIVATION,
  CONTINUATION_LIBRARY_FUNCTIONS,
  CONTINUATION_LIBRARY_GLOBALS,
  CONTINUATION_LIBRARY_KIND,
  CONTINUATION_LIBRARY_MODULE,
  FORK_RESUME_CONTINUATION_SITES_TABLE,
} from "../generated/program-extensions";

const FUNCTION_NAMES = CONTINUATION_LIBRARY_FUNCTIONS.map(({ name }) => name);

/**
 * Whether `program` can suspend a side module's functions. One without
 * continuations cannot, nor can one that resumes them by replay or was built
 * before `kandelo.continuation-library.v1`.
 */
function sharesContinuations(program: WebAssembly.Instance): boolean {
  return FUNCTION_NAMES.every((name) => typeof program.exports[name] === "function");
}

/**
 * A side module's `kandelo.continuation-library.v1` imports.
 *
 * The functions are the program's own exports, unwrapped: one that takes or
 * returns an `exnref` cannot be called through JavaScript. In a program that
 * cannot suspend the module's functions, the capture kind is a global nothing
 * sets, so the module saves its frames for a fork only and the functions are
 * never called.
 */
export function continuationLibraryImports(
  program: WebAssembly.Instance,
  activationId: number,
): WebAssembly.Imports {
  const imports: Record<string, WebAssembly.ImportValue> = {
    [CONTINUATION_LIBRARY_ACTIVATION]: new WebAssembly.Global({ value: "i32" }, activationId | 0),
  };
  const shared = sharesContinuations(program);
  const names: string[] = [
    ...CONTINUATION_LIBRARY_GLOBALS.map(({ name }) => name),
    FORK_RESUME_CONTINUATION_SITES_TABLE,
    ...FUNCTION_NAMES,
  ];
  for (const name of names) {
    if (name in imports) continue;
    if (shared) {
      const value = program.exports[name];
      if (value === undefined) {
        throw new Error(`program exports only part of ${CONTINUATION_LIBRARY_MODULE}: no ${name}`);
      }
      imports[name] = value as WebAssembly.ImportValue;
    } else if (name === FORK_RESUME_CONTINUATION_SITES_TABLE) {
      imports[name] = new WebAssembly.Table({ element: "anyfunc", initial: 1 });
    } else if (CONTINUATION_LIBRARY_GLOBALS.some((global) => global.name === name)) {
      imports[name] = new WebAssembly.Global({ value: "i32", mutable: true }, 0);
    } else {
      imports[name] = () => {
        throw new Error(`${name} called in a program that does not provide ${CONTINUATION_LIBRARY_KIND}`);
      };
    }
  }
  return { [CONTINUATION_LIBRARY_MODULE]: imports };
}
