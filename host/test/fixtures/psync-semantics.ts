/**
 * Expected results of `examples/psync_semantics_test.c`, shared by the Node
 * test (host/node/test/psync-semantics.test.ts) and the Chromium spec
 * (apps/browser-demos/test/psync-semantics.spec.ts).
 *
 * Each case checks one POSIX requirement for process-shared synchronization.
 * The table records what Kandelo does today, so the suite stays green while
 * known gaps remain visible: a case expected to diverge must still diverge,
 * and the change that fixes it must flip its entry here. The user-facing
 * status is docs/posix-status.md.
 */

export type PsyncExpectation =
  /** The case must report PASS. */
  | { status: "passes" }
  /** The case must report DIVERGE, until `fixedBy` lands. */
  | { status: "diverges"; fixedBy: string };

export const PSYNC_SEMANTICS_EXPECTATIONS: Record<string, PsyncExpectation> = {
  "sem-pshared-wakeup": { status: "passes" },
  "sem-open-wakeup": { status: "passes" },
  "sem-binary-one-holder": { status: "passes" },
  "sem-lock-counter": { status: "passes" },
  "sem-clocks": { status: "passes" },
  "sem-open-lifetime": { status: "passes" },
  "sem-file-alias": { status: "passes" },
  "sem-signal-restart": { status: "passes" },
  "sem-cancel-wait": { status: "passes" },
  "sem-retire-wait": { status: "passes" },
  "sem-operation-cost": { status: "passes" },
  "mutex-thread-exclusion": { status: "passes" },
  "mutex-errorcheck-foreign-unlock": { status: "passes" },
  "mutex-owner-exit-stalled": { status: "passes" },
  "robust-mutex-owner-exit": { status: "passes" },
  "robust-mutex-thread-exit": { status: "passes" },
  "robust-mutex-exec": { status: "passes" },
  "mutex-timedlock-deadline": { status: "passes" },
  "mutex-handoff": { status: "passes" },
  "mutex-lock-signal-no-eintr": { status: "passes" },
  "mutex-lock-counter": { status: "passes" },
  "cond-wait-wakeup": { status: "passes" },
  "cond-wait-signal-resumes": { status: "passes" },
  "cond-timedwait-wakeup": { status: "passes" },
  "cond-two-thread-broadcast": { status: "passes" },
  "cond-clocks": { status: "passes" },
  "cond-cancel-reacquires": { status: "passes" },
  "cond-private-mutex-broadcast": { status: "passes" },
  "cond-private-mutex-clocks": { status: "passes" },
  "cond-private-mutex-cancel": { status: "passes" },
  "spin-exclusion": { status: "passes" },
  "rwlock-wakeup": { status: "passes" },
  "barrier-two-processes": { status: "passes" },
  "barrier-two-threads": { status: "passes" },
};

/**
 * Compare the program's output with the table. Returns one message per
 * mismatch; an empty list means the output matches.
 */
export function checkPsyncSemantics(stdout: string, prefix = ""): string[] {
  const reports = new Map<string, string[]>();
  for (const match of stdout.matchAll(/^case ([a-z0-9-]+): (PASS|DIVERGE) ?(.*)$/gm)) {
    const [, name, verdict, detail] = match;
    const list = reports.get(name) ?? [];
    list.push(`${verdict} ${detail}`);
    reports.set(name, list);
  }
  const problems: string[] = [];
  if (!/^PSYNC_SEMANTICS_DONE$/m.test(stdout)) {
    problems.push("the program did not finish (no PSYNC_SEMANTICS_DONE)");
  }
  for (const name of reports.keys()) {
    if (!(name in PSYNC_SEMANTICS_EXPECTATIONS)) {
      problems.push(`case ${name} has no expectation`);
    }
  }
  for (const [name, expected] of Object.entries(PSYNC_SEMANTICS_EXPECTATIONS)) {
    if (!name.startsWith(prefix)) continue;
    const got = reports.get(name);
    if (!got) {
      problems.push(`case ${name} did not report`);
      continue;
    }
    // A case that reported PASS and then crashed reports twice; any
    // DIVERGE counts.
    const diverged = got.some((line) => line.startsWith("DIVERGE"));
    if (expected.status === "passes" && diverged) {
      problems.push(`case ${name} must pass: ${got.join(" / ")}`);
    } else if (expected.status === "diverges" && !diverged) {
      problems.push(
        `case ${name} now passes (${got.join(" / ")}); flip its expectation ` +
          `to "passes" in host/test/fixtures/psync-semantics.ts and update ` +
          `docs/posix-status.md (expected fix: ${expected.fixedBy})`,
      );
    }
  }
  return problems;
}
