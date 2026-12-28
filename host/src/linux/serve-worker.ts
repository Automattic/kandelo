// SPDX-License-Identifier: GPL-2.0-or-later

import { HostTcpServiceEndpoint, parseHostTcpServiceAddress } from "../networking/host-tcp-service";
import { startLinuxService } from "./broker";
import type { LinuxEngine } from "./engine";
import { LinuxHttpEgress } from "./http-egress";
import { LINUX_HTTP_SERVICE_PORT, LINUX_SERVICE_ADDRESS } from "./protocol";
import type { LinuxWorkerInit } from "./worker-service";
import { controls, serveControl } from "./worker-control";

export function serveLinuxWorker(init: LinuxWorkerInit, engine: LinuxEngine): void {
  serveControl(controls(init.controlPort), async () => {
    const port = init.networkPort;
    const egress = port && init.network ? new LinuxHttpEgress(init.network.gateway, init.network) : undefined;
    const listener = port && egress && new HostTcpServiceEndpoint(
      parseHostTcpServiceAddress(LINUX_SERVICE_ADDRESS), LINUX_HTTP_SERVICE_PORT, port,
      connection => egress.accept(connection),
    );
    try {
      const service = await startLinuxService(init.options, engine, async (address, port, accept) =>
        new HostTcpServiceEndpoint(parseHostTcpServiceAddress(address), port, init.servicePort, accept), egress);
      return {
        async close() {
          try { await service.close(); }
          finally { listener?.close(); }
        },
        memoryUsage: service.memoryUsage,
      };
    } catch (error) {
      listener?.close();
      egress?.close();
      throw error;
    }
  });
}
