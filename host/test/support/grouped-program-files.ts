import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { createGroupedSdkFixtures } from "./compile-sdk-fixture";
import { EXEC_TARGET, GROUPED_PROGRAMS, type GroupedProgram } from "./grouped-programs";

/** Compiles the programs of grouped-programs.ts and puts them into images. */
export function groupedProgramFiles() {
  const fixtures = createGroupedSdkFixtures();
  const build = (source: string, flags: readonly string[] = [], shared = false) =>
    fixtures.build(new URL(`../fixtures/${shared ? "" : "grouped-sdk-"}${source}.c`, import.meta.url), [...flags]);
  return {
    build: ({ name, source = name, flags, shared }: GroupedProgram) => build(source, flags, shared),
    /** An image with `program` as `path`, and what it execs. If `alone`, the
     * program does not run in a group but in a memory of its own. */
    async image(program: GroupedProgram, others: readonly GroupedProgram[] = [], alone = false): Promise<Uint8Array> {
      const image = KandeloImageFs.create();
      try {
        image.mkdir("/tmp", 0o1777);
        image.mkdir("/bin", 0o755);
        if (alone) image.writeFile(pathOf(program), this.build(program).ordinaryBytes, 0o755);
        else for (const each of [program, ...others]) image.writeFile(pathOf(each), this.build(each).groupedBytes, 0o755);
        const { target } = program;
        image.writeFile(EXEC_TARGET, (target ? build(target.source, target.flags) : this.build(program)).groupedBytes, 0o755);
        return await image.saveImage();
      } finally {
        image.reset();
      }
    },
    cleanup: () => fixtures.cleanup(),
  };
}

export const pathOf = ({ name }: GroupedProgram): string => `/bin/${name}`;

export function groupedProgram(name: string): GroupedProgram {
  const program = GROUPED_PROGRAMS.find((program) => program.name === name);
  if (program === undefined) throw new Error(`There is no grouped program ${name}`);
  return program;
}
