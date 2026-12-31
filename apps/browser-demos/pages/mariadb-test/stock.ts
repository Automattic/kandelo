import { BrowserComputer, internals } from "@host/owner/browser/computer";
import {
  MARIADB_STOCK_VARDIR, mariaDbStockCommand,
} from "../../../../packages/registry/mariadb/test/stock-command";
import { stageRawVfsSourceImage } from "../kandelo/kernel-host/opfs-source-image";

type Stream = "stdout" | "stderr";

declare global {
  interface Window {
    __runMariadbStock: (names: string[], listOnly?: boolean) => Promise<number>;
    __mariadbStockLog?: (stream: Stream, text: string) => Promise<void>;
  }
}

export async function runMariadbStock(
  kernelWasm: ArrayBuffer, response: Response, names: string[], listOnly = false,
): Promise<number> {
  const command = mariaDbStockCommand(names, listOnly);
  const decoders = { stdout: new TextDecoder(), stderr: new TextDecoder() };
  let output = Promise.resolve();
  function write(stream: Stream, text: string) {
    if (text) output = output.then(() => window.__mariadbStockLog?.(stream, text));
  }

  const staged = await stageRawVfsSourceImage(response, () => {});
  const kernel = new BrowserComputer({
    maxWorkers: 12,
    onStdout: (_pid, data) => write("stdout", decoders.stdout.decode(data, { stream: true })),
    onStderr: (_pid, data) => write("stderr", decoders.stderr.decode(data, { stream: true })),
  });
  try {
    // The long-running suite writes server data and temporary tables. Match
    // the browser SQLite runner's private, file-backed test storage.
    const name = "mariadb-stock-" + crypto.randomUUID();
    await kernel.start({
      from: { file: staged.file, integrity: staged.integrity },
      kernel: kernelWasm,
      savedComputer: { name },
    });
    if (internals(kernel).getRootfsFormatVersion() !== 3) {
      throw new Error("The stock MariaDB suite requires a file-backed KIFS v3 test volume");
    }

    const runner = await kernel.spawn(command.executable, command.argv, command.options);
    const code = await runner.exit;
    if (code !== 0) {
      const log = await kernel.readFileFromVfs(MARIADB_STOCK_VARDIR + "/log/mysqld.1.err");
      if (log) write("stderr", new TextDecoder().decode(log).trimEnd().split("\n").slice(-80).join("\n") + "\n");
    }
    return code;
  } finally {
    try {
      await kernel.destroy();
      write("stdout", decoders.stdout.decode());
      write("stderr", decoders.stderr.decode());
      await output;
    } finally {
      await staged.remove();
    }
  }
}
