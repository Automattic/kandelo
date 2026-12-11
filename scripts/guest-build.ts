#!/usr/bin/env node
/**
 * Run a package build command inside a Kandelo machine.
 *
 *   guest-build.ts --kernel <kernel.wasm> --image <build.kandelo-disk>
 *     --workspace <dir> [--input <guest>=<host>]... [--env K=V]...
 *     --timeout-ms <n> --source-date-epoch <n> [--log <file>]
 *     [--delegate-sdk-tools <native kandelo-cc>]
 *     -- <argv...>
 *
 * Recipes reach this through scripts/guest-build.sh rather than directly.
 * The process exits with the guest command's status (124 on timeout).
 * See docs/package-management.md, "Building inside Kandelo".
 */
import { closeSync, openSync, readFileSync, writeSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { parseGuestBuildArgs, type GuestBuildCli } from "../host/src/guest-build-request";
import { runGuestBuild } from "../host/src/node-guest-build";

export { parseGuestBuildArgs } from "../host/src/guest-build-request";
export type { GuestBuildCli } from "../host/src/guest-build-request";

async function main(): Promise<number> {
  let cli: GuestBuildCli;
  try {
    cli = parseGuestBuildArgs(process.argv.slice(2));
  } catch (error) {
    process.stderr.write(`guest-build: ${(error as Error).message}\n`);
    return 2;
  }
  const logFd = cli.log === undefined ? undefined : openSync(cli.log, "w");
  try {
    const result = await runGuestBuild({
      kernelWasm: new Uint8Array(readFileSync(cli.kernel)),
      image: new Uint8Array(readFileSync(cli.image)),
      request: cli.request,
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
      process.stderr.write(
        `guest-build: command exceeded ${cli.request.timeoutMs} ms and was stopped\n`,
      );
    }
    return result.exitCode;
  } finally {
    if (logFd !== undefined) closeSync(logFd);
  }
}

const invokedPath = process.argv[1] === undefined ? "" : resolve(process.argv[1]);
if (invokedPath === fileURLToPath(import.meta.url)) {
  main().then(
    (code) => process.exit(code),
    (error) => {
      process.stderr.write(`guest-build: ${(error as Error).stack ?? error}\n`);
      process.exit(1);
    },
  );
}
