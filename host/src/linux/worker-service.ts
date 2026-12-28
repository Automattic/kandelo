// SPDX-License-Identifier: GPL-2.0-or-later

import type { LinuxService } from "./broker";
import type { LinuxOptions } from "./engine";
import type { WebGatewayOptions } from "../networking/web-gateway";
import { LINUX_HTTP_SERVICE_PORT, LINUX_SERVICE_ADDRESS, LINUX_SERVICE_PORT } from "./protocol";
import { controls, ownControl } from "./worker-control";

interface LinuxWorkerNetwork extends Pick<WebGatewayOptions, "corsProxy" | "dnsAliases"> {
  /** crates/kandelo-net, compiled. */
  gateway: WebAssembly.Module;
}

export interface LinuxWorkerInit {
  options: LinuxOptions;
  network?: LinuxWorkerNetwork;
  controlPort: MessagePort;
  servicePort: MessagePort;
  networkPort?: MessagePort;
}

interface LinuxWorker {
  initialize(init: LinuxWorkerInit, ports: MessagePort[]): void;
  onFailure(fail: (error: Error) => void): void;
  terminate(): void | Promise<void>;
}

export async function startLinuxWorkerService(
  worker: LinuxWorker,
  options: LinuxOptions,
  register: (address: string, port: number, socket: MessagePort) => Promise<void>,
  network?: LinuxWorkerNetwork,
): Promise<LinuxService> {
  const control = new MessageChannel();
  const service = new MessageChannel();
  const egress = network ? new MessageChannel() : undefined;
  const owner = ownControl(controls(control.port1), () => worker.terminate());
  worker.onFailure(owner.workerFailed);
  const init = { options, network, controlPort: control.port2, servicePort: service.port2, networkPort: egress?.port2 };
  const transfers = [control.port2, service.port2];
  if (egress) transfers.push(egress.port2);
  const close = async () => {
    try { await owner.close(); }
    finally {
      service.port1.close();
      egress?.port1.close();
    }
  };
  try {
    worker.initialize(init, transfers);
    await Promise.all([
      owner.ready,
      register(LINUX_SERVICE_ADDRESS, LINUX_SERVICE_PORT, service.port1),
      egress && register(LINUX_SERVICE_ADDRESS, LINUX_HTTP_SERVICE_PORT, egress.port1),
    ]);
    return { close, memoryUsage: owner.memoryUsage };
  } catch (error) {
    owner.workerFailed(error instanceof Error ? error : new Error(String(error)));
    await close().catch(() => {});
    throw error;
  }
}
