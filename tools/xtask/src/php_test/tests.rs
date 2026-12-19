use super::*;

fn write_file(path: &Path, contents: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn prepare(source: &Path, fixtures: &Path) {
    fixtures::prepare(source, fixtures).unwrap();
}

#[test]
fn keeps_native_stat_inode_values_signed_and_compares_a_script_to_its_own_inode() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dir = root.join("ext/standard/tests/file");
    let stat = dir.join("lstat_stat_variation18.phpt");
    let statpage = dir.join("statpage.phpt");
    write_file(
        &stat,
        "--FILE--\n<?php /* int(%d) */ ?>\n--EXPECTF--\n  [1]=>\n  int(%d)\n  [2]=>\n  int(%d)\n  [\"ino\"]=>\n  int(%d)\n",
    );
    write_file(
        &statpage,
        "--FILE--\n<?php var_dump(getmyinode()); ?>\n--EXPECTF--\n".to_string() + &"int(%d)\n".repeat(5) + "Done\n",
    );

    let missing = root.join("missing-fixtures");
    prepare(root, &missing);
    let stat_text = read(&stat);
    let statpage_text = read(&statpage);
    assert_eq!(
        stat_text,
        "--FILE--\n<?php /* int(%d) */ ?>\n--EXPECTF--\n  [1]=>\n  int(%i)\n  [2]=>\n  int(%d)\n  [\"ino\"]=>\n  int(%i)\n"
    );
    assert!(statpage_text.contains("is_int($inode) && $inode === fileinode(__FILE__)"));
    assert!(statpage_text
        .contains(&("--EXPECTF--\nint(%d)\nbool(true)\n".to_string() + &"int(%d)\n".repeat(3) + "Done")));
    prepare(root, &missing);
    assert_eq!(read(&stat), stat_text);
    assert_eq!(read(&statpage), statpage_text);
}

#[test]
fn allows_signed_inodes_for_permitted_lookups_while_keeping_open_basedir_denials() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let path = source.join("tests/security/open_basedir_fileinode.phpt");
    let prefix = [
        "--FILE--",
        "<?php require_once \"open_basedir.inc\"; test_open_basedir(\"fileinode\"); ?>",
        "--EXPECTF--",
        "Warning: fileinode(): open_basedir restriction in effect in %s on line %d",
        "bool(false)",
        "",
    ]
    .join("\n");
    let footer = "*** Finished testing open_basedir configuration [fileinode] ***\n";
    write_file(&path, prefix.clone() + &"int(%d)\n".repeat(5) + footer);

    let fixtures = temp.path().join("missing-fixtures");
    prepare(&source, &fixtures);
    let expected = prefix + &"int(%i)\n".repeat(5) + footer;
    assert_eq!(read(&path), expected);
    prepare(&source, &fixtures);
    assert_eq!(read(&path), expected);
}

#[test]
fn patches_and_re_signs_the_wasm32_no_phar_fixture_exactly_once() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fixture = source.join("ext/phar/tests/files/nophar.phar");
    let payload = b"prefix 0xffffffff middle 0xffffffff suffix".to_vec();
    let mut trailer = vec![0u8; 28];
    trailer[..20].copy_from_slice(&sha1::Sha1::digest(&payload));
    trailer[20..24].copy_from_slice(&2u32.to_le_bytes());
    trailer[24..].copy_from_slice(b"GBMB");
    write_file(&fixture, [payload.clone(), trailer.clone()].concat());

    let missing = temp.path().join("missing-fixtures");
    prepare(&source, &missing);
    let once = fs::read(&fixture).unwrap();
    assert_eq!(once.len(), payload.len() + trailer.len());
    assert_eq!(&once[..payload.len()], b"prefix (-1)       middle (-1)       suffix");
    let len = once.len();
    assert_eq!(u32::from_le_bytes(once[len - 8..len - 4].try_into().unwrap()), 2);
    assert_eq!(&once[len - 4..], b"GBMB");
    assert_eq!(&once[len - 28..len - 8], sha1::Sha1::digest(&once[..len - 28]).as_slice());

    prepare(&source, &missing);
    assert_eq!(fs::read(&fixture).unwrap(), once);
}

#[test]
fn keeps_both_wsdl_cache_imports_available_offline() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("source");
    let soap = source.join("ext/soap/tests/bugs");
    let run = soap.join("bug76348.phpt");
    let documents = ["bug76348.wsdl", "bug76348.xsd"].map(|name| soap.join(name));
    let remote = "<import namespace=\"http://www.w3.org/XML/1998/namespace\" schemaLocation=\"http://www.w3.org/2009/01/xml.xsd\"/>";
    let body = "--FILE--\n<?php new SoapClient('bug76348.wsdl'); ?>\n--EXPECT--\n";
    let skip = "--SKIPIF--\n<?php\nif (getenv(\"SKIP_ONLINE_TESTS\")) die(\"skip online test\");\n?>\n";
    for doc in &documents {
        write_file(doc, remote);
    }
    write_file(&run, format!("{skip}{body}"));
    prepare(&source, root);
    assert_eq!(read(&run), format!("{skip}{body}"));

    write_file(&soap.join("xml2.xsd"), "<schema/>");
    for _ in 0..2 {
        prepare(&source, root);
        for doc in &documents {
            assert_eq!(read(doc), remote.replacen("http://www.w3.org/2009/01/xml.xsd", "xml2.xsd", 1));
        }
        assert_eq!(read(&run), body);
        assert_eq!(read(&soap.join("xml2.xsd")), "<schema/>");
    }
}

#[test]
fn uses_an_available_curl_protocol_without_changing_the_file_restriction_assertion() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("source");
    let fixture = source.join("ext/curl/tests/curl_basic_028.phpt");
    let expected = [
        "--EXPECTF--",
        "Warning: curl_setopt(): The FILE protocol cannot be activated when an open_basedir is set in %s on line %d",
        "bool(false)",
        "bool(true)",
        "bool(true)",
        "",
    ]
    .join("\n");
    write_file(
        &fixture,
        [
            "--FILE--",
            "var_dump(curl_setopt($ch, CURLOPT_PROTOCOLS_STR, \"FilE,DICT\"));",
            "var_dump(curl_setopt($ch, CURLOPT_PROTOCOLS_STR, \"DICT\"));",
            "var_dump(curl_setopt($ch, CURLOPT_REDIR_PROTOCOLS_STR, \"HTTP\"));",
            &expected,
        ]
        .join("\n"),
    );

    prepare(&source, root);
    let once = read(&fixture);
    assert!(once.contains("CURLOPT_PROTOCOLS_STR, \"FilE,HTTP\""));
    assert!(once.contains("CURLOPT_PROTOCOLS_STR, \"HTTP\""));
    assert!(once.contains("CURLOPT_REDIR_PROTOCOLS_STR, \"HTTP\""));
    assert!(once.ends_with(&expected));
    prepare(&source, root);
    assert_eq!(read(&fixture), once);
}

#[test]
fn edits_the_curl_protocol_fixture_as_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fixture = source.join("ext/curl/tests/curl_basic_028.phpt");
    let mut original = b"\xe9 CURLOPT_PROTOCOLS_STR, \"DICT\" \xff".to_vec();
    write_file(&fixture, &original);
    prepare(&source, temp.path());
    original.splice(26..30, b"HTTP".iter().copied());
    assert_eq!(fs::read(&fixture).unwrap(), original);
}

#[test]
fn installs_loopback_curl_and_openssl_fixtures_only_over_their_matching_remote_cases() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fixtures = temp.path().join("fixtures");
    let cases = [
        ("openssl", "bug65538_002.phpt", "'cafile' => 'http://www.nginx.org'", "reject a loopback HTTP CA"),
        (
            "openssl",
            "bug79589.phpt",
            "'https://chromedriver.storage.googleapis.com/LATEST_RELEASE'",
            "read to loopback transport EOF",
        ),
        (
            "curl",
            "bug78775.phpt",
            "'https://self-signed.badssl.com/'",
            "reject a loopback certificate and reuse a separate TLS stream",
        ),
    ];
    for (extension, name, original, replacement) in cases {
        let upstream = source.join("ext").join(extension).join("tests").join(name);
        write_file(&fixtures.join(extension).join(name), replacement);
        write_file(&upstream, "a future upstream fixture");

        prepare(&source, &fixtures);
        assert_eq!(read(&upstream), "a future upstream fixture");

        write_file(&upstream, original);
        prepare(&source, &fixtures);
        assert_eq!(read(&upstream), replacement);

        prepare(&source, &fixtures);
        assert_eq!(read(&upstream), replacement);
    }
}

#[test]
fn uses_available_cpus_for_affinity_fixtures_without_changing_their_assertions() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fixture = source.join("ext/pcntl/tests/pcntl_cpuaffinity.phpt");
    let expected = "--EXPECTF--\nbool(true)\narray(0) {\n}\n";
    write_file(
        &fixture,
        [
            "--FILE--",
            "$mask = [0, 1];",
            "var_dump(pcntl_setcpuaffinity(null, [\"0\", \"1\"]));",
            "pcntl_setcpuaffinity(null, [1, array(1)]);",
            "var_dump(array_diff($mask, pcntl_getcpuaffinity()));",
            expected,
        ]
        .join("\n"),
    );

    prepare(&source, temp.path());
    let once = read(&fixture);
    assert!(once.contains("array_slice(pcntl_getcpuaffinity(), 0, 2)"));
    assert!(once.contains("array_map(\"strval\", $mask)"));
    assert!(once.contains("[$mask[0], array(1)]"));
    assert!(once.contains("array_diff($mask, pcntl_getcpuaffinity())"));
    assert!(once.ends_with(expected));
    prepare(&source, temp.path());
    assert_eq!(read(&fixture), once);
}

#[test]
fn compares_the_unsigned_inode_text_without_narrowing_it_to_a_php_integer() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fixture = source.join("ext/spl/tests/SplFileInfo_getInode_basic.phpt");
    let expected = "\n--EXPECT--\nbool(true)\n";
    write_file(&fixture, format!("--FILE--\nvar_dump($fileInfo->getInode() == (int) $result);{expected}"));

    prepare(&source, temp.path());
    let updated = read(&fixture);
    assert!(updated.contains(r"preg_match('/^\s*([0-9]+)\s/', $result ?? '', $inode)"));
    assert!(updated.contains("sprintf('%u', $fileInfo->getInode()) === $inode[1]"));
    assert!(updated.ends_with(expected));
    prepare(&source, temp.path());
    assert_eq!(read(&fixture), updated);
}

#[test]
fn checks_that_both_php_links_report_the_target_inode() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fixture = source.join("ext/standard/tests/file/fileinode_variation1.phpt");
    write_file(
        &fixture,
        [
            "--FILE--",
            "fclose( fopen($file_path.\"/fileinode_variation1.tmp\", \"w\") );",
            "var_dump( fileinode($file_path.\"/fileinode_variation1_symlink.tmp\") ); //expected true",
            "var_dump( fileinode($file_path.\"/fileinode_variation1_link.tmp\") );  // expected: true",
            "--EXPECTF--",
            "*** Testing fileinode() with links ***",
            "int(%d)",
            "int(%d)",
            "",
        ]
        .join("\n"),
    );

    prepare(&source, temp.path());
    let updated = read(&fixture);
    assert!(updated.contains("$targetInode = fileinode($target);"));
    for link in ["symlink", "link"] {
        assert!(updated.contains(&format!(
            "var_dump(is_int($targetInode) && fileinode($file_path.\"/fileinode_variation1_{link}.tmp\") === $targetInode);"
        )));
    }
    assert!(updated.contains("--EXPECT--\n*** Testing fileinode() with links ***\nbool(true)\nbool(true)\n"));
    prepare(&source, temp.path());
    assert_eq!(read(&fixture), updated);
}

#[test]
fn declares_the_postgresql_driver_required_for_pdo_transaction_constants() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fixture = source.join("ext/pdo_pgsql/tests/transations_deprecations.phpt");
    let body = [
        "--SKIPIF--",
        "<?php /* platform check */ ?>",
        "--FILE--",
        "<?php var_dump(PDO::PGSQL_TRANSACTION_IDLE); ?>",
        "--EXPECTF--",
        "Deprecated: Constant PDO::PGSQL_TRANSACTION_IDLE is deprecated since 8.5 in %s on line %d",
        "int(0)",
        "",
    ]
    .join("\n");
    write_file(&fixture, format!("--EXTENSIONS--\npdo\n{body}"));

    prepare(&source, temp.path());
    let updated = read(&fixture);
    assert_eq!(updated, format!("--EXTENSIONS--\npdo\npdo_pgsql\n{body}"));
    prepare(&source, temp.path());
    assert_eq!(read(&fixture), updated);
}

#[test]
fn keeps_the_postgresql_driver_line_breaks_consistent() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fixture = source.join("ext/pdo_pgsql/tests/transations_deprecations.phpt");
    // Mixed line breaks did not match the original backreference.
    write_file(&fixture, "--EXTENSIONS--\r\npdo\n--SKIPIF--\n");
    prepare(&source, temp.path());
    assert_eq!(read(&fixture), "--EXTENSIONS--\r\npdo\n--SKIPIF--\n");
    write_file(&fixture, "--EXTENSIONS--\r\npdo\r\n--SKIPIF--\r\n");
    prepare(&source, temp.path());
    assert_eq!(read(&fixture), "--EXTENSIONS--\r\npdo\r\npdo_pgsql\r\n--SKIPIF--\r\n");
}

#[test]
fn uses_a_reserved_dns_name_for_the_pdo_connection_failure_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fixture = source.join("ext/pdo_mysql/tests/bug_64705.phpt");
    let body = [
        "--FILE--",
        "$dsn = 'mysql:host=DonotExistsHost;dbname=test';",
        "var_dump(!empty($e->errorInfo) && is_array($e->errorInfo));",
        "--EXPECT--",
        "bool(true)",
        "",
    ]
    .join("\n");
    write_file(&fixture, &body);

    prepare(&source, temp.path());
    let updated = read(&fixture);
    assert_eq!(updated, body.replacen("host=DonotExistsHost;", "host=does-not-exist.invalid;", 1));
    prepare(&source, temp.path());
    assert_eq!(read(&fixture), updated);
}

#[test]
fn uses_the_same_reserved_hostname_in_the_ftp_lookup_and_warning() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let fixture = root.join("ext/ftp/tests/ftp_connect_001.phpt");
    let original = [
        "--FILE--",
        "<?php var_dump(ftp_connect('dummy-host-name', 21, 5)); ?>",
        "--EXPECTF--",
        "Warning: ftp_connect(): php_network_getaddresses: getaddrinfo for dummy-host-name failed: %s in %s on line %d",
        "bool(false)",
        "",
    ]
    .join("\n");
    write_file(&fixture, &original);

    let missing = root.join("missing-fixtures");
    prepare(root, &missing);
    let updated = read(&fixture);
    assert_eq!(updated, original.replace("dummy-host-name", "does-not-exist.invalid"));
    prepare(root, &missing);
    assert_eq!(read(&fixture), updated);
}

#[test]
fn enables_opcache_in_subprocesses_that_compare_file_cache_environments() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fixture = source.join("ext/opcache/tests/gh17733.phpt");
    let child_command = [
        "    array_push($cmd,",
        "        '-d', 'opcache.enable_cli=1',",
        "        '-d', 'opcache.file_cache_only=1',",
        "        '-d', 'disable_functions=' . $disable_functions,",
        "        $script,",
        "    );",
    ]
    .join("\n");
    let expected = "\n--EXPECT--\nv1\nint(1)\nv1\nint(1)\n";
    let original = format!("--FILE--\n{child_command}{expected}");
    write_file(&fixture, &original);

    prepare(&source, temp.path());
    let updated = read(&fixture);
    assert_eq!(
        updated,
        original.replacen("    array_push($cmd,\n", "    array_push($cmd,\n        '-d', 'opcache.enable=1',\n", 1)
    );
    prepare(&source, temp.path());
    assert_eq!(read(&fixture), updated);
}

#[test]
fn applies_non_openssl_maintenance_once_when_sni_fixtures_are_absent() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let fake_server = source.join("ext/mysqli/tests/fake_server.inc");
    write_file(
        &fake_server,
        r#"    public function read($bytes_len = 1024)
    {
        // wait 20ms to fill the buffer
        usleep(20000);
        $data = fread($this->conn, $bytes_len);
        if ($data) {
            fprintf(STDERR, "[*] Received: %s\n", bin2hex($data));
        }
    }"#,
    );

    let missing = temp.path().join("missing-fixtures");
    prepare(&source, &missing);
    let once = read(&fake_server);
    assert!(once.contains("MYSQLI_FAKE_SERVER_DRAIN_IDLE_MS"));
    prepare(&source, &missing);
    assert_eq!(read(&fake_server), once);
}

// ---------------------------------------------------------------------------
// PHPT selection
// ---------------------------------------------------------------------------

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

/// The staged tree as sorted `path kind` lines.
fn listing(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for name in sorted_names(dir).unwrap() {
            let path = dir.join(&name);
            let rel = path.strip_prefix(root).unwrap().display().to_string();
            let metadata = fs::symlink_metadata(&path).unwrap();
            if metadata.file_type().is_symlink() {
                out.push(format!("{rel} -> {}", fs::read_link(&path).unwrap().display()));
            } else if metadata.is_dir() {
                out.push(format!("{rel}/"));
                walk(root, &path, out);
            } else {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn stages_phpt_directories_and_the_support_files_above_them() {
    let temp = tempfile::tempdir().unwrap();
    let src = temp.path().join("php-src");
    let mount = temp.path().join("phpt");
    // A PHPT directory with a nested data directory and a symlink.
    write_file(&src.join("ext/foo/tests/basic.phpt"), "--TEST--");
    write_file(&src.join("ext/foo/tests/data/input.bin"), "data");
    std::os::unix::fs::symlink("data/input.bin", src.join("ext/foo/tests/link.bin")).unwrap();
    set_mode(&src.join("ext/foo/tests/data"), 0o750).unwrap();
    write_file(&src.join("ext/foo/tests/run.sh"), "#!/bin/sh");
    set_mode(&src.join("ext/foo/tests/run.sh"), 0o755).unwrap();
    // Generated artifacts of a PHPT and build products are left out.
    write_file(&src.join("ext/foo/tests/basic.php"), "generated");
    write_file(&src.join("ext/foo/tests/basic.skip.php"), "generated");
    write_file(&src.join("ext/foo/tests/basic.clean.php"), "generated");
    write_file(&src.join("ext/foo/tests/helper.o"), "object");
    write_file(&src.join("ext/foo/tests/.nfs0001"), "stale");
    // A large same-stem directory is a leftover; a small one is a fixture.
    for i in 0..100 {
        write_file(&src.join(format!("ext/foo/tests/basic/{i}.tmp")), "x");
    }
    write_file(&src.join("ext/foo/tests/small.phpt"), "--TEST--");
    write_file(&src.join("ext/foo/tests/small/keep.txt"), "fixture");
    // Support files in a test ancestor without PHPTs of its own.
    write_file(&src.join("ext/bar/tests/common.INC"), "<?php");
    write_file(&src.join("ext/bar/tests/notes.md"), "not support");
    write_file(&src.join("ext/bar/tests/sub/case.phpt"), "--TEST--");
    write_file(&src.join("ext/bar/tests/sub/case.php"), "generated");
    // Support files outside a `tests` path are not staged.
    write_file(&src.join("ext/bar/helper.inc"), "<?php");
    // A helper fixture directory without PHPTs.
    write_file(&src.join("ext/dl_test/tests/skip.inc"), "<?php");
    // VCS and libtool state is never visited.
    write_file(&src.join("ext/baz/.libs/tests/ignored.phpt"), "--TEST--");
    write_file(&src.join("ext/baz/tests/.git/hidden.phpt"), "--TEST--");

    let count = stage_phpt_tree(&src, &mount).unwrap();
    assert_eq!(
        listing(&mount),
        [
            "ext/",
            "ext/bar/",
            "ext/bar/tests/",
            "ext/bar/tests/common.INC",
            "ext/bar/tests/sub/",
            "ext/bar/tests/sub/case.phpt",
            "ext/dl_test/",
            "ext/dl_test/tests/",
            "ext/dl_test/tests/skip.inc",
            "ext/foo/",
            "ext/foo/tests/",
            "ext/foo/tests/basic.phpt",
            "ext/foo/tests/data/",
            "ext/foo/tests/data/input.bin",
            "ext/foo/tests/link.bin -> data/input.bin",
            "ext/foo/tests/run.sh",
            "ext/foo/tests/small/",
            "ext/foo/tests/small/keep.txt",
            "ext/foo/tests/small.phpt",
        ]
    );
    assert_eq!(count, 9);
    assert_eq!(mode(&mount.join("ext/foo/tests/data")), 0o750);
    assert_eq!(mode(&mount.join("ext/foo/tests/run.sh")), 0o755);
}

#[test]
fn excludes_large_php_executables_but_keeps_small_helpers_of_the_same_name() {
    let temp = tempfile::tempdir().unwrap();
    let src = temp.path().join("php-src");
    write_file(&src.join("sapi/cli/tests/a.phpt"), "--TEST--");
    write_file(&src.join("sapi/cli/tests/php"), "#!/bin/sh");
    write_file(&src.join("sapi/fpm/tests/a.phpt"), "--TEST--");
    write_file(&src.join("sapi/fpm/tests/php-fpm"), vec![0u8; 1024 * 1024 + 1]);
    let mount = temp.path().join("phpt");
    stage_phpt_tree(&src, &mount).unwrap();
    assert!(mount.join("sapi/cli/tests/php").is_file());
    assert!(!mount.join("sapi/fpm/tests/php-fpm").exists());
}

#[test]
fn recognizes_support_files_by_extension_ignoring_ascii_case() {
    for name in ["a.inc", "b.PHP", "c.Stub", ".inc", "x.y.data", "cert.pem"] {
        assert!(is_support_file_name(name.as_bytes()), "{name}");
    }
    for name in ["inc", "a.inc.bak", "a_inc", "a.phpt", "a.md", "a.data2"] {
        assert!(!is_support_file_name(name.as_bytes()), "{name}");
    }
}

#[test]
fn copies_the_source_tree_without_vcs_or_libtool_state() {
    let temp = tempfile::tempdir().unwrap();
    let src = temp.path().join("src");
    write_file(&src.join("a/file.txt"), "a");
    write_file(&src.join(".git/HEAD"), "ref");
    write_file(&src.join("a/.deps/x"), "dep");
    write_file(&src.join("a/.libs/y"), "lib");
    set_mode(&src.join("a"), 0o700).unwrap();
    std::os::unix::fs::symlink("../a/file.txt", src.join("rel-link")).unwrap();
    let copy = temp.path().join("copy");
    copy_source_tree(&src, &copy).unwrap();
    assert_eq!(listing(&copy), ["a/", "a/file.txt", "rel-link -> ../a/file.txt"]);
    assert_eq!(mode(&copy.join("a")), 0o700);
}

#[test]
fn fingerprints_trees_by_content_mode_and_kind() {
    let temp = tempfile::tempdir().unwrap();
    let tree = temp.path().join("tree");
    write_file(&tree.join("b.txt"), "b");
    write_file(&tree.join("a.txt"), "a");
    write_file(&tree.join(".git/HEAD"), "ignored");
    let digest = |path: Option<&Path>| {
        let mut hash = Sha256::new();
        hash_input_path(&mut hash, "label", path).unwrap();
        crate::util::hex(&hash.finalize())
    };
    let first = digest(Some(&tree));
    write_file(&tree.join(".git/HEAD"), "changed");
    assert_eq!(digest(Some(&tree)), first);
    set_mode(&tree.join("a.txt"), 0o600).unwrap();
    assert_ne!(digest(Some(&tree)), first);
    assert_eq!(digest(None), digest(Some(&temp.path().join("absent"))));
}

#[test]
fn formats_timestamps_like_javascript_to_iso_string() {
    assert_eq!(iso_timestamp(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso_timestamp(1_798_000_000_123), "2026-12-23T04:26:40.123Z");
    assert_eq!(iso_timestamp(951_782_400_000), "2000-02-29T00:00:00.000Z");
}

#[test]
fn rejects_maximum_sizes_that_are_not_non_negative_safe_integers() {
    assert_eq!(parse_maximum_bytes("0").unwrap(), 0);
    assert_eq!(parse_maximum_bytes("9007199254740991").unwrap(), MAX_SAFE_INTEGER);
    for value in ["", "-1", "+5", "1.5", "9007199254740992", "abc"] {
        assert!(parse_maximum_bytes(value).is_err(), "{value}");
    }
}
