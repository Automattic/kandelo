// SPDX-License-Identifier: GPL-2.0-or-later

import type { Fs, NetBackend } from "unkernel/node";
import distroCatalog from "./distros.json" with { type: "json" };
import type { OpenRequest, WindowSize } from "./protocol";
import type { AgentDiskFile } from "./file-agent";

export const UNKERNEL_VERSION = distroCatalog.unkernelVersion;
export const UNKERNEL_WASM_BYTES = distroCatalog.unkernelWasm.size;

export interface LinuxDistro {
  name: string;
  image: string;
  size: number;
  sha256: string;
  memoryMiB: number;
}

export const BUILTIN_DISTROS: readonly LinuxDistro[] = Object.freeze(
  distroCatalog.distros.map((distro) => Object.freeze(distro)),
);
export const ALPINE = BUILTIN_DISTROS.find(({ name }) => name === "alpine")!;

export interface LinuxOptions {
  /** Host-owned image locations, optionally overriding the built-in distro. */
  distros?: readonly LinuxDistro[];
  /** Maximum number of instances, including those booting. Defaults to two. */
  maxInstances?: number;
  /** On the web, the URL of the published SDK's web.mjs and sibling assets. */
  webSdkUrl?: string;
  /** Enable the browser service only in images that carry the guest command. */
  requireGuestPackage?: boolean;
  /** Embedder-provided engine, primarily for testing. */
  engine?: LinuxEngine;
}

export type LinuxProcessEnd =
  | { type: "exit"; code: number }
  | { type: "signal"; signal: number }
  | { type: "closed" | "lost" };

export interface LinuxProcess {
  readonly stdout: ReadableStream<Uint8Array>;
  readonly stderr?: ReadableStream<Uint8Array>;
  readonly ended: Promise<LinuxProcessEnd>;
  write(bytes: Uint8Array): Promise<void>;
  writeTerminal?(bytes: Uint8Array): Promise<void>;
  eof(): Promise<void>;
  resize(size: WindowSize): void;
  kill(signal: string): void;
  close(): Promise<void>;
}

export interface LinuxInstance {
  readonly exited: Promise<unknown>;
  readonly persistent?: boolean;
  spawn(request: OpenRequest, uid: number, signal: AbortSignal): Promise<LinuxProcess>;
  mount?(path: string, fs: Fs): Promise<unknown>;
  prepareHome?(path: string, uid: number): Promise<void>;
  stop(): Promise<unknown>;
}

export interface LinuxBootNetwork {
  readonly backend: NetBackend;
  caCertificate(): Promise<string>;
}

export type OpenLinuxDisk = () => Promise<AgentDiskFile>;

export interface LinuxEngine {
  /** A prerequisite failure detectable without loading the engine or assets. */
  unavailableReason?(): string | undefined;
  boot(
    distro: LinuxDistro, signal: AbortSignal, progress: (text: string) => void, network?: LinuxBootNetwork,
    openDisk?: OpenLinuxDisk,
  ): Promise<LinuxInstance>;
}
