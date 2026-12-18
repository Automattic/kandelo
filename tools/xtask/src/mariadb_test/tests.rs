use super::*;

fn write_file(path: &Path, contents: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

/// A minimal mysql-test tree with the files every stage needs.
struct Source {
    _temp: tempfile::TempDir,
    root: PathBuf,
    stage: PathBuf,
}

fn mariadb_source() -> Source {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    write_file(&root.join("main/selected.test"), "selected");
    write_file(&root.join("main/other.test"), "other");
    write_file(&root.join("main/helper.inc"), "sibling include");
    write_file(&root.join("main/fixture.sql"), "sibling SQL");
    write_file(&root.join("main/README"), "not a test");
    write_file(&root.join("include/helper.inc"), "include");
    write_file(&root.join("include/have_debug.inc"), "# Upstream suite.pm checks the server build\n");
    for name in ["kill_mysqld.inc", "shutdown_mysqld.inc", "start_mysqld.inc"] {
        write_file(&root.join("include").join(name), "--write_line restart mysql.expect\n");
    }
    write_file(&root.join("include/have_stat_tables.inc"), "--echo check for statistics tables\n");
    write_file(&root.join("include/have_stat_tables.opt"), "--use-stat-tables='complementary'\n");
    write_file(&root.join("include/default_mysqld.cnf"), "[mysqld]\nuse_stat_tables=preferably\n");
    write_file(&root.join("std_data/fixture.dat"), "fixture");
    for entry in manifest_entries("fixtures").unwrap() {
        if text_field(&entry, "kind") == Some("node") && text_field(&entry, "type") == Some("f") {
            if let Some(source) = text_field(&entry, "artifactSrc") {
                write_file(&root.join(source), "required fixture");
            }
        }
    }
    let stage = root.join("staged");
    Source { _temp: temp, root, stage }
}

fn stage(source: &Source, selection: Selection) -> Result<usize, String> {
    stage_test_sources(&TestLayout::read().unwrap(), &source.root, &source.stage, &selection)
}

fn curated(names: &[&str]) -> Selection {
    Selection::Curated(names.iter().map(|name| name.to_string()).collect())
}

#[test]
fn uses_a_reserved_dump_hostname_and_preserves_the_fixture_bytes() {
    let legacy_prefix = [0xc4, 0x0a];
    let options = [
        r"--replace_regex /mariadb-dump\.exe/mariadb-dump/ /'unknownhost' \(.*\)/'unknownhost'/",
        "--error 2",
        "--exec $MYSQL_DUMP -hunknownhost --dump-slave nulldb 2>&1",
        "",
    ]
    .join("\n");
    let input = [&legacy_prefix[..], options.as_bytes()].concat();
    let result = fixtures::use_deterministic_dump_dns_fixture(&input).unwrap();
    assert_eq!(result[..2], legacy_prefix);
    let text = String::from_utf8(result[2..].to_vec()).unwrap();
    assert!(text.contains("-hunknownhost.invalid --dump-slave"));
    assert!(text.contains(r"/'unknownhost\.invalid' \(.*\)/'unknownhost'/"));
    assert!(text.contains("--error 2"));
}

#[test]
fn keeps_the_artifact_and_browser_runner_on_one_curated_selection() {
    let runner = read(&crate::repo_root().join("scripts/run-browser-mariadb-tests.sh"));
    let names = curated_test_names(&TestLayout::read().unwrap()).unwrap();
    assert!(names.iter().any(|name| name == "bad_frm_crash_5029"));
    assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), names.len());
    assert!(runner.contains("mariadb-test curated-names"));
}

#[test]
fn copies_every_curated_test_and_both_required_fixture_trees() {
    let source = mariadb_source();
    assert_eq!(stage(&source, curated(&["selected"])), Ok(1));

    let staged = &source.stage;
    assert_eq!(read(&staged.join("main/selected.test")), "selected");
    assert!(!staged.join("main/other.test").exists());
    assert!(!staged.join("main/helper.inc").exists());
    assert_eq!(read(&staged.join("include/helper.inc")), "include");
    assert_eq!(read(&staged.join("std_data/fixture.dat")), "fixture");
    assert_eq!(read(&staged.join("suite/binlog/include/binlog_xa_prepare_connection.inc")), "required fixture");
}

#[test]
fn delegates_guest_server_control_to_the_stock_runner() {
    let source = mariadb_source();
    stage(&source, curated(&["selected"])).unwrap();

    for name in ["kill_mysqld.inc", "shutdown_mysqld.inc", "start_mysqld.inc"] {
        let search_path = Path::new("include").join(name);
        assert_eq!(
            read(&source.stage.join(&search_path)),
            "--skip Requires mysql-test-run server supervision\n--write_line restart mysql.expect\n"
        );
        assert_eq!(read(&source.root.join(&search_path)), "--write_line restart mysql.expect\n");
    }
}

#[test]
fn keeps_the_upstream_debug_build_requirement_in_the_packaged_fixture() {
    let source = mariadb_source();
    stage(&source, curated(&["selected"])).unwrap();

    let original = read(&source.root.join("include/have_debug.inc"));
    let staged = read(&source.stage.join("include/have_debug.inc"));
    assert!(staged.starts_with(&original));
    assert!(staged.contains("information_schema.GLOBAL_VARIABLES WHERE VARIABLE_NAME = 'DEBUG_DBUG'"));
    assert!(staged.contains("--skip Requires debug build"));
    assert!(!original.contains("--skip"));
}

#[test]
fn applies_the_upstream_statistics_option_and_restores_the_configured_server_default_between_cases() {
    let source = mariadb_source();
    stage(&source, curated(&["selected"])).unwrap();

    let staged_include = read(&source.stage.join("include/have_stat_tables.inc"));
    assert!(staged_include.starts_with("--echo check for statistics tables"));
    assert!(staged_include.contains("SET GLOBAL use_stat_tables = 'complementary';"));
    assert!(staged_include.contains("SET SESSION use_stat_tables = 'complementary';"));
    assert_eq!(
        read(&source.stage.join("include/kandelo-reset-stat-tables.inc")),
        "SET GLOBAL use_stat_tables = 'preferably';\n"
    );
    assert_eq!(read(&source.root.join("include/have_stat_tables.inc")), "--echo check for statistics tables\n");
}

#[test]
fn copies_all_tests_and_their_sibling_fixtures_in_all_tests_mode() {
    let source = mariadb_source();
    assert_eq!(stage(&source, Selection::All), Ok(2));

    let staged = &source.stage;
    assert_eq!(read(&staged.join("main/selected.test")), "selected");
    assert_eq!(read(&staged.join("main/other.test")), "other");
    assert_eq!(read(&staged.join("main/helper.inc")), "sibling include");
    assert_eq!(read(&staged.join("main/fixture.sql")), "sibling SQL");
    assert!(!staged.join("main/README").exists());
}

#[test]
fn compares_the_mysql_user_explain_plan_independently_of_bootstrap_accounts() {
    let source = mariadb_source();
    let query = "EXPLAIN UPDATE v1, mysql.user SET v1.a = v1.a + 1;";
    let unrelated = "1\tSIMPLE\tt1\tALL\tNULL\tNULL\tNULL\tNULL\t3\t";
    let heading = "id\tselect_type\ttable\ttype\tpossible_keys\tkey\tkey_len\tref\trows\tExtra";
    let test = source.root.join("main/explain_non_select.test");
    let expected = source.root.join("main/explain_non_select.result");
    write_file(&test, format!("{query}\nDROP TABLE t1;\n"));
    write_file(
        &expected,
        [
            unrelated,
            query,
            heading,
            "1\tSIMPLE\tt1\tALL\tNULL\tNULL\tNULL\tNULL\t2\t",
            "1\tSIMPLE\tglobal_priv\tindex\tNULL\tPRIMARY\t420\tNULL\t5\tUsing index",
            "",
        ]
        .join("\n"),
    );

    stage(&source, Selection::All).unwrap();
    assert_eq!(read(&test), format!("{query}\nDROP TABLE t1;\n"));
    assert!(read(&source.stage.join("main/explain_non_select.test"))
        .contains(&format!("--replace_column 9 #\n{query}\nDROP TABLE t1;\n")));
    assert_eq!(
        String::from_utf8(read_test_result(&expected).unwrap()).unwrap(),
        [
            unrelated,
            query,
            heading,
            "1\tSIMPLE\tt1\tALL\tNULL\tNULL\tNULL\tNULL\t#\t",
            "1\tSIMPLE\tglobal_priv\tindex\tNULL\tPRIMARY\t420\tNULL\t#\tUsing index",
            "",
        ]
        .join("\n")
    );
}

#[test]
fn normalizes_estimates_only_for_the_hostname_dependent_selectivity_query() {
    let source = mariadb_source();
    let query = "EXPLAIN\nSELECT * FROM t1 AS a NATURAL JOIN t1 AS b;";
    let heading = "id\tselect_type\ttable\ttype\tpossible_keys\tkey\tkey_len\tref\trows\tExtra";
    let a = "1\tSIMPLE\ta\tALL\tNULL\tNULL\tNULL\tNULL\t";
    let b = "1\tSIMPLE\tb\thash_ALL\tNULL\t#hash#$hj\t612\ttest.a.Host\t";
    let expected = source.root.join("main/selectivity_no_engine.result");
    let next = "\nDROP TABLE t1,t2,t3;\n";
    write_file(&source.root.join("main/selectivity_no_engine.test"), format!("{query}{next}"));
    write_file(&expected, format!("{query}\n{heading}\n{a}5\tUsing where\n{b}5\tUsing join buffer{next}"));

    stage(&source, Selection::All).unwrap();
    assert!(read(&source.stage.join("main/selectivity_no_engine.test"))
        .contains(&format!("--replace_column 9 #\n{query}{next}")));
    assert_eq!(
        String::from_utf8(read_test_result(&expected).unwrap()).unwrap(),
        format!("{query}\n{heading}\n{a}#\tUsing where\n{b}#\tUsing join buffer{next}")
    );
}

#[test]
fn checks_both_dump_streams_with_the_original_exit_expectation() {
    let source = mariadb_source();
    let command = "--exec $MYSQL_DUMP --compact --master-data=2 test";
    let fixture = "main/mysqldump-no-binlog.test";
    let dump_position = "--replace_regex /MASTER_LOG_POS=[0-9]+/XX/";
    let executable_name = "--replace_result mariadb-dump.exe mariadb-dump";
    let original = format!("{dump_position}\n{executable_name}\n--error 2\n{command} 2>&1\n");
    write_file(&source.root.join(fixture), &original);

    stage(&source, Selection::All).unwrap();
    let staged = read(&source.stage.join(fixture));
    let prefix = "$MYSQLTEST_VARDIR/mysqldump-no-binlog";
    assert!(staged.contains(&format!("--error 2\n{command} > \"{prefix}.stdout\" 2> \"{prefix}.stderr\"\n")));
    assert!(staged.contains(&format!("{executable_name}\n--cat_file {prefix}.stderr\n")));
    assert!(staged.contains(&format!("{dump_position}\n--cat_file {prefix}.stdout\n")));
    assert!(staged.contains(&format!("--remove_file {prefix}.stderr\n--remove_file {prefix}.stdout\n")));
    assert_eq!(read(&source.root.join(fixture)), original);
}

#[test]
fn compares_both_client_streams_and_leaves_the_exit_assertions_intact() {
    let source = mariadb_source();
    let delimiter = "--exec $MYSQL test < \"./main/mysql_delimiter.sql\"";
    let sandbox: Vec<String> = [r"select 1; \! echo foo; select 0", r"select 2; \T echo foo; select 0", r"select 3; \. echo.foo; select 0"]
        .iter()
        .map(|query| format!("--exec $MYSQL --sandbox -Ne \"{query}\""))
        .collect();
    let mut lines = vec!["--exec $MYSQL test 2>&1 < \"./main/mysql_delimiter.sql\"".to_string()];
    for command in &sandbox {
        lines.extend(["--error 1".to_string(), format!("{command} 2>&1")]);
    }
    lines.extend(["SELECT 4;".to_string(), String::new()]);
    let original = lines.join("\n");
    let fixture = source.root.join("main/mysql.test");
    write_file(&fixture, &original);

    stage(&source, Selection::All).unwrap();
    let prefix = "$MYSQLTEST_VARDIR/mysql-client";
    let capture = [
        format!("> \"{prefix}.stdout\" 2> \"{prefix}.stderr\""),
        format!("--cat_file {prefix}.stderr"),
        format!("--cat_file {prefix}.stdout"),
        format!("--remove_file {prefix}.stderr"),
        format!("--remove_file {prefix}.stdout"),
    ]
    .join("\n");
    let mut expected = vec![format!("{delimiter} {capture}")];
    for command in &sandbox {
        expected.extend(["--error 1".to_string(), format!("{command} {capture}")]);
    }
    expected.extend(["SELECT 4;".to_string(), String::new()]);
    assert_eq!(read(&source.stage.join("main/mysql.test")), expected.join("\n"));
    assert_eq!(read(&fixture), original);
}

#[test]
fn rejects_a_missing_declared_curated_test() {
    let source = mariadb_source();
    fs::remove_file(source.root.join("main/selected.test")).unwrap();

    let error = stage(&source, curated(&["selected"])).unwrap_err();
    assert!(error.contains("selected.test"), "{error}");
}

#[test]
fn rejects_a_non_regular_test_source() {
    let source = mariadb_source();
    fs::remove_file(source.root.join("main/selected.test")).unwrap();
    fs::create_dir(source.root.join("main/selected.test")).unwrap();

    let error = stage(&source, curated(&["selected"])).unwrap_err();
    assert!(error.contains("MariaDB test source entry is not a regular file"), "{error}");
}

#[test]
fn rejects_a_missing_required_fixture_tree() {
    for fixture in ["include", "std_data"] {
        let source = mariadb_source();
        fs::remove_dir_all(source.root.join(fixture)).unwrap();

        assert!(stage(&source, curated(&["selected"])).is_err(), "{fixture}");
    }
}

#[test]
fn rejects_an_empty_required_fixture_tree() {
    for fixture in ["include", "std_data"] {
        let source = mariadb_source();
        fs::remove_dir_all(source.root.join(fixture)).unwrap();
        fs::create_dir(source.root.join(fixture)).unwrap();

        let error = stage(&source, curated(&["selected"])).unwrap_err();
        assert!(error.contains("Required MariaDB test fixture tree is empty"), "{fixture}: {error}");
    }
}

#[test]
fn stages_every_result_with_estimates_replaced_only_in_the_hostname_dependent_plans() {
    let source = mariadb_source();
    let query = "EXPLAIN UPDATE v1, mysql.user SET v1.a = v1.a + 1;";
    let heading = "id\tselect_type\ttable\ttype\tpossible_keys\tkey\tkey_len\tref\trows\tExtra";
    let plan = format!(
        "{query}\n{heading}\n1\tSIMPLE\tt1\tALL\tNULL\tNULL\tNULL\tNULL\t2\t\n1\tSIMPLE\tglobal_priv\tindex\tNULL\tPRIMARY\t420\tNULL\t5\tUsing index\n"
    );
    write_file(&source.root.join("main/explain_non_select.result"), &plan);
    let legacy = [0xc4, b'\n', 0xff];
    write_file(&source.root.join("main/other.result"), legacy);

    stage_test_results(&source.root, &source.stage).unwrap();
    assert_eq!(
        read(&source.stage.join("main/explain_non_select.result")),
        plan.replace("NULL\t2\t", "NULL\t#\t").replace("NULL\t5\t", "NULL\t#\t")
    );
    assert_eq!(fs::read(source.stage.join("main/other.result")).unwrap(), legacy);
    let staged: Vec<_> = sorted_names(&source.stage.join("main")).unwrap();
    assert_eq!(staged, ["explain_non_select.result", "other.result"]);
}

#[test]
fn copies_a_stock_tree_with_its_modes_and_symlinks() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    write_file(&source.join("main/run.sh"), "#!/bin/sh\n");
    fs::set_permissions(source.join("main/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(source.join("main"), fs::Permissions::from_mode(0o750)).unwrap();
    std::os::unix::fs::symlink("main", source.join("t")).unwrap();

    let destination = temp.path().join("copy");
    copy_tree(&source, &destination).unwrap();
    let mode = |path: &Path| fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&destination.join("main")), 0o750);
    assert_eq!(mode(&destination.join("main/run.sh")), 0o755);
    assert_eq!(fs::read_link(destination.join("t")).unwrap(), Path::new("main"));
}
