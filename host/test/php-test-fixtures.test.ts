import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { preparePhpTestFixtures } from "../../images/vfs/scripts/php-test-fixtures";
import { resolvePhpTestRuntime } from "../../scripts/php-test-runtime";

describe("preparePhpTestFixtures", () => {
  it("keeps native stat inode values signed and compares a script to its own inode", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-native-inode-test-"));
    try {
      const dir = join(root, "ext/standard/tests/file");
      mkdirSync(dir, { recursive: true });
      const stat = join(dir, "lstat_stat_variation18.phpt");
      const statpage = join(dir, "statpage.phpt");
      writeFileSync(stat, '--FILE--\n<?php /* int(%d) */ ?>\n--EXPECTF--\n  [1]=>\n  int(%d)\n  [2]=>\n  int(%d)\n  ["ino"]=>\n  int(%d)\n');
      writeFileSync(statpage, "--FILE--\n<?php var_dump(getmyinode()); ?>\n--EXPECTF--\n" + "int(%d)\n".repeat(5) + "Done\n");

      preparePhpTestFixtures(root, join(root, "missing-fixtures"));
      const statText = readFileSync(stat, "utf8");
      const statpageText = readFileSync(statpage, "utf8");
      expect(statText).toBe('--FILE--\n<?php /* int(%d) */ ?>\n--EXPECTF--\n  [1]=>\n  int(%i)\n  [2]=>\n  int(%d)\n  ["ino"]=>\n  int(%i)\n');
      expect(statpageText).toContain("is_int($inode) && $inode === fileinode(__FILE__)");
      expect(statpageText).toContain("--EXPECTF--\nint(%d)\nbool(true)\n" + "int(%d)\n".repeat(3) + "Done");
      preparePhpTestFixtures(root, join(root, "missing-fixtures"));
      expect(readFileSync(stat, "utf8")).toBe(statText);
      expect(readFileSync(statpage, "utf8")).toBe(statpageText);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("allows signed inodes for permitted lookups while keeping open_basedir denials", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-basedir-test-"));
    try {
      const sourceRoot = join(root, "source");
      const fixtureDir = join(sourceRoot, "tests/security");
      const path = join(fixtureDir, "open_basedir_fileinode.phpt");
      mkdirSync(fixtureDir, { recursive: true });
      const prefix = [
        "--FILE--",
        '<?php require_once "open_basedir.inc"; test_open_basedir("fileinode"); ?>',
        "--EXPECTF--",
        "Warning: fileinode(): open_basedir restriction in effect in %s on line %d",
        "bool(false)",
        "",
      ].join("\n");
      const footer = "*** Finished testing open_basedir configuration [fileinode] ***\n";
      writeFileSync(path, prefix + "int(%d)\n".repeat(5) + footer, "utf8");

      const fixtureRoot = join(root, "missing-fixtures");
      preparePhpTestFixtures(sourceRoot, fixtureRoot);
      const expected = prefix + "int(%i)\n".repeat(5) + footer;
      expect(readFileSync(path, "utf8")).toBe(expected);

      preparePhpTestFixtures(sourceRoot, fixtureRoot);
      expect(readFileSync(path, "utf8")).toBe(expected);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("patches and re-signs the wasm32 no-phar fixture exactly once", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-phar-test-"));
    try {
      const sourceRoot = join(root, "source");
      const fixtureDir = join(sourceRoot, "ext/phar/tests/files");
      const fixture = join(fixtureDir, "nophar.phar");
      mkdirSync(fixtureDir, { recursive: true });

      const payload = Buffer.from(
        "prefix 0xffffffff middle 0xffffffff suffix",
        "ascii",
      );
      const trailer = Buffer.alloc(28);
      createHash("sha1").update(payload).digest().copy(trailer, 0);
      trailer.writeUInt32LE(2, 20);
      trailer.write("GBMB", 24, "ascii");
      writeFileSync(fixture, Buffer.concat([payload, trailer]));

      preparePhpTestFixtures(sourceRoot, join(root, "missing-fixtures"));
      const once = readFileSync(fixture);
      expect(once.length).toBe(payload.length + trailer.length);
      expect(once.toString("ascii", 0, payload.length)).toBe(
        "prefix (-1)       middle (-1)       suffix",
      );
      expect(once.readUInt32LE(once.length - 8)).toBe(2);
      expect(once.subarray(once.length - 4).toString("ascii")).toBe("GBMB");
      expect(once.subarray(once.length - 28, once.length - 8)).toEqual(
        createHash("sha1")
          .update(once.subarray(0, once.length - 28))
          .digest(),
      );

      preparePhpTestFixtures(sourceRoot, join(root, "missing-fixtures"));
      expect(readFileSync(fixture)).toEqual(once);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("keeps both WSDL cache imports available offline", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-soap-test-"));
    try {
      const sourceRoot = join(root, "source");
      const soapDir = join(sourceRoot, "ext/soap/tests/bugs");
      const run = join(soapDir, "bug76348.phpt");
      const documents = ["bug76348.wsdl", "bug76348.xsd"].map((name) => join(soapDir, name));
      const remote = '<import namespace="http://www.w3.org/XML/1998/namespace" schemaLocation="http://www.w3.org/2009/01/xml.xsd"/>';
      const body = "--FILE--\n<?php new SoapClient('bug76348.wsdl'); ?>\n--EXPECT--\n";
      const skip = '--SKIPIF--\n<?php\nif (getenv("SKIP_ONLINE_TESTS")) die("skip online test");\n?>\n';
      mkdirSync(soapDir, { recursive: true });
      for (const doc of documents) writeFileSync(doc, remote);
      writeFileSync(run, skip + body);
      preparePhpTestFixtures(sourceRoot, root);
      expect(readFileSync(run, "utf8")).toBe(skip + body);

      writeFileSync(join(soapDir, "xml2.xsd"), "<schema/>");
      for (let runCount = 0; runCount < 2; runCount++) {
        preparePhpTestFixtures(sourceRoot, root);
        for (const doc of documents) {
          expect(readFileSync(doc, "utf8")).toBe(remote.replace("http://www.w3.org/2009/01/xml.xsd", "xml2.xsd"));
        }
        expect(readFileSync(run, "utf8")).toBe(body);
        expect(readFileSync(join(soapDir, "xml2.xsd"), "utf8")).toBe("<schema/>");
      }
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("uses an available cURL protocol without changing the FILE restriction assertion", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-curl-test-"));
    try {
      const sourceRoot = join(root, "source");
      const curlDir = join(sourceRoot, "ext/curl/tests");
      const fixture = join(curlDir, "curl_basic_028.phpt");
      const expected = [
        "--EXPECTF--",
        "Warning: curl_setopt(): The FILE protocol cannot be activated when an open_basedir is set in %s on line %d",
        "bool(false)",
        "bool(true)",
        "bool(true)",
        "",
      ].join("\n");
      mkdirSync(curlDir, { recursive: true });
      writeFileSync(
        fixture,
        [
          "--FILE--",
          'var_dump(curl_setopt($ch, CURLOPT_PROTOCOLS_STR, "FilE,DICT"));',
          'var_dump(curl_setopt($ch, CURLOPT_PROTOCOLS_STR, "DICT"));',
          'var_dump(curl_setopt($ch, CURLOPT_REDIR_PROTOCOLS_STR, "HTTP"));',
          expected,
        ].join("\n"),
      );

      preparePhpTestFixtures(sourceRoot, root);
      const once = readFileSync(fixture, "utf8");
      expect(once).toContain('CURLOPT_PROTOCOLS_STR, "FilE,HTTP"');
      expect(once).toContain('CURLOPT_PROTOCOLS_STR, "HTTP"');
      expect(once).toContain('CURLOPT_REDIR_PROTOCOLS_STR, "HTTP"');
      expect(once.endsWith(expected)).toBe(true);

      preparePhpTestFixtures(sourceRoot, root);
      expect(readFileSync(fixture, "utf8")).toBe(once);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("installs loopback cURL and OpenSSL fixtures only over their matching remote cases", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-openssl-test-"));
    try {
      const sourceRoot = join(root, "source");
      const fixtureRoot = join(root, "fixtures");
      const cases = [
        ["openssl", "bug65538_002.phpt", "'cafile' => 'http://www.nginx.org'", "reject a loopback HTTP CA"],
        ["openssl", "bug79589.phpt", "'https://chromedriver.storage.googleapis.com/LATEST_RELEASE'", "read to loopback transport EOF"],
        ["curl", "bug78775.phpt", "'https://self-signed.badssl.com/'", "reject a loopback certificate and reuse a separate TLS stream"],
      ];
      for (const [extension, name, original, replacement] of cases) {
        const upstream = join(sourceRoot, "ext", extension, "tests");
        const local = join(fixtureRoot, extension);
        mkdirSync(upstream, { recursive: true });
        mkdirSync(local, { recursive: true });
        writeFileSync(join(local, name), replacement);
        writeFileSync(join(upstream, name), "a future upstream fixture");

        preparePhpTestFixtures(sourceRoot, fixtureRoot);
        expect(readFileSync(join(upstream, name), "utf8")).toBe("a future upstream fixture");

        writeFileSync(join(upstream, name), original);
        preparePhpTestFixtures(sourceRoot, fixtureRoot);
        expect(readFileSync(join(upstream, name), "utf8")).toBe(replacement);

        preparePhpTestFixtures(sourceRoot, fixtureRoot);
        expect(readFileSync(join(upstream, name), "utf8")).toBe(replacement);
      }
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("uses available CPUs for affinity fixtures without changing their assertions", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-affinity-test-"));
    try {
      const sourceRoot = join(root, "source");
      const fixtureDir = join(sourceRoot, "ext/pcntl/tests");
      const fixture = join(fixtureDir, "pcntl_cpuaffinity.phpt");
      const expected = "--EXPECTF--\nbool(true)\narray(0) {\n}\n";
      mkdirSync(fixtureDir, { recursive: true });
      writeFileSync(fixture, [
        "--FILE--",
        "$mask = [0, 1];",
        'var_dump(pcntl_setcpuaffinity(null, ["0", "1"]));',
        "pcntl_setcpuaffinity(null, [1, array(1)]);",
        "var_dump(array_diff($mask, pcntl_getcpuaffinity()));",
        expected,
      ].join("\n"));

      preparePhpTestFixtures(sourceRoot, root);
      const once = readFileSync(fixture, "utf8");
      expect(once).toContain("array_slice(pcntl_getcpuaffinity(), 0, 2)");
      expect(once).toContain('array_map("strval", $mask)');
      expect(once).toContain("[$mask[0], array(1)]");
      expect(once).toContain("array_diff($mask, pcntl_getcpuaffinity())");
      expect(once.endsWith(expected)).toBe(true);

      preparePhpTestFixtures(sourceRoot, root);
      expect(readFileSync(fixture, "utf8")).toBe(once);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("compares the unsigned inode text without narrowing it to a PHP integer", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-inode-test-"));
    try {
      const sourceRoot = join(root, "source");
      const fixtureDir = join(sourceRoot, "ext/spl/tests");
      const fixture = join(fixtureDir, "SplFileInfo_getInode_basic.phpt");
      const expected = "\n--EXPECT--\nbool(true)\n";
      mkdirSync(fixtureDir, { recursive: true });
      writeFileSync(
        fixture,
        "--FILE--\nvar_dump($fileInfo->getInode() == (int) $result);" + expected,
      );

      preparePhpTestFixtures(sourceRoot, root);
      const updated = readFileSync(fixture, "utf8");
      expect(updated).toContain(String.raw`preg_match('/^\s*([0-9]+)\s/', $result ?? '', $inode)`);
      expect(updated).toContain("sprintf('%u', $fileInfo->getInode()) === $inode[1]");
      expect(updated.endsWith(expected)).toBe(true);

      preparePhpTestFixtures(sourceRoot, root);
      expect(readFileSync(fixture, "utf8")).toBe(updated);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("checks that both PHP links report the target inode", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-inode-links-test-"));
    try {
      const sourceRoot = join(root, "source");
      const fixtureDir = join(sourceRoot, "ext/standard/tests/file");
      const fixture = join(fixtureDir, "fileinode_variation1.phpt");
      mkdirSync(fixtureDir, { recursive: true });
      writeFileSync(fixture, [
        "--FILE--",
        'fclose( fopen($file_path."/fileinode_variation1.tmp", "w") );',
        'var_dump( fileinode($file_path."/fileinode_variation1_symlink.tmp") ); //expected true',
        'var_dump( fileinode($file_path."/fileinode_variation1_link.tmp") );  // expected: true',
        "--EXPECTF--",
        "*** Testing fileinode() with links ***",
        "int(%d)",
        "int(%d)",
        "",
      ].join("\n"));

      preparePhpTestFixtures(sourceRoot, root);
      const updated = readFileSync(fixture, "utf8");
      expect(updated).toContain("$targetInode = fileinode($target);");
      for (const link of ["symlink", "link"]) {
        expect(updated).toContain(
          `var_dump(is_int($targetInode) && fileinode($file_path."/fileinode_variation1_${link}.tmp") === $targetInode);`,
        );
      }
      expect(updated).toContain("--EXPECT--\n*** Testing fileinode() with links ***\nbool(true)\nbool(true)\n");

      preparePhpTestFixtures(sourceRoot, root);
      expect(readFileSync(fixture, "utf8")).toBe(updated);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("declares the PostgreSQL driver required for PDO transaction constants", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-pdo-pgsql-test-"));
    try {
      const sourceRoot = join(root, "source");
      const fixtureDir = join(sourceRoot, "ext/pdo_pgsql/tests");
      const fixture = join(fixtureDir, "transations_deprecations.phpt");
      mkdirSync(fixtureDir, { recursive: true });
      const testBody = [
        "--SKIPIF--",
        "<?php /* platform check */ ?>",
        "--FILE--",
        "<?php var_dump(PDO::PGSQL_TRANSACTION_IDLE); ?>",
        "--EXPECTF--",
        "Deprecated: Constant PDO::PGSQL_TRANSACTION_IDLE is deprecated since 8.5 in %s on line %d",
        "int(0)",
        "",
      ].join("\n");
      writeFileSync(fixture, "--EXTENSIONS--\npdo\n" + testBody);

      preparePhpTestFixtures(sourceRoot, root);
      const updated = readFileSync(fixture, "utf8");
      expect(updated).toBe("--EXTENSIONS--\npdo\npdo_pgsql\n" + testBody);

      preparePhpTestFixtures(sourceRoot, root);
      expect(readFileSync(fixture, "utf8")).toBe(updated);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("uses a reserved DNS name for the PDO connection failure fixture", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-pdo-mysql-test-"));
    try {
      const sourceRoot = join(root, "source");
      const fixtureDir = join(sourceRoot, "ext/pdo_mysql/tests");
      const fixture = join(fixtureDir, "bug_64705.phpt");
      mkdirSync(fixtureDir, { recursive: true });
      const testBody = [
        "--FILE--",
        "$dsn = 'mysql:host=DonotExistsHost;dbname=test';",
        "var_dump(!empty($e->errorInfo) && is_array($e->errorInfo));",
        "--EXPECT--",
        "bool(true)",
        "",
      ].join("\n");
      writeFileSync(fixture, testBody);

      preparePhpTestFixtures(sourceRoot, root);
      const updated = readFileSync(fixture, "utf8");
      expect(updated).toBe(testBody.replace(
        "host=DonotExistsHost;",
        "host=does-not-exist.invalid;",
      ));

      preparePhpTestFixtures(sourceRoot, root);
      expect(readFileSync(fixture, "utf8")).toBe(updated);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("uses the same reserved hostname in the FTP lookup and warning", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-ftp-test-"));
    try {
      const fixtureDir = join(root, "ext/ftp/tests");
      const fixture = join(fixtureDir, "ftp_connect_001.phpt");
      mkdirSync(fixtureDir, { recursive: true });
      const original = [
        "--FILE--",
        "<?php var_dump(ftp_connect('dummy-host-name', 21, 5)); ?>",
        "--EXPECTF--",
        "Warning: ftp_connect(): php_network_getaddresses: getaddrinfo for dummy-host-name failed: %s in %s on line %d",
        "bool(false)",
        "",
      ].join("\n");
      writeFileSync(fixture, original);

      preparePhpTestFixtures(root, join(root, "missing-fixtures"));
      const updated = readFileSync(fixture, "utf8");
      expect(updated).toBe(original.replaceAll("dummy-host-name", "does-not-exist.invalid"));

      preparePhpTestFixtures(root, join(root, "missing-fixtures"));
      expect(readFileSync(fixture, "utf8")).toBe(updated);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("enables OPcache in subprocesses that compare file-cache environments", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-opcache-test-"));
    try {
      const sourceRoot = join(root, "source");
      const fixtureDir = join(sourceRoot, "ext/opcache/tests");
      const fixture = join(fixtureDir, "gh17733.phpt");
      mkdirSync(fixtureDir, { recursive: true });
      const childCommand = [
        "    array_push($cmd,",
        "        '-d', 'opcache.enable_cli=1',",
        "        '-d', 'opcache.file_cache_only=1',",
        "        '-d', 'disable_functions=' . $disable_functions,",
        "        $script,",
        "    );",
      ].join("\n");
      const expected = "\n--EXPECT--\nv1\nint(1)\nv1\nint(1)\n";
      const source = "--FILE--\n" + childCommand + expected;
      writeFileSync(fixture, source);

      preparePhpTestFixtures(sourceRoot, root);
      const updated = readFileSync(fixture, "utf8");
      expect(updated).toBe(source.replace(
        "    array_push($cmd,\n",
        "    array_push($cmd,\n        '-d', 'opcache.enable=1',\n",
      ));

      preparePhpTestFixtures(sourceRoot, root);
      expect(readFileSync(fixture, "utf8")).toBe(updated);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("applies non-OpenSSL maintenance once when SNI fixtures are absent", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-fixtures-test-"));
    try {
      const mysqliDir = join(root, "source/ext/mysqli/tests");
      const fakeServer = join(mysqliDir, "fake_server.inc");
      mkdirSync(mysqliDir, { recursive: true });
      writeFileSync(
        fakeServer,
        `    public function read($bytes_len = 1024)
    {
        // wait 20ms to fill the buffer
        usleep(20000);
        $data = fread($this->conn, $bytes_len);
        if ($data) {
            fprintf(STDERR, "[*] Received: %s\\n", bin2hex($data));
        }
    }`,
      );

      const sourceRoot = join(root, "source");
      const missingFixtureRoot = join(root, "missing-fixtures");
      preparePhpTestFixtures(sourceRoot, missingFixtureRoot);
      const once = readFileSync(fakeServer, "utf8");
      expect(once).toContain("MYSQLI_FAKE_SERVER_DRAIN_IDLE_MS");

      preparePhpTestFixtures(sourceRoot, missingFixtureRoot);
      expect(readFileSync(fakeServer, "utf8")).toBe(once);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("resolvePhpTestRuntime", () => {
  it("uses the explicit executable's packaged extensions and FPM with explicit directory overrides", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-php-test-runtime-"));
    try {
      const selected = join(root, "selected");
      const overrides = join(root, "overrides");
      mkdirSync(selected);
      mkdirSync(overrides);
      for (const file of ["php.wasm", "php-fpm.wasm", "zip.so", "curl.so"]) {
        writeFileSync(join(selected, file), "selected package");
      }
      writeFileSync(join(overrides, "zip.so"), "explicit side module");

      // No registry or xtask is available beneath this root. An explicit
      // package must be enough to resolve its executable and sibling modules.
      const runtime = resolvePhpTestRuntime(root, {
        PHP_WASM: join(selected, "php.wasm"),
        PHP_EXTENSION_DIR: overrides,
      });
      expect(runtime.phpPath).toBe(join(selected, "php.wasm"));
      expect(runtime.phpFpmPath).toBe(join(selected, "php-fpm.wasm"));
      expect(runtime.extensions.get("curl")).toBe(join(selected, "curl.so"));
      expect(runtime.extensions.get("zip")).toBe(join(overrides, "zip.so"));
      expect(runtime.icuData).toBeUndefined();
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});
