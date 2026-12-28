/**
 * Programs linked against shared libraries, on the Node host.
 *
 * The fixture (fixtures/shared-libraries) is two libraries and two programs.
 * WHY TypeScript: the test drives the Node host's own API.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { join, posix } from "node:path";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { createLibraryImage, libraryFacts, releaseLibraryFacts } from "../src/library-image";
import { sharedMemoryProgramPath } from "../src/shared-memory-program";
import { SharedLibraries, type Launch } from "../src/shared-libraries";
import { makeHostScratchTempRoot } from "./centralized-test-helper";
import { memoryGroupOfPages, TEST_MEMORY_GROUPS } from "./support/memory-group";
import { SharedLibraryMachine } from "./support/shared-library-machine";
import { readLibrary, readLibraryFile, readProgram } from "./support/wasm-reader";

const root = join(__dirname, "../..");
const kernel = tryResolveBinary("kernel.wasm") !== null;

describe.each([["wasm32", "sysroot"], ["wasm64", "sysroot64"]])("%s programs linked against shared libraries", (arch, sysroot) => {
  const ready = kernel && existsSync(join(root, sysroot, "lib/libc.a"));
  const out = makeHostScratchTempRoot(`shared-libraries-${arch}-`);
  let machine: SharedLibraryMachine;
  const files = (libraries = "/usr/lib"): Record<string, string | Uint8Array> => ({
    ...Object.fromEntries(["program-a", "program-b", "program-b-runpath", "program-c"]
      .map((name) => [`/bin/${name}`, join(out, `${name}.wasm`)])),
    [`${libraries}/libbase.so.1`]: join(out, "libbase.so.1"),
    [`${libraries}/libtop.so.1`]: join(out, "libtop.so.1"),
  });
  const boot = async (contents = files()) => machine = await SharedLibraryMachine.boot(contents);
  const PROGRAM_B = "program-b : counter=5 calls=0 hook=-4 compute=30 events=base,top\n";
  const PROGRAM_B_OUTPUT = { exitCode: 0, stderr: "", stdout: `${PROGRAM_B}destroy top\ndestroy base\n` };

  /** The libraries compiled for a launch of the program `name`, given those in `places`. */
  const prepare = async (name: string, launch: Launch, places: Record<string, string>) => {
    const compiled: string[] = [];
    const paths = Object.keys(places);
    const libraries = new SharedLibraries({
      version: async (path) => paths.indexOf(posix.normalize(path)) + 1,
      read: async (path) => {
        const place = posix.normalize(path);
        if (!places[place]) return null;
        compiled.push(place);
        return new Uint8Array(readFileSync(join(out, places[place])));
      },
      admitTranslation: async () => undefined,
    }, readLibraryFile);
    const program = readProgram(new Uint8Array(readFileSync(join(out, `${name}.wasm`))));
    await libraries.prepare(program, false, launch);
    return { compiled, stats: libraries.stats() };
  };

  beforeAll(() => {
    if (!ready) return;
    execFileSync("bash", [join(__dirname, "fixtures/shared-libraries/build.sh"), out], {
      cwd: root, stdio: "pipe", env: { ...process.env, KANDELO_FIXTURE_ARCH: arch },
    });
  }, 300_000);
  afterEach(() => machine?.destroy());

  // First, because it starts no machine.
  it.skipIf(!ready)("describe themselves to a Worker completely and without repeats", () => {
    const bytes = new Uint8Array(readFileSync(join(out, "libtop.so.1")));
    const described = readLibrary(bytes);
    const image = createLibraryImage(1, new WebAssembly.Module(bytes), bytes, readLibraryFile(bytes));
    const facts = libraryFacts(image);
    expect(described.functionImports.length).toBeGreaterThan(1);
    expect(facts).toEqual(described);
    // Each thread of a program decodes these facts, so equal signatures are one
    // object. The module's own list shares one per type, and may repeat a type.
    const signatures = ({ functionImports }: typeof described | typeof facts) =>
      new Set(functionImports.map(({ signature }) => signature)).size;
    const distinct = new Set(described.functionImports.map(({ signature }) => JSON.stringify(signature)));
    expect(signatures(facts)).toBe(distinct.size);
    expect(signatures(described)).toBeLessThan(described.functionImports.length);
    // A loaded library's thread lets go of them, and a fork reads them again.
    releaseLibraryFacts(image);
    expect(libraryFacts(image)).not.toBe(facts);
    expect(libraryFacts(image)).toEqual(described);
  });

  it.skipIf(!ready)("calls, shares data, starts threads, forks, execs and reopens them", { timeout: 60_000 }, async () => {
    await boot();
    const result = await machine.run("/bin/program-a");
    expect(result, JSON.stringify(result)).toMatchObject({ exitCode: 0, stderr: "" });
    expect(result.stdout).toContain("program-b from-a: counter=5 calls=0 hook=-4 compute=30 events=base,top\n");
    expect(result.stdout).toContain("program-a passed\ndestroy top\ndestroy base\n");
    expect(machine.diagnostics).toEqual([]);
    // Both programs, two fork children and three threads.
    expect(await machine.libraries()).toEqual({ compiles: 2, live: 2 });
  });

  it.skipIf(!ready)("compiles each library once for programs that start together", { timeout: 60_000 }, async () => {
    await boot();
    const runs = await Promise.all([
      machine.run("/bin/program-b"), machine.run("/bin/program-a", ["program-a", "events"]), machine.run("/bin/program-b"),
    ]);
    expect(runs.map(({ exitCode }) => exitCode)).toEqual([0, 0, 0]);
    // Writable data is each process's own: program-b changes the counter.
    expect(await machine.run("/bin/program-b")).toEqual(PROGRAM_B_OUTPUT);
    expect(await machine.libraries()).toEqual({ compiles: 2, live: 2 });
  });

  it.skipIf(!ready)("compiles a library larger than 64 MiB once", { timeout: 60_000 }, async () => {
    // LLVM's library is this large. A custom section is id 0, then the
    // section's size and a name, here empty.
    const padding = 70_000_000;
    const size = [0, 7, 14, 21].map((shift) => ((padding >> shift) & 0x7f) | (shift < 21 ? 0x80 : 0));
    const library = Buffer.concat([readFileSync(join(out, "libbase.so.1")), Buffer.from([0, ...size]), Buffer.alloc(padding)]);
    await boot({ ...files(), "/usr/lib/libbase.so.1": library });
    expect(await machine.run("/bin/program-b")).toEqual(PROGRAM_B_OUTPUT);
    await vi.waitFor(async () => expect((await machine.libraries()).live).toBe(2), 10_000);
    expect(await machine.run("/bin/program-b")).toEqual(PROGRAM_B_OUTPUT);
    expect(await machine.libraries()).toEqual({ compiles: 2, live: 2 });
  });

  it.skipIf(!ready)("shares them with a program that uses dlopen, in either order", { timeout: 60_000 }, async () => {
    for (const programs of [["program-b", "program-c"], ["program-c", "program-b"]]) {
      await boot();
      for (const program of programs) {
        const result = await machine.run(`/bin/${program}`);
        expect(result.stdout, JSON.stringify(result))
          .toContain(program === "program-c" ? "program-c compute=40\n" : PROGRAM_B);
        await vi.waitFor(async () => expect((await machine.libraries()).live).toBe(2), 10_000);
      }
      expect(await machine.libraries()).toEqual({ compiles: 2, live: 2 });
      if (programs[0] === "program-b") await machine.destroy();
    }
  });

  it.skipIf(!ready)("compiles them and programs once when they come from a host directory", { timeout: 60_000 }, async () => {
    const hostPath = makeHostScratchTempRoot(`shared-libraries-host-${arch}-`);
    const place = (name: string, source = name) => copyFileSync(join(out, source), join(hostPath, name));
    for (const name of ["program-b.wasm", "libbase.so.1", "libtop.so.1"]) place(name);
    // A file that has just changed has no version yet (hostdir/versions.rs).
    const settle = () => new Promise((resolve) => setTimeout(resolve, 3500));
    await settle();
    machine = await SharedLibraryMachine.boot({}, { extraMounts: [{ mountPoint: "/usr/local/lib", hostPath, readonly: true }] });
    const run = () => machine.run("/usr/local/lib/program-b.wasm", ["program-b"]);
    const compiles = async () => {
      const { compiles, libraries } = await machine.host.getWasmModuleCacheStats();
      return { programs: compiles, libraries: libraries!.compiles };
    };
    expect(await run()).toEqual(PROGRAM_B_OUTPUT);
    const first = await compiles();
    expect(first.libraries).toBe(2);
    expect(await run()).toEqual(PROGRAM_B_OUTPUT);
    expect(await compiles()).toEqual(first);
    // Another program of this computer changes a library's contents.
    writeFileSync(join(hostPath, "libbase.so.1"), "not wasm");
    expect((await run()).stderr).toContain("/usr/local/lib/libbase.so.1");
    await settle();
    expect((await run()).stderr).toContain("/usr/local/lib/libbase.so.1");
    place("libbase.so.1");
    expect(await run()).toEqual(PROGRAM_B_OUTPUT);
  });

  it.skipIf(!ready)("finds them through the program's run path and LD_LIBRARY_PATH", { timeout: 60_000 }, async () => {
    await boot(files("/opt/fixture/lib"));
    expect(await machine.run("/bin/program-b-runpath", ["program-b"])).toEqual(PROGRAM_B_OUTPUT);
    expect(await machine.run("/bin/program-b", ["program-b"], ["LD_LIBRARY_PATH=/none:/opt/fixture/lib"]))
      .toEqual(PROGRAM_B_OUTPUT);
    expect((await machine.run("/bin/program-b")).exitCode).toBe(127);
  });

  it.skipIf(!ready)("finds them beside the program through $ORIGIN in its run path", { timeout: 60_000 }, async () => {
    const program = join(out, "program-b-origin.wasm");
    await boot({ ...files("/opt/fixture/lib"), "/opt/fixture/bin/program-b": program, "/bin/program-b-origin": program });
    expect(await machine.run("/opt/fixture/bin/program-b", ["program-b"])).toEqual(PROGRAM_B_OUTPUT);
    // The directory is the program's own, so a copy elsewhere finds nothing.
    expect((await machine.run("/bin/program-b-origin", ["program-b"])).exitCode).toBe(127);
    // Only a run path expands it.
    expect((await machine.run("/bin/program-b", ["program-b"], ["LD_LIBRARY_PATH=$ORIGIN/../opt/fixture/lib"])).exitCode)
      .toBe(127);
  });

  it.skipIf(!ready)("finds what a library needs through the library's own run path", { timeout: 60_000 }, async () => {
    const place = (top: string) => ({
      "/bin/program-c": join(out, "program-c.wasm"),
      "/opt/top/libtop.so.1": join(out, top),
      "/opt/lib/libbase.so.1": join(out, "libbase.so.1"),
    });
    const run = () => machine.run("/bin/program-c", ["program-c"], ["LD_LIBRARY_PATH=/opt/top"]);
    await boot(place("run-path/libtop.so.1"));
    expect((await run()).stdout).toContain("program-c compute=40\n");
    await machine.destroy();
    await boot(place("libtop.so.1"));
    expect((await run()).stdout).toBe("dlopen: library not found in the library search path: libbase.so.1\n");
  });

  // Otherwise each program that starts compiles its own copy (SharedLibraries.prepare).
  it.skipIf(!ready).each([
    ["the program's run path", "program-b-runpath", "/bin/program", "",
      { "/opt/fixture/lib/libtop.so.1": "libtop.so.1", "/opt/fixture/lib/libbase.so.1": "libbase.so.1" }],
    ["$ORIGIN in it", "program-b-origin", "/opt/bin/program", "",
      { "/opt/lib/libtop.so.1": "libtop.so.1", "/opt/lib/libbase.so.1": "libbase.so.1" }],
    ["LD_LIBRARY_PATH", "program-b-runpath", "/bin/program", "LD_LIBRARY_PATH=relative:/first",
      { "/first/libtop.so.1": "libtop.so.1", "/first/libbase.so.1": "libbase.so.1" }],
  ])("compiles before the start what it finds through %s", async (_, name, path, variable, places) => {
    const { compiled, stats } = await prepare(name, { path, envp: ["HOME=/", variable] }, {
      ...places, "/usr/lib/libtop.so.1": "libtop.so.1", "/usr/lib/libbase.so.1": "libbase.so.1",
    });
    expect(compiled.sort()).toEqual(Object.keys(places).sort());
    expect(stats).toEqual({ compiles: 2, live: 2 });
  });

  it.skipIf(!ready)("compiles before the start what a library's own run path finds", async () => {
    const { compiled } = await prepare("indirect-origin", { path: "/bin/program", envp: ["LD_LIBRARY_PATH=/opt/middle"] }, {
      "/opt/middle/libmiddle.so.1": "indirect/origin/libmiddle.so", "/opt/deep/libdeep.so.1": "libdeep.so.1",
    });
    expect(compiled).toEqual(["/opt/middle/libmiddle.so.1", "/opt/deep/libdeep.so.1"]);
  });

  it.skipIf(!ready)("gives an ordinary program a library's variables and function addresses", { timeout: 60_000 }, async () => {
    await boot({
      "/bin/program-plain": join(out, "program-plain.wasm"),
      "/bin/program-static": join(out, "static/program-plain.wasm"),
      "/usr/lib/libplain.so.1": join(out, "libplain.so.1"),
      "/usr/lib/libplain-user.so.1": join(out, "libplain-user.so.1"),
    });
    const result = await machine.run("/bin/program-plain", ["program"]);
    expect(result).toEqual({
      exitCode: 0,
      stderr: "",
      stdout: "initial: 41 41 one\na library's constructor: 42\nshared: 50 50 50 51\none variable: 1 1 1 1\none function: 1 1, 8 10\n" +
        "another library: 1\njump: 9\nthread: 304 152\nfork: 7 152\n",
    });
    expect(await machine.run("/bin/program-static", ["program"])).toEqual(result);
    expect(machine.diagnostics).toEqual([]);
  });

  it.skipIf(!ready)("gives each thread its own instance of a library's thread-local variables", { timeout: 60_000 }, async () => {
    await boot({
      "/bin/program-local": join(out, "program-local.wasm"),
      "/bin/program-static": join(out, "static/program-local.wasm"),
      "/usr/lib/liblocal.so.1": join(out, "liblocal.so.1"),
      "/usr/lib/liblocal-user.so.1": join(out, "liblocal-user.so.1"),
    });
    const result = await machine.run("/bin/program-local", ["program"]);
    expect(result).toEqual({
      exitCode: 0,
      stderr: "",
      stdout: "start: 5 5 initial 1 4 user=1053 one=1 1 1 pointers=1\n" +
        "written here: 7 7 initial 11 4 user=2073 one=1 1 1 pointers=1\n" +
        "written there: 8 8 initial 11 4 user=3083 one=1 1 1 pointers=1\n" +
        "of the program: 61 61\n" +
        "threads: 1 1\n" +
        "after threads: 8 8 initial 11 4 user=4083 one=1 1 1 pointers=1\n" +
        "fork: 9 9 8\n",
    });
    expect(await machine.run("/bin/program-static", ["program"])).toEqual(result);
    expect(machine.diagnostics).toEqual([]);
  });

  it.skipIf(!ready)("gives libraries it needs only indirectly what they take from a program", { timeout: 60_000 }, async () => {
    // How the link found the library that forks and starts a thread.
    const found = ["beside", "run-path", "origin", "mapped", "searched", "named"];
    await boot({
      ...Object.fromEntries(found.map((name) => [`/bin/${name}`, join(out, `indirect-${name}.wasm`)])),
      "/usr/lib/libmiddle.so.1": join(out, "libmiddle.so.1"),
      "/usr/lib/libdeep.so.1": join(out, "libdeep.so.1"),
    });
    for (const name of found) {
      expect(await machine.run(`/bin/${name}`), name).toEqual({ exitCode: 0, stderr: "", stdout: "indirect library: 42\n" });
    }
    expect(machine.diagnostics).toEqual([]);
  });

  it.skipIf(!ready)("does what their link options and dlopen's flags ask", { timeout: 60_000 }, async () => {
    const library = (name: string): [string, string] => [`/usr/lib/${name}.so.1`, join(out, `${name}.so.1`)];
    await boot({
      "/bin/program-options": join(out, "program-options.wasm"),
      ...Object.fromEntries(["libone", "libtwo", "libthree"].map(library)),
    });
    // Each library calls its own helper function, and offers it to no one.
    expect(await machine.run("/bin/program-options")).toEqual({
      exitCode: 0,
      stderr: "",
      stdout: "linked: one=1 two=0 value=11\n" +
        "beside a configure check: value=5\n" +
        "nodelete library: value=22 stays=1 by path=1\n" +
        "ordinary library: value=33 stays=0\n" +
        "RTLD_NODELETE: value=33 stays=1\n" +
        "no mode: invalid dlopen flags\n",
    });
  });

  it.skipIf(!ready)("loads only the libraries that are used, unless told otherwise", { timeout: 60_000 }, async () => {
    const library = (name: string): [string, string] => [`/usr/lib/${name}.so.1`, join(out, `${name}.so.1`)];
    await boot({
      "/bin/program-needed": join(out, "program-needed.wasm"),
      "/bin/program-all": join(out, "program-all.wasm"),
      ...Object.fromEntries(["libone", "libthree", "libsilent"].map(library)),
    });
    // libsilent uses libone without recording it, so the program does.
    expect(await machine.run("/bin/program-needed")).toEqual({ exitCode: 0, stderr: "", stdout: "silent=111 one=1 three=0\n" });
    expect(await machine.run("/bin/program-all")).toEqual({ exitCode: 0, stderr: "", stdout: "silent=111 one=1 three=1\n" });
  });

  it.skipIf(!ready)("lets a program fork with a library of data loaded last", { timeout: 60_000 }, async () => {
    const library = (name: string): [string, string] => [`/usr/lib/${name}.so.1`, join(out, `${name}.so.1`)];
    await boot({ "/bin/program-data": join(out, "program-data.wasm"), ...Object.fromEntries(["libone", "libdata"].map(library)) });
    expect(await machine.run("/bin/program-data")).toEqual({ exitCode: 0, stderr: "", stdout: "child=15\n" });
    expect(machine.diagnostics).toEqual([]);
  });

  it.skipIf(!ready)("runs a library's atexit() handlers when it is unloaded", { timeout: 60_000 }, async () => {
    await boot({ "/bin/program-leaving": join(out, "program-leaving.wasm"), "/usr/lib/libleaving.so.1": join(out, "libleaving.so.1") });
    expect(await machine.run("/bin/program-leaving")).toEqual({
      exitCode: 0, stderr: "", stdout: "handler ran at dlclose\nunloaded\nhandler ran at exit\nprogram's handler\n",
    });
  });

  it.skipIf(!ready)("forgets a library's pthread_atfork() handlers when it is unloaded", { timeout: 60_000 }, async () => {
    await boot({ "/bin/program-forking": join(out, "program-forking.wasm"), "/usr/lib/libforking.so.1": join(out, "libforking.so.1") });
    const { stdout, ...result } = await machine.run("/bin/program-forking");
    expect(result).toEqual({ exitCode: 0, stderr: "" });
    const [loaded, unloaded] = stdout.split("unloaded\n");
    // The parent and the child run their handlers at the same time.
    expect(loaded.trimEnd().split("\n").sort()).toEqual([
      "library: before fork", "library: in the child", "library: in the parent", "program: before fork",
    ]);
    expect(unloaded).toBe("program: before fork\n");
    // Another thread loads and unloads the library during these forks.
    expect(await machine.run("/bin/program-forking", ["program-forking", "race"])).toEqual({ exitCode: 0, stderr: "", stdout: "done\n" });
  });

  it.skipIf(!ready)("lets a program fork after it loaded libraries often", { timeout: 60_000 }, async () => {
    await boot({ "/bin/program-forking": join(out, "program-forking.wasm"), "/usr/lib/libforking.so.1": join(out, "libforking.so.1") });
    expect(await machine.run("/bin/program-forking", ["program-forking", "far"])).toEqual({ exitCode: 0, stderr: "", stdout: "done\n" });
  });

  it.skipIf(!ready).each([
    ["a missing library", { "/usr/lib/libtop.so.1": undefined }, "library not found in the library search path: libtop.so.1"],
    ["a missing dependency of a library", { "/usr/lib/libbase.so.1": undefined },
      "library not found in the library search path: libbase.so.1"],
    ["a missing symbol", { "/usr/lib/libbase.so.1": "incompatible/libbase.so.1" }, "symbol not found: base_sum"],
    ["a file that is not a library", { "/usr/lib/libbase.so.1": new TextEncoder().encode("not wasm") },
      "/usr/lib/libbase.so.1"],
  ])("reports %s before main", { timeout: 60_000 }, async (_name, changes, message) => {
    const contents = Object.entries({ ...files(), ...changes as Record<string, string | Uint8Array | undefined> })
      .filter((entry): entry is [string, string | Uint8Array] => entry[1] !== undefined)
      .map(([path, source]) => [path, typeof source === "string" && !source.startsWith("/") ? join(out, source) : source]);
    await boot(Object.fromEntries(contents));
    const result = await machine.run("/bin/program-a");
    expect(result.exitCode, JSON.stringify(result)).toBe(127);
    expect(result.stdout).toBe("");
    expect(result.stderr).toMatch(/^\S*program-a: error while loading shared libraries: /);
    expect(result.stderr).toContain(message);
  });
});

describe.skipIf(!kernel || !existsSync(join(root, "sysroot/lib/libc.a")))("shared libraries in a memory group", () => {
  const out = makeHostScratchTempRoot("shared-libraries-grouped-");
  const group = memoryGroupOfPages(16384);
  let machine: SharedLibraryMachine;
  const boot = async (translated = ["program-a.wasm", "program-b.wasm", "program-c.wasm", "libbase.so.1", "libtop.so.1"]) => {
    const files: Record<string, string> = {};
    for (const name of ["program-a", "program-b", "program-c"]) files[`/bin/${name}`] = join(out, `${name}.wasm`);
    for (const name of ["libbase.so.1", "libtop.so.1"]) files[`/usr/lib/${name}`] = join(out, name);
    for (const name of translated) {
      const digest = createHash("sha256").update(readFileSync(join(out, name))).digest("hex");
      files[sharedMemoryProgramPath(digest)] = join(out, "grouped", name);
    }
    machine = await SharedLibraryMachine.boot(files, { maxPages: 16384, memoryGroups: TEST_MEMORY_GROUPS });
  };
  const run = (name: string) => machine.run(`/bin/${name}`, [name], [], group);

  beforeAll(() => {
    execFileSync("bash", [join(__dirname, "fixtures/shared-libraries/build.sh"), out], { cwd: root, stdio: "pipe" });
  }, 300_000);
  afterEach(() => machine.destroy());

  it("behave as outside it and are compiled once", { timeout: 60_000 }, async () => {
    await boot();
    const first = await run("program-a");
    expect(first, JSON.stringify(first)).toMatchObject({ exitCode: 0, stderr: "" });
    expect(first.stdout).toContain("program-a passed\ndestroy top\ndestroy base\n");
    for (const name of ["program-b", "program-c", "program-b"]) expect((await run(name)).exitCode).toBe(0);
    expect(await machine.libraries()).toEqual({ compiles: 2, live: 2 });
    expect(machine.diagnostics).toEqual([]);
    // Ordinary processes run the ordinary code, which is compiled separately.
    expect((await machine.run("/bin/program-b")).exitCode).toBe(0);
    expect(await machine.libraries()).toEqual({ compiles: 4, live: 4 });
  });

  it("are shared after a program opened them with dlopen", { timeout: 60_000 }, async () => {
    await boot();
    expect((await run("program-c")).stdout).toContain("program-c compute=40\n");
    await vi.waitFor(async () => expect((await machine.libraries()).live).toBe(2), 10_000);
    expect((await run("program-b")).exitCode).toBe(0);
    expect(await machine.libraries()).toEqual({ compiles: 2, live: 2 });
  });

  it("need a translation", { timeout: 60_000 }, async () => {
    await boot(["program-b.wasm", "libbase.so.1"]);
    const result = await run("program-b");
    expect(result.exitCode).toBe(127);
    expect(result.stderr).toMatch(/error while loading shared libraries: .*translated variant.*libtop\.so\.1/);
  });
});
