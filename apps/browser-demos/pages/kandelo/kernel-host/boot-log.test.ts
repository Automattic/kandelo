import assert from "node:assert/strict";
import test from "node:test";
import { logEachStepOnce } from "./boot-log";
import type { DmesgLine, DmesgProgress } from "../../../../../web-libs/kandelo-session/src/kernel-host";

const line = (id: string, completed: number, status: DmesgProgress["status"]): DmesgLine => ({
  t: completed, facility: "image", level: status === "error" ? "err" : "info", msg: `${id} ${completed} (${status})`,
  progress: { id, label: id, completed, total: 400, unit: "bytes", status },
});

test("interleaved steps with 400 updates each log their start and their end", () => {
  const lines: DmesgLine[] = [];
  const log = logEachStepOnce(entry => { lines.push(entry); });
  for (let completed = 1; completed <= 400; completed++) {
    log(line("download", completed, completed === 400 ? "complete" : "loading"));
    log(line("decompression", completed, "loading"));
  }
  // The loader repeats a finished stream's last state with the other stream's updates.
  log(line("download", 400, "complete"));
  log(line("decompression", 400, "complete"));
  assert.deepEqual(lines.map(({ msg }) => msg), [
    "download 1 (loading)", "decompression 1 (loading)", "download 400 (complete)", "decompression 400 (complete)",
  ]);
});

test("a started step shows as running, not as stuck at its first byte count", () => {
  const lines: DmesgLine[] = [];
  logEachStepOnce(entry => { lines.push(entry); })(line("download", 1, "loading"));
  assert.equal(lines[0].progress?.status, "loading");
  assert.equal(lines[0].progress?.total, undefined);
});

test("failures, retries and ordinary lines are all logged", () => {
  const lines: DmesgLine[] = [];
  const log = logEachStepOnce(entry => { lines.push(entry); });
  const plain: DmesgLine = { t: 0, facility: "kandelo", level: "info", msg: "same" };
  log(plain);
  log(line("download", 1, "loading"));
  log(line("download", 2, "error"));
  log(line("download", 1, "loading"));
  log(line("download", 400, "complete"));
  log(plain);
  assert.deepEqual(lines.map(({ msg }) => msg), [
    "same", "download 1 (loading)", "download 2 (error)", "download 1 (loading)", "download 400 (complete)", "same",
  ]);
});
