// SPDX-License-Identifier: GPL-2.0-or-later

import { ALPINE, BUILTIN_DISTROS, type LinuxBootNetwork, type LinuxDistro, type LinuxEngine, type LinuxInstance, type LinuxOptions, type OpenLinuxDisk } from "./engine";
import { LinuxRunError } from "./protocol";

interface Instance {
  uid: number;
  stamp: string;
  distro: LinuxDistro;
  abort: AbortController;
  boot: Promise<LinuxInstance>;
  stop?: Promise<void>;
  setup?: Promise<void>;
  phase: "starting" | "running" | "stopping";
}

export class LinuxInstances {
  private readonly entries = new Map<string, Instance>();
  private readonly max: number;
  private closing = false;
  readonly distros: ReadonlyMap<string, LinuxDistro>;

  constructor(options: LinuxOptions, private readonly engine: LinuxEngine) {
    this.distros = new Map([...BUILTIN_DISTROS, ...(options.distros ?? []).map((distro) => ({ ...distro }))]
      .map((distro) => [distro.name, distro]));
    this.max = options.maxInstances ?? 2;
    if (!Number.isSafeInteger(this.max) || this.max < 1) {
      throw new RangeError("linux.maxInstances must be a positive integer");
    }
  }

  distro(name?: string): LinuxDistro {
    const distro = this.distros.get(name ?? ALPINE.name);
    if (!distro) throw new LinuxRunError(2, `unknown Linux distro: ${name}`);
    return distro;
  }

  open(
    uid: number, distro: LinuxDistro, progress: (text: string) => void, network?: () => LinuxBootNetwork,
    openDisk?: OpenLinuxDisk,
  ): Promise<LinuxInstance> {
    if (this.closing) throw new LinuxRunError(108, "the machine is shutting down");
    const key = this.key(uid, distro);
    const existing = this.entries.get(key);
    if (existing) {
      if (existing.stop) throw new LinuxRunError(16, `${distro.name} is stopping. Try again after it shuts down.`);
      return existing.boot;
    }
    if (this.entries.size >= this.max) {
      throw new LinuxRunError(16, "the machine's Linux instance limit was reached. Run linux-run --shutdown when an instance is no longer needed.");
    }
    const abort = new AbortController();
    const entry: Instance = {
      uid, distro, abort, phase: "starting",
      stamp: distro.sha256 + "/" + crypto.randomUUID(),
      boot: Promise.resolve().then(() => this.engine.boot(distro, abort.signal, progress, network?.(), openDisk)),
    };
    this.entries.set(key, entry);
    const remove = () => {
      if (this.entries.get(key) === entry) this.entries.delete(key);
    };
    void entry.boot.then((vm) => {
      if (!entry.stop) entry.phase = "running";
      void vm.exited.then(remove, remove);
    }, remove);
    return entry.boot;
  }

  async setup(uid: number, distro: LinuxDistro, configure: () => Promise<void>): Promise<void> {
    const entry = this.entries.get(this.key(uid, distro));
    if (!entry || entry.stop) throw new LinuxRunError(108, "Linux instance is stopping");
    if (!entry.setup) entry.setup = configure();
    try {
      await entry.setup;
    } catch (error) {
      await this.stopEntry(entry);
      throw error;
    }
  }

  stamp(uid: number, distro: LinuxDistro): string {
    return this.entries.get(this.key(uid, distro))?.stamp ?? "";
  }

  status(uid: number): string[] {
    return [...this.entries.values()].filter((entry) => entry.uid === uid).map(
      ({ distro, phase }) => `${distro.name}: ${phase}, ${distro.memoryMiB} MiB`,
    );
  }

  memoryUsage(): { instances: number; configuredBytes: number } {
    let configuredBytes = 0;
    for (const entry of this.entries.values()) configuredBytes += entry.distro.memoryMiB * 1024 * 1024;
    return { instances: this.entries.size, configuredBytes };
  }

  async stop(uid: number, distro: LinuxDistro): Promise<void> {
    const entry = this.entries.get(this.key(uid, distro));
    if (entry) await this.stopEntry(entry);
  }

  async close(): Promise<void> {
    this.closing = true;
    await Promise.all([...this.entries.values()].map((entry) => this.stopEntry(entry)));
  }

  private key(uid: number, distro: LinuxDistro): string {
    return `${uid}/${distro.name}`;
  }

  private stopEntry(entry: Instance): Promise<void> {
    if (entry.stop) return entry.stop;
    const booting = entry.phase === "starting";
    entry.phase = "stopping";
    if (booting) entry.abort.abort();
    return entry.stop = entry.boot.then(async (vm) => {
      await vm.stop();
    }, () => {
      // Boot failed or was cancelled before an instance was created.
    });
  }
}
