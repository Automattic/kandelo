import assert from "node:assert/strict";
import test from "node:test";
import { CaseProgress, ctsAttemptCeilingMs, ctsChunkTimeoutMs, ctsDeadlineConfig, MAX_TIMER_MS, waitForExitOrStall,
  CtsHostDeadlineError, withCtsHostDeadline, watchCtsPageLiveness } from "./cts-progress.mjs";

const config = { startupMs: 100, caseMs: 1000 };

test("reads the startup and per-case limits from the environment and rejects nonsense", () => {
  assert.deepEqual(ctsDeadlineConfig({}), { startupMs: 60_000, caseMs: 600_000 });
  assert.deepEqual(ctsDeadlineConfig({ KANDELO_CTS_ATTEMPT_BASE_MS: "5", KANDELO_CTS_CASE_MS: "7" }), { startupMs: 5, caseMs: 7 });
  for (const bad of ["0", "-1", "x"]) {
    assert.throws(() => ctsDeadlineConfig({ KANDELO_CTS_CASE_MS: bad }), /must be positive/);
    assert.throws(() => ctsDeadlineConfig({ KANDELO_CTS_ATTEMPT_BASE_MS: bad }), /must be positive/);
  }
  assert.equal(ctsAttemptCeilingMs(3, config), 3100);
  assert.equal(ctsAttemptCeilingMs(0, config), 1100);
});

test("bounds a chunk's whole timeout to what a JavaScript timer can hold", () => {
  assert.equal(MAX_TIMER_MS, 2 ** 31 - 1);
  // Small: (ceiling + 60 s) per attempt, plus 120 s, as before.
  assert.equal(ctsChunkTimeoutMs(3, config, 2), (3100 + 60_000) * 2 + 120_000);
  // 100 cases at the default 600 s each, 60 attempts: 3,607,320,000 ms
  // before the bound, which a timer would fire at once.
  const defaults = ctsDeadlineConfig({});
  assert.equal((ctsAttemptCeilingMs(100, defaults) + 60_000) * 60 + 120_000, 3_607_320_000);
  assert.equal(ctsChunkTimeoutMs(100, defaults, 60), MAX_TIMER_MS);
  for (const bad of [0, -1, 1.5, NaN]) {
    assert.throws(() => ctsChunkTimeoutMs(1, config, bad), /KANDELO_CTS_MAX_ATTEMPTS/);
  }
});

test("gives startup its own limit, then resets the deadline at every case line", () => {
  const progress = new CaseProgress(config, 0);
  assert.equal(progress.deadline(), 100);
  assert.equal(progress.expired(99), false);
  assert.equal(progress.expired(100), true);
  progress.feed("Writing test log into /tmp/result.qpa\n\nTest case 'dEQP-EGL.a'..\n", 50);
  assert.deepEqual([progress.cases, progress.current, progress.deadline()], [1, "dEQP-EGL.a", 1050]);
  progress.feed("  Pass (ok)\n", 900);
  assert.equal(progress.deadline(), 1050, "a result line is not a new case");
  progress.feed("\nTest case 'dEQP-EGL.b'..\n", 1040);
  assert.equal(progress.deadline(), 2040);
  assert.deepEqual(progress.snapshot(2500),
    { casesEntered: 2, lastCase: "dEQP-EGL.b", sinceLastCaseMs: 1460, limitMs: 1000, elapsedMs: 2500 });
});

test("matches case lines split across output pieces and only complete lines", () => {
  const progress = new CaseProgress(config, 0);
  progress.feed("\nTest ca", 10);
  progress.feed("se 'dEQP-EGL.split'", 20);
  assert.equal(progress.cases, 0, "a line is not complete until its newline");
  progress.feed("..\r\n", 30);
  assert.deepEqual([progress.cases, progress.current, progress.lastAt], [1, "dEQP-EGL.split", 30]);
  progress.feed("noise Test case 'dEQP-EGL.embedded'..\n", 40);
  assert.equal(progress.cases, 1, "a case line must start the line");
  progress.feed("x".repeat(10_000), 50);
  assert.ok(progress.partial.length <= 4096);
});

test("resolves exit, error or stall, whichever comes first", async () => {
  const exited = await waitForExitOrStall(Promise.resolve(1), new CaseProgress({ startupMs: 10_000, caseMs: 10_000 }));
  assert.deepEqual(exited, { kind: "exit", code: 1 });
  const failed = await waitForExitOrStall(Promise.reject(new Error("lost")), new CaseProgress(config));
  assert.deepEqual(failed, { kind: "error", message: "Error: lost" });
  const never = new Promise(() => {});
  const started = Date.now();
  const stalled = await waitForExitOrStall(never, new CaseProgress({ startupMs: 30, caseMs: 30 }), { pollMs: 5 });
  assert.deepEqual(stalled, { kind: "timeout" });
  assert.ok(Date.now() - started >= 30);
});

test("keeps a progressing guest alive past the flat budget and stops a stalled one", async () => {
  const progress = new CaseProgress({ startupMs: 40, caseMs: 40 });
  let cases = 0;
  const feeder = setInterval(() => { progress.feed(`\nTest case 'dEQP-EGL.c${cases++}'..\n`); }, 10);
  const exit = new Promise(resolve => setTimeout(() => { clearInterval(feeder); resolve(0); }, 200));
  assert.deepEqual(await waitForExitOrStall(exit, progress, { pollMs: 5 }), { kind: "exit", code: 0 });
  assert.ok(cases > 5);
  const stalled = new CaseProgress({ startupMs: 40, caseMs: 40 });
  stalled.feed("\nTest case 'dEQP-EGL.hang'..\n");
  assert.deepEqual(await waitForExitOrStall(new Promise(() => {}), stalled, { pollMs: 5 }), { kind: "timeout" });
  assert.equal(stalled.current, "dEQP-EGL.hang");
});

test("bounds a wedged page operation from the host and preserves ordinary results and failures", async () => {
  assert.equal(await withCtsHostDeadline(Promise.resolve(7), 1000, "setup"), 7);
  const original = new Error("guest initialization failed");
  await assert.rejects(withCtsHostDeadline(Promise.reject(original), 1000, "setup"), error => error === original);
  await assert.rejects(withCtsHostDeadline(new Promise(() => {}), 20, "QPA read"), error =>
    error instanceof CtsHostDeadlineError && error.phase === "QPA read");
});

test("detects a lost page without converting a long progressing chunk to a case timeout", async () => {
  let probes = 0;
  const healthy = watchCtsPageLiveness(() => { probes++; return true; }, { timeoutMs: 20, intervalMs: 5 });
  try {
    assert.equal(await Promise.race([healthy.failure,
      new Promise(resolve => setTimeout(() => resolve("long chunk finished"), 100))]), "long chunk finished");
    assert.ok(probes > 1);
  } finally { healthy.stop(); }
  const lost = watchCtsPageLiveness(() => new Promise(() => {}), { timeoutMs: 20, intervalMs: 5 });
  try { await assert.rejects(lost.failure, CtsHostDeadlineError); }
  finally { lost.stop(); }
});

test("a stopped liveness owner cannot fail a completed run when its probe settles later", async () => {
  let rejectProbe, calls = 0;
  const probe = new Promise((_, reject) => { rejectProbe = reject; });
  const watch = watchCtsPageLiveness(() => { calls++; return probe; }, { timeoutMs: 1000, intervalMs: 5 });
  await Promise.resolve();
  watch.stop();
  rejectProbe(new Error("page closed after completion"));
  assert.equal(await Promise.race([watch.failure,
    new Promise(resolve => setTimeout(() => resolve("stopped"), 30))]), "stopped");
  assert.equal(calls, 1);
});
