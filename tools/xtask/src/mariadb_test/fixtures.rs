//! Kandelo's adjustments to pinned mysql-test fixtures.
//!
//! Each edit rewrites one exact upstream assertion and fails when that text
//! no longer appears exactly once, so a changed upstream suite is noticed
//! instead of silently shipped unadjusted. The image stager and the stock
//! mysql-test-run inputs apply them to their own copies; the pinned source
//! is never modified.
//!
//! These edits change only test fixtures. They do not change MariaDB or
//! Kandelo kernel behavior.

use std::fs;
use std::path::Path;

/// A hostname-dependent `EXPLAIN` whose row estimates vary with the
/// bootstrap accounts, and the tables of its plan rows in order.
pub(super) struct ExplainPlan {
    pub(super) test: &'static str,
    query: &'static str,
    tables: &'static [&'static str],
}

pub(super) const HOSTNAME_DEPENDENT_EXPLAIN_PLANS: [ExplainPlan; 2] = [
    ExplainPlan {
        test: "explain_non_select",
        query: "EXPLAIN UPDATE v1, mysql.user SET v1.a = v1.a + 1;",
        tables: &["t1", "global_priv"],
    },
    ExplainPlan {
        test: "selectivity_no_engine",
        query: "EXPLAIN\nSELECT * FROM t1 AS a NATURAL JOIN t1 AS b;",
        tables: &["a", "b"],
    },
];

/// The offset of the only occurrence of `needle` in `haystack`.
fn unique_offset(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let mut matches = haystack.windows(needle.len()).enumerate().filter(|(_, window)| *window == needle);
    let (first, _) = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// `text` with its first occurrence of `from` replaced by `to`.
fn replace_first(text: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    match text.windows(from.len()).position(|window| window == from) {
        Some(offset) => [&text[..offset], to, &text[offset + from.len()..]].concat(),
        None => text.to_vec(),
    }
}

/// `text` with the only occurrence of `from` replaced by `to`, or `error`.
fn replace_unique(text: &[u8], from: &str, to: &str, error: impl FnOnce() -> String) -> Result<Vec<u8>, String> {
    let offset = unique_offset(text, from.as_bytes()).ok_or_else(error)?;
    Ok([&text[..offset], to.as_bytes(), &text[offset + from.len()..]].concat())
}

/// Text as the fixtures' UTF-8 readers decode it: invalid sequences become
/// U+FFFD. `strip_bom` drops a leading byte-order mark, as `TextDecoder`
/// does and Node's `Buffer` decoding does not.
fn utf8_text(bytes: &[u8], strip_bom: bool) -> Vec<u8> {
    let bytes = match bytes.strip_prefix(b"\xEF\xBB\xBF") {
        Some(rest) if strip_bom => rest,
        _ => bytes,
    };
    String::from_utf8_lossy(bytes).into_owned().into_bytes()
}

/// Read a test source, refusing anything but a regular file (a symlink
/// included).
pub(super) fn read_regular(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("MariaDB test source entry is not a regular file: {}", path.display()));
    }
    fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))
}

/// The upstream fixture expects InnoDB to be disabled. This guest also runs
/// tests that need it, and the unattached .frm then produces a different
/// error.
pub(super) fn adjust_legacy_innodb_fixture(source: &[u8]) -> Result<Vec<u8>, String> {
    let remove_legacy_table = "remove_file $datadir/test/t1.frm;";
    let expected = ["--error ER_UNKNOWN_STORAGE_ENGINE", "show create table t1;", remove_legacy_table].join("\n");
    let assertion = [
        "let $legacy_frm_error=`SELECT IF(COUNT(*) = 1, 'ER_NO_SUCH_TABLE_IN_ENGINE', 'ER_UNKNOWN_STORAGE_ENGINE') \
         FROM information_schema.ENGINES WHERE ENGINE='InnoDB' AND SUPPORT IN ('YES', 'DEFAULT')`;",
        "--error $legacy_frm_error",
        "show create table t1;",
        remove_legacy_table,
        // Evict the InnoDB table definition before loading the Aria .frm as t1.
        "flush tables t1;",
    ]
    .join("\n");
    replace_unique(&utf8_text(source, true), &expected, &assertion, || {
        "MariaDB bad_frm_crash_5029 no longer has the expected InnoDB assertion".into()
    })
}

fn adjust_hostname_dependent_explain_fixture(source: &[u8], plan: &ExplainPlan) -> Result<Vec<u8>, String> {
    let query = format!("{}\n", plan.query);
    let portable_query = [
        "# Bootstrap accounts vary with the server hostname. Check the plan shape",
        "# and statement lifecycle independently of the estimated row counts.",
        "--replace_column 9 #",
        &query,
    ]
    .join("\n");
    replace_unique(&utf8_text(source, true), &query, &portable_query, || {
        format!("MariaDB {} no longer has the expected EXPLAIN", plan.test)
    })
}

/// Compare the dump's diagnostics and output in a fixed order.
fn adjust_dump_no_binlog_fixture(source: &[u8]) -> Result<Vec<u8>, String> {
    let command = "--exec $MYSQL_DUMP --compact --master-data=2 test";
    let dump_position = "--replace_regex /MASTER_LOG_POS=[0-9]+/XX/";
    let executable_name = "--replace_result mariadb-dump.exe mariadb-dump";
    let expected_exit = "--error 2";
    let merged = [dump_position, executable_name, expected_exit, &format!("{command} 2>&1"), ""].join("\n");
    let stdout = "$MYSQLTEST_VARDIR/mysqldump-no-binlog.stdout";
    let stderr = "$MYSQLTEST_VARDIR/mysqldump-no-binlog.stderr";
    let streams = [
        "# Compare diagnostics and dump output in a fixed order across libc implementations.",
        expected_exit,
        &format!("{command} > \"{stdout}\" 2> \"{stderr}\""),
        executable_name,
        &format!("--cat_file {stderr}"),
        dump_position,
        &format!("--cat_file {stdout}"),
        &format!("--remove_file {stderr}"),
        &format!("--remove_file {stdout}"),
        "",
    ]
    .join("\n");
    replace_unique(&utf8_text(source, true), &merged, &streams, || {
        "MariaDB mysqldump-no-binlog no longer has the expected dump command".into()
    })
}

/// Keep the expected bytes of both client streams and the preceding
/// `--error` assertion. Musl and glibc can flush a merged stdout/stderr pipe
/// in different orders. The fixture's bytes are kept as they are.
fn adjust_mysql_client_fixture(source: &[u8]) -> Result<Vec<u8>, String> {
    let mut commands = vec![(
        "--exec $MYSQL test 2>&1 < \"./main/mysql_delimiter.sql\"".to_string(),
        "--exec $MYSQL test < \"./main/mysql_delimiter.sql\"".to_string(),
    )];
    for sql in [r"select 1; \! echo foo; select 0", r"select 2; \T echo foo; select 0", r"select 3; \. echo.foo; select 0"] {
        let command = format!("--exec $MYSQL --sandbox -Ne \"{sql}\"");
        commands.push((format!("{command} 2>&1"), command));
    }
    let stdout = "$MYSQLTEST_VARDIR/mysql-client.stdout";
    let stderr = "$MYSQLTEST_VARDIR/mysql-client.stderr";
    let mut text = source.to_vec();
    for (merged, command) in commands {
        let streams = [
            &format!("{command} > \"{stdout}\" 2> \"{stderr}\""),
            &format!("--cat_file {stderr}"),
            &format!("--cat_file {stdout}"),
            &format!("--remove_file {stderr}"),
            &format!("--remove_file {stdout}"),
            "",
        ]
        .join("\n");
        text = replace_unique(&text, &format!("{merged}\n"), &streams, || {
            "MariaDB mysql no longer has an expected client command".into()
        })?;
    }
    Ok(text)
}

/// Point mysqldump's unknown-host check at a reserved name. The `.invalid`
/// suffix makes resolution fail on both the Node and browser hosts before
/// the client tries to open a MySQL connection. The fixture contains legacy
/// bytes; only the ASCII host and expected diagnostic change.
pub(super) fn use_deterministic_dump_dns_fixture(source: &[u8]) -> Result<Vec<u8>, String> {
    let host = "-hunknownhost --dump-slave";
    let diagnostic = r"/'unknownhost' \(.*\)/'unknownhost'/";
    for entry in [host, diagnostic] {
        if unique_offset(source, entry.as_bytes()).is_none() {
            return Err("MariaDB mysqldump no longer has the expected unknown host check".into());
        }
    }
    let text = replace_first(source, host.as_bytes(), b"-hunknownhost.invalid --dump-slave");
    Ok(replace_first(&text, diagnostic.as_bytes(), br"/'unknownhost\.invalid' \(.*\)/'unknownhost'/"))
}

/// A `main/` test source with the portable assertions shared by the image
/// runners and the stock suite.
pub(super) fn read_portable_main_test_source(path: &Path) -> Result<Vec<u8>, String> {
    let source = read_regular(path)?;
    let name = path.file_name().map(|name| name.as_encoded_bytes()).unwrap_or_default();
    match name {
        b"mysql.test" => adjust_mysql_client_fixture(&source),
        b"mysqldump-no-binlog.test" => adjust_dump_no_binlog_fixture(&source),
        b"mysqldump.test" => use_deterministic_dump_dns_fixture(&source),
        _ => match HOSTNAME_DEPENDENT_EXPLAIN_PLANS.iter().find(|plan| name == format!("{}.test", plan.test).as_bytes()) {
            Some(plan) => adjust_hostname_dependent_explain_fixture(&source, plan),
            None => Ok(source),
        },
    }
}

/// A `main/` expected result as the image runners compare it: the row
/// estimates of the hostname-dependent plans become `#`, matching the
/// `--replace_column 9 #` their tests gain. Other results are unchanged.
pub(super) fn read_test_result(path: &Path) -> Result<Vec<u8>, String> {
    let source = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let name = path.file_name().map(|name| name.as_encoded_bytes()).unwrap_or_default();
    let Some(plan) = HOSTNAME_DEPENDENT_EXPLAIN_PLANS.iter().find(|plan| name == format!("{}.result", plan.test).as_bytes())
    else {
        return Ok(source);
    };
    adjust_explain_result(&source, plan)
}

fn adjust_explain_result(source: &[u8], plan: &ExplainPlan) -> Result<Vec<u8>, String> {
    let text = String::from_utf8_lossy(source);
    let query = format!("{}\n", plan.query);
    let offset = unique_offset(text.as_bytes(), query.as_bytes())
        .ok_or_else(|| format!("MariaDB {} no longer has the expected EXPLAIN result", plan.test))?;
    let start = offset + query.len();
    let mut lines: Vec<String> = text[start..].split('\n').map(str::to_owned).collect();
    if lines[0].split('\t').nth(8) != Some("rows") {
        return Err(format!("MariaDB {} has an unexpected EXPLAIN result header", plan.test));
    }
    for (index, table) in plan.tables.iter().enumerate() {
        let row = index + 1;
        let mut columns: Vec<&str> = lines.get(row).map(|line| line.split('\t').collect()).unwrap_or_default();
        let estimate = columns.get(8).copied().unwrap_or_default();
        let is_estimate = estimate == "#" || (!estimate.is_empty() && estimate.bytes().all(|b| b.is_ascii_digit()));
        if columns.len() != 10 || columns[2] != *table || !is_estimate {
            return Err(format!("MariaDB {} has an unexpected plan row for {table}", plan.test));
        }
        columns[8] = "#";
        lines[row] = columns.join("\t");
    }
    Ok(format!("{}{}", &text[..start], lines.join("\n")).into_bytes())
}

/// Append mysqltest commands to an include, on a line of their own.
pub(super) fn append_mysqltest_include(path: &Path, commands: &[&str]) -> Result<(), String> {
    let source = utf8_text(&fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?, false);
    let separator: &[u8] = if source.ends_with(b"\n") { b"" } else { b"\n" };
    let text = [&source, separator, commands.join("\n").as_bytes(), b"\n"].concat();
    fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Prefix an include with a line, keeping its text.
pub(super) fn prepend_line(path: &Path, line: &str) -> Result<(), String> {
    let source = utf8_text(&fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?, false);
    let text = [line.as_bytes(), b"\n", &source].concat();
    fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

/// The statistics mode `have_stat_tables.opt` sets: its one
/// `--use-stat-tables=<mode>` option, optionally quoted.
pub(super) fn stat_tables_option(options: &str) -> Option<&str> {
    // Trim as JavaScript's String.prototype.trim does: Unicode white space and
    // the BOM, but not U+0085.
    let options = options.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}');
    let prefix = "--use-stat-tables=";
    options.get(..prefix.len()).filter(|head| head.eq_ignore_ascii_case(prefix))?;
    let value = &options[prefix.len()..];
    let mode = match value.as_bytes().first() {
        Some(&quote @ (b'\'' | b'"')) => value[1..].strip_suffix(quote as char)?,
        _ => value,
    };
    is_mode(mode).then_some(mode)
}

/// The `use_stat_tables` values of `default_mysqld.cnf`, one per line that
/// sets it.
pub(super) fn configured_stat_tables_modes(config: &str) -> Vec<&str> {
    config
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .filter_map(|line| {
            let rest = line.trim_start_matches([' ', '\t']);
            let key = rest.get(.."use_stat_tables".len()).filter(|key| key.eq_ignore_ascii_case("use_stat_tables"))?;
            let rest = rest[key.len()..].trim_start_matches([' ', '\t']).strip_prefix('=')?;
            let value = rest.trim_start_matches([' ', '\t']).trim_end_matches([' ', '\t']);
            is_mode(value).then_some(value)
        })
        .collect()
}

fn is_mode(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_')
}
