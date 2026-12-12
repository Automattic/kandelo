/** Run the pinned upstream MariaDB harness inside a private Kandelo guest. */
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { NodeKernelHost } from "../../../../host/src/node-kernel-host";
import { MARIADB_STOCK_VARDIR, mariaDbStockCommand } from "./stock-command";
import { prepareMariaDbStockImage } from "./stock-inputs";

async function main(): Promise<number> {
  const [scratchPath, ...args] = process.argv.slice(2);
  const imagePath = process.env.MARIADB_TEST_IMAGE;
  if (!scratchPath || !imagePath) throw new Error("Expected a private directory and MARIADB_TEST_IMAGE");
  const scratch = resolve(scratchPath);
  const listOnly = args[0] === "--list";
  const command = mariaDbStockCommand(listOnly ? args.slice(1) : args, listOnly);
  const stockImage = prepareMariaDbStockImage(resolve(imagePath), scratch);
  const host = new NodeKernelHost({
    rootfsImage: readFileSync(stockImage),
    experimentalResizablePersistencePath: join(scratch, "stock-mariadb-volume"),
    kifsUpgradeProfile: "development",
    journalEnabled: false,
    offlineEgressLink: true,
    onStdout: (_pid, bytes) => process.stdout.write(bytes),
    onStderr: (_pid, bytes) => process.stderr.write(bytes),
  });

  try {
    await host.init();
    const runner = await host.spawnFromVfs(command.executable, command.argv, command.options);
    const result = await runner.exit;
    if (result !== 0) {
      const log = await host.readFileFromVfs(MARIADB_STOCK_VARDIR + "/log/mysqld.1.err");
      if (log) console.error(new TextDecoder().decode(log).trimEnd().split("\n").slice(-80).join("\n"));
    }
    return result;
  } finally {
    await host.destroy();
  }
}

main().then(code => { process.exitCode = code; }, error => {
  console.error(error);
  process.exitCode = 1;
});
