import {
  cpSync,
  existsSync,
  readFileSync,
  readdirSync,
  writeFileSync,
} from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";

const NOPHAR_CRC_MASK = Buffer.from("0xffffffff", "ascii");
const NOPHAR_SIGNED_CRC_MASK = Buffer.from("(-1)      ", "ascii");

function patchNoPharFixture(sourceRoot: string): void {
  const path = join(sourceRoot, "ext/phar/tests/files/nophar.phar");
  if (!existsSync(path)) return;

  const bytes = readFileSync(path);
  if (bytes.length < 28) {
    throw new Error(
      `Unable to patch PHP no-phar fixture: truncated archive ${path}`,
    );
  }

  const signatureOffset = bytes.length - 28;
  const algorithmOffset = bytes.length - 8;
  const magicOffset = bytes.length - 4;
  const originalMaskOffset = bytes.indexOf(NOPHAR_CRC_MASK, 0);
  const hasOriginalMask =
    originalMaskOffset >= 0 && originalMaskOffset < signatureOffset;
  if (!hasOriginalMask) return;
  if (!bytes.subarray(magicOffset).equals(Buffer.from("GBMB", "ascii"))) {
    throw new Error(
      `Unable to patch PHP no-phar fixture: missing signature magic in ${path}`,
    );
  }
  if (bytes.readUInt32LE(algorithmOffset) !== 2) {
    throw new Error(
      `Unable to patch PHP no-phar fixture: expected a SHA1 signature in ${path}`,
    );
  }

  let offset = 0;
  while (offset < signatureOffset) {
    const found = bytes.indexOf(NOPHAR_CRC_MASK, offset);
    if (found < 0 || found >= signatureOffset) break;
    NOPHAR_SIGNED_CRC_MASK.copy(bytes, found);
    offset = found + NOPHAR_SIGNED_CRC_MASK.length;
  }

  createHash("sha1")
    .update(bytes.subarray(0, signatureOffset))
    .digest()
    .copy(bytes, signatureOffset);
  writeFileSync(path, bytes);
}

export function preparePhpTestFixtures(
  sourceRoot: string,
  fixtureRoot: string,
): void {
  // PHP 8.3.15's upstream SNI PHPT fixtures expired on 2026-04-02. Do not
  // fake guest time to make them pass: that would compromise Kandelo as a
  // general POSIX platform. Instead, treat this as test-fixture maintenance
  // and copy equivalent long-lived certificates into the local test tree
  // before discovery/VFS packaging.
  const fixtureDir = join(fixtureRoot, "openssl-sni-2036");
  const destDir = join(sourceRoot, "ext/openssl/tests");
  if (existsSync(fixtureDir) && existsSync(destDir)) {
    for (const entry of readdirSync(fixtureDir)) {
      if (!entry.startsWith("sni_server_") || !entry.endsWith(".pem")) continue;
      cpSync(join(fixtureDir, entry), join(destDir, entry));
    }
  }

  // The upstream no-phar fixture embeds a fixed-offset PHP stub whose
  // `0xffffffff` CRC mask is a float on wasm32. PHP 8.3 then emits E_DEPRECATED
  // before the expected fixture output. Keep the replacement byte-width
  // stable and refresh the fixture's SHA1 phar signature. This belongs in the
  // shared test-source preparation path so clean package builds, Node PHPTs,
  // and browser VFS images all exercise the same maintained fixture.
  patchNoPharFixture(sourceRoot);

  // This case tests open_basedir's FILE restriction. Use HTTP as the
  // supported non-FILE control because this libcurl build omits DICT.
  const curlProtocolFixture = join(sourceRoot, "ext/curl/tests/curl_basic_028.phpt");
  if (existsSync(curlProtocolFixture)) {
    const source = readFileSync(curlProtocolFixture, "latin1");
    const updated = source.replace(
      /(\bCURLOPT_PROTOCOLS_STR, "(?:FilE,)?)DICT(?=")/g,
      "$1HTTP",
    );
    if (updated !== source) writeFileSync(curlProtocolFixture, updated, "latin1");
  }

  // Exercise the original cURL and OpenSSL assertions over real loopback
  // connections. Leave a future upstream replacement in place.
  for (const [extension, name, original] of [
    ["curl", "bug64267.phpt", 'curl_init("http://google.com")'],
    ["curl", "bug78775.phpt", "https://self-signed.badssl.com/"],
    ["openssl", "bug65538_002.phpt", "http://www.nginx.org"],
    ["openssl", "bug79589.phpt", "https://chromedriver.storage.googleapis.com/LATEST_RELEASE"],
  ]) {
    const upstream = join(sourceRoot, "ext", extension, "tests", name);
    const local = join(fixtureRoot, extension, name);
    if (existsSync(upstream) && existsSync(local) &&
        readFileSync(upstream, "utf8").includes(original)) {
      cpSync(local, upstream);
    }
  }

  // The affinity API reports the guest's available CPUs. Use valid IDs for
  // the mask round trips and string conversion, and reach the type check even
  // when the guest exposes only one CPU.
  const affinityFixture = join(sourceRoot, "ext/pcntl/tests/pcntl_cpuaffinity.phpt");
  if (existsSync(affinityFixture)) {
    const source = readFileSync(affinityFixture, "utf8");
    const updated = source
      .replace('$mask = [0, 1];', '$mask = array_slice(pcntl_getcpuaffinity(), 0, 2);')
      .replace('pcntl_setcpuaffinity(null, ["0", "1"])', 'pcntl_setcpuaffinity(null, array_map("strval", $mask))')
      .replace('pcntl_setcpuaffinity(null, [1, array(1)])', 'pcntl_setcpuaffinity(null, [$mask[0], array(1)])');
    if (updated !== source) writeFileSync(affinityFixture, updated, "utf8");
  }

  // ls prints the inode as unsigned. PHP's signed wasm32 integer can
  // represent the same inode with its high bit set.
  const inodeFixture = join(sourceRoot, "ext/spl/tests/SplFileInfo_getInode_basic.phpt");
  if (existsSync(inodeFixture)) {
    const source = readFileSync(inodeFixture, "utf8");
    const updated = source.replace(
      "var_dump($fileInfo->getInode() == (int) $result);",
      String.raw`var_dump(preg_match('/^\s*([0-9]+)\s/', $result ?? '', $inode) === 1`
        + "\n    && sprintf('%u', $fileInfo->getInode()) === $inode[1]);",
    );
    if (updated !== source) writeFileSync(inodeFixture, updated, "utf8");
  }

  // Compare the links with their target inode even when PHP exposes a
  // high-bit wasm32 inode as a negative integer.
  const inodeLinksFixture = join(sourceRoot, "ext/standard/tests/file/fileinode_variation1.phpt");
  if (existsSync(inodeLinksFixture)) {
    const source = readFileSync(inodeLinksFixture, "utf8");
    const updated = source
      .replace(
        'fclose( fopen($file_path."/fileinode_variation1.tmp", "w") );',
        '$target = $file_path."/fileinode_variation1.tmp";\nfclose(fopen($target, "w"));\n$targetInode = fileinode($target);',
      )
      .replace(
        /var_dump\( fileinode\(\$file_path\."(\/fileinode_variation1_(?:symlink|link)\.tmp)"\) \);[^\n]*/g,
        'var_dump(is_int($targetInode) && fileinode($file_path."$1") === $targetInode);',
      )
      .replace(
        "--EXPECTF--\n*** Testing fileinode() with links ***\nint(%d)\nint(%d)",
        "--EXPECT--\n*** Testing fileinode() with links ***\nbool(true)\nbool(true)",
      );
    if (updated !== source) writeFileSync(inodeLinksFixture, updated, "utf8");
  }

  // Native mounts can report high-bit inodes as signed PHP integers. Keep
  // the access checks and match either sign for the five allowed lookups.
  const basedirInodeFixture = join(sourceRoot, "tests/security/open_basedir_fileinode.phpt");
  if (existsSync(basedirInodeFixture)) {
    const source = readFileSync(basedirInodeFixture, "utf8");
    const updated = source.replace(
      /(?:^int\(%d\)\r?\n){5}(?=\*\*\* Finished testing open_basedir configuration \[fileinode\] \*\*\*$)/m,
      (inodes) => inodes.replaceAll("%d", "%i"),
    );
    if (updated !== source) writeFileSync(basedirInodeFixture, updated, "utf8");
  }

  // stat() exposes ino_t through PHP's signed integer type. Allow either
  // sign for both inode entries while preserving the other stat assertions.
  for (const variation of [18, 19, 20]) {
    const fixture = join(sourceRoot, `ext/standard/tests/file/lstat_stat_variation${variation}.phpt`);
    if (!existsSync(fixture)) continue;
    const source = readFileSync(fixture, "utf8");
    const expected = source.indexOf("--EXPECTF--");
    if (expected < 0) continue;
    const updated = source.slice(0, expected) + source.slice(expected).replace(
      /^(  \[(?:1|"ino")\]=>\r?\n  int\()%d(\))/gm,
      "$1%i$2",
    );
    if (updated !== source) writeFileSync(fixture, updated, "utf8");
  }

  const statpageFixture = join(sourceRoot, "ext/standard/tests/file/statpage.phpt");
  if (existsSync(statpageFixture)) {
    const source = readFileSync(statpageFixture, "utf8");
    const call = "var_dump(getmyinode());";
    const result = /(--EXPECTF--\r?\nint\(%d\)\r?\n)int\(%d\)(?=\r?\nint\(%d\)\r?\nint\(%d\)\r?\nint\(%d\)\r?\nDone)/;
    if (source.includes(call) && result.test(source)) {
      const updated = source.replace(call, [
        "$inode = getmyinode();",
        "var_dump(is_int($inode) && $inode === fileinode(__FILE__));",
      ].join("\n")).replace(result, "$1bool(true)");
      writeFileSync(statpageFixture, updated, "utf8");
    }
  }

  // Socket options can be tested with the bundled HTTP server on localhost.
  const tcpNodelayFixture = join(sourceRoot, "ext/standard/tests/streams/stream_context_tcp_nodelay_fopen.phpt");
  if (existsSync(tcpNodelayFixture)) {
    const source = readFileSync(tcpNodelayFixture, "utf8");
    const updated = source
      .replace(
        "sockets\n--SKIPIF--\n<?php\nif (getenv(\"SKIP_ONLINE_TESTS\")) die(\"skip online test\");\n?>",
        "sockets\npcntl\nposix\n--INI--\nallow_url_fopen=1\n--SKIPIF--\n<?php require __DIR__ . '/../http/server.inc'; http_server_skipif(); ?>",
      )
      .replace(
        "--FILE--\n<?php\n$ctxt",
        "--FILE--\n<?php\nrequire __DIR__ . '/../http/server.inc';\n['pid' => $pid, 'uri' => $uri] = http_server([\n    \"data://text/plain,HTTP/1.1 200 OK\\r\\nContent-Length: 4\\r\\n\\r\\ntest\"\n]);\n\n$ctxt",
      )
      .replace(
        "fopen(\"http://www.php.net\", \"r\", false,  $ctxt)",
        "fopen($uri, \"r\", false, $ctxt)",
      )
      .replace(
        "var_dump(socket_get_option($socket, STREAM_IPPROTO_TCP, TCP_NODELAY) > 0);\n?>",
        "var_dump(socket_get_option($socket, STREAM_IPPROTO_TCP, TCP_NODELAY) > 0);\n\nfclose($stream);\nhttp_server_kill($pid);\n?>",
      );
    if (updated !== source) writeFileSync(tcpNodelayFixture, updated, "utf8");
  }

  // Exercise real TCP half-closes over loopback, including ENOTCONN on
  // a brand-new socket. The original public HTTP endpoint did not provide
  // a transport-independent way to test shutdown.
  const shutdownFixture = join(sourceRoot, "ext/sockets/tests/socket_shutdown.phpt");
  if (existsSync(shutdownFixture)) {
    const source = readFileSync(shutdownFixture, "utf8");
    const updated = source
      .replace(
        /--FILE--\n<\?php\n\$host = "yahoo\.com";[\s\S]*?(?=^--EXPECTF--$)/m,
        `--FILE--
<?php
$listener = socket_create(AF_INET, SOCK_STREAM, SOL_TCP);
socket_bind($listener, "127.0.0.1", 0);
socket_listen($listener);
socket_getsockname($listener, $host, $port);

foreach ([SHUT_RD, SHUT_WR, SHUT_RDWR] as $how) {
    $client = socket_create(AF_INET, SOCK_STREAM, SOL_TCP);
    socket_connect($client, $host, $port);
    $peer = socket_accept($listener);
    var_dump(socket_shutdown($client, $how));
    socket_close($client);
    socket_close($peer);
}

$client = socket_create(AF_INET, SOCK_STREAM, SOL_TCP);
var_dump(socket_shutdown($client, SHUT_RD));
var_dump(socket_last_error($client) === SOCKET_ENOTCONN);
socket_connect($client, $host, $port);
$peer = socket_accept($listener);
try {
    socket_shutdown($client, -1);
} catch (ValueError $error) {
    echo $error->getMessage(), PHP_EOL;
}
socket_close($client);
socket_close($peer);
socket_close($listener);
?>
`,
      );
    if (updated !== source) {
      writeFileSync(shutdownFixture, updated
        .replace('if (getenv("SKIP_ONLINE_TESTS")) die("skip online test");\n\n', "")
        .replace(
          "bool(false)\n\nmust be one of SHUT_RD, SHUT_WR or SHUT_RDWR",
          "bool(false)\nbool(true)\nsocket_shutdown(): Argument #2 ($mode) must be one of SHUT_RD, SHUT_WR or SHUT_RDWR",
        ), "utf8");
    }
  }

  // PostgreSQL supplies the PDO::PGSQL_TRANSACTION_* constants. Declare
  // the driver so the full PHPT inventory can check whether it is available.
  const pdoPgsqlFixture = join(sourceRoot, "ext/pdo_pgsql/tests/transations_deprecations.phpt");
  if (existsSync(pdoPgsqlFixture)) {
    const source = readFileSync(pdoPgsqlFixture, "utf8");
    const updated = source.replace(
      /(^--EXTENSIONS--(\r?\n)pdo\2)(?=--SKIPIF--\r?$)/m,
      "$1pdo_pgsql$2",
    );
    if (updated !== source) writeFileSync(pdoPgsqlFixture, updated, "utf8");
  }

  // This case inspects PDO's errorInfo after a failed lookup. Use a reserved
  // hostname for a deterministic lookup failure in both hosts.
  const pdoMysqlConnectFixture = join(sourceRoot, "ext/pdo_mysql/tests/bug_64705.phpt");
  if (existsSync(pdoMysqlConnectFixture)) {
    const source = readFileSync(pdoMysqlConnectFixture, "utf8");
    const updated = source.replace("host=DonotExistsHost;", "host=does-not-exist.invalid;");
    if (updated !== source) writeFileSync(pdoMysqlConnectFixture, updated, "utf8");
  }

  // This test expects DNS resolution to fail before FTP opens a connection.
  // A reserved name keeps that precondition independent of DNS search domains.
  const ftpConnectFixture = join(sourceRoot, "ext/ftp/tests/ftp_connect_001.phpt");
  if (existsSync(ftpConnectFixture)) {
    const source = readFileSync(ftpConnectFixture, "utf8");
    const updated = source.replaceAll("dummy-host-name", "does-not-exist.invalid");
    if (updated !== source) writeFileSync(ftpConnectFixture, updated, "utf8");
  }

  // The WSDL cache regression needs two imports of the XML namespace.
  // Resolve both to PHP's bundled schema so parsing can run offline.
  const soapDir = join(sourceRoot, "ext/soap/tests/bugs");
  const soapImports = ["bug76348.wsdl", "bug76348.xsd"].map((name) => join(soapDir, name));
  const bundledXmlSchema = join(soapDir, "xml2.xsd");
  if (existsSync(bundledXmlSchema) && soapImports.every((path) => existsSync(path))) {
    const localSchema = 'schemaLocation="xml2.xsd"';
    const resolved = soapImports.map((path) => {
      const before = readFileSync(path, "utf8");
      const after = before.replaceAll('schemaLocation="http://www.w3.org/2009/01/xml.xsd"', localSchema);
      if (after !== before) writeFileSync(path, after, "utf8");
      return after.includes(localSchema);
    });
    const soapCase = join(soapDir, "bug76348.phpt");
    if (resolved.every(Boolean) && existsSync(soapCase)) {
      const before = readFileSync(soapCase, "utf8");
      const after = before.replace(
        /^--SKIPIF--\r?\n<\?php\r?\nif \(getenv\("SKIP_ONLINE_TESTS"\)\) die\("skip online test"\);\r?\n\?>\r?\n(?=--FILE--)/m,
        "",
      );
      if (after !== before) writeFileSync(soapCase, after, "utf8");
    }
  }

  // These child interpreters start with -n to compare separate file caches.
  // Enable OPcache explicitly because the Kandelo package makes it opt-in.
  const opcacheEnvironmentFixture = join(sourceRoot, "ext/opcache/tests/gh17733.phpt");
  if (existsSync(opcacheEnvironmentFixture)) {
    const source = readFileSync(opcacheEnvironmentFixture, "utf8");
    const updated = source.replace(
      /(array_push\(\$cmd,(\r?\n))([ \t]+)'-d', 'opcache\.enable_cli=1',/,
      "$1$3'-d', 'opcache.enable=1',$2$3'-d', 'opcache.enable_cli=1',",
    );
    if (updated !== source) writeFileSync(opcacheEnvironmentFixture, updated, "utf8");
  }

  // PHP 8.3.15's FPM test fixtures need small harness-side maintenance under
  // Kandelo:
  // - ext/opcache/tests/preload_user_004.phpt calls FPM\Tester::getLogLines(),
  //   but the shipped FPM tester helper does not define that method.
  // - logreader.inc has a native three-second default that is too short for
  //   OPcache preload startup under emulation.
  // - fcgi.inc has a native five-second client read/write timeout; under
  //   wasm emulation, OPcache preload requests can legitimately take longer
  //   while still producing the correct FastCGI response.
  //
  // These changes only affect the copied PHPT fixture tree used by the
  // harness. They do not change PHP runtime behavior or Kandelo kernel
  // behavior.
  const fpmTester = join(sourceRoot, "sapi/fpm/tests/tester.inc");
  if (existsSync(fpmTester)) {
    const text = readFileSync(fpmTester, "utf8");
    if (text.includes("class Tester")) {
      const marker = "    /**\n     * Expect no log lines to be logged.\n";
      const method = `    /**\n     * Return currently available FPM log lines.\n     *\n     * @param int $timeoutSeconds Seconds to wait for the first line.\n     * @param int $timeoutMicroseconds Additional microseconds to wait for the first line.\n     *\n     * @return array\n     * @throws \\Exception\n     */\n    public function getLogLines(int $timeoutSeconds = 3, int $timeoutMicroseconds = 0): array\n    {\n        $configuredTimeout = getenv('TEST_FPM_LOG_TIMEOUT_SECONDS');\n        if ($configuredTimeout !== false && is_numeric($configuredTimeout)) {\n            $timeoutSeconds = max($timeoutSeconds, (int) $configuredTimeout);\n        }\n\n        $lines = [];\n        $line = $this->logReader->getLine($timeoutSeconds, $timeoutMicroseconds);\n        while ($line !== null) {\n            if ($line !== '') {\n                $lines[] = $line;\n            }\n            $line = $this->logReader->getLine(timeoutSeconds: 0, timeoutMicroseconds: 1000);\n        }\n\n        return $lines;\n    }\n\n`;
      let next = text;
      if (text.includes("function getLogLines(")) {
        const start = text.indexOf("    /**\n     * Return currently available FPM log lines.");
        const end = text.indexOf(marker, start);
        if (start < 0 || end <= start) {
          throw new Error(
            `Unable to update PHP FPM tester fixture: getLogLines block not found in ${fpmTester}`,
          );
        }
        next = text.slice(0, start) + method + text.slice(end);
      } else {
        if (!text.includes(marker)) {
          throw new Error(
            `Unable to patch PHP FPM tester fixture: marker not found in ${fpmTester}`,
          );
        }
        next = text.replace(marker, method + marker);
      }
      if (!next.includes("TEST_FPM_CHECK_CONNECTION_ATTEMPTS")) {
        const from = `    ) {\n        $i = 0;\n        do {`;
        const to = `    ) {\n        $configuredAttempts = getenv('TEST_FPM_CHECK_CONNECTION_ATTEMPTS');\n        if ($configuredAttempts !== false && is_numeric($configuredAttempts)) {\n            $attempts = max($attempts, (int) $configuredAttempts);\n        }\n\n        $i = 0;\n        do {`;
        if (!next.includes(from)) {
          throw new Error(
            `Unable to patch PHP FPM tester fixture: checkConnection marker not found in ${fpmTester}`,
          );
        }
        next = next.replace(from, to);
      }
      if (!next.includes("$cmd .= ' --allow-to-run-as-root';")) {
        const from = `$cmd           = self::findExecutable() . " -n $configTestArg -y $configFile 2>&1";`;
        const to = `$cmd           = self::findExecutable() . " -n $configTestArg -y $configFile";\n        if (getenv('TEST_FPM_RUN_AS_ROOT')) {\n            $cmd .= ' --allow-to-run-as-root';\n        }\n        $cmd .= " 2>&1";`;
        if (!next.includes(from)) {
          throw new Error(
            `Unable to patch PHP FPM tester fixture: testConfig command marker not found in ${fpmTester}`,
          );
        }
        next = next.replace(from, to);
      }
      if (!next.includes("file_exists($extensionDir . '/' . $extension . '.so')")) {
        const from = `            foreach ($extensions as $extension) {\n                $cmd[] = '-dextension=' . $extension;\n            }`;
        const to = `            foreach ($extensions as $extension) {\n                if (file_exists($extensionDir . '/' . $extension . '.so')) {\n                    $cmd[] = '-dextension=' . $extension;\n                }\n            }`;
        if (!next.includes(from)) {
          throw new Error(
            `Unable to patch PHP FPM tester fixture: extension loading marker not found in ${fpmTester}`,
          );
        }
        next = next.replace(from, to);
      }
      if (next !== text) writeFileSync(fpmTester, next, "utf8");
    }
  }

  const fpmLogReader = join(sourceRoot, "sapi/fpm/tests/logreader.inc");
  if (existsSync(fpmLogReader)) {
    const text = readFileSync(fpmLogReader, "utf8");
    if (!text.includes("TEST_FPM_LOG_TIMEOUT_SECONDS")) {
      const from = `if (is_null($timeoutSeconds) && is_null($timeoutMicroseconds)) {\n            $timeoutSeconds      = 3;\n            $timeoutMicroseconds = 0;\n        }`;
      const to = `if (is_null($timeoutSeconds) && is_null($timeoutMicroseconds)) {\n            $configuredTimeout = getenv('TEST_FPM_LOG_TIMEOUT_SECONDS');\n            $timeoutSeconds = $configuredTimeout !== false && is_numeric($configuredTimeout)\n                ? max(3, (int) $configuredTimeout)\n                : 3;\n            $timeoutMicroseconds = 0;\n        }`;
      if (!text.includes(from)) {
        throw new Error(
          `Unable to patch PHP FPM logreader fixture: marker not found in ${fpmLogReader}`,
        );
      }
      writeFileSync(fpmLogReader, text.replace(from, to), "utf8");
    }
  }

  const fpmFcgi = join(sourceRoot, "sapi/fpm/tests/fcgi.inc");
  if (existsSync(fpmFcgi)) {
    const text = readFileSync(fpmFcgi, "utf8");
    if (!text.includes("TEST_FPM_READ_WRITE_TIMEOUT_MS")) {
      const from = `        $this->transport = $transport;\n    }`;
      const to = `        $this->transport = $transport;\n\n        $configuredTimeout = getenv('TEST_FPM_READ_WRITE_TIMEOUT_MS');\n        if ($configuredTimeout !== false && is_numeric($configuredTimeout)) {\n            $this->_readWriteTimeout = max($this->_readWriteTimeout, (int) $configuredTimeout);\n        }\n    }`;
      if (!text.includes(from)) {
        throw new Error(
          `Unable to patch PHP FPM FastCGI fixture: constructor marker not found in ${fpmFcgi}`,
        );
      }
      writeFileSync(fpmFcgi, text.replace(from, to), "utf8");
    }
  }

  const fpmIpv4Fallback = join(sourceRoot, "sapi/fpm/tests/socket-ipv4-fallback.phpt");
  if (existsSync(fpmIpv4Fallback)) {
    const text = readFileSync(fpmIpv4Fallback, "utf8");
    const from = "Address already in use \\(\\d+\\)";
    const to = "Address (?:already )?in use \\(\\d+\\)";
    if (text.includes(from) && !text.includes(to)) {
      // musl's strerror(EADDRINUSE) is "Address in use" while glibc's is
      // "Address already in use". Both describe the same POSIX errno, so make
      // this fixture regex libc-portable rather than changing Kandelo/libc
      // message strings to match one C library.
      writeFileSync(fpmIpv4Fallback, text.replace(from, to), "utf8");
    }
  }

  const mysqliFakeServer = join(sourceRoot, "ext/mysqli/tests/fake_server.inc");
  if (existsSync(mysqliFakeServer)) {
    const text = readFileSync(mysqliFakeServer, "utf8");
    if (!text.includes("MYSQLI_FAKE_SERVER_DRAIN_IDLE_MS")) {
      const from = `    public function read($bytes_len = 1024)
    {
        // wait 20ms to fill the buffer
        usleep(20000);
        $data = fread($this->conn, $bytes_len);
        if ($data) {
            fprintf(STDERR, "[*] Received: %s\\n", bin2hex($data));
        }
    }`;
      const to = `    public function read($bytes_len = 1024)
    {
        // wait 20ms to fill the buffer
        usleep(20000);
        $data = fread($this->conn, $bytes_len);

        if ($data && $bytes_len > 1024) {
            // Large reads in this fake MySQL server are used to drain the
            // connection tail after the client reacts to a crafted packet.
            // fread() on a POSIX stream may return as soon as any bytes are
            // available; it is not required to wait for later client writes to
            // coalesce into the same TCP segment. Native php-src runs usually
            // see the final COM_STMT_CLOSE and COM_QUIT together after the
            // fixed sleep above, but the browser host can schedule the guest
            // peer more slowly. Keep draining for a short idle window and print
            // one Received line so the fixture remains semantically identical
            // without relying on transport coalescing.
            $idleMs = getenv('MYSQLI_FAKE_SERVER_DRAIN_IDLE_MS');
            $idleMs = $idleMs !== false && is_numeric($idleMs) ? max(0, (int) $idleMs) : 250;
            $deadline = microtime(true) + ($idleMs / 1000);
            $wasBlocking = stream_get_meta_data($this->conn)['blocked'] ?? true;
            stream_set_blocking($this->conn, false);
            try {
                while (strlen($data) < $bytes_len && microtime(true) < $deadline) {
                    usleep(10000);
                    $chunk = fread($this->conn, $bytes_len - strlen($data));
                    if ($chunk !== false && $chunk !== '') {
                        $data .= $chunk;
                        $deadline = microtime(true) + ($idleMs / 1000);
                    }
                }
            } finally {
                stream_set_blocking($this->conn, $wasBlocking);
            }
        }

        if ($data) {
            fprintf(STDERR, "[*] Received: %s\\n", bin2hex($data));
        }
    }`;
      if (!text.includes(from)) {
        throw new Error(
          `Unable to patch PHP mysqli fake_server fixture: read() marker not found in ${mysqliFakeServer}`,
        );
      }
      writeFileSync(mysqliFakeServer, text.replace(from, to), "utf8");
    }
  }
}
