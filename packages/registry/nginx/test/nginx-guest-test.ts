/** Run one stock Test::Nginx TAP producer in a private Kandelo guest. */
import { readFileSync, realpathSync } from "node:fs";
import { basename, join } from "node:path";
import { NodeKernelHost } from "../../../../host/src/node-kernel-host";

const suiteMount = "/opt/nginx-tests";
const binaryMount = "/opt/nginx-test-bin";
const runnerUid = 1000;
const runnerGid = 1000;

function requiredPath(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`missing ${name}`);
  return realpathSync(value);
}

function readonlyMount(mountPoint: string, hostPath: string) {
  return {
    mountPoint, hostPath, readonly: true, uid: runnerUid, gid: runnerGid,
  };
}

async function main(): Promise<number> {
  const [test, ...extra] = process.argv.slice(2);
  if (!test || extra.length !== 0) {
    throw new Error("expected one upstream Nginx test path or --version");
  }
  const suite = requiredPath("KANDELO_NGINX_TEST_SUITE");
  const assets = requiredPath("KANDELO_NGINX_TEST_ASSETS");
  const version = test === "--version";
  const name = basename(test);
  if (!version && (!/^[\w-]+\.t$/.test(name)
      || realpathSync(test) !== join(suite, name))) {
    throw new Error(`expected a test from the selected upstream Nginx suite: ${test}`);
  }

  // Test::Nginx can fork clients and peer servers (including UDP helpers).
  // They all need the same guest loopback as the Nginx process.
  const host = new NodeKernelHost({
    extraMounts: [
      readonlyMount(suiteMount, suite),
      readonlyMount(binaryMount, join(assets, "bin")),
      readonlyMount("/usr/lib/perl5", join(assets, "perl-runtime", "lib", "perl5")),
    ],
    onStdout: (_pid, bytes) => process.stdout.write(bytes),
    onStderr: (_pid, bytes) => process.stderr.write(bytes),
  }, {
    offlineEgressLink: true,
  });
  try {
    await host.start({
      from: readFileSync(requiredPath("KANDELO_NGINX_ROOTFS")),
      kernel: Uint8Array.from(readFileSync(requiredPath("KANDELO_NGINX_KERNEL"))).buffer,
    });
    const env = [
      "PATH=/usr/local/bin:/usr/bin:/bin",
      "HOME=/tmp",
      "TMPDIR=/tmp",
      `TEST_NGINX_BINARY=${binaryMount}/nginx`,
    ];
    for (const [key, value] of Object.entries(process.env)) {
      if (key.startsWith("TEST_NGINX_") && key !== "TEST_NGINX_BINARY" && value !== undefined) {
        env.push(`${key}=${value}`);
      }
    }

    const command = version ? "nginx" : "perl";
    const argv = version ? [command, "-V"] : [command, join(suiteMount, name)];
    const guest = await host.spawn(join(binaryMount, command), argv, {
      uid: runnerUid, gid: runnerGid, cwd: suiteMount, env,
    });
    return await guest.exit;
  } finally {
    await host.destroy();
  }
}

main().then(code => { process.exitCode = code; }, error => {
  console.error("nginx guest test:", error);
  process.exitCode = 1;
});
