import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { resolveBinary } from "../src/shared/binary-resolver";
import type { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { createShellDerivedImageFilesystem } from "../../images/vfs/scripts/package-shell-vfs-build";
import { writeVfsFile } from "../../images/vfs/scripts/vfs-image-helpers";

const environment = ["HOME=/root", "USER=root", "LOGNAME=root", "PATH=/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin", "TMPDIR=/tmp", "KANDELO_PREFORK_WORKERS=1"];

async function start(image: string, initial: string, prepare?: (fs: KandeloImageFs) => void) {
  const fs = createShellDerivedImageFilesystem();
  fs.loadImage(new Uint8Array(readFileSync(resolveBinary(`programs/${image}-vfs.kandelo-disk`))));
  prepare?.(fs);
  const imageBytes = await fs.saveImage();
  let logs = "";
  const append = (_pid: number, bytes: Uint8Array) => { logs = (logs + new TextDecoder().decode(bytes)).slice(-262144); };
  const host = new NodeComputer({ maxWorkers: 24, onStdout: append, onStderr: append });
  await host.start({ from: imageBytes });
  const init = await host.spawn("/bin/sh", ["sh", "/sbin/kandelo-init", initial], { uid: 0, gid: 0, env: environment });
  void init.exit.catch(() => {});
  const command = async (script: string, uid = 0, expected = 0) => {
    const id = `family-test-${randomUUID()}`;
    const child = await internals(host).spawn("/bin/sh", ["sh", "-c", script], { uid, gid: uid, env: environment, ownedJob: { id, timeoutMs: 90000 } });
    const exitCode = await child.exit;
    let result = await internals(host).readOwnedJob(id, 0, 65536);
    await expect.poll(async () => {
      result = await internals(host).readOwnedJob(id, 0, 65536);
      return !result.expired && result.terminationObserved;
    }, { timeout: 10000 }).toBe(true);
    expect(result.expired).toBe(false);
    if (result.expired) throw new Error("Command output expired");
    expect(result.terminationObserved).toBe(true);
    await internals(host).releaseOwnedJob(id);
    const output = result.chunks.map(chunk => new TextDecoder().decode(chunk.bytes)).join("");
    expect(exitCode, `${script}\n${output}\n${logs}`).toBe(expected);
    return output;
  };
  return { host, command, init, logs: () => logs };
}

it.each([false, true])("web-stack-service-switch: switches websites and reports start failures (new target fails: %s)", async targetFails => {
  const computer = await start("web-stack", "web-php", fs => {
    if (!targetFails) {
      // Hold boot before nginx can bind, so the switch reliably overlaps STARTING.
      writeVfsFile(fs, "/etc/dinit.d/boot-gate", 'type = scripted\ncommand = /bin/sh -c "while [ ! -f /tmp/boot-gate-open ]; do sleep 1; done"\n');
      writeVfsFile(fs, "/etc/dinit.d/web-php", new TextDecoder().decode(fs.readFile("/etc/dinit.d/web-php")) + "\ndepends-on = boot-gate\n");
    }
    if (targetFails) writeVfsFile(fs, "/etc/dinit.d/web-static", "type = process\ncommand = /missing/server\nrestart = false\n");
  });
  try {
    await computer.command("while [ ! -S /run/kandelo-services/dinitctl ]; do sleep 1; done");
    if (targetFails) await computer.command("curl --fail --silent --location --cookie-jar /tmp/recovery-cookies --cookie /tmp/recovery-cookies --retry 30 --retry-connrefused --retry-delay 1 --max-time 3 --output /dev/null http://127.0.0.1:8080/", 1000);
    const before = await computer.command("kandelo-service inspect", 1000);
    expect(before).toMatch(targetFails ? /web-php\s+running\s+enabled/ : /web-php\s+starting\s+enabled/);
    const requested = await computer.command("/sbin/dinitctl -p /run/kandelo-services/dinitctl list");
    const transition = await computer.command(targetFails ? "kandelo-service start web-static" : "(sleep 5; touch /tmp/boot-gate-open) & kandelo-service start web-static; result=$?; wait; exit $result", 1000, targetFails ? 1 : 0);
    const after = await computer.command("kandelo-service inspect", 1000);
    expect(after).toMatch(targetFails ? /web-static\s+failed\s+disabled/ : /web-static\s+running\s+disabled/);
    expect(after, `${requested}\n${transition}`).toMatch(targetFails ? /web-php\s+running\s+enabled/ : /web-php\s+stopped\s+enabled/);
    expect(after.match(/\trunning\t/g)).toHaveLength(1);
    expect(await computer.command("curl --fail --silent --location --cookie-jar /tmp/recovery-cookies --cookie /tmp/recovery-cookies --retry 30 --retry-connrefused --retry-delay 1 --max-time 3 http://127.0.0.1:8080/", 1000)).toContain(targetFails ? "Kandelo SQLite demo" : "Hello from nginx");
  } finally { await computer.host.destroy(); }
}, 120000);

it("web-stack-service-switch: one image switches all five web demos and keeps its supervisor and files", async () => {
  const computer = await start("web-stack", "web-php");
  try {
    expect(await computer.command("kandelo-preview --help", 1000)).toContain("Usage: kandelo-preview");
    expect(await computer.command("kandelo-preview http://localhost:3000/", 1000, 1)).toContain("standard output must be an attached Kandelo terminal");
    await computer.command("curl --fail --silent --location --cookie-jar /tmp/adminer-cookies --cookie /tmp/adminer-cookies --retry 30 --retry-connrefused --retry-delay 1 --max-time 3 -o /tmp/first-page http://127.0.0.1:8080/ && grep -i 'Kandelo SQLite demo' /tmp/first-page >/dev/null || { cat /tmp/first-page /var/log/php-fpm.log; exit 1; }");
    await computer.command("echo kept >/home/maker/family-note; ps -A | grep '[d]init' | awk '{print $1}' >/tmp/init-before");
    const initialList = await computer.command("kandelo-service list", 1000);
    expect(initialList).toMatch(/ACTIVITY\s+STATE\s+NEXT BOOT/);
    expect(initialList).toMatch(/web-php\s+running\s+enabled/);
    expect(initialList).toMatch(/web-python\s+not-loaded\s+disabled/);
    expect(initialList.trim().split("\n")).toHaveLength(6);
    await computer.command("kandelo-service enable web-python", 1000);
    const enabledList = await computer.command("kandelo-service list", 1000);
    expect(enabledList).toMatch(/web-php\s+running\s+disabled/);
    expect(enabledList).toMatch(/web-python\s+not-loaded\s+enabled/);
    await computer.command("kandelo-service disable web-python", 1000);
    expect(await computer.command("kandelo-service list", 1000)).not.toMatch(/\senabled\b/);
    for (const [target, content] of [["web-static", "Hello from nginx"], ["web-python", "Notes"], ["web-ruby", "Todo"], ["web-redis", "What should we do next"], ["web-php", "Kandelo SQLite demo"]]) {
      await computer.command(`/usr/bin/kandelo-service start ${target}`, 1000);
      const listing = await computer.command("kandelo-service list", 1000);
      expect(listing).toMatch(new RegExp(`${target}\\s+running\\s+disabled`));
      expect(listing.match(/\brunning\b/g)).toHaveLength(1);
      await computer.command(`curl --fail --silent --location --cookie-jar /tmp/adminer-cookies --cookie /tmp/adminer-cookies --max-time 10 -o /tmp/family-page http://127.0.0.1:8080/ && grep -i '${content}' /tmp/family-page >/dev/null && /sbin/dinitctl -p /run/kandelo-services/dinitctl is-started ${target}`);
      await computer.command("test \"$(cat /home/maker/family-note)\" = kept; ps -A | grep '[d]init' | awk '{print $1}' >/tmp/init-after; cmp /tmp/init-before /tmp/init-after");
    }
    await computer.command("/usr/bin/kandelo-service stop web-php", 1000);
    expect(await computer.command("kandelo-service list", 1000)).toMatch(/web-php\s+stopped\s+disabled/);
    await computer.command("! /sbin/dinitctl -p /run/kandelo-services/dinitctl is-started web-php; /sbin/dinitctl -p /run/kandelo-services/dinitctl is-started computer");
    await computer.command("/usr/bin/kandelo-service start web-php", 65534, 1);
    await computer.command("/usr/bin/kandelo-service start ../bad", 1000, 2);
    await computer.command("kandelo-service list", 65534, 1);
    for (const invalid of ["", "list web-php", "list web-php extra", "start", "status", "nonsense web-php"]) {
      await computer.command(`kandelo-service ${invalid}`, 1000, 2);
    }
    await computer.command("mv /run/kandelo-services/dinitctl /run/kandelo-services/dinitctl.hidden");
    try {
      expect(await computer.command("kandelo-service list", 1000, 1)).not.toContain("ACTIVITY");
    } finally {
      await computer.command("mv /run/kandelo-services/dinitctl.hidden /run/kandelo-services/dinitctl");
    }
  } finally { await computer.host.destroy(); }
}, 360000);

for (const backend of ["sqlite", "mariadb"] as const) {
  it(`wordpress-family-service-switch: ${backend} switches independent sites without copying core files or losing data`, async () => {
    const computer = await start("wordpress-family", `wordpress-${backend}`);
    try {
      expect(await computer.command("kandelo-preview --help", 1000)).toContain("Usage: kandelo-preview");
      await computer.command("curl --fail --silent --show-error --retry 30 --retry-connrefused --retry-delay 1 --max-time 3 -o /tmp/wordpress-page http://127.0.0.1:8080/ && grep -i wordpress /tmp/wordpress-page >/dev/null || { cat /tmp/wordpress-page /var/log/nginx.log /var/log/php-fpm.log; exit 1; }");
      await computer.host.writeFileToVfs("/srv/www/html/backend-probe.php", new TextEncoder().encode(`<?php
require __DIR__ . '/wp-load.php';
header('Content-Type: application/json');
if (isset($_GET['value'])) update_option('kandelo_site_probe', $_GET['value']);
echo json_encode(array('backend' => defined('DB_DIR') ? 'sqlite' : 'mariadb', 'value' => get_option('kandelo_site_probe', 'unset')));
`), 0o644);
      const listing = await computer.command("kandelo-service list", 1000);
      expect(listing).toMatch(new RegExp(`wordpress-${backend}\\s+running\\s+enabled`));
      const other = backend === "sqlite" ? "mariadb" : "sqlite";
      for (const site of [backend, other]) {
        await computer.command(`/usr/bin/kandelo-service start wordpress-${site}`, 1000);
        const result = JSON.parse(await computer.command(`curl --fail --silent --max-time 30 'http://127.0.0.1:8080/backend-probe.php?value=${site}-private'`));
        expect(result).toEqual({ backend: site, value: `${site}-private` });
        await computer.command(`printf '${site}-upload' > /var/lib/wordpress-sites/${site}/wp-content/uploads/probe.txt`);
        await computer.command(`printf '${site}-pdf' > /var/lib/wordpress-sites/${site}/wp-content/uploads/probe.pdf; printf '<?php echo "must-not-run"; ?>' > /var/lib/wordpress-sites/${site}/wp-content/uploads/probe.php`);
        await computer.command(`printf '<?php echo "must-not-run"; ?>' > /var/lib/wordpress-sites/${site}/wp-content/uploads/index.php`);
      }
      for (const site of [backend, other, backend]) {
        await computer.command(`/usr/bin/kandelo-service start wordpress-${site}`, 1000);
        expect(JSON.parse(await computer.command("curl --fail --silent --max-time 30 http://127.0.0.1:8080/backend-probe.php"))).toEqual({ backend: site, value: `${site}-private` });
        expect(await computer.command("curl --fail --silent --max-time 10 http://127.0.0.1:8080/wp-content/uploads/probe.txt")).toBe(`${site}-upload`);
        expect(await computer.command("curl --fail --silent --max-time 10 http://127.0.0.1:8080/wp-content/uploads/probe.pdf")).toBe(`${site}-pdf`);
        for (const path of ["/wp-content/uploads", "/wp-content/uploads/", "/wp-content/uploads/probe.php", "/wp-content/db.php", "/wp-content/database/wordpress.db", `/wp-content/../../${site === "sqlite" ? "mariadb" : "sqlite"}/wp-content/uploads/probe.txt`]) {
          expect(await computer.command(`curl --path-as-is --silent --output /tmp/denied-body --write-out '%{http_code}' --max-time 10 'http://127.0.0.1:8080${path}'`)).toMatch(/^(400|404)$/);
        }
        const state = await computer.command("kandelo-service inspect", 1000);
        expect(state.match(/\trunning\t/g)).toHaveLength(1);
      }
      await computer.command(`/usr/bin/kandelo-service enable wordpress-${other}`, 1000);
      await computer.command("test ! -e /etc/kandelo/wordpress-backend; test ! -d /var/lib/wordpress-sites/sqlite/wp-admin; test ! -d /var/lib/wordpress-sites/mariadb/wp-admin");
    } finally { await computer.host.destroy(); }
  }, 240000);
}
