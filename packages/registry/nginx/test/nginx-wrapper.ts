/**
 * nginx-wrapper.ts — Drop-in replacement for the nginx binary.
 *
 * The upstream nginx test suite (Test::Nginx) expects to exec() an nginx
 * binary. This wrapper accepts the same command-line interface but runs
 * nginx through the kernel worker.
 *
 * Supported flags:
 *   -V              Print version and configure arguments
 *   -t              Test configuration
 *   -T              Test and dump configuration
 *   -p prefix       Set prefix path
 *   -c config       Set config file
 *   -e errorlog     Set error log path
 *   -g directives   Set global directives
 *   -s signal       Send signal to running process (not supported)
 */
import { readFileSync, writeFileSync, realpathSync, unlinkSync } from "node:fs";
import { dirname, relative, resolve, sep } from "node:path";
import { randomUUID } from "node:crypto";
import { createConnection } from "node:net";
import { NodeKernelHost } from "../../../../host/src/node-kernel-host";
import { resolveBinary, withProgramIndexFreshness } from "../../../../host/src/binary-resolver";

function parseArgs(args: string[]) {
  const result: {
    version: boolean;
    test: boolean;
    testDump: boolean;
    prefix: string;
    config: string;
    errorLog: string;
    globals: string;
    signal: string;
  } = {
    version: false,
    test: false,
    testDump: false,
    prefix: "",
    config: "conf/nginx.conf",
    errorLog: "",
    globals: "",
    signal: "",
  };

  for (let i = 0; i < args.length; i++) {
    switch (args[i]) {
      case "-V":
        result.version = true;
        break;
      case "-t":
        result.test = true;
        break;
      case "-T":
        result.testDump = true;
        break;
      case "-p":
        result.prefix = args[++i] || "";
        break;
      case "-c":
        result.config = args[++i] || "";
        break;
      case "-e":
        result.errorLog = args[++i] || "";
        break;
      case "-g":
        result.globals = args[++i] || "";
        break;
      case "-s":
        result.signal = args[++i] || "";
        break;
    }
  }

  return result;
}

async function runNginx(opts: ReturnType<typeof parseArgs>) {
  const { nginxBytes, kernelBytes, rootfsImage } = withProgramIndexFreshness(() => ({
    nginxBytes: readFileSync(resolveBinary("programs/nginx.wasm")),
    kernelBytes: readFileSync(resolveBinary("kernel.wasm")),
    rootfsImage: readFileSync(resolveBinary("programs/rootfs.kandelo-disk")),
  }));
  const prefix = resolve(opts.prefix || process.cwd());
  const launchesServer = !opts.version && !opts.test && !opts.testDump;
  const config = launchesServer ? readFileSync(resolve(prefix, opts.config), "utf8") : "";
  const guestPidFile = "/tmp/nginx-test.pid";
  let guestConfig = opts.config;
  let stagedConfig: string | undefined;

  // Extract PID file path from globals (if -g was used) and strip it
  let pidFile = "";
  let globals = opts.globals;
  const pidMatch = launchesServer ? globals.match(/pid\s+([^;]+);/) : null;
  if (pidMatch) {
    pidFile = pidMatch[1].trim();
    globals = globals.replace(/pid\s+[^;]+;/, `pid ${guestPidFile};`);
  }

  if (!pidFile) {
    const configPid = /^\s*pid\s+([^;]+);/m;
    const configPidMatch = config.match(configPid);
    if (configPidMatch) {
      pidFile = configPidMatch[1].trim();
      // The Perl driver sends a native signal to nginx.pid. Make the guest
      // write its PID in its own scratch filesystem before publishing ours.
      guestConfig = `.kandelo-${randomUUID()}.conf`;
      stagedConfig = resolve(prefix, guestConfig);
      writeFileSync(stagedConfig, config.replace(configPid, `pid ${guestPidFile};`), { flag: "wx" });
    }
  }
  if (pidFile) {
    const fixtureRoot = realpathSync(prefix);
    const parent = realpathSync(dirname(resolve(prefix, pidFile)));
    const inside = relative(fixtureRoot, parent);
    if (inside === ".." || inside.startsWith(".." + sep)) {
      throw new Error("nginx PID file must be inside its test fixture");
    }
    pidFile = resolve(prefix, pidFile);
  }

  const fixtureUid = 1000;
  const fixtureGid = 1000;
  const hostPath = opts.version ? undefined : realpathSync(prefix);
  const casesRoot = process.env.KANDELO_NGINX_TEST_CASES;
  const ownsCase = hostPath !== undefined && casesRoot !== undefined
    && dirname(hostPath) === realpathSync(casesRoot);
  const host = new NodeKernelHost({
    rootfsImage,
    // Perl supplies fixture inputs before launching nginx and reads the
    // outputs. Only guest processes write the case's live log files.
    extraMounts: hostPath === undefined ? [] : [{
      mountPoint: prefix, hostPath,
      uid: fixtureUid, gid: fixtureGid, exclusiveNativeWriters: ownsCase,
    }],
    onStdout: (_pid, bytes) => process.stdout.write(bytes),
    onStderr: (_pid, bytes) => process.stderr.write(bytes),
  });
  const argv = ["nginx", "-p", prefix + sep, "-c", guestConfig];
  if (opts.version) argv.push("-V");
  else if (opts.testDump) argv.push("-T");
  else if (opts.test) argv.push("-t");
  if (opts.errorLog) argv.push("-e", opts.errorLog);
  if (globals) argv.push("-g", globals);

  let guestPid: number | undefined;
  const stop = (signal: number) => {
    if (guestPid !== undefined) {
      void host.signalProcess(guestPid, signal).catch(error => {
        process.stderr.write(`nginx-wrapper signal failed: ${error.message}\n`);
      });
    }
  };
  const onQuit = () => stop(3);
  const onTerm = () => stop(15);
  const onInterrupt = () => stop(2);

  try {
    await host.init(Uint8Array.from(kernelBytes).buffer);
    process.on("SIGQUIT", onQuit);
    process.on("SIGTERM", onTerm);
    process.on("SIGINT", onInterrupt);
    const exit = host.spawn(Uint8Array.from(nginxBytes).buffer, argv, {
      uid: fixtureUid,
      gid: fixtureGid,
      env: ["HOME=/tmp", "PATH=/usr/local/bin:/usr/bin:/bin"],
      onStarted: async pid => { guestPid = pid; },
    });

    // The upstream driver signals this host wrapper. Publish its PID only
    // once a real nginx listener accepts a loopback connection.
    const port = Number(config.match(/listen\s+(?:[\d.]+:)?(\d+)/)?.[1]);
    if (pidFile && Number.isInteger(port) && port > 0) {
      const started = await Promise.race([
        waitForNginx(port, 4000),
        exit.then(() => false),
      ]);
      if (started) writeFileSync(pidFile, String(process.pid) + "\n", { flag: "wx" });
    }

    process.exitCode = await exit;
  } finally {
    process.off("SIGQUIT", onQuit);
    process.off("SIGTERM", onTerm);
    process.off("SIGINT", onInterrupt);
    try { await host.destroy(); }
    finally { if (stagedConfig) unlinkSync(stagedConfig); }
  }
}

async function waitForNginx(port: number, timeoutMs: number): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const ready = await new Promise<boolean>(resolveReady => {
      const socket = createConnection({ host: "127.0.0.1", port });
      const complete = (value: boolean) => {
        socket.destroy();
        resolveReady(value);
      };
      socket.once("connect", () => complete(true));
      socket.once("error", () => complete(false));
      socket.setTimeout(250, () => complete(false));
    });
    if (ready) return true;
    await new Promise(resolveDelay => setTimeout(resolveDelay, 100));
  }
  return false;
}

async function main() {
  const args = process.argv.slice(2);
  const opts = parseArgs(args);

  if (opts.signal) {
    process.stderr.write("nginx-wrapper: -s signal not supported\n");
    process.exit(1);
  }

  await runNginx(opts);
}

main().catch((err) => {
  process.stderr.write(`nginx-wrapper error: ${err.message}\n`);
  process.exit(1);
});
