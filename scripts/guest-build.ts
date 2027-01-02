/**
 * Run the plan `xtask guest-build` writes to standard input: a package build
 * command inside a Kandelo computer. The process exits with the guest command's
 * status (124 on timeout). See docs/package-management.md, "Building inside
 * Kandelo".
 *
 * WHY TypeScript: it boots the computer on the Node host, which is the host
 * that can mount build directories.
 */
import { closeSync, openSync, readFileSync, writeSync } from "node:fs";

import { runGuestBuild, type GuestBuildPlan } from "../host/src/owner/node/guest-build";

const plan = JSON.parse(readFileSync(0, "utf8")) as GuestBuildPlan & { kernel: string; image: string; log?: string };
const logFd = plan.log === undefined ? undefined : openSync(plan.log, "w");
try {
  const result = await runGuestBuild({
    kernelWasm: new Uint8Array(readFileSync(plan.kernel)),
    image: new Uint8Array(readFileSync(plan.image)),
    plan,
    log: (chunk) => {
      process.stderr.write(chunk);
      if (logFd !== undefined) writeSync(logFd, chunk);
    },
  });
  if (result.sdkTools !== undefined) {
    process.stderr.write(
      `guest-build: SDK tools ran natively ${result.sdkTools.native} times, in the guest ${result.sdkTools.guest} times\n`,
    );
  }
  if (result.timedOut) {
    process.stderr.write(`guest-build: command exceeded ${plan.timeoutMs} ms and was stopped\n`);
  }
  process.exitCode = result.exitCode;
} catch (error) {
  process.stderr.write(`guest-build: ${(error as Error).stack ?? error}\n`);
  process.exitCode = 1;
} finally {
  if (logFd !== undefined) closeSync(logFd);
}
process.exit();
