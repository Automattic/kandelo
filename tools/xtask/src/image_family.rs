//! `xtask image-family stage`: render the generated files a service-family
//! image composes.
//!
//! A family image (`web-stack-vfs`, `wordpress-family-vfs`) is one machine
//! that runs several web activities, one at a time, on the same port.
//! `images/vfs/scripts/build-image-family.sh` composes it from the exact
//! component disks its recipe stages. Most of the family's dinit services and
//! nginx configurations are the components' own files with a few exact
//! rewrites, so this command reads those files out of the component disks,
//! rewrites them, and adds what the family itself owns: the per-activity
//! services, the service-activity control files (`/etc/kandelo/services.json`,
//! `/etc/dinit.d/machine`, `/usr/libexec/kandelo-service`,
//! `/sbin/kandelo-init`) and the syslogd service. Each output is written to
//! `<stage-dir>/<key>`, where `vfs-image build` takes it as
//! `--artifact <key>=<file>` for the family's product manifest.
//!
//! The activity list is `--activities`: the family's `services.json` as the
//! browser's validator normalizes it, written by
//! `images/vfs/scripts/image-family-browser-inputs.ts`, which also writes the
//! two WordPress configuration artifacts the browser renders the same way.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::vfs_image_build::ordered_json::{Object, Value};

const USAGE: &str = "usage: xtask image-family stage web-stack|wordpress-family <stage-dir> \
--activities <json> --component <package>=<disk>...\n\
web-stack takes the nginx-php-vfs, nginx-vfs, nginx-python-vfs and redis-vfs disks;\n\
wordpress-family takes the lamp and wordpress disks. <json> is the family's\n\
services.json as images/vfs/scripts/image-family-browser-inputs.ts writes it.\n\
Writes one file per generated artifact into <stage-dir>, which must exist.";

/// The largest component file this reads. Every one is a configuration file
/// or a short PHP script.
const MAX_TEXT_BYTES: u64 = 1 << 20;

/// The dinit service name of the family's logger.
const SYSLOGD: &str = "syslogd";

/// `/etc/dinit.d/syslogd`. A `process` service, so it reads the shared
/// baseline environment every dinit process service gets
/// (`/etc/dinit.d/env`). `-F` keeps syslogd in the foreground, which dinit
/// needs to supervise it, and restart is explicit because dinit's
/// compiled-in default restarts on failure. The daemon's rules are the
/// image's own `/etc/syslog.conf`, which the family manifest requires.
const SYSLOGD_SERVICE: &str = "type = process\ncommand = /usr/sbin/syslogd -F -s\nenv-file = /etc/dinit.d/env\nrestart = true\n";

/// The nginx service every web-stack component ships.
const NGINX_SERVICE: &str = "/etc/dinit.d/nginx";

/// Run before an activity starts or is enabled. A WordPress activity's
/// backend is selected before nginx serves it.
const WORDPRESS_PREFLIGHT: &str =
    r#"backend=${target#wordpress-}; /usr/bin/kandelo-wordpress-select "$backend""#;

pub fn run(args: Vec<String>) -> Result<(), String> {
    let mut args = args.into_iter();
    match args.next().as_deref() {
        Some("stage") => {
            let mut positional = Vec::new();
            let mut activities = None;
            let mut components = BTreeMap::new();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--activities" => activities = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
                    "--component" => {
                        let value = args.next().ok_or(USAGE)?;
                        let (package, disk) = value
                            .split_once('=')
                            .filter(|(package, disk)| !package.is_empty() && !disk.is_empty())
                            .ok_or_else(|| {
                                format!("--component takes <package>=<disk>, not {value}\n{USAGE}")
                            })?;
                        if components
                            .insert(package.to_owned(), PathBuf::from(disk))
                            .is_some()
                        {
                            return Err(format!("component {package} is given twice"));
                        }
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option {arg}\n{USAGE}"));
                    }
                    _ => positional.push(arg),
                }
            }
            let [family, stage] = positional.as_slice() else {
                return Err(USAGE.into());
            };
            let activities = activities.ok_or(USAGE)?;
            let family = Family::parse(family)?;
            run_stage(family, Path::new(stage), &activities, &components)
        }
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Family {
    WebStack,
    WordPressFamily,
}

impl Family {
    fn parse(name: &str) -> Result<Self, String> {
        match name {
            "web-stack" => Ok(Self::WebStack),
            "wordpress-family" => Ok(Self::WordPressFamily),
            _ => Err(format!("unknown image family {name}\n{USAGE}")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::WebStack => "web-stack",
            Self::WordPressFamily => "wordpress-family",
        }
    }

    /// The component disks this family reads, by package.
    fn components(self) -> &'static [&'static str] {
        match self {
            Self::WebStack => &[
                "nginx-php-vfs",
                "nginx-vfs",
                "nginx-python-vfs",
                "redis-vfs",
            ],
            Self::WordPressFamily => &["lamp", "wordpress"],
        }
    }

    fn preflight(self) -> &'static str {
        match self {
            Self::WebStack => "",
            Self::WordPressFamily => WORDPRESS_PREFLIGHT,
        }
    }
}

fn run_stage(
    family: Family,
    stage: &Path,
    activities: &Path,
    components: &BTreeMap<String, PathBuf>,
) -> Result<(), String> {
    let expected: BTreeSet<&str> = family.components().iter().copied().collect();
    let given: BTreeSet<&str> = components.keys().map(String::as_str).collect();
    if expected != given {
        return Err(format!(
            "{} takes the components {:?}, not {:?}",
            family.name(),
            family.components(),
            given
        ));
    }
    let disk = |package: &str| components[package].as_path();
    let activities = parse_activities(
        &fs::read_to_string(activities)
            .map_err(|e| format!("read {}: {e}", activities.display()))?,
    )?;
    let files = match family {
        Family::WebStack => render_web_stack(
            disk("nginx-php-vfs"),
            disk("nginx-vfs"),
            disk("nginx-python-vfs"),
            disk("redis-vfs"),
        )?,
        Family::WordPressFamily => render_wordpress_family(disk("lamp"), disk("wordpress"))?,
    };
    for (name, content) in family_artifacts(files, &activities, family.preflight())? {
        let path = stage.join(&name);
        // A new file: the browser-input step wrote its own artifacts here, and
        // no key may silently replace another.
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut file| file.write_all(content.as_bytes()))
            .map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Every artifact the family stages: its rendered service and configuration
/// files, the service-activity files and the syslogd service. Each activity
/// must name one of the family's rendered services.
fn family_artifacts(
    files: Vec<(String, String)>,
    activities: &[Activity],
    preflight: &str,
) -> Result<Vec<(String, String)>, String> {
    for activity in activities {
        if !files.iter().any(|(name, _)| *name == activity.target) {
            return Err(format!(
                "Missing service configuration for {}",
                activity.target
            ));
        }
    }
    let activity_files = render_service_activity_files(activities, preflight)?;
    let mut artifacts = files;
    artifacts.extend([
        ("services".into(), activity_files.services),
        ("machine".into(), activity_files.machine),
        ("helper".into(), activity_files.helper),
        ("init".into(), activity_files.init),
        ("syslog-service".into(), SYSLOGD_SERVICE.into()),
    ]);
    let mut seen = BTreeSet::new();
    for (name, _) in &artifacts {
        if !seen.insert(name.as_str()) {
            return Err(format!("image family artifact {name} is rendered twice"));
        }
    }
    Ok(artifacts)
}

// ---------------------------------------------------------------------------
// Component files

/// The strict UTF-8 text of resident regular files in a component disk, in
/// the order asked. A leading byte-order mark is dropped, as the TextDecoder
/// that used to read them did.
fn component_texts<const N: usize>(disk: &Path, paths: [&str; N]) -> Result<[String; N], String> {
    let read = crate::vfs_image_build::edit::load_checked(disk).and_then(|image| {
        let mut texts = Vec::with_capacity(N);
        for path in paths {
            let bytes =
                crate::vfs_image_build::edit::read_resident_file(&image, path, MAX_TEXT_BYTES)
                    .map_err(|error| format!("{}: {error}", disk.display()))?;
            let text = String::from_utf8(bytes)
                .map_err(|_| format!("{}: {path} is not UTF-8", disk.display()))?;
            texts.push(
                text.strip_prefix('\u{feff}')
                    .map(str::to_owned)
                    .unwrap_or(text),
            );
        }
        Ok(texts)
    });
    runtime_core::rootfs::reset();
    Ok(read?.try_into().expect("one text per path"))
}

/// Replace every occurrence of each `before` with its `after`, in order.
/// Each `before` must be present: a component whose file no longer has the
/// text the family rewrites has changed in a way this must be told about.
fn substitute(
    path: &str,
    mut text: String,
    replacements: &[(&str, &str)],
) -> Result<String, String> {
    for (before, after) in replacements {
        if !text.contains(before) {
            return Err(format!(
                "{path} is missing expected composition input {before}"
            ));
        }
        text = text.replace(before, after);
    }
    Ok(text)
}

fn repo_text(path: &str) -> Result<String, String> {
    let path = crate::repo_root().join(path);
    fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))
}

/// Add a soft dependency on syslogd unless the service already has one.
///
/// `waits-for`, not `depends-on`: a machine whose logging failed should still
/// serve its pages. kandelo-init starts `machine` and the enabled activity in
/// parallel, so each activity waits for the logger itself, or it could log
/// before syslogd binds `/dev/log` and lose the messages that explain a
/// failed start.
fn with_syslog_wait(service: &str) -> String {
    let wait = format!("waits-for = {SYSLOGD}");
    if service
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .any(|line| line == wait)
    {
        return service.to_owned();
    }
    let mut service = service.to_owned();
    if !service.ends_with('\n') {
        service.push('\n');
    }
    service.push_str(&wait);
    service.push('\n');
    service
}

// ---------------------------------------------------------------------------
// web-stack

fn render_web_stack(
    php: &Path,
    static_app: &Path,
    python: &Path,
    redis: &Path,
) -> Result<Vec<(String, String)>, String> {
    let [php_service] = component_texts(php, [NGINX_SERVICE])?;
    let [static_config] = component_texts(static_app, ["/etc/nginx/nginx.conf"])?;
    let [python_service] = component_texts(python, [NGINX_SERVICE])?;
    let [redis_service, redis_board] =
        component_texts(redis, ["/etc/dinit.d/redis", "/etc/dinit.d/redis-board"])?;
    let own = "images/vfs/manifests/products/web-stack/files/etc/dinit.d";
    Ok(vec![
        (
            "web-php".into(),
            with_syslog_wait(&substitute(
                NGINX_SERVICE,
                php_service,
                &[("/etc/nginx/nginx.conf", "/etc/nginx/php.conf")],
            )?),
        ),
        (
            "static-config".into(),
            substitute(
                "/etc/nginx/nginx.conf",
                static_config,
                &[("/srv/www/html", "/srv/www/static")],
            )?,
        ),
        (
            "web-static".into(),
            with_syslog_wait(&repo_text(&format!("{own}/web-static"))?),
        ),
        (
            "web-python".into(),
            with_syslog_wait(&substitute(
                NGINX_SERVICE,
                python_service,
                &[("/etc/nginx/nginx.conf", "/etc/nginx/python.conf")],
            )?),
        ),
        (
            "web-ruby".into(),
            with_syslog_wait(&repo_text(&format!("{own}/web-ruby"))?),
        ),
        (
            "redis-service".into(),
            substitute(
                "/etc/dinit.d/redis",
                redis_service,
                &[(
                    r#"--save "" --appendonly no"#,
                    r#"--save "" --appendonly yes"#,
                )],
            )?,
        ),
        ("web-redis".into(), with_syslog_wait(&redis_board)),
    ])
}

// ---------------------------------------------------------------------------
// wordpress-family

const WORDPRESS_BACKENDS: [&str; 2] = ["sqlite", "mariadb"];

const LAMP_ROUTER: &str = "/srv/www/fpm-router.php";
const FAMILY_ROUTER: &str = "/srv/www/wordpress-family-router.php";

/// The LAMP router resolves the raw request URI. The family router takes
/// nginx's normalized `DOCUMENT_URI` and refuses one that could leave the
/// document root.
const ROUTER_URI_BEFORE: &str =
    "$uri = urldecode(parse_url($_SERVER['REQUEST_URI'], PHP_URL_PATH));";
const ROUTER_URI_AFTER: &str = r##"$uri = $_SERVER['DOCUMENT_URI'] ?? '';
if ($uri === '' || $uri[0] !== '/' || strpos($uri, chr(0)) !== false || strpos($uri, chr(92)) !== false || preg_match('#(?:^|/)\.{1,2}(?:/|$)#', $uri)) {
    http_response_code(400);
    exit;
}"##;

/// Each site keeps its own `wp-content` under
/// `/var/lib/wordpress-sites/<backend>`, chosen by the backend nginx passes.
/// Uploads are served as data, never run.
const ROUTER_FILE_BEFORE: &str = "$file = $docRoot . $uri;";
const ROUTER_FILE_AFTER: &str = r##"$file = $docRoot . $uri;
if (strpos($uri, '/wp-content/') === 0) {
    $backend = $_SERVER['KANDELO_WORDPRESS_BACKEND'] ?? '';
    if (!in_array($backend, array('sqlite', 'mariadb'), true)) {
        throw new RuntimeException('Unknown WordPress site backend.');
    }
    if ($uri === '/wp-content/db.php' || $uri === '/wp-content/database' || strpos($uri, '/wp-content/database/') === 0) {
        http_response_code(404);
        exit;
    }
    $file = '/var/lib/wordpress-sites/' . $backend . $uri;
    if ($uri === '/wp-content/uploads' || strpos($uri, '/wp-content/uploads/') === 0) {
        $uploads = '/var/lib/wordpress-sites/' . $backend . '/wp-content/uploads/';
        $resolved = realpath($file);
        if (!$resolved || strpos($resolved, $uploads) !== 0 || !is_file($resolved) || preg_match('/\.(php[0-9]*|phtml|phar)(?:$|\/)/i', $resolved)) {
            http_response_code(404);
            exit;
        }
        $types = array('png' => 'image/png', 'jpg' => 'image/jpeg', 'jpeg' => 'image/jpeg', 'gif' => 'image/gif', 'webp' => 'image/webp', 'avif' => 'image/avif', 'svg' => 'image/svg+xml', 'pdf' => 'application/pdf', 'zip' => 'application/zip', 'mp4' => 'video/mp4', 'mp3' => 'audio/mpeg', 'txt' => 'text/plain');
        header('Content-Type: ' . ($types[strtolower(pathinfo($resolved, PATHINFO_EXTENSION))] ?? 'application/octet-stream'));
        header('X-Content-Type-Options: nosniff');
        header('Content-Length: ' . filesize($resolved));
        readfile($resolved);
        exit;
    }
}"##;

/// LAMP serves `/wp-content/` as static files; the family routes it through
/// PHP-FPM so each site reads its own content directory.
const STATIC_CONTENT_ROUTE: &str =
    "location /wp-content/ {\n            try_files $uri @fpm;\n        }";
const FPM_LOCATION: &str = "location @fpm {";
const LOCATION_END: &str = "\n        }";
const REQUEST_URI_PARAM: &str = "fastcgi_param REQUEST_URI $request_uri;";

fn render_wordpress_family(lamp: &Path, wordpress: &Path) -> Result<Vec<(String, String)>, String> {
    let [router, base_nginx, nginx_service, blacklist, php_fpm] = component_texts(
        lamp,
        [
            LAMP_ROUTER,
            "/etc/nginx/nginx.conf",
            NGINX_SERVICE,
            "/etc/php-opcache-blacklist.txt",
            "/etc/dinit.d/php-fpm",
        ],
    )?;
    let [db] = component_texts(wordpress, ["/srv/www/html/wp-content/db.php"])?;
    let router = substitute(
        LAMP_ROUTER,
        router,
        &[
            (ROUTER_URI_BEFORE, ROUTER_URI_AFTER),
            (ROUTER_FILE_BEFORE, ROUTER_FILE_AFTER),
        ],
    )?;
    let mut files = Vec::new();
    for backend in WORDPRESS_BACKENDS {
        files.push((
            format!("{backend}-config"),
            wordpress_nginx_config(&base_nginx, backend)?,
        ));
        let mut service = nginx_service.replace(
            "/etc/nginx/nginx.conf",
            &format!("/etc/nginx/wordpress-{backend}.conf"),
        );
        if backend == "mariadb" {
            service.push_str("depends-on = mariadb-ready\n");
        }
        files.push((format!("wordpress-{backend}"), with_syslog_wait(&service)));
    }
    files.extend([
        (
            "sqlite-db".into(),
            substitute(
                "/srv/www/html/wp-content/db.php",
                db,
                &[(
                    "{SQLITE_IMPLEMENTATION_FOLDER_PATH}",
                    "/srv/www/html/wp-content/plugins/sqlite-database-integration",
                )],
            )?,
        ),
        ("router".into(), router),
        (
            "blacklist".into(),
            format!("{blacklist}\n/srv/www/html/wp-config.php\n{FAMILY_ROUTER}\n"),
        ),
        (
            "php-fpm-service".into(),
            // Only the MariaDB site needs MariaDB; its nginx service waits
            // for it instead.
            substitute(
                "/etc/dinit.d/php-fpm",
                php_fpm,
                &[("depends-on = mariadb-ready\n", "")],
            )?,
        ),
    ]);
    Ok(files)
}

/// One site's nginx configuration: LAMP's, with `/wp-content/` routed
/// through PHP-FPM like `@fpm`, the family router, and the site's backend
/// passed to PHP.
fn wordpress_nginx_config(base: &str, backend: &str) -> Result<String, String> {
    let fpm = base
        .find(FPM_LOCATION)
        .map(|start| &base[start + FPM_LOCATION.len()..])
        .and_then(|rest| rest.find(LOCATION_END).map(|end| &rest[..end]));
    let (Some(fpm), true) = (fpm, base.contains(STATIC_CONTENT_ROUTE)) else {
        return Err("WordPress content routing template is missing".into());
    };
    Ok(base
        .replacen(STATIC_CONTENT_ROUTE, &format!("location /wp-content/ {{{fpm}{LOCATION_END}"), 1)
        .replace(LAMP_ROUTER, FAMILY_ROUTER)
        .replace(
            REQUEST_URI_PARAM,
            &format!("{REQUEST_URI_PARAM}\n            fastcgi_param KANDELO_WORDPRESS_BACKEND {backend};"),
        ))
}

// ---------------------------------------------------------------------------
// Service activities

/// One web activity: a dinit service the user can switch to, and the port
/// it serves.
struct Activity {
    target: String,
    port: u16,
    /// The browser-validated declaration, written to `services.json` as is.
    declaration: Object,
}

/// Read the `--activities` document: `{"version":1,"services":[...]}`, each
/// service as the browser's `parseComputerServices` returned it.
fn parse_activities(text: &str) -> Result<Vec<Activity>, String> {
    let invalid = |why: &str| format!("invalid --activities document: {why}");
    let document: Object =
        serde_json::from_str(text).map_err(|error| invalid(&error.to_string()))?;
    if !matches!(document.get("version"), Some(Value::Number(version)) if version.as_u64() == Some(1))
    {
        return Err(invalid("version is not 1"));
    }
    let Some(Value::Array(services)) = document.get("services") else {
        return Err(invalid("services is not an array"));
    };
    let mut activities = Vec::new();
    for service in services {
        let Value::Object(service) = service else {
            return Err(invalid("a service is not an object"));
        };
        let Some(Value::String(target)) = service.get("id") else {
            return Err(invalid("a service has no id"));
        };
        let Some(Value::Number(port)) = service.get("port") else {
            return Err(invalid("a service has no port"));
        };
        let port = port
            .as_u64()
            .and_then(|port| u16::try_from(port).ok())
            .unwrap_or(0);
        activities.push(Activity {
            target: target.clone(),
            port,
            declaration: service.clone(),
        });
    }
    Ok(activities)
}

/// A dinit service name the helper scripts may interpolate unquoted.
fn valid_target(target: &str) -> bool {
    let mut chars = target.chars();
    target.len() <= 64
        && chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

struct ActivityFiles {
    services: String,
    machine: String,
    helper: String,
    init: String,
}

/// The files that let a user switch between activities: the catalog the
/// browser reads, the `machine` supervisor target, the `kandelo-service`
/// helper and `kandelo-init`.
///
/// `machine` is what kandelo-init always starts, so waiting for syslogd there
/// runs the logger on every boot whichever activity is enabled; it waits
/// rather than depends, so a failed logger still lets the services start.
fn render_service_activity_files(
    activities: &[Activity],
    preflight: &str,
) -> Result<ActivityFiles, String> {
    let targets: Vec<&str> = activities
        .iter()
        .map(|activity| activity.target.as_str())
        .collect();
    if targets.is_empty() || targets.iter().collect::<BTreeSet<_>>().len() != targets.len() {
        return Err("Service activities must be nonempty and unique".into());
    }
    if activities
        .iter()
        .any(|activity| !valid_target(&activity.target) || activity.port == 0)
    {
        return Err("Invalid service activity".into());
    }
    let ports: String = activities
        .iter()
        .map(|activity| format!("  {}) port={} ;;", activity.target, activity.port))
        .collect::<Vec<_>>()
        .join("\n");
    let alternatives = targets.join("|");
    let targets = targets.join(" ");
    let catalog = Object(vec![
        ("version".into(), Value::Number(1.into())),
        (
            "services".into(),
            Value::Array(
                activities
                    .iter()
                    .map(|activity| Value::Object(activity.declaration.clone()))
                    .collect(),
            ),
        ),
    ]);
    let values = [
        ("ALTERNATIVES", alternatives.as_str()),
        ("TARGETS", targets.as_str()),
        ("PORTS", ports.as_str()),
        ("PREFLIGHT", preflight),
    ];
    Ok(ActivityFiles {
        services: serde_json::to_string(&catalog).map_err(|error| error.to_string())?,
        machine: format!("type = internal\nrestart = false\nwaits-for = {SYSLOGD}\n"),
        helper: fill(HELPER_TEMPLATE, &values),
        init: fill(INIT_TEMPLATE, &values),
    })
}

/// Replace each `@@NAME@@` in `template` with its value, in one pass, so a
/// value is never itself searched for markers.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("@@") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find("@@").expect("a template marker is closed");
        let name = &after[..end];
        let (_, value) = values
            .iter()
            .find(|(key, _)| *key == name)
            .unwrap_or_else(|| panic!("template marker {name} has no value"));
        out.push_str(value);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// `/usr/libexec/kandelo-service`, which `/usr/bin/kandelo-service` runs with
/// delegated credentials. `list` and `inspect` report each activity's
/// current supervisor state separately from the one enabled for next boot.
/// (The long curl command is one line, with the indentation of what used to
/// be its continuation line kept, so the published images stay unchanged.)
const HELPER_TEMPLATE: &str = r#"#!/bin/sh
set -eu
action=${1:-}
target=${2:-}
case "$action" in
  list|inspect) [ "$#" = 1 ] || exit 2 ;;
  start|stop|enable|disable|status) [ "$#" = 2 ] || exit 2 ;;
  *) echo 'Use list, inspect, start, stop, enable, disable, or status' >&2; exit 2 ;;
esac
if [ "$(id -u)" != 0 ]; then echo 'Service helper requires its delegated credentials' >&2; exit 1; fi
control() { /sbin/dinitctl -p /run/kandelo-services/dinitctl "$@"; }
if [ "$action" = list ] || [ "$action" = inspect ]; then
  machine=0
  if [ "$action" = inspect ]; then machine=1; fi
  enabled=-
  if [ -f /etc/kandelo/enabled-service ]; then enabled=$(cat /etc/kandelo/enabled-service); fi
  case "$enabled" in @@ALTERNATIVES@@|-) ;; *) echo 'Invalid enabled service configuration' >&2; exit 1 ;; esac
  snapshot=$(control list)
  printf '%s\n' "$snapshot" | awk -v targets='@@TARGETS@@' -v machine="$machine" -v enabled="$enabled" '
    {
      split(substr($0, 12), fields, " ")
      state = "unknown"
      if (substr($0, 5, 2) == "<<") state = "starting"
      else if (substr($0, 5, 2) == ">>") state = "stopping"
      else if (substr($0, 3, 1) == "+") state = "running"
      else if (substr($0, 3, 1) == "s") state = "skipped"
      else if (substr($0, 8, 1) == "X") state = "failed"
      else if (substr($0, 8, 1) == "-") state = "stopped"
      states[fields[1]] = state
    }
    END {
      if (machine) printf "KANDELO_SERVICES\t1\n"
      else printf "%-24s %-12s %s\n", "ACTIVITY", "STATE", "NEXT BOOT"
      count = split(targets, activities, " ")
      for (activityIndex = 1; activityIndex <= count; activityIndex++) {
        activity = activities[activityIndex]
        if (machine) printf "%s\t%s\t%s\n", activity, (activity in states ? states[activity] : "not-loaded"), (activity == enabled ? "enabled" : "disabled")
        else printf "%-24s %-12s %s\n", activity, (activity in states ? states[activity] : "not-loaded"), (activity == enabled ? "enabled" : "disabled")
      }
    }'
  exit
fi
case "$target" in
@@PORTS@@
  *) echo 'Unknown service activity' >&2; exit 2 ;;
esac
case "$action" in
  start)
    @@PREFLIGHT@@
    # A boot service may still be STARTING. is-started skips it and lets
    # both websites race for the same port. Stop every competing target;
    # remember only targets dinit intended to run for failure recovery.
    snapshot=$(control list)
    stopped=$(printf '%s\n' "$snapshot" | awk -v targets='@@TARGETS@@' -v target="$target" '
      BEGIN { count = split(targets, names, " "); for (i = 1; i <= count; i++) declared[names[i]] = 1 }
      {
        split(substr($0, 12), fields, " ")
        name = fields[1]
        if (name in declared && name != target && substr($0, 7, 1) == " ") print name
      }')
    for other in @@TARGETS@@; do
      if [ "$other" != "$target" ]; then control stop --ignore-unstarted "$other"; fi
    done
    if ! control start "$target"; then
      for other in $stopped; do control start "$other" || echo "Could not restore $other" >&2; done
      exit 1
    fi
    # Bound failed connections and the retry window separately. A response
    # may need to boot and render an application, even after nginx has bound.
    /usr/bin/curl --fail --silent --show-error --retry 30 --retry-connrefused --retry-delay 1       --retry-max-time 40 --connect-timeout 3 --max-time 35 --output /dev/null "http://127.0.0.1:$port/"
    control is-started "$target"
    ;;
  stop) control stop --ignore-unstarted "$target" ;;
  status) control status "$target" ;;
  enable)
    @@PREFLIGHT@@
    printf '%s\n' "$target" > /etc/kandelo/enabled-service.pending
    sync
    mv /etc/kandelo/enabled-service.pending /etc/kandelo/enabled-service
    sync
    ;;
  disable)
    if [ -f /etc/kandelo/enabled-service ] && [ "$(cat /etc/kandelo/enabled-service)" = "$target" ]; then
      printf '%s\n' - > /etc/kandelo/enabled-service.pending
      sync
      mv /etc/kandelo/enabled-service.pending /etc/kandelo/enabled-service
      sync
    fi
    ;;
esac
"#;

/// `/sbin/kandelo-init`: enable the initial activity on first boot (or when
/// the boot asks for a different one), then run dinit on `machine` and the
/// enabled activity.
const INIT_TEMPLATE: &str = r#"#!/bin/sh
set -eu
target=${1:-}
case "$target" in
@@PORTS@@
  *) echo 'Unknown initial service activity' >&2; exit 2 ;;
esac
@@PREFLIGHT@@
previous=
if [ -f /etc/kandelo/initial-service ]; then previous=$(cat /etc/kandelo/initial-service); fi
if [ "$previous" != "$target" ]; then
  /usr/bin/kandelo-service enable "$target"
  printf '%s\n' "$target" > /etc/kandelo/initial-service
  sync
fi
enabled=$(cat /etc/kandelo/enabled-service)
case "$enabled" in
@@PORTS@@
  -) exec /sbin/dinit --container -p /run/kandelo-services/dinitctl machine ;;
  *) echo 'Invalid enabled service configuration' >&2; exit 2 ;;
esac
target=$enabled
@@PREFLIGHT@@
exec /sbin/dinit --container -p /run/kandelo-services/dinitctl machine "$enabled"
"#;

#[cfg(test)]
mod tests;
