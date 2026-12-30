import { afterAll, beforeAll, expect, it } from "vitest";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, resolve, join } from "node:path";
import { fileURLToPath } from "node:url";
import { NodeKernelHost, internals } from "../../../../host/src/node-kernel-host";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { evdevRecords } from "../../../../host/src/input/host-input";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../../../..");

let temp = "";
let udevLibrary = new Uint8Array();

// Build and fork-instrument both guests before the tests. Linking the SDL2
// dependency closure takes minutes on a loaded machine.
beforeAll(() => {
  temp = mkdtempSync(join(tmpdir(), "kandelo-sdl-tests-"));
  // Enter through the resolver, including its active cache policy and
  // receipt checks; never scan caches or assume a staged library prefix.
  const xtask = process.env.WASM_POSIX_XTASK_BIN;
  const command = xtask ?? "cargo";
  const hostTarget = execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (.+)$/m)![1];
  const prefix = xtask ? [] : ["run", "-p", "xtask", "--target", hostTarget, "--quiet", "--"];
  const paths = new Map<string, string>();
  for (const name of ["sdl2", "libwayland", "libxkbcommon", "libffi", "libdrm", "libudev-zero"]) {
    paths.set(name, execFileSync(command, [...prefix, "build-deps", "resolve", name, "--arch", "wasm32"],
      { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] }).trim().split("\n").at(-1)!);
  }
  // SDL opens libudev.so.1 to find its input devices, and the side module
  // takes its libc from the program: export what its installed list names
  // (docs/package-management.md, "Run-time side modules").
  udevLibrary = new Uint8Array(readFileSync(join(paths.get("libudev-zero")!, "lib/libudev.so")));
  const udevExports = readFileSync(join(paths.get("libudev-zero")!, "lib/libudev-imports.txt"), "utf8")
    .split("\n").filter(Boolean).flatMap(symbol => [`-Wl,-u,${symbol}`, `-Wl,--export=${symbol}`]);
  function buildGuest(name: string, extraFlags: string[] = []) {
    const wasm = join(temp, name + ".wasm");
    execFileSync(join(root, "sdk/bin/wasm32posix-cc"), [
      "-O2", `-I${paths.get("sdl2")}/include`, join(here, name + ".c"),
      ...[...paths.values()].map(path => `-L${path}/lib`), ...extraFlags, ...udevExports,
      "-lSDL2", "-lwayland-client", "-lwayland-egl", "-lwayland-cursor", "-lxkbcommon", "-lffi", "-lgbm", "-ldrm", "-lEGL", "-lGLESv2", "-lm", "-o", `${wasm}.linked`,
    ], { cwd: root, stdio: "inherit" });
    execFileSync("bash", [join(root, "scripts/run-wasm-fork-instrument.sh"), `${wasm}.linked`, "-o", wasm],
      { cwd: root, stdio: "inherit" });
    execFileSync(command, [...prefix, "stamp-abi-contract", wasm], { cwd: root, stdio: "inherit" });
  }
  buildGuest("text-input");
  buildGuest("test-timeout", ["-Wl,--wrap=SDL_AddTimer", "-lSDL2_test"]);
}, 600_000);
afterAll(() => {
  if (temp) rmSync(temp, { recursive: true, force: true });
});

it("evdev preserves text, event order, overflow recovery, and inclusive pointer bounds", async () => {
  let output = "";
  const record = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
  // The root image carries libudev.so.1 where SDL's dlopen searches.
  const image = KandeloImageFs.create();
  for (const dir of ["/usr", "/usr/lib", "/tmp"]) image.mkdir(dir, dir === "/tmp" ? 0o1777 : 0o755);
  image.writeFile("/usr/lib/libudev.so.1", udevLibrary, 0o755);
  const host = new NodeKernelHost({ onStdout: record, onStderr: record });
  try {
    await host.start({ from: await image.saveImage() });
    let pid = 0;
    const exit = host.spawn(new Uint8Array(readFileSync(join(temp, "text-input.wasm"))).buffer, ["sdl-text-input"], {
      stdin: "open",
    }).then(({ pid: started, exit }) => { pid = started; return exit; });
    await expect.poll(() => output, { timeout: 30_000 }).toContain("READY:0");
    const key = (code: number, value: number) => internals(host).reportInput(evdevRecords([0, 1, code, value]));
    const tap = (code: number) => { key(code, 1); key(code, 0); };
    tap(2); tap(3); tap(30); // 12a
    key(42, 1); tap(30); tap(2); key(42, 0); // A!
    tap(58); tap(30); key(42, 1); tap(30); key(42, 0); tap(58); // Aa
    tap(69); tap(79); tap(83); // NumLock: keypad 1 and decimal
    key(2, 1); key(2, 2); key(2, 0); // repeat: 11
    for (const modifier of [29, 56, 125]) { key(modifier, 1); tap(30); key(modifier, 0); }
    tap(14); tap(111); // Backspace/Delete remain key events only.
    internals(host).reportInput(evdevRecords([0, 0, 0, 0]));
    host.appendStdinData(pid, new Uint8Array([120]));
    await expect.poll(() => output, { timeout: 30_000 }).toContain("READY:1");
    const text = [...output.matchAll(/^TEXT:0:(.*)$/gm)].map(match => match[1]).join("");
    expect(text, output).toBe("12aA!Aa1.11");
    expect(output).toContain("KEY:0:8");
    expect(output).toContain("KEY:0:127");
    tap(30);
    internals(host).reportInput(evdevRecords([0, 0, 0, 0]));
    host.appendStdinData(pid, new Uint8Array([120]));
    await expect.poll(() => output, { timeout: 30_000 }).toContain("READY:2");
    // Both devices have more than one 32-record batch pending before SDL
    // pumps. Enumeration order must not turn click-then-Tab into Tab-then-click.
    for (let round = 0; round < 12; round++) {
      internals(host).reportInput(evdevRecords([1, 1, 272, 1]));
      internals(host).reportInput(evdevRecords([1, 1, 272, 0]));
      internals(host).reportInput(evdevRecords([1, 0, 0, 0]));
      tap(15);
      internals(host).reportInput(evdevRecords([0, 0, 0, 0]));
      internals(host).reportInput(evdevRecords([1, 1, 273, 1]));
      internals(host).reportInput(evdevRecords([1, 1, 273, 0]));
      internals(host).reportInput(evdevRecords([1, 0, 0, 0]));
      tap(1);
      internals(host).reportInput(evdevRecords([0, 0, 0, 0]));
    }
    host.appendStdinData(pid, new Uint8Array([120]));
    await expect.poll(() => output, { timeout: 30_000 }).toContain("READY:3");
    internals(host).reportInput(evdevRecords([1, 1, 272, 1]));
    internals(host).reportInput(evdevRecords([1, 0, 0, 0]));
    host.appendStdinData(pid, new Uint8Array([120]));
    await expect.poll(() => output, { timeout: 30_000 }).toContain("READY:4");
    expect(output).toContain("BUTTONS:3:1");
    // A slow guest can lose a release to its bounded evdev ring. The
    // device's EVIOCGKEY state remains authoritative after SYN_DROPPED.
    internals(host).reportInput(evdevRecords([1, 1, 272, 0]));
    for (let i = 0; i < 1200; i++) {
      internals(host).reportInput(evdevRecords([1, 3, 0, i % 1000]));
      internals(host).reportInput(evdevRecords([1, 0, 0, 0]));
    }
    host.appendStdinData(pid, new Uint8Array([120]));
    await expect.poll(() => output, { timeout: 30_000 }).toContain("READY:5");
    internals(host).reportInput(evdevRecords([1, 1, 272, 1]));
    internals(host).reportInput(evdevRecords([1, 1, 272, 0]));
    internals(host).reportInput(evdevRecords([1, 0, 0, 0]));
    host.appendStdinData(pid, new Uint8Array([120]));
    await expect.poll(() => output, { timeout: 30_000 }).toContain("READY:6");
    // The device maximum is a legal sample. SDL must map it to the
    // final pixel, then confine noisy samples before sending motion.
    const [, maxX, maxY, lastX, lastY] = output.match(/GRID:(\d+):(\d+):(\d+):(\d+)/)!.map(Number);
    const positions = [[maxX, maxY], [maxX + 100, -100], [Math.floor(maxX / 2), Math.floor(maxY / 2)]];
    for (const [index, [x, y]] of positions.entries()) {
      internals(host).reportInput(evdevRecords([1, 3, 0, x]));
      internals(host).reportInput(evdevRecords([1, 3, 1, y]));
      internals(host).reportInput(evdevRecords([1, 0, 0, 0]));
      host.appendStdinData(pid, new Uint8Array([120]));
      await expect.poll(() => output, { timeout: 30_000 }).toContain(index === 2 ? "DONE" : `READY:${index + 7}`);
    }
    expect(await exit, output).toBe(0);
    expect(output).toContain(`POSITION:6:${lastX}:${lastY}`);
    expect(output).toContain(`POSITION:7:${lastX}:0`);
    expect(output).toContain(`POSITION:8:${Math.floor(positions[2][0] * lastX / maxX)}:${Math.floor(positions[2][1] * lastY / maxY)}`);
    expect(output).toContain("DEVICE:0:3:199:0");
    expect(output).toContain("MOUSE:5:1:1");
    expect(output).toContain("MOUSE:5:1:0");
    expect(output, "SDL must recover the release after evdev overflow").toContain("BUTTONS:4:0");
    expect(output.split("\n").filter(line => /^(?:KEY|MOUSE):2:/.test(line)), output).toEqual(Array.from({ length: 12 }, () => [
      "MOUSE:2:1:1", "MOUSE:2:1:0", "KEY:2:9",
      "MOUSE:2:3:1", "MOUSE:2:3:0", "KEY:2:27",
    ]).flat());
    expect(output).toContain("KEY:1:97");
    expect(output).not.toContain("TEXT:1:");
  } finally {
    await host.destroy();
  }
}, 120_000);

it("SDL's test timer logs the timeout and exits with TEST_ABORTED", async () => {
  let output = "";
  const record = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
  const host = new NodeKernelHost({ onStdout: record, onStderr: record });
  try {
    await host.start({ from: "host" });
    const guest = new Uint8Array(readFileSync(join(temp, "test-timeout.wasm")));
    const status = await (await host.spawn(guest.buffer, ["test-timeout"])).exit;
    expect(output).toContain("TestCaseTimeout timer expired. Aborting test run.");
    expect(status).toBe(255); // exit(TEST_ABORTED), which is -1, as a parent sees it.
  } finally {
    await host.destroy();
  }
}, 30_000);
