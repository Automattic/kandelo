use super::*;
use std::process::{Command, Stdio};

fn activities(declarations: &str) -> Vec<Activity> {
    parse_activities(&format!(r#"{{"version":1,"services":[{declarations}]}}"#)).unwrap()
}

fn web_php() -> Vec<Activity> {
    activities(r#"{"id":"web-php","title":"web-php","port":8080}"#)
}

fn artifact<'a>(artifacts: &'a [(String, String)], name: &str) -> &'a str {
    &artifacts
        .iter()
        .find(|(key, _)| key == name)
        .unwrap_or_else(|| panic!("no {name}"))
        .1
}

#[test]
fn image_family_supervises_a_syslog_daemon_without_letting_it_block_boot() {
    // Logging is infrastructure, not an activity: no port, no page, and it has
    // to be up before whichever activity is enabled starts talking to it.
    let files = vec![("web-php".to_owned(), with_syslog_wait("type = internal\n"))];
    let artifacts = family_artifacts(files, &web_php(), "").unwrap();

    let service = artifact(&artifacts, "syslog-service");
    assert!(service.contains("command = /usr/sbin/syslogd"));
    // -F keeps it in the foreground, which dinit needs to supervise it.
    assert!(service.contains(" -F"));
    assert!(service.contains("restart = true\n"));

    // waits-for, not depends-on: a computer whose logging failed should still
    // serve its pages.
    assert_eq!(
        artifact(&artifacts, "computer"),
        "type = internal\nrestart = false\nwaits-for = syslogd\n"
    );
    // Each activity waits for it too, not just `computer`.
    assert_eq!(
        artifact(&artifacts, "web-php"),
        "type = internal\nwaits-for = syslogd\n"
    );

    // It is not offered as something a user can switch between.
    assert_eq!(
        artifact(&artifacts, "services"),
        r#"{"version":1,"services":[{"id":"web-php","title":"web-php","port":8080}]}"#
    );
}

#[test]
fn image_family_syslog_wait_is_added_once() {
    assert_eq!(
        with_syslog_wait("type = process"),
        "type = process\nwaits-for = syslogd\n"
    );
    assert_eq!(with_syslog_wait(""), "\nwaits-for = syslogd\n");
    let waiting = "type = process\nwaits-for = syslogd\nrestart = false\n";
    assert_eq!(with_syslog_wait(waiting), waiting);
    // Another service's wait is not the logger's.
    assert_eq!(
        with_syslog_wait("waits-for = syslogd-old\n"),
        "waits-for = syslogd-old\nwaits-for = syslogd\n"
    );
}

#[test]
fn image_family_separates_current_service_state_from_boot_enablement() {
    let files = render_service_activity_files(&web_php(), "").unwrap();
    assert!(
        files
            .init
            .contains("/sbin/dinit --container -p /run/kandelo-services/dinitctl computer")
    );
    for expected in [
        "control stop --ignore-unstarted",
        "control is-started",
        r#"control start "$other" || echo"#,
        "mv /etc/kandelo/enabled-service.pending /etc/kandelo/enabled-service",
        "Unknown service activity",
        "snapshot=$(control list)",
        r#""ACTIVITY", "STATE", "NEXT BOOT""#,
        r#""not-loaded""#,
        r#""starting""#,
        r#""stopping""#,
        r#""failed""#,
        "  web-php) port=8080 ;;",
    ] {
        assert!(files.helper.contains(expected), "helper lacks {expected}");
    }
    assert!(!files.helper.contains("@@"));
    assert!(!files.init.contains("@@"));
}

#[test]
fn image_family_runs_the_preflight_before_starting_enabling_and_booting() {
    let files = render_service_activity_files(
        &activities(
            r#"{"id":"site-a","title":"A","port":8080},{"id":"site-b","title":"B","port":8081}"#,
        ),
        WORDPRESS_PREFLIGHT,
    )
    .unwrap();
    assert_eq!(files.helper.matches(WORDPRESS_PREFLIGHT).count(), 2);
    assert_eq!(files.init.matches(WORDPRESS_PREFLIGHT).count(), 2);
    assert!(
        files
            .helper
            .contains("case \"$enabled\" in site-a|site-b|-) ;;")
    );
    assert!(files.helper.contains("for other in site-a site-b; do"));
    assert!(
        files
            .init
            .contains("  site-a) port=8080 ;;\n  site-b) port=8081 ;;\n")
    );
}

#[test]
fn image_family_reports_supervisor_transitions_failure_and_unloaded_activities() {
    let files = render_service_activity_files(&web_php(), "").unwrap();
    let parser = files
        .helper
        .split(" -v enabled=\"$enabled\" '\n")
        .nth(1)
        .and_then(|rest| rest.split("\n    }'").next())
        .expect("the list parser");
    let program = format!("{parser}\n    }}");
    let awk = |computer: bool, snapshot: &str| {
        let mut command = Command::new("awk");
        if computer {
            command.args(["-v", "computer=1"]);
        }
        let mut child = command
            .args(["-v", "targets=web-php", "-v", "enabled=web-php", &program])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run awk");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{snapshot}\n").as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    for (snapshot, state) in [
        ("[[+]     ] web-php", "running"),
        ("[{s}     ] web-php", "skipped"),
        ("[[ ]<<   ] web-php", "starting"),
        ("[   >>{ }] web-php", "stopping"),
        ("[     {-}] web-php", "stopped"),
        ("[     {X}] web-php", "failed"),
        ("[[+]     ] computer", "not-loaded"),
    ] {
        let human = awk(false, snapshot);
        let row = human.lines().nth(1).unwrap_or_default();
        assert_eq!(
            row.split_whitespace().collect::<Vec<_>>(),
            ["web-php", state, "enabled"],
            "{snapshot}"
        );
        assert_eq!(
            awk(true, snapshot),
            format!("KANDELO_SERVICES\t1\nweb-php\t{state}\tenabled\n")
        );
    }
}

#[test]
fn image_family_refuses_invalid_targets_and_ports() {
    for target in [
        "../bad",
        "-shutdown",
        "bad;reboot",
        "",
        "Bad",
        &"a".repeat(65),
    ] {
        let declaration = serde_json::json!({ "id": target, "title": "t", "port": 8080 });
        let list = activities(&declaration.to_string());
        assert!(
            render_service_activity_files(&list, "").is_err(),
            "accepted {target:?}"
        );
    }
    assert!(render_service_activity_files(&activities(&"a".repeat(0)), "").is_err());
    for port in ["0", "65536", "80.5"] {
        let list = activities(&format!(r#"{{"id":"web-php","title":"t","port":{port}}}"#));
        assert!(
            render_service_activity_files(&list, "").is_err(),
            "accepted port {port}"
        );
    }
    let duplicate = activities(
        r#"{"id":"web-php","title":"a","port":1},{"id":"web-php","title":"b","port":2}"#,
    );
    assert!(render_service_activity_files(&duplicate, "").is_err());
    assert!(parse_activities(r#"{"version":2,"services":[]}"#).is_err());
}

#[test]
fn image_family_requires_a_rendered_service_for_each_activity() {
    let error = family_artifacts(Vec::new(), &web_php(), "").err().unwrap();
    assert_eq!(error, "Missing service configuration for web-php");
    let colliding = vec![
        ("web-php".to_owned(), String::new()),
        ("computer".to_owned(), String::new()),
    ];
    assert!(family_artifacts(colliding, &web_php(), "").is_err());
}

#[test]
fn image_family_keeps_the_browser_declaration_in_the_catalog() {
    // Field order and nested shortcuts are the browser validator's; the
    // catalog repeats them byte for byte.
    let declaration = r#"{"id":"web-static","title":"nginx","port":8080,"shortcuts":{"title":"nginx","groups":[{"title":"S","actions":[]}],"summary":"a \"quoted\"\nline"}}"#;
    let files = render_service_activity_files(&activities(declaration), "").unwrap();
    assert_eq!(
        files.services,
        format!(r#"{{"version":1,"services":[{declaration}]}}"#)
    );
}

#[test]
fn image_family_substitutions_must_each_be_present() {
    assert_eq!(
        substitute("/f", "a b a".into(), &[("a", "c"), ("b", "d")]).unwrap(),
        "c d c"
    );
    let error = substitute("/f", "a".into(), &[("a", "b"), ("a", "c")]).unwrap_err();
    assert_eq!(error, "/f is missing expected composition input a");
}

#[test]
fn image_family_routes_wordpress_content_through_the_site_backend() {
    let base = "server {\n        location /wp-content/ {\n            try_files $uri @fpm;\n        }\n        \
                location @fpm {\n            fastcgi_param SCRIPT_FILENAME /srv/www/fpm-router.php;\n            \
                fastcgi_param REQUEST_URI $request_uri;\n        }\n}\n";
    let rendered = wordpress_nginx_config(base, "mariadb").unwrap();
    let block = "{\n            fastcgi_param SCRIPT_FILENAME /srv/www/wordpress-family-router.php;\n            \
                 fastcgi_param REQUEST_URI $request_uri;\n            \
                 fastcgi_param KANDELO_WORDPRESS_BACKEND mariadb;\n        }";
    assert_eq!(
        rendered,
        format!(
            "server {{\n        location /wp-content/ {block}\n        location @fpm {block}\n}}\n"
        )
    );
    assert_eq!(
        wordpress_nginx_config("location @fpm {\n        }", "sqlite").unwrap_err(),
        "WordPress content routing template is missing"
    );
}

#[test]
fn image_family_cli_names_each_family_component() {
    let stage = |args: &[&str]| {
        run(["stage"]
            .iter()
            .chain(args)
            .map(|arg| arg.to_string())
            .collect())
    };
    assert!(
        stage(&[
            "web-stack",
            "/nonexistent",
            "--activities",
            "/nonexistent",
            "--component",
            "nginx-php-vfs=/x"
        ])
        .unwrap_err()
        .contains("takes the components")
    );
    assert!(
        stage(&["wordpress-family", "/nonexistent", "--activities", "/nonexistent"])
            .unwrap_err()
            .contains("takes the components")
    );
    assert!(
        stage(&["other", "/x", "--activities", "/y"])
            .unwrap_err()
            .contains("unknown image family")
    );
    assert!(
        stage(&[
            "wordpress-family",
            "/x",
            "--activities",
            "/y",
            "--component",
            "lamp"
        ])
        .unwrap_err()
        .contains("<package>=<disk>")
    );
    assert!(
        stage(&[
            "wordpress-family",
            "/x",
            "--activities",
            "/y",
            "--component",
            "lamp=/a",
            "--component",
            "lamp=/b"
        ])
        .unwrap_err()
        .contains("given twice")
    );
}

#[test]
fn web_stack_renders_each_declared_activity_from_its_tracked_service() {
    let services: serde_json::Value = serde_json::from_str(
        &repo_text("packages/registry/web-stack-vfs/services.json").unwrap(),
    )
    .unwrap();
    let mut declared: Vec<&str> = services["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|service| service["id"].as_str().unwrap())
        .collect();
    let rendered = render_web_stack().unwrap();
    let mut names: Vec<&str> = rendered.iter().map(|(name, _)| name.as_str()).collect();
    declared.sort_unstable();
    names.sort_unstable();
    assert_eq!(names, declared);
    for (name, service) in &rendered {
        let tracked = repo_text(&format!("{WEB_STACK_SERVICES}/{name}")).unwrap();
        assert_eq!(*service, with_syslog_wait(&tracked));
        assert!(service.ends_with("waits-for = syslogd\n"), "{name}");
    }
}
