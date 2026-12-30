// SPDX-License-Identifier: GPL-2.0-or-later

import type { GuestTcpPeer } from "../shared/types";
import type { HostTcpConnection, HostTcpService } from "../networking/host-tcp-service";
import { UNKERNEL_WASM_BYTES, type LinuxDistro, type LinuxEngine, type LinuxInstance, type LinuxOptions, type LinuxProcess } from "./engine";
import { LinuxInstances } from "./instances";
import type { LinuxHttpEgress } from "./http-egress";
import { FileAgent, absolutePath, kandeloFiles, openAgentDisk } from "./file-agent";
import {
  Frame, LINUX_SERVICE_ADDRESS, LINUX_SERVICE_PORT, LinuxRunError, MAX_DATA_BYTES, ProtocolReader, Stdio, VERSION,
  decodeOpen, decodeText, decodeWindowSize, encodeError, encodeFrame, encodeText,
} from "./protocol";

const MAX_CONNECTIONS = 32;
const HANDSHAKE_TIMEOUT_MS = 15_000;
const AGENT_START_TIMEOUT_MS = 10_000;
const AGENT_IDLE_TIMEOUT_MS = 30_000;
const KANDELO_MOUNT = "/mnt/kandelo";
const PRIVATE_LINUX_HOME = "/data/kandelo-home";
const SIGNALS = new Set([
  "HUP", "INT", "QUIT", "PIPE", "TERM", "USR1", "USR2", "ALRM", "TSTP", "CONT",
]);

type ServeHostTcp = (
  address: string, port: number, accept: (connection: HostTcpConnection) => void,
) => Promise<HostTcpService>;

export interface LinuxService {
  close(): Promise<void>;
  memoryUsage(): ReturnType<LinuxInstances["memoryUsage"]> | Promise<ReturnType<LinuxInstances["memoryUsage"]>>;
}

export async function startLinuxService(
  options: LinuxOptions, engine: LinuxEngine, serve: ServeHostTcp, egress?: LinuxHttpEgress,
): Promise<LinuxService> {
  const instances = new LinuxInstances(options, engine);
  const broker = new LinuxBroker(instances, engine, egress);
  const service = await serve(LINUX_SERVICE_ADDRESS, LINUX_SERVICE_PORT, (connection) => broker.accept(connection));
  const close = () => broker.close().finally(() => {
    service.close();
    egress?.close();
  });
  void service.closed.then(close).catch(() => {});
  return { close, memoryUsage: () => instances.memoryUsage() };
}

interface AgentEntry {
  agent: FileAgent;
  peer: GuestTcpPeer;
  home: string | undefined;
  stamp?: string;
}

function under(path: string, root: string): boolean {
  return path === root || path.startsWith(root + "/");
}

class LinuxBroker {
  private readonly agents = new Map<string, AgentEntry>();
  private readonly agentWaiters = new Map<string, Set<(entry: AgentEntry) => void>>();
  private readonly connections = new Set<HostTcpConnection>();
  private closed?: Promise<void>;

  constructor(
    private readonly instances: LinuxInstances, private readonly engine: LinuxEngine,
    private readonly egress?: LinuxHttpEgress,
  ) {}

  accept(connection: HostTcpConnection): void {
    if (this.closed || this.connections.size >= MAX_CONNECTIONS) {
      connection.abort();
      return;
    }
    this.connections.add(connection);
    void this.handle(connection).finally(() => this.connections.delete(connection)).catch(() => {
      connection.abort();
    });
  }

  close(): Promise<void> {
    if (this.closed) return this.closed;
    return this.closed = this.instances.close().finally(() => {
      for (const connection of this.connections) connection.abort();
    });
  }

  private async handle(connection: HostTcpConnection): Promise<void> {
    const input = connection.readable.getReader();
    const output = connection.writable.getWriter();
    const read = new ProtocolReader(input);
    const send = (type: number, payload?: Uint8Array) => output.write(encodeFrame(type, payload));
    const abort = new AbortController();
    const helloTimeout = setTimeout(() => connection.abort(), HANDSHAKE_TIMEOUT_MS);
    let negotiated = false;
    let process: LinuxProcess | undefined;
    try {
      if (!await read.hello()) return;
      await output.write(encodeText("linux-run/" + VERSION + "\n"));
      negotiated = true;
      const request = await read.frame();
      clearTimeout(helloTimeout);
      if (!request) return;
      const { uid } = connection.peer;
      if (uid !== 0 && (uid < 1000 || uid === 65534 || uid === 0xffffffff)) {
        throw new LinuxRunError(13, "this Kandelo user cannot run Linux");
      }
      const { type, payload } = request;
      if (type === Frame.AGENT_REGISTER) {
        await this.registerAgent(connection, read, send, uid, decodeText(payload));
        return;
      }
      if (type === Frame.AGENT_STATUS) {
        const distro = this.instances.distro(decodeText(payload));
        const agent = this.agents.get(this.agentKey(uid, distro))?.agent;
        await send(Frame.AGENT_STATUS, Uint8Array.of(agent?.isOpen ? 1 : 0));
        return;
      }
      if (type === Frame.OPEN) {
        const unavailable = this.engine.unavailableReason?.();
        if (unavailable) throw new LinuxRunError(95, unavailable);
        const open = decodeOpen(payload);
        const distro = this.instances.distro(open.distro);
        const agent = await this.awaitAgent(uid, distro);
        const egress = this.egress;
        const network = egress ? () => ({
          backend: egress.forAgent(agent.agent, agent.peer),
          caCertificate: async () => egress.caCertificate,
        }) : undefined;
        const vm = this.instances.open(uid, distro, (text) => {
          void send(Frame.PROGRESS, encodeText(text)).catch(() => {});
        }, network, () => openAgentDisk(agent.agent));
        const stamp = this.instances.stamp(uid, distro);
        agent.stamp = stamp;
        void vm.catch(() => agent.agent.close());
        const spawned = vm.then(async (vm) => {
          abort.signal.throwIfAborted();
          await this.instances.setup(uid, distro, () => this.mountFiles(vm, agent));
          if (open.kandeloCwd) {
            const path = open.kandeloCwd;
            if (!absolutePath(path)) throw new LinuxRunError(22, "invalid Kandelo working directory");
            open.cwd = [agent.agent.home, ...agent.agent.shares].some((root) => under(path, root))
              ? path : KANDELO_MOUNT + path;
          }
          open.home = agent.home;
          return vm.spawn(open, uid, abort.signal);
        });
        // A client that disconnects during boot must not leave a command
        // running. The instance itself remains available to its owner.
        const next = read.frame();
        process = await Promise.race([spawned, next.then(() => {
          throw new LinuxRunError(71, "connection closed or sent data before OPENED");
        })]).catch((error) => {
          abort.abort();
          void spawned.then((late) => late.close(), () => {}).catch(() => {});
          throw error;
        });
        await send(Frame.OPENED, encodeText(stamp));
        let lastOutput = 0;
        const sendProgramOutput = (type: number, bytes: Uint8Array) => {
          lastOutput = performance.now();
          return send(type, bytes);
        };
        const quiet = async () => {
          const deadline = performance.now() + 300;
          lastOutput = performance.now();
          for (;;) {
            const delay = Math.min(deadline, lastOutput + 50) - performance.now();
            if (delay <= 0 || abort.signal.aborted) break;
            await new Promise((resolve) => setTimeout(resolve, delay));
          }
          if (!abort.signal.aborted) await send(Frame.QUIESCED);
        };
        const ended = await Promise.race([
          this.receiveInput(read, next, process, open.stdin === Stdio.CLOSED, quiet),
          Promise.all([
            process.ended,
            this.sendOutput(process.stdout, (bytes) => sendProgramOutput(Frame.DATA, bytes)),
            this.sendOutput(process.stderr, (bytes) => sendProgramOutput(Frame.STDERR, bytes)),
          ]).then(([ended]) => ended),
        ]);
        switch (ended.type) {
          case "exit": await send(Frame.EXIT, Uint8Array.of(0, ended.code)); break;
          case "signal": await send(Frame.EXIT, Uint8Array.of(1, ended.signal)); break;
          default: throw new LinuxRunError(5, "Linux ended without a program exit status");
        }
      } else {
        const response = await this.control(uid, type, payload);
        await send(type, encodeText(response));
      }
    } catch (error) {
      const failure = error instanceof LinuxRunError
        ? error
        : new LinuxRunError(5, error instanceof Error ? error.message : "Linux request failed");
      if (!negotiated) await output.write(encodeText("error\n"));
      await send(Frame.ERROR, encodeError(failure));
    } finally {
      clearTimeout(helloTimeout);
      abort.abort();
      await Promise.allSettled([
        input.cancel(),
        output.close(),
        process?.close(),
      ]);
    }
  }

  private agentKey(uid: number, distro: LinuxDistro): string {
    return uid + "/" + distro.name;
  }

  private async registerAgent(
    connection: HostTcpConnection, read: ProtocolReader, send: (type: number, bytes: Uint8Array) => Promise<void>,
    uid: number, registration: string,
  ): Promise<void> {
    const [name, home, ...shares] = registration.split("\n");
    const distro = this.instances.distro(name);
    const mountPaths = [home, ...shares];
    if (mountPaths.length > 17 || mountPaths.some((path) => !path || !absolutePath(path) || path === "/" ||
      ["/proc", "/sys", "/dev", "/run", "/data", KANDELO_MOUNT].some((reserved) => under(path, reserved)))) {
      throw new LinuxRunError(22, "invalid Kandelo file-agent mount");
    }
    const key = this.agentKey(uid, distro);
    if (this.agents.get(key)?.agent.isOpen) throw new LinuxRunError(16, "a Kandelo file agent is already registered");
    const agent = new FileAgent(uid, connection.peer.gid, home, [...new Set(shares)], read, send, () => connection.abort());
    const entry: AgentEntry = { agent, peer: connection.peer, home: undefined };
    this.agents.set(key, entry);
    const idle = setTimeout(() => { if (!entry.stamp) agent.close(); }, AGENT_IDLE_TIMEOUT_MS);
    try {
      await send(Frame.AGENT_REGISTER, new Uint8Array(0));
      for (const wake of this.agentWaiters.get(key) ?? []) wake(entry);
      await agent.run();
    } finally {
      clearTimeout(idle);
      agent.close();
      if (this.agents.get(key) === entry) this.agents.delete(key);
      if (entry.stamp && this.instances.stamp(uid, distro) === entry.stamp) {
        await this.instances.stop(uid, distro);
      }
    }
  }

  private async awaitAgent(uid: number, distro: LinuxDistro): Promise<AgentEntry> {
    const key = this.agentKey(uid, distro);
    const existing = this.agents.get(key);
    if (existing?.agent.isOpen) return existing;
    const waiters = this.agentWaiters.get(key) ?? new Set<(entry: AgentEntry) => void>();
    this.agentWaiters.set(key, waiters);
    const waiting = Promise.withResolvers<AgentEntry>();
    waiters.add(waiting.resolve);
    const timer = setTimeout(() => waiting.reject(new LinuxRunError(110, "the Kandelo file agent did not start")),
      AGENT_START_TIMEOUT_MS);
    try {
      return await waiting.promise;
    } finally {
      clearTimeout(timer);
      waiters.delete(waiting.resolve);
      if (!waiters.size) this.agentWaiters.delete(key);
    }
  }

  private async mountFiles(vm: LinuxInstance, entry: AgentEntry): Promise<void> {
    const { agent } = entry;
    void vm.exited.then(() => agent.close(), () => agent.close());
    const nativeHome = agent.uid === 0 ? "/root" : "/home/user";
    const samePaths = [...new Set([agent.home, ...agent.shares])].sort((a, b) => a.length - b.length);
    if (samePaths.some((root) => under(nativeHome, root))) {
      await vm.prepareHome(PRIVATE_LINUX_HOME, agent.uid);
      entry.home = PRIVATE_LINUX_HOME;
    }
    await vm.mount(KANDELO_MOUNT, kandeloFiles(agent, "/"));
    for (const path of samePaths) {
      await vm.mount(path, kandeloFiles(agent, path));
    }
  }

  private async control(uid: number, type: number, payload: Uint8Array): Promise<string> {
    const name = decodeText(payload);
    switch (type) {
      case Frame.STATUS: {
        const unavailable = this.engine.unavailableReason?.();
        if (unavailable) throw new LinuxRunError(95, unavailable);
        const distro = this.instances.distro(name || undefined);
        return [
          `Linux is available. ${distro.name} image: ${distro.size} bytes. Linux kernel: ${UNKERNEL_WASM_BYTES} bytes. Memory: ${distro.memoryMiB} MiB per instance.`,
          ...this.instances.status(uid),
        ].join("\n");
      }
      case Frame.LIST_DISTROS:
        if (name) break;
        return Array.from(this.instances.distros.keys()).join("\n");
      case Frame.SHUTDOWN: {
        const distro = this.instances.distro(name || undefined);
        const agent = this.agents.get(this.agentKey(uid, distro))?.agent;
        await this.instances.stop(uid, distro);
        agent?.close();
        return `${distro.name} is stopped.`;
      }
    }
    throw new LinuxRunError(71, "unexpected linux-run request");
  }

  private async receiveInput(
    read: ProtocolReader, first: ReturnType<ProtocolReader["frame"]>, process: LinuxProcess, stdinClosed: boolean,
    quiet: () => Promise<void>,
  ): Promise<never> {
    let eof = stdinClosed;
    if (eof) await process.eof();
    for (let frame = await first; frame; frame = await read.frame()) {
      const { type, payload } = frame;
      switch (type) {
        case Frame.DATA:
          if (eof) throw new LinuxRunError(71, "DATA after EOF");
          await process.write(payload);
          break;
        case Frame.TTY_DATA:
          if (!process.writeTerminal) throw new LinuxRunError(71, "no separate Linux terminal input");
          await process.writeTerminal(payload);
          break;
        case Frame.EOF:
          if (payload.length !== 0) throw new LinuxRunError(71, "invalid EOF");
          if (!eof) await process.eof();
          eof = true;
          break;
        case Frame.SIGNAL: {
          const signal = decodeText(payload);
          if (!SIGNALS.has(signal)) throw new LinuxRunError(71, "unknown process signal");
          process.kill(signal);
          if (signal === "TSTP") await quiet();
          break;
        }
        case Frame.RESIZE: process.resize(decodeWindowSize(payload)); break;
        default: throw new LinuxRunError(71, "unexpected frame after OPEN");
      }
    }
    throw new LinuxRunError(32, "the linux-run client disconnected");
  }

  private async sendOutput(
    stream: ReadableStream<Uint8Array> | undefined, send: (bytes: Uint8Array) => Promise<void>,
  ): Promise<void> {
    if (!stream) return;
    const reader = stream.getReader();
    try {
      for (;;) {
        const next = await reader.read();
        if (next.done) return;
        for (let offset = 0; offset < next.value.length; offset += MAX_DATA_BYTES) {
          await send(next.value.subarray(offset, offset + MAX_DATA_BYTES));
        }
      }
    } finally {
      reader.releaseLock();
    }
  }
}
