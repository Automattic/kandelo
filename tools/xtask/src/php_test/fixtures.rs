//! Test-fixture maintenance applied to a copied php-src test tree.
//!
//! Each edit is idempotent and leaves a file alone when its upstream text no
//! longer matches, so a future upstream fix stays in place. The PHPT image
//! stager and the upstream PHPT harness (`scripts/run-php-upstream-tests.ts`)
//! both run this on their own copy of php-src; it must never touch a
//! caller-supplied or cached checkout.
//!
//! These edits change only test fixtures. They do not change PHP runtime
//! behavior or Kandelo kernel behavior.

use std::fs;
use std::path::Path;

use regex::Regex;
use sha1::{Digest, Sha1};

const NOPHAR_CRC_MASK: &[u8] = b"0xffffffff";
const NOPHAR_SIGNED_CRC_MASK: &[u8] = b"(-1)      ";

/// JavaScript's multiline `^` also matches after `\r`, U+2028 and U+2029.
/// The patterns below were written for that engine; this prefix keeps them
/// matching the same lines. It consumes the terminator, so callers replace
/// only a capture group.
const LINE_START: &str = r"(?:(?m:^)|[\r\x{2028}\x{2029}])";
/// JavaScript's multiline `$`, consumed: a line terminator or the end.
const LINE_END: &str = r"(?:[\r\n\x{2028}\x{2029}]|\z)";

fn read_text(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn write(path: &Path, contents: impl AsRef<[u8]>) -> Result<(), String> {
    fs::write(path, contents).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Replace `destination` with a copy of `source` carrying the source's mode.
fn copy_file(source: &Path, destination: &Path) -> Result<(), String> {
    if fs::symlink_metadata(destination).is_ok() {
        fs::remove_file(destination)
            .map_err(|e| format!("remove {}: {e}", destination.display()))?;
    }
    fs::copy(source, destination).map_err(|e| {
        format!("copy {} to {}: {e}", source.display(), destination.display())
    })?;
    let permissions = fs::metadata(source)
        .map_err(|e| format!("stat {}: {e}", source.display()))?
        .permissions();
    fs::set_permissions(destination, permissions)
        .map_err(|e| format!("chmod {}: {e}", destination.display()))
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|error| panic!("invalid fixture pattern {pattern}: {error}"))
}

/// Rewrite `path` with `edit` when it exists and the edit changes it.
fn edit_text(path: &Path, edit: impl FnOnce(&str) -> String) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let source = read_text(path)?;
    let updated = edit(&source);
    if updated != source {
        write(path, updated)?;
    }
    Ok(())
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|position| position + from)
}

fn patch_no_phar_fixture(source_root: &Path) -> Result<(), String> {
    let path = source_root.join("ext/phar/tests/files/nophar.phar");
    if !path.exists() {
        return Ok(());
    }
    let mut bytes = fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if bytes.len() < 28 {
        return Err(format!(
            "Unable to patch PHP no-phar fixture: truncated archive {}",
            path.display()
        ));
    }
    let signature_offset = bytes.len() - 28;
    let algorithm_offset = bytes.len() - 8;
    let magic_offset = bytes.len() - 4;
    match find_bytes(&bytes, NOPHAR_CRC_MASK, 0) {
        Some(found) if found < signature_offset => {}
        _ => return Ok(()),
    }
    if &bytes[magic_offset..] != b"GBMB" {
        return Err(format!(
            "Unable to patch PHP no-phar fixture: missing signature magic in {}",
            path.display()
        ));
    }
    let algorithm = u32::from_le_bytes(bytes[algorithm_offset..algorithm_offset + 4].try_into().unwrap());
    if algorithm != 2 {
        return Err(format!(
            "Unable to patch PHP no-phar fixture: expected a SHA1 signature in {}",
            path.display()
        ));
    }
    let mut offset = 0;
    while offset < signature_offset {
        let Some(found) = find_bytes(&bytes, NOPHAR_CRC_MASK, offset) else { break };
        if found >= signature_offset {
            break;
        }
        bytes[found..found + NOPHAR_SIGNED_CRC_MASK.len()].copy_from_slice(NOPHAR_SIGNED_CRC_MASK);
        offset = found + NOPHAR_SIGNED_CRC_MASK.len();
    }
    let digest = Sha1::digest(&bytes[..signature_offset]);
    bytes[signature_offset..signature_offset + digest.len()].copy_from_slice(&digest);
    write(&path, bytes)
}

/// Apply Kandelo's PHPT fixture maintenance to the php-src tree at
/// `source_root`, taking replacement fixtures from `fixture_root`
/// (`tests/php-fixtures`).
pub(crate) fn prepare(source_root: &Path, fixture_root: &Path) -> Result<(), String> {
    // PHP 8.3.15's upstream SNI PHPT fixtures expired on 2026-04-02. Do not
    // fake guest time to make them pass: that would compromise Kandelo as a
    // general POSIX platform. Instead, treat this as test-fixture maintenance
    // and copy equivalent long-lived certificates into the local test tree
    // before discovery/VFS packaging.
    let fixture_dir = fixture_root.join("openssl-sni-2036");
    let dest_dir = source_root.join("ext/openssl/tests");
    if fixture_dir.exists() && dest_dir.exists() {
        let mut names = Vec::new();
        for entry in fs::read_dir(&fixture_dir).map_err(|e| format!("read {}: {e}", fixture_dir.display()))? {
            let entry = entry.map_err(|e| format!("read {}: {e}", fixture_dir.display()))?;
            names.push(entry.file_name());
        }
        names.sort();
        for name in names {
            let text = name.to_string_lossy();
            if !text.starts_with("sni_server_") || !text.ends_with(".pem") {
                continue;
            }
            copy_file(&fixture_dir.join(&name), &dest_dir.join(&name))?;
        }
    }

    // The upstream no-phar fixture embeds a fixed-offset PHP stub whose
    // `0xffffffff` CRC mask is a float on wasm32. PHP 8.3 then emits E_DEPRECATED
    // before the expected fixture output. Keep the replacement byte-width
    // stable and refresh the fixture's SHA1 phar signature. This belongs in the
    // shared test-source preparation path so clean package builds, Node PHPTs,
    // and browser VFS images all exercise the same maintained fixture.
    patch_no_phar_fixture(source_root)?;

    // This case tests open_basedir's FILE restriction. Use HTTP as the
    // supported non-FILE control because this libcurl build omits DICT.
    // The file is not necessarily UTF-8, so edit its bytes.
    let curl_protocol_fixture = source_root.join("ext/curl/tests/curl_basic_028.phpt");
    if curl_protocol_fixture.exists() {
        let source = fs::read(&curl_protocol_fixture)
            .map_err(|e| format!("read {}: {e}", curl_protocol_fixture.display()))?;
        let pattern = regex::bytes::Regex::new(r#"((?-u:\b)CURLOPT_PROTOCOLS_STR, "(?:FilE,)?)DICT""#)
            .expect("valid cURL protocol pattern");
        let updated = pattern.replace_all(&source, |caps: &regex::bytes::Captures| {
            let mut out = caps[1].to_vec();
            out.extend_from_slice(b"HTTP\"");
            out
        });
        if *updated != source[..] {
            write(&curl_protocol_fixture, &updated)?;
        }
    }

    // Exercise the original cURL and OpenSSL assertions over real loopback
    // connections. Leave a future upstream replacement in place.
    for (extension, name, original) in [
        ("curl", "bug64267.phpt", "curl_init(\"http://google.com\")"),
        ("curl", "bug78775.phpt", "https://self-signed.badssl.com/"),
        ("openssl", "bug65538_002.phpt", "http://www.nginx.org"),
        ("openssl", "bug79589.phpt", "https://chromedriver.storage.googleapis.com/LATEST_RELEASE"),
    ] {
        let upstream = source_root.join("ext").join(extension).join("tests").join(name);
        let local = fixture_root.join(extension).join(name);
        if upstream.exists() && local.exists() && read_text(&upstream)?.contains(original) {
            copy_file(&local, &upstream)?;
        }
    }

    // The affinity API reports the guest's available CPUs. Use valid IDs for
    // the mask round trips and string conversion, and reach the type check even
    // when the guest exposes only one CPU.
    edit_text(&source_root.join("ext/pcntl/tests/pcntl_cpuaffinity.phpt"), |source| {
        source
            .replacen("$mask = [0, 1];", "$mask = array_slice(pcntl_getcpuaffinity(), 0, 2);", 1)
            .replacen(
                "pcntl_setcpuaffinity(null, [\"0\", \"1\"])",
                "pcntl_setcpuaffinity(null, array_map(\"strval\", $mask))",
                1,
            )
            .replacen(
                "pcntl_setcpuaffinity(null, [1, array(1)])",
                "pcntl_setcpuaffinity(null, [$mask[0], array(1)])",
                1,
            )
    })?;

    // ls prints the inode as unsigned. PHP's signed wasm32 integer can
    // represent the same inode with its high bit set.
    edit_text(&source_root.join("ext/spl/tests/SplFileInfo_getInode_basic.phpt"), |source| {
        let replacement = String::from(r"var_dump(preg_match('/^\s*([0-9]+)\s/', $result ?? '', $inode) === 1")
            + "\n    && sprintf('%u', $fileInfo->getInode()) === $inode[1]);";
        source.replacen("var_dump($fileInfo->getInode() == (int) $result);", &replacement, 1)
    })?;

    // Compare the links with their target inode even when PHP exposes a
    // high-bit wasm32 inode as a negative integer.
    edit_text(&source_root.join("ext/standard/tests/file/fileinode_variation1.phpt"), |source| {
        let updated = source.replacen(
            "fclose( fopen($file_path.\"/fileinode_variation1.tmp\", \"w\") );",
            "$target = $file_path.\"/fileinode_variation1.tmp\";\nfclose(fopen($target, \"w\"));\n$targetInode = fileinode($target);",
            1,
        );
        let links = regex(
            r#"var_dump\( fileinode\(\$file_path\."(/fileinode_variation1_(?:symlink|link)\.tmp)"\) \);[^\n]*"#,
        );
        let updated = links.replace_all(&updated, |caps: &regex::Captures| {
            format!(
                "var_dump(is_int($targetInode) && fileinode($file_path.\"{}\") === $targetInode);",
                &caps[1]
            )
        });
        updated.replacen(
            "--EXPECTF--\n*** Testing fileinode() with links ***\nint(%d)\nint(%d)",
            "--EXPECT--\n*** Testing fileinode() with links ***\nbool(true)\nbool(true)",
            1,
        )
    })?;

    // Native mounts can report high-bit inodes as signed PHP integers. Keep
    // the access checks and match either sign for the five allowed lookups.
    edit_text(&source_root.join("tests/security/open_basedir_fileinode.phpt"), |source| {
        let pattern = regex(&format!(
            r"{LINE_START}((?:int\(%d\)\r?\n){{5}})\*\*\* Finished testing open_basedir configuration \[fileinode\] \*\*\*{LINE_END}"
        ));
        match pattern.captures(source) {
            Some(caps) => {
                let inodes = caps.get(1).unwrap();
                format!(
                    "{}{}{}",
                    &source[..inodes.start()],
                    inodes.as_str().replace("%d", "%i"),
                    &source[inodes.end()..]
                )
            }
            None => source.to_string(),
        }
    })?;

    // stat() exposes ino_t through PHP's signed integer type. Allow either
    // sign for both inode entries while preserving the other stat assertions.
    let stat_inode = regex(&format!(r#"({LINE_START})(  \[(?:1|"ino")\]=>\r?\n  int\()%d(\))"#));
    for variation in [18, 19, 20] {
        let fixture = source_root.join(format!("ext/standard/tests/file/lstat_stat_variation{variation}.phpt"));
        edit_text(&fixture, |source| {
            let Some(expected) = source.find("--EXPECTF--") else { return source.to_string() };
            let tail = stat_inode.replace_all(&source[expected..], "${1}${2}%i${3}");
            format!("{}{}", &source[..expected], tail)
        })?;
    }

    let statpage_fixture = source_root.join("ext/standard/tests/file/statpage.phpt");
    if statpage_fixture.exists() {
        let source = read_text(&statpage_fixture)?;
        let call = "var_dump(getmyinode());";
        let result = regex(
            r"(--EXPECTF--\r?\nint\(%d\)\r?\n)int\(%d\)(\r?\nint\(%d\)\r?\nint\(%d\)\r?\nint\(%d\)\r?\nDone)",
        );
        if source.contains(call) && result.is_match(&source) {
            let updated = source.replacen(
                call,
                "$inode = getmyinode();\nvar_dump(is_int($inode) && $inode === fileinode(__FILE__));",
                1,
            );
            let updated = result.replacen(&updated, 1, "${1}bool(true)${2}");
            write(&statpage_fixture, updated.as_bytes())?;
        }
    }

    // Socket options can be tested with the bundled HTTP server on localhost.
    edit_text(
        &source_root.join("ext/standard/tests/streams/stream_context_tcp_nodelay_fopen.phpt"),
        |source| {
            source
                .replacen(
                    "sockets\n--SKIPIF--\n<?php\nif (getenv(\"SKIP_ONLINE_TESTS\")) die(\"skip online test\");\n?>",
                    "sockets\npcntl\nposix\n--INI--\nallow_url_fopen=1\n--SKIPIF--\n<?php require __DIR__ . '/../http/server.inc'; http_server_skipif(); ?>",
                    1,
                )
                .replacen(
                    "--FILE--\n<?php\n$ctxt",
                    "--FILE--\n<?php\nrequire __DIR__ . '/../http/server.inc';\n['pid' => $pid, 'uri' => $uri] = http_server([\n    \"data://text/plain,HTTP/1.1 200 OK\\r\\nContent-Length: 4\\r\\n\\r\\ntest\"\n]);\n\n$ctxt",
                    1,
                )
                .replacen(
                    "fopen(\"http://www.php.net\", \"r\", false,  $ctxt)",
                    "fopen($uri, \"r\", false, $ctxt)",
                    1,
                )
                .replacen(
                    "var_dump(socket_get_option($socket, STREAM_IPPROTO_TCP, TCP_NODELAY) > 0);\n?>",
                    "var_dump(socket_get_option($socket, STREAM_IPPROTO_TCP, TCP_NODELAY) > 0);\n\nfclose($stream);\nhttp_server_kill($pid);\n?>",
                    1,
                )
        },
    )?;

    // Exercise real TCP half-closes over loopback, including ENOTCONN on
    // a brand-new socket. The original public HTTP endpoint did not provide
    // a transport-independent way to test shutdown.
    let shutdown_fixture = source_root.join("ext/sockets/tests/socket_shutdown.phpt");
    if shutdown_fixture.exists() {
        let source = read_text(&shutdown_fixture)?;
        // The body runs to the line that holds only `--EXPECTF--`.
        let pattern = regex(&format!(
            r#"(--FILE--\n<\?php\n\$host = "yahoo\.com";(?s:.)*?[\n\r\x{{2028}}\x{{2029}}])--EXPECTF--{LINE_END}"#
        ));
        if let Some(caps) = pattern.captures(&source) {
            let body = caps.get(1).unwrap();
            let updated = format!("{}{}{}", &source[..body.start()], SOCKET_SHUTDOWN_FILE, &source[body.end()..]);
            if updated != source {
                let updated = updated
                    .replacen("if (getenv(\"SKIP_ONLINE_TESTS\")) die(\"skip online test\");\n\n", "", 1)
                    .replacen(
                        "bool(false)\n\nmust be one of SHUT_RD, SHUT_WR or SHUT_RDWR",
                        "bool(false)\nbool(true)\nsocket_shutdown(): Argument #2 ($mode) must be one of SHUT_RD, SHUT_WR or SHUT_RDWR",
                        1,
                    );
                write(&shutdown_fixture, updated.as_bytes())?;
            }
        }
    }

    // PostgreSQL supplies the PDO::PGSQL_TRANSACTION_* constants. Declare
    // the driver so the full PHPT inventory can check whether it is available.
    edit_text(&source_root.join("ext/pdo_pgsql/tests/transations_deprecations.phpt"), |source| {
        let pattern = regex(&format!(r"{LINE_START}(--EXTENSIONS--(\r?\n)pdo(\r?\n))--SKIPIF--{LINE_END}"));
        // The two line breaks must be the same, as the original backreference
        // required.
        for caps in pattern.captures_iter(source) {
            if caps[2] == caps[3] {
                let header = caps.get(1).unwrap();
                return format!(
                    "{}pdo_pgsql{}{}",
                    &source[..header.end()],
                    &caps[2],
                    &source[header.end()..]
                );
            }
        }
        source.to_string()
    })?;

    // This case inspects PDO's errorInfo after a failed lookup. Use a reserved
    // hostname for a deterministic lookup failure in both hosts.
    edit_text(&source_root.join("ext/pdo_mysql/tests/bug_64705.phpt"), |source| {
        source.replacen("host=DonotExistsHost;", "host=does-not-exist.invalid;", 1)
    })?;

    // This test expects DNS resolution to fail before FTP opens a connection.
    // A reserved name keeps that precondition independent of DNS search domains.
    edit_text(&source_root.join("ext/ftp/tests/ftp_connect_001.phpt"), |source| {
        source.replace("dummy-host-name", "does-not-exist.invalid")
    })?;

    // The WSDL cache regression needs two imports of the XML namespace.
    // Resolve both to PHP's bundled schema so parsing can run offline.
    let soap_dir = source_root.join("ext/soap/tests/bugs");
    let soap_imports = ["bug76348.wsdl", "bug76348.xsd"].map(|name| soap_dir.join(name));
    if soap_dir.join("xml2.xsd").exists() && soap_imports.iter().all(|path| path.exists()) {
        let local_schema = "schemaLocation=\"xml2.xsd\"";
        let mut resolved = true;
        for path in &soap_imports {
            let before = read_text(path)?;
            let after = before.replace("schemaLocation=\"http://www.w3.org/2009/01/xml.xsd\"", local_schema);
            if after != before {
                write(path, after.as_bytes())?;
            }
            resolved &= after.contains(local_schema);
        }
        if resolved {
            edit_text(&soap_dir.join("bug76348.phpt"), |before| {
                let pattern = regex(&format!(
                    r#"{LINE_START}(--SKIPIF--\r?\n<\?php\r?\nif \(getenv\("SKIP_ONLINE_TESTS"\)\) die\("skip online test"\);\r?\n\?>\r?\n)--FILE--"#
                ));
                match pattern.captures(before) {
                    Some(caps) => {
                        let skip = caps.get(1).unwrap();
                        format!("{}{}", &before[..skip.start()], &before[skip.end()..])
                    }
                    None => before.to_string(),
                }
            })?;
        }
    }

    // These child interpreters start with -n to compare separate file caches.
    // Enable OPcache explicitly because the Kandelo package makes it opt-in.
    edit_text(&source_root.join("ext/opcache/tests/gh17733.phpt"), |source| {
        regex(r"(array_push\(\$cmd,(\r?\n))([ \t]+)'-d', 'opcache\.enable_cli=1',")
            .replacen(source, 1, "${1}${3}'-d', 'opcache.enable=1',${2}${3}'-d', 'opcache.enable_cli=1',")
            .into_owned()
    })?;

    // PHP 8.3.15's FPM test fixtures need small harness-side maintenance under
    // Kandelo:
    // - ext/opcache/tests/preload_user_004.phpt calls FPM\Tester::getLogLines(),
    //   but the shipped FPM tester helper does not define that method.
    // - logreader.inc has a native three-second default that is too short for
    //   OPcache preload startup under emulation.
    // - fcgi.inc has a native five-second client read/write timeout; under
    //   wasm emulation, OPcache preload requests can legitimately take longer
    //   while still producing the correct FastCGI response.
    let fpm_tester = source_root.join("sapi/fpm/tests/tester.inc");
    if fpm_tester.exists() {
        let text = read_text(&fpm_tester)?;
        if text.contains("class Tester") {
            let next = patch_fpm_tester(&text, &fpm_tester)?;
            if next != text {
                write(&fpm_tester, next.as_bytes())?;
            }
        }
    }

    let fpm_log_reader = source_root.join("sapi/fpm/tests/logreader.inc");
    if fpm_log_reader.exists() {
        let text = read_text(&fpm_log_reader)?;
        if !text.contains("TEST_FPM_LOG_TIMEOUT_SECONDS") {
            let from = "if (is_null($timeoutSeconds) && is_null($timeoutMicroseconds)) {\n            $timeoutSeconds      = 3;\n            $timeoutMicroseconds = 0;\n        }";
            let to = "if (is_null($timeoutSeconds) && is_null($timeoutMicroseconds)) {\n            $configuredTimeout = getenv('TEST_FPM_LOG_TIMEOUT_SECONDS');\n            $timeoutSeconds = $configuredTimeout !== false && is_numeric($configuredTimeout)\n                ? max(3, (int) $configuredTimeout)\n                : 3;\n            $timeoutMicroseconds = 0;\n        }";
            if !text.contains(from) {
                return Err(format!(
                    "Unable to patch PHP FPM logreader fixture: marker not found in {}",
                    fpm_log_reader.display()
                ));
            }
            write(&fpm_log_reader, text.replacen(from, to, 1).as_bytes())?;
        }
    }

    let fpm_fcgi = source_root.join("sapi/fpm/tests/fcgi.inc");
    if fpm_fcgi.exists() {
        let text = read_text(&fpm_fcgi)?;
        if !text.contains("TEST_FPM_READ_WRITE_TIMEOUT_MS") {
            let from = "        $this->transport = $transport;\n    }";
            let to = "        $this->transport = $transport;\n\n        $configuredTimeout = getenv('TEST_FPM_READ_WRITE_TIMEOUT_MS');\n        if ($configuredTimeout !== false && is_numeric($configuredTimeout)) {\n            $this->_readWriteTimeout = max($this->_readWriteTimeout, (int) $configuredTimeout);\n        }\n    }";
            if !text.contains(from) {
                return Err(format!(
                    "Unable to patch PHP FPM FastCGI fixture: constructor marker not found in {}",
                    fpm_fcgi.display()
                ));
            }
            write(&fpm_fcgi, text.replacen(from, to, 1).as_bytes())?;
        }
    }

    let fpm_ipv4_fallback = source_root.join("sapi/fpm/tests/socket-ipv4-fallback.phpt");
    if fpm_ipv4_fallback.exists() {
        let text = read_text(&fpm_ipv4_fallback)?;
        let from = "Address already in use \\(\\d+\\)";
        let to = "Address (?:already )?in use \\(\\d+\\)";
        if text.contains(from) && !text.contains(to) {
            // musl's strerror(EADDRINUSE) is "Address in use" while glibc's is
            // "Address already in use". Both describe the same POSIX errno, so make
            // this fixture regex libc-portable rather than changing Kandelo/libc
            // message strings to match one C library.
            write(&fpm_ipv4_fallback, text.replacen(from, to, 1).as_bytes())?;
        }
    }

    let mysqli_fake_server = source_root.join("ext/mysqli/tests/fake_server.inc");
    if mysqli_fake_server.exists() {
        let text = read_text(&mysqli_fake_server)?;
        if !text.contains("MYSQLI_FAKE_SERVER_DRAIN_IDLE_MS") {
            if !text.contains(MYSQLI_READ_ORIGINAL) {
                return Err(format!(
                    "Unable to patch PHP mysqli fake_server fixture: read() marker not found in {}",
                    mysqli_fake_server.display()
                ));
            }
            write(&mysqli_fake_server, text.replacen(MYSQLI_READ_ORIGINAL, MYSQLI_READ_DRAINING, 1).as_bytes())?;
        }
    }
    Ok(())
}

fn patch_fpm_tester(text: &str, path: &Path) -> Result<String, String> {
    let marker = "    /**\n     * Expect no log lines to be logged.\n";
    let method = FPM_GET_LOG_LINES;
    let mut next = if text.contains("function getLogLines(") {
        let start = text.find("    /**\n     * Return currently available FPM log lines.");
        let end = start.and_then(|start| text[start..].find(marker).map(|offset| start + offset));
        match (start, end) {
            (Some(start), Some(end)) if end > start => format!("{}{}{}", &text[..start], method, &text[end..]),
            _ => {
                return Err(format!(
                    "Unable to update PHP FPM tester fixture: getLogLines block not found in {}",
                    path.display()
                ))
            }
        }
    } else {
        if !text.contains(marker) {
            return Err(format!(
                "Unable to patch PHP FPM tester fixture: marker not found in {}",
                path.display()
            ));
        }
        text.replacen(marker, &format!("{method}{marker}"), 1)
    };
    let edits = [
        (
            "TEST_FPM_CHECK_CONNECTION_ATTEMPTS",
            "    ) {\n        $i = 0;\n        do {",
            "    ) {\n        $configuredAttempts = getenv('TEST_FPM_CHECK_CONNECTION_ATTEMPTS');\n        if ($configuredAttempts !== false && is_numeric($configuredAttempts)) {\n            $attempts = max($attempts, (int) $configuredAttempts);\n        }\n\n        $i = 0;\n        do {",
            "checkConnection marker",
        ),
        (
            "$cmd .= ' --allow-to-run-as-root';",
            "$cmd           = self::findExecutable() . \" -n $configTestArg -y $configFile 2>&1\";",
            "$cmd           = self::findExecutable() . \" -n $configTestArg -y $configFile\";\n        if (getenv('TEST_FPM_RUN_AS_ROOT')) {\n            $cmd .= ' --allow-to-run-as-root';\n        }\n        $cmd .= \" 2>&1\";",
            "testConfig command marker",
        ),
        (
            "file_exists($extensionDir . '/' . $extension . '.so')",
            "            foreach ($extensions as $extension) {\n                $cmd[] = '-dextension=' . $extension;\n            }",
            "            foreach ($extensions as $extension) {\n                if (file_exists($extensionDir . '/' . $extension . '.so')) {\n                    $cmd[] = '-dextension=' . $extension;\n                }\n            }",
            "extension loading marker",
        ),
    ];
    for (applied, from, to, what) in edits {
        if next.contains(applied) {
            continue;
        }
        if !next.contains(from) {
            return Err(format!(
                "Unable to patch PHP FPM tester fixture: {what} not found in {}",
                path.display()
            ));
        }
        next = next.replacen(from, to, 1);
    }
    Ok(next)
}

const FPM_GET_LOG_LINES: &str = "    /**\n     * Return currently available FPM log lines.\n     *\n     * @param int $timeoutSeconds Seconds to wait for the first line.\n     * @param int $timeoutMicroseconds Additional microseconds to wait for the first line.\n     *\n     * @return array\n     * @throws \\Exception\n     */\n    public function getLogLines(int $timeoutSeconds = 3, int $timeoutMicroseconds = 0): array\n    {\n        $configuredTimeout = getenv('TEST_FPM_LOG_TIMEOUT_SECONDS');\n        if ($configuredTimeout !== false && is_numeric($configuredTimeout)) {\n            $timeoutSeconds = max($timeoutSeconds, (int) $configuredTimeout);\n        }\n\n        $lines = [];\n        $line = $this->logReader->getLine($timeoutSeconds, $timeoutMicroseconds);\n        while ($line !== null) {\n            if ($line !== '') {\n                $lines[] = $line;\n            }\n            $line = $this->logReader->getLine(timeoutSeconds: 0, timeoutMicroseconds: 1000);\n        }\n\n        return $lines;\n    }\n\n";

const SOCKET_SHUTDOWN_FILE: &str = r#"--FILE--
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
"#;

const MYSQLI_READ_ORIGINAL: &str = r#"    public function read($bytes_len = 1024)
    {
        // wait 20ms to fill the buffer
        usleep(20000);
        $data = fread($this->conn, $bytes_len);
        if ($data) {
            fprintf(STDERR, "[*] Received: %s\n", bin2hex($data));
        }
    }"#;

const MYSQLI_READ_DRAINING: &str = r#"    public function read($bytes_len = 1024)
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
            fprintf(STDERR, "[*] Received: %s\n", bin2hex($data));
        }
    }"#;
