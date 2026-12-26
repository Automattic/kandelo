import type { DmesgLine, DmesgProgress } from "../../../../../web-libs/kandelo-session/src/kernel-host";

/**
 * Logs the start and the end of each step that reports progress, and every
 * line that has none.
 *
 * WHY: a large image reports hundreds of byte counts. The progress bar shows
 * those; in the log they pushed out the lines that say what happened.
 */
export function logEachStepOnce(push: (line: DmesgLine) => void): (line: DmesgLine) => void {
  const logged = new Map<string, DmesgProgress["status"]>();
  return (line) => {
    const { progress } = line;
    if (progress === undefined) { push(line); return; }
    if (progress.status !== "error" && logged.get(progress.id) === progress.status) return;
    logged.set(progress.id, progress.status);
    // No later line moves a started step's bar, so give it no total: the log
    // then draws a bar that says "running" instead of one stuck near zero.
    push(progress.status === "loading" ? { ...line, progress: { ...progress, total: undefined } } : line);
  };
}
