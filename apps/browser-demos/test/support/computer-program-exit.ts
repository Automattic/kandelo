// A kgpu display computer's own program (Cage, Sway) and the terminal it
// leaves behind (Rust GPU slice 7, ruling C1).
//
// The computer terminal's login shell execs the program, so when it exits
// the user lands in a NEW ordinary shell (the after-exit program), which
// never waited for the program: its `$?` is not the program's status, and
// keys typed before that shell starts reach no process. The boot log
// reports the status the kernel gave at the program's exit
// (`ActiveComputer.startComputerProgram` with `untilExit`).
import { expect, type Page } from "../../playwright-test";
import { setInternalsOpen } from "./dock";

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Every exit status the boot log reports for `program` (its path, as the
 *  computer's command names it). The boot clears the log, so these belong to
 *  the computer on the page. Leaves Internals open on Syslog. */
export async function computerProgramExitStatuses(page: Page, program: string): Promise<number[]> {
  await setInternalsOpen(page, true);
  const tab = page.getByRole("tab", { name: "Syslog", exact: true });
  if ((await tab.getAttribute("aria-selected")) !== "true") await tab.click();
  const text = (await page.locator(".ksys-line").allInnerTexts()).join("\n");
  const pattern = new RegExp(`${escapeRegExp(program)}\\b.* exited with status (\\d+)`, "g");
  return [...text.matchAll(pattern)].map(match => Number(match[1]));
}

/** The computer program exited exactly once, with `status`. */
export async function expectComputerProgramExit(page: Page, program: string, status = 0, timeout = 30_000) {
  await expect.poll(() => computerProgramExitStatuses(page, program), {
    timeout, message: `the boot log reports ${program}'s exit status`,
  }).toEqual([status]);
}

/** Whether `text`, a terminal's visible rows, ends at the prompt of a
 *  shell that logged in after the program started: after the last automatic
 *  login line, no prompt has had a command typed at it, and the last line is
 *  a bare prompt. The login that started the computer's program fails this
 *  (its prompt carries the command), and so does a screen that has
 *  scrolled that login away but shows no new one yet. */
export function showsAfterExitPrompt(text: string): boolean {
  const logins = [...text.matchAll(/^.*\blogin: \S+.*$/gm)];
  const last = logins.at(-1);
  if (last === undefined) return false;
  const lines = text.slice(last.index! + last[0].length).split("\n")
    .map(line => line.trimEnd()).filter(line => line !== "");
  const prompt = /^\S+@\S*[$]$/;
  return lines.length > 0 && prompt.test(lines.at(-1)!)
    && !lines.some(line => /^\S+@\S*[$] \S/.test(line));
}
