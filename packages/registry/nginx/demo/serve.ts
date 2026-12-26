/**
 * serve.ts — Run the Web Stack image's static nginx site on the Node host.
 *
 * The image boots dinit as the first user process, and dinit starts nginx from
 * /etc/dinit.d/web-static, the service behind the browser's nginx activity.
 * This mirrors the browser demo instead of staging nginx manually on the Node
 * host filesystem.
 *
 * Usage:
 *   npx tsx packages/registry/nginx/demo/serve.ts [port]
 *
 * Then: curl http://localhost:8080/
 */

import {
  bootDinitServiceVfs,
  finishWhenDinitExits,
  installSignalHandlers,
  rewriteNginxListenPort,
  trackDinitExit,
  waitForHttp,
} from "../../service-vfs-demo";

async function main() {
  const port = parsePort(process.argv[2] ?? "8080");

  console.log("Booting the Web Stack image's static site with dinit...");
  const { host, exitPromise } = await bootDinitServiceVfs({
    image: {
      relPath: "programs/web-stack-vfs.kandelo-disk",
      publicFile: "web-stack-vfs.kandelo-disk",
      buildHint: "./run.sh build web-stack-vfs",
    },
    target: "web-static",
    maxWorkers: 8,
    configure: (fs) => rewriteNginxListenPort(fs, port, "/etc/nginx/static.conf"),
  });

  installSignalHandlers(host);
  const dinitExited = trackDinitExit(exitPromise);

  console.log(`Waiting for nginx on http://localhost:${port}/...`);
  await waitForHttp(`http://localhost:${port}/`, 120_000, dinitExited);

  console.log("\nnginx running under dinit.");
  console.log(`  Static files: curl http://localhost:${port}/`);
  console.log("\nPress Ctrl+C to stop.");

  await finishWhenDinitExits(host, exitPromise);
}

function parsePort(value: string): number {
  const port = Number(value);
  if (!Number.isInteger(port) || port <= 0 || port > 65535) {
    throw new Error(`Invalid port: ${value}`);
  }
  return port;
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
