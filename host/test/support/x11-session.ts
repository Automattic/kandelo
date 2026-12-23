import { createHash, randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { BroadcastChannel, MessageChannel } from "node:worker_threads";
import { resolveBinary, withProgramIndexFreshness } from "../../src/binary-resolver";
import { NodeKernelHost } from "../../src/node-kernel-host";
import { sharedMemoryProgramPath } from "../../src/shared-memory-program";
import { ensureDirRecursive, writeVfsBinary } from "../../src/vfs/image-helpers";
import { extractZipEntry, parseZipCentralDirectory } from "../../src/vfs/zip";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { DISPLAY_GROUP, TEST_MEMORY_GROUPS } from "./memory-group";

export interface GuestFile { path: string; bytes: Uint8Array; mode: number }

const bytes = (artifact: string) => new Uint8Array(readFileSync(resolveBinary(artifact)));
const sha256 = (data: Uint8Array) => createHash("sha256").update(data).digest("hex");

/** A package artifact at `path`. */
export const guestFile = (path: string, artifact: string, mode = 0o755): GuestFile =>
  ({ path, bytes: bytes(artifact), mode });

/** Files the X server needs: itself, its modules, each one's grouped build
 *  where the shell image installs it, the keymap compiler and its data. */
export const xServerFiles = (): GuestFile[] => withProgramIndexFreshness(() => {
  const program = guestFile("/usr/bin/Xorg", "programs/xorg-server/Xorg.wasm");
  const archive = bytes("programs/xorg-server/Xorg-shared.zip");
  const modules = ["drivers/modesetting_drv", "input/libinput_drv", "libglamoregl", "libshadow"].flatMap((name) => {
    const module = guestFile(`/usr/lib/xorg/modules/${name}.so`, `programs/xorg-server/lib/xorg/modules/${name}.so`);
    const variant = guestFile(sharedMemoryProgramPath(sha256(module.bytes)),
      `programs/xorg-server/${name.slice(name.lastIndexOf("/") + 1)}-shared.zip`);
    return [module, { ...variant, bytes: onlyProgram(variant.bytes) }];
  });
  return [
    program,
    { path: sharedMemoryProgramPath(sha256(program.bytes)), bytes: onlyProgram(archive), mode: 0o755 },
    ...modules,
    ...["20-evdev-kbd.conf", "40-libinput.conf"].map((name) =>
      guestFile(`/usr/share/X11/xorg.conf.d/${name}`, `programs/xorg-server/share/X11/xorg.conf.d/${name}`, 0o644)),
    guestFile("/usr/bin/xkbcomp", "programs/xkbcomp.wasm"),
    guestFile("/bin/sh", "programs/dash.wasm"),
    ...zipFiles("/usr/share/X11/xkb", "programs/desktop-data/xkeyboard-config.zip"),
    ...zipFiles("/usr/share/libinput", "programs/desktop-data/libinput-quirks.zip"),
  ];
});

function onlyProgram(archive: Uint8Array): Uint8Array {
  const entries = parseZipCentralDirectory(archive);
  if (entries.length !== 1 || entries[0]!.fileName !== "program.wasm") {
    throw new Error("a grouped build's archive must hold exactly program.wasm");
  }
  return extractZipEntry(archive, entries[0]!);
}

export function zipFiles(root: string, artifact: string): GuestFile[] {
  const archive = bytes(artifact);
  return parseZipCentralDirectory(archive).filter((entry) => !entry.isDirectory).map((entry) =>
    ({ path: `${root}/${entry.fileName}`, bytes: extractZipEntry(archive, entry), mode: 0o644 }));
}

const KEYBOARD = 0, POINTER = 1;
const EV_SYN = 0, EV_KEY = 1, EV_REL = 2, REL_X = 0, REL_Y = 1, BTN_MOUSE = 0x110;

export interface XSession {
  host: NodeKernelHost;
  server: { pid: number; exit: Promise<number> };
  out: () => string;
  err: () => string;
  /** Runs a client to completion and returns its status and output. */
  run: (path: string, args: string[], env?: string[]) => Promise<{ status: number; stdout: string; stderr: string }>;
  /** Starts a client and leaves it running. */
  start: (path: string, args: string[], env?: string[]) => Promise<{ pid: number; exit: Promise<number>; stdout: () => string }>;
  /** Moves the pointer by `dx`, `dy`. */
  move: (dx: number, dy: number) => void;
  /** Presses and releases a key, or a button when `code` is a BTN_ code. */
  press: (code: number) => void;
  readFile: (path: string) => Promise<string>;
  close: () => Promise<void>;
}

export const X_ENV = ["DISPLAY=:0", "HOME=/tmp", "PATH=/usr/bin:/bin"];

/** A display machine whose GPU worker renders with the WebGL 2 double, with
 *  Xorg on display :0 in the GPU memory group. Clients run ordinary. */
export async function startX(files: GuestFile[], serverArgs: string[] = []): Promise<XSession> {
  const fs = KandeloImageFs.create();
  for (const directory of ["/tmp", "/var/log", "/var/lib/xkb"]) ensureDirRecursive(fs, directory);
  fs.chmod("/tmp", 0o1777);
  for (const file of [...xServerFiles(), ...files]) {
    ensureDirRecursive(fs, file.path.slice(0, file.path.lastIndexOf("/")));
    writeVfsBinary(fs, file.path, file.bytes, file.mode);
  }
  const output = new Map<number, { stdout: string; stderr: string }>();
  const text = new TextDecoder();
  const record = (stream: "stdout" | "stderr") => (pid: number, data: Uint8Array) => {
    const entry = output.get(pid) ?? { stdout: "", stderr: "" };
    entry[stream] += text.decode(data);
    output.set(pid, entry);
  };
  const channel = new MessageChannel();
  channel.port2.on("message", (m: { sequence: number }) =>
    channel.port2.postMessage({ type: "frame-ack", sequence: m.sequence }));
  channel.port2.unref();
  const traceName = `x11-${randomUUID()}`;
  const trace = new BroadcastChannel(traceName);
  const diagnostics: string[] = [];
  const host = new NodeKernelHost({
    rootfsImage: await fs.saveImage(), maxPages: 16384, maxWorkers: 16,
    memoryGroups: TEST_MEMORY_GROUPS,
    kgpuWebGL2Factory: new URL(`./kgpu-webgl2-double.ts?trace=${traceName}`, import.meta.url).href,
    displayPort: channel.port1 as unknown as MessagePort,
    onStdout: record("stdout"), onStderr: record("stderr"),
    onHostDiagnostic: (event) => diagnostics.push(event.message),
  });
  await host.init(Uint8Array.from(bytes("kernel.wasm")).buffer);
  host.kmsSetDisplaySize(1, 1024, 768);
  host.setInputCanvasDims(1024, 768);
  const started = await host.spawnFromVfs("/usr/bin/Xorg",
    ["Xorg", ":0", "-ac", "-noreset", ...serverArgs], { env: X_ENV, memoryGroup: DISPLAY_GROUP });
  const all = (stream: "stdout" | "stderr") => () => [...output.values()].map((entry) => entry[stream]).join("");
  return {
    host, server: started, out: all("stdout"),
    err: () => `${all("stderr")()}\n${diagnostics.join("\n")}`,
    async run(path, args, env = X_ENV) {
      const { pid, exit } = await host.spawnFromVfs(path, [path.slice(path.lastIndexOf("/") + 1), ...args], { env });
      const status = await exit;
      return { status, ...(output.get(pid) ?? { stdout: "", stderr: "" }) };
    },
    async start(path, args, env = X_ENV) {
      const { pid, exit } = await host.spawnFromVfs(path, [path.slice(path.lastIndexOf("/") + 1), ...args], { env });
      return { pid, exit, stdout: () => output.get(pid)?.stdout ?? "" };
    },
    move(dx, dy) {
      host.injectInputEvent(POINTER, EV_REL, REL_X, dx);
      host.injectInputEvent(POINTER, EV_REL, REL_Y, dy);
      host.injectInputEvent(POINTER, EV_SYN, 0, 0);
    },
    press(code) {
      const device = code >= BTN_MOUSE ? POINTER : KEYBOARD;
      for (const value of [1, 0]) {
        host.injectInputEvent(device, EV_KEY, code, value);
        host.injectInputEvent(device, EV_SYN, 0, 0);
      }
    },
    async readFile(path) { return text.decode((await host.readFileFromVfs(path)) ?? new Uint8Array()); },
    async close() { trace.close(); await host.destroy().catch(() => {}); },
  };
}
