import { execFileSync } from "node:child_process";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { prepareXtask } from "../../src/shared/binary-resolver";
import type { GuestBuildPlan } from "../../src/owner/node/guest-build";

const repoRoot = join(import.meta.dirname, "../../..");

/** The plan `xtask guest-build` makes of a request. */
export function guestBuildPlan(request: {
  workspace: string;
  argv: string[];
  sourceDateEpoch: number;
  timeoutMs: number;
  inputs?: { guestPath: string; hostPath: string }[];
}): GuestBuildPlan {
  for (const name of [".home", ".tmp"]) mkdirSync(join(request.workspace, name), { recursive: true });
  return JSON.parse(execFileSync(prepareXtask(repoRoot), [
    "guest-build", "--print-plan", "--kernel", "/unused", "--image", "/unused",
    "--workspace", request.workspace,
    "--source-date-epoch", String(request.sourceDateEpoch), "--timeout-ms", String(request.timeoutMs),
    ...(request.inputs ?? []).flatMap(({ guestPath, hostPath }) => ["--input", `${guestPath}=${hostPath}`]),
    "--", ...request.argv,
  ], { encoding: "utf8", stdio: "pipe" }));
}
