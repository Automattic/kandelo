import { writeFileSync } from "node:fs";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const source = new URL("./fixtures/library-history.c", import.meta.url);
/** Seeds and rounds that the tests of both hosts run. */
export const LIBRARY_HISTORIES = [[1, 60], [4, 60], [5, 60], [6, 60]] as const;
/** Its other modes, and what they print. */
export const LIBRARY_MODES = [["exit", 30, "30 children\n"], ["constructors", 10, "10 rounds of constructors\n"]] as const;

/** `library-history.c` and its libraries, by guest path. */
export function buildLibraryHistoryFixture() {
  const cleanups: (() => void)[] = [];
  const build = (flags: string[]): string => {
    const { programPath, cleanup } = compileSdkFixture(source, flags, { forkInstrument: true, timeout: 120_000 });
    cleanups.push(cleanup);
    return programPath;
  };
  const cleanup = (): void => cleanups.forEach((clean) => clean());
  try {
    const library = (number: number, ...more: string[]): string => build(["-shared", "-fPIC", `-DLIBRARY=${number}`, ...more]);
    const libraries = new Map(Array.from({ length: 6 }, (_, number) => [`/lib/history${number}.so`, library(number)]));
    libraries.set("/lib/unresolved.so", library(9, "-DUNRESOLVED"));
    libraries.set("/lib/constructor.so", library(8, "-DCONSTRUCTOR"));
    const programPath = build(["-pthread", "-ldl"]);
    libraries.set("/lib/text.so", `${programPath}.txt`);
    writeFileSync(`${programPath}.txt`, "This is no library.\n");
    return { programPath, libraries, cleanup };
  } catch (error) {
    cleanup();
    throw error;
  }
}
