/**
 * Host-runtime diagnostic delivered outside a guest process's fd 2 stream.
 *
 * `status` is present when the diagnostic describes a process disposition.
 * Protocol/setup failures that are not tied to an exit status leave it absent.
 */
export interface HostDiagnostic {
  pid: number;
  status?: number;
  source: string;
  message: string;
}

export interface HostDiagnosticMessage extends HostDiagnostic {
  type: "host_diagnostic";
}

/**
 * Full host-failure diagnostic: the error's name and message, each recorded
 * cause, then the deepest available stack.
 *
 * WHY the name: browser storage, Wasm and network failures arrive as
 * DOMException, CompileError or TypeError whose name is the classification
 * (`UnknownError` vs `QuotaExceededError`) and whose message alone is generic.
 * WebKit's DOMException also has an empty stack, so the name may be the only
 * classifying detail a Safari report contains.
 */
export function formatHostErrorDiagnostic(error: unknown): string {
  return formatErrorChain(error, true) ?? "host failure could not be formatted";
}

/**
 * One-line form of {@link formatHostErrorDiagnostic} for status text and boot
 * log lines: names and messages through the cause chain, without the stack.
 */
export function formatErrorSummary(error: unknown): string {
  return formatErrorChain(error, false, "; caused by: ") ?? "failure could not be formatted";
}

function formatErrorChain(error: unknown, withStack: boolean, causeSeparator = "\nCaused by: "): string | null {
  try {
    const messages: string[] = [];
    const seen = new Set<unknown>();
    let current = error;
    let deepestStack = "";
    for (let depth = 0; depth < 4 && !seen.has(current); depth += 1) {
      seen.add(current);
      if (!(current instanceof Error)) {
        messages.push(String(current).slice(0, 512));
        break;
      }
      const line = namedMessage(current);
      // A wrapper that already quotes its cause need not repeat it.
      if (!messages.at(-1)?.endsWith(line)) messages.push(line);
      if (withStack) {
        try {
          if (typeof current.stack === "string") deepestStack = current.stack.slice(0, 4096);
        } catch {}
      }
      const cause = Object.getOwnPropertyDescriptor(current, "cause");
      if (cause === undefined || !("value" in cause)) break;
      current = cause.value;
    }
    return `${messages.join(causeSeparator)}${deepestStack ? `\n${deepestStack}` : ""}`;
  } catch {
    return null;
  }
}

function namedMessage(error: Error): string {
  const message = error.message.slice(0, 512);
  let name: unknown;
  try { name = error.name; } catch { return message; }
  if (typeof name !== "string" || name === "" || name === "Error") return message;
  const prefix = name.slice(0, 128);
  return message.startsWith(`${prefix}:`) ? message : `${prefix}: ${message}`;
}
