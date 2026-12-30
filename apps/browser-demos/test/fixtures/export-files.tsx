import * as React from "react";
import { createRoot } from "react-dom/client";
import { App } from "../../pages/kandelo/app/App";
import { ActiveComputerProvider } from "../../pages/kandelo/kernel-host/react";
import { ActiveComputer, type KernelLike } from "../../../../web-libs/kandelo-session/src/kernel-host";
import { initializeTheme } from "../../pages/kandelo/app/theme";
import "../../pages/kandelo/tokens.css";
import "../../pages/kandelo/styles.css";

// Deterministic filesystem boundary for UI/save/cancellation tests. The guest
// spec separately exercises the live kernel's real file reads.
const data: Record<string, Uint8Array> = {
  "/home/hello.txt": new TextEncoder().encode("Hello from Kandelo\n"),
  "/home/.config": new Uint8Array([0, 255, 10, 128]),
  "/home/new.txt": new TextEncoder().encode("New file\n"),
};
const directory = (name: string) => ({ name, mode: 0o40755, uid: 1000, gid: 1000, size: 0, changed: false });
const calls: string[] = [];
const times: (number | undefined)[] = [];
let failure = false;
let unfetched = "";
let pause: (() => void) | null = null;
let paused = false;
const kernel = {
  readDirFromVfs: async (path: string, madeAt?: number) => {
    calls.push(path);
    times.push(madeAt);
    if (path === "/") return [directory("home"), directory("proc"), directory("dev"), directory("sys")];
    if (path === "/home") return [
      ...Object.entries(data).map(([name, bytes]) => ({ name: name.split("/").at(-1)!, mode: 0o100644, size: bytes.length, uid: 1000, gid: 1000, changed: name !== "/home/hello.txt" })),
      directory("empty"),
      { name: "link", mode: 0o120777, size: 4, uid: 1000, gid: 1000, target: "../home", changed: true },
      { name: "pipe", mode: 0o10600, size: 0, uid: 1000, gid: 1000, changed: true },
    ];
    if (path === "/home/empty") return [];
    throw new Error(`Unexpected directory read: ${path}`);
  },
  readFileRangeFromVfs: async (path: string, offset: number, length: number) => {
    calls.push(`${path}:${offset}:${length}`);
    if (paused) await new Promise<void>(resolve => { pause = resolve; });
    if (failure) throw new Error(`Cannot read ${path}`);
    // ENODATA, as the kernel answers when a file did not come.
    if (path === unfetched) throw Object.assign(new Error(`rootfs read failed: ${path}`), { errno: 61 });
    return data[path]?.slice(offset, offset + length) ?? null;
  },
} as unknown as KernelLike;
const host = new ActiveComputer({ status: "running", kernel });
host.setDescriptor({ ...host.getBootDescriptor(), title: "Export demo" });
initializeTheme();
createRoot(document.getElementById("root")!).render(<ActiveComputerProvider host={host}><App /></ActiveComputerProvider>);
Object.assign(window, { __exportTest: {
  calls,
  fail: () => { failure = true; },
  loseFile: (path: string) => { unfetched = path; },
  pause: () => { paused = true; },
  resume: () => { paused = false; pause?.(); pause = null; },
  replace: () => host.attachKernel(kernel),
  times,
  ownImage: (madeAt: number) => { host.madeOfOwnImageAt = madeAt; },
} });
