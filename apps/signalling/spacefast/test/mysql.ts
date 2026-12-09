import { execFile, spawn, type ChildProcess } from "node:child_process";
import { promisify } from "node:util";
import { mkdir, mkdtemp, readFile, rm } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { once } from "node:events";
import type { Database, QueryResult } from "../store.ts";
const execute = promisify(execFile);
export async function mysql() {
  const tools = process.env.KANDELO_SIGNALLING_TEST_TOOLS;
  if (!tools) throw new Error("Build test/tools.nix and set KANDELO_SIGNALLING_TEST_TOOLS; these tests require real MySQL/MariaDB.");
  const root = await mkdtemp(join(tmpdir(), "ksql-"));
  let socketRoot = root;
  let socket = join(root, "db.sock");
  let child: ChildProcess | undefined;
  let exited: Promise<void> | undefined;
  const binary = (name: string) => join(tools, "bin", name);
  async function close() {
    if (child?.exitCode === null && child.signalCode === null) child.kill("SIGTERM");
    await exited;
    await Promise.all([
      rm(root, { recursive: true, force: true }),
      socketRoot === root ? undefined : rm(socketRoot, { recursive: true, force: true }),
    ]);
  }
  // Use stdin: request bodies can exceed the operating system's argv ceiling.
  async function command(sql: string): Promise<string> {
    const p = spawn(binary("mariadb"), ["--no-defaults", `--socket=${socket}`, "--user=root", "--batch", "--raw", "--default-character-set=utf8mb4", "--max-allowed-packet=32M"], { stdio: ["pipe", "pipe", "pipe"] });
    let out = "", err = ""; p.stdout.setEncoding("utf8"); p.stderr.setEncoding("utf8");
    p.stdout.on("data", s => out += s); p.stderr.on("data", s => err += s); p.stdin.on("error", () => {}); p.stdin.end(sql);
    const [code] = await once(p, "exit"); if (code !== 0) throw new Error(err); return out;
  }
  try {
    // Playwright can set a long TMPDIR. Put the socket in a short directory
    // when the database path would exceed the Unix socket name limit.
    if (socket.length > 100) {
      socketRoot = await mkdtemp("/tmp/ksql-");
      socket = join(socketRoot, "db.sock");
    }
    const data = join(root, "data");
    const temporary = join(root, "tmp");
    const errorLog = join(root, "error.log");
    await mkdir(temporary);
    // Both concurrent bootstrap jobs and running servers need private
    // temporary files. Their default directory is the test runner's TMPDIR.
    const storage = ["--no-defaults", `--datadir=${data}`, `--tmpdir=${temporary}`];
    await execute(binary("mariadb-install-db"), [...storage, "--auth-root-authentication-method=normal"], {
      maxBuffer: 4 * 1024 * 1024,
    });
    const server = spawn(binary("mariadbd"), [
      ...storage, `--socket=${socket}`, "--skip-networking", "--innodb-buffer-pool-size=32M",
      "--max-allowed-packet=32M", `--log-error=${errorLog}`,
    ], { stdio: "ignore" });
    child = server;
    exited = new Promise((resolve) => server.once("close", () => resolve()));
    await once(server, "spawn");
    let ready = false;
    for (let i = 0; i < 100; i++) {
      if (server.exitCode !== null || server.signalCode !== null) {
        throw new Error(await readFile(errorLog, "utf8"));
      }
      try { await command("SELECT 1;"); ready = true; break; } catch { await new Promise(r => setTimeout(r, 50)); }
    }
    if (!ready) throw new Error("MySQL did not become ready");
    await command("CREATE DATABASE signalling CHARACTER SET utf8mb4 COLLATE utf8mb4_bin;");
  } catch (error) {
    try {
      await close();
    } catch (cleanupError) {
      throw new AggregateError([error, cleanupError], "Database setup and cleanup failed");
    }
    throw error;
  }
  // `0x` alone is not a literal, so an empty string needs its own form.
  const sqlValue = (v: string | number) => typeof v === "number" ? String(v)
    : v === "" ? "_utf8mb4''" : `CONVERT(0x${Buffer.from(v).toString("hex")} USING utf8mb4)`;
  async function query(sql: string, values: (string | number)[] = []): Promise<QueryResult> {
    let i = 0; const bound = sql.replace(/\?/g, () => sqlValue(values[i++]));
    if (i !== values.length) throw new Error("Wrong SQL parameter count");
    const output = await command(`USE signalling; ${bound}; SELECT CONCAT('__CHANGES__', ROW_COUNT());`);
    const lines = output.trimEnd().split("\n"); const marker = lines.findIndex(l => /^__CHANGES__-?\d+$/.test(l));
    const changes = Number(lines[marker]?.slice(11));
    const data = lines.slice(0, Math.max(0, marker - 1));
    const headers = data.shift()?.split("\t") ?? [];
    return { success: true, meta: { changes: Math.max(0, changes) }, results: data.map(line => Object.fromEntries(line.split("\t").map((value, index) => [headers[index], value === "NULL" ? null : value]))) };
  }
  const db: Database = { prepare(sql) { return { all: () => query(sql), bind: (...values) => ({ all: () => query(sql, values) }) }; } };
  // The socket lets PHP mysqli clients use the same disposable server.
  return { db, query, tools, socket, close };
}
