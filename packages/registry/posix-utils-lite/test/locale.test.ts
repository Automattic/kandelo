import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { runCentralizedProgram } from "../../../../host/test/centralized-test-helper";

const locale = tryResolveBinary("programs/posix-utils-lite/locale.wasm");

async function run(args: string[], env: string[] = []) {
  const { stdout, stderr, exitCode } = await runCentralizedProgram({
    programPath: locale!,
    argv: ["locale", ...args],
    env,
    useDefaultRootfs: false,
    timeout: 30_000,
  });
  return { stdout, stderr, exitCode };
}

describe.skipIf(!locale)("posix-utils-lite locale", () => {
  it("prints the character encoding", async () => {
    expect(await run(["charmap"], ["LC_ALL=C.UTF-8"])).toEqual({ stdout: "UTF-8\n", stderr: "", exitCode: 0 });
    expect(await run(["charmap"], ["LC_ALL=C"])).toEqual({ stdout: "ASCII\n", stderr: "", exitCode: 0 });
  });

  it("prints keywords with their names and categories", async () => {
    const { stdout, exitCode } = await run(["-ck", "abday", "decimal_point", "frac_digits", "yesexpr"], ["LC_ALL=C"]);
    expect(exitCode).toBe(0);
    expect(stdout).toBe(
      'LC_TIME\nabday="Sun;Mon;Tue;Wed;Thu;Fri;Sat"\nLC_NUMERIC\ndecimal_point="."\n'
        + 'LC_MONETARY\nfrac_digits=-1\nLC_MESSAGES\nyesexpr="^[yY]"\n',
    );
  });

  it("prints a whole category", async () => {
    expect((await run(["-k", "LC_NUMERIC"], ["LC_ALL=C"])).stdout).toBe(
      'decimal_point="."\nthousands_sep=""\ngrouping=-1\n',
    );
  });

  it("quotes the values a category takes from another variable", async () => {
    const { stdout } = await run([], ["LANG=C.UTF-8", "LC_TIME=C"]);
    expect(stdout.split("\n").slice(0, 4)).toEqual([
      "LANG=C.UTF-8", 'LC_CTYPE="C.UTF-8"', 'LC_COLLATE="C.UTF-8"', "LC_TIME=C",
    ]);
    expect((await run([], ["LC_ALL=C", "LC_TIME=C.UTF-8"])).stdout).toContain('LC_TIME="C"\n');
  });

  it("reports a name it doesn't know", async () => {
    expect(await run(["nosuch"])).toEqual({ stdout: "", stderr: "locale: unknown name: nosuch\n", exitCode: 1 });
  });
});
