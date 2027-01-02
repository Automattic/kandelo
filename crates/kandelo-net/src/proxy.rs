//! What a request may carry through a CORS proxy.
//!
//! A web page may read only answers whose server allows it, so a browser
//! computer sends guest requests through a proxy that adds that permission.
//! The proxy passes on only the request headers its configuration names.
use alloc::{
    collections::BTreeSet,
    format,
    string::{String, ToString},
    vec::Vec,
};

use crate::http::{Header, date, is_token, last};

#[derive(Debug, Clone, Default)]
pub struct Config {
    /// The address that a request's own address is appended to.
    pub url: String,
    pub allowed: Vec<String>,
    /// Whether a plain `GET` without credentials may lose other headers.
    pub omits_from_anonymous_get: bool,
    /// A second request field this proxy reads a byte range from.
    ///
    /// WORKAROUND for a WP Cloud limitation. The WordPress Playground CORS
    /// proxy is a PHP script hosted on WP Cloud, and WP Cloud's front-end web
    /// servers strip the `Range` header before the request reaches PHP. The
    /// proxy therefore also accepts the same value in the custom header
    /// `X-Cors-Proxy-Range`, which WP Cloud passes through, and forwards it to
    /// the target as `Range`. Every request copies an outgoing `Range` into
    /// this field unchanged and keeps `Range` itself, a combination the proxy
    /// documents as safe once `Range` gets through.
    ///
    /// The whole workaround can be removed as soon as WP Cloud relays `Range`
    /// headers to PHP: this field, its value in the default profile, the
    /// copies here, in the service worker and in the development relay, and
    /// the uncached requests that exist only because of the alias. Check with
    /// a plain `Range: bytes=0-15` request through the proxy: a `206` answer
    /// means `Range` now reaches PHP.
    pub range_alias: Option<String>,
}

impl Config {
    pub fn check(&self) -> Result<(), String> {
        if self.url.trim().is_empty() {
            return Err("browser CORS proxy URL must not be empty".into());
        }
        if origin(&self.url).is_none() {
            return Err("browser CORS proxy URL must be an HTTP(S) URL".into());
        }
        if let Some(index) = self.allowed.iter().position(|name| !is_token(name.as_bytes())) {
            return Err(format!(
                "browser CORS proxy request header name at index {index} is an invalid HTTP field-name token"
            ));
        }
        let Some(alias) = &self.range_alias else { return Ok(()) };
        if !is_token(alias.as_bytes()) {
            Err("browser CORS proxy rangeRequestHeaderAlias must be an HTTP field-name token".into())
        } else if alias.eq_ignore_ascii_case("range") {
            Err("browser CORS proxy rangeRequestHeaderAlias must differ from Range".into())
        } else if self.allows(alias) {
            // The alias is written from Range, never taken from the program: a
            // value of its own could disagree with the Range it sent.
            Err("browser CORS proxy rangeRequestHeaderAlias must not be an allowed request header".into())
        } else {
            Ok(())
        }
    }

    pub fn allows(&self, name: &str) -> bool {
        self.allowed.iter().any(|allowed| allowed.eq_ignore_ascii_case(name))
    }
}

/// Headers that fetch() sets itself or refuses. A program's value for one can
/// never reach the server, whatever the proxy allows, so leaving it out loses
/// nothing the proxy could have kept. That is what lets protocols that POST a
/// body through (git's `git-upload-pack` carries content-length,
/// accept-encoding and user-agent). Kept in step with the service worker
/// (apps/browser-demos/public/service-worker.js) by
/// host/test/browser-cors-proxy-service-worker-parity.test.ts.
pub const SET_BY_THE_BROWSER: [&str; 21] = [
    "accept-charset",
    "accept-encoding",
    "access-control-request-headers",
    "access-control-request-method",
    "connection",
    "content-length",
    "date",
    "dnt",
    "expect",
    "host",
    "keep-alive",
    "origin",
    "permissions-policy",
    "referer",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "via",
    "accept-language",
    "user-agent",
];

/// Headers whose loss would send a request with other rights than the program
/// meant. They fail the request instead.
const CREDENTIALS: [&str; 4] = ["authorization", "cookie", "cookie2", "proxy-authorization"];

fn set_by_the_browser(lower: &str) -> bool {
    SET_BY_THE_BROWSER.contains(&lower) || lower.starts_with("proxy-") || lower.starts_with("sec-")
}

/// A request as the proxy may carry it.
#[derive(Debug, PartialEq, Eq)]
pub struct Projection {
    pub headers: Vec<Header>,
    /// What was left out of the request, for a person to read.
    pub omission: Option<String>,
}

/// Chooses which of `headers` go through the proxy. `has_body` describes the
/// request that the program made, even if its body will not be sent.
pub fn project(
    config: &Config,
    method: &str,
    url: &str,
    headers: &[Header],
    has_body: bool,
) -> Result<Projection, String> {
    let mut kept = Vec::new();
    let mut unsupported = BTreeSet::new();
    let mut credentials = false;
    for header in headers {
        let lower = header.name.to_ascii_lowercase();
        let credential = CREDENTIALS.contains(&lower.as_str());
        credentials |= credential;
        if config.allows(&header.name) {
            kept.push(header.clone());
        } else if credential || !set_by_the_browser(&lower) {
            unsupported.insert(lower);
        }
    }
    if let Some(alias) = &config.range_alias {
        let ranges: Vec<&[u8]> = kept
            .iter()
            .filter(|header| header.is("range"))
            .map(|header| header.value.as_slice())
            .collect();
        if !ranges.is_empty() {
            kept.push(Header::new(alias, &ranges.join(&b", "[..])));
        }
    }
    if unsupported.is_empty() {
        return Ok(Projection { headers: kept, omission: None });
    }
    let origin = origin(url).unwrap_or(url);
    let names = unsupported.into_iter().collect::<Vec<_>>().join(", ");
    if method == "GET" && !has_body && config.omits_from_anonymous_get && !credentials {
        let omission =
            format!("Browser CORS proxy omitted unsupported request headers for {origin}: {names}");
        return Ok(Projection { headers: kept, omission: Some(omission) });
    }
    Err(format!(
        "Browser CORS proxy {} cannot relay {method} request to {origin} with unsupported request headers: {names}",
        config.url
    ))
}

/// The scheme and host of a web address, without the scheme's own port.
pub fn origin(url: &str) -> Option<&str> {
    let url = url.trim();
    let scheme = ["http://", "https://"].into_iter().find(|scheme| {
        url.get(..scheme.len()).is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })?;
    let host = url[scheme.len()..].find(['/', '?', '#']).map_or(url.len(), |at| scheme.len() + at);
    let own_port = if scheme == "http://" { ":80" } else { ":443" };
    let origin = &url[..host];
    (host > scheme.len()).then(|| origin.strip_suffix(own_port).unwrap_or(origin))
}

/// Takes a request's `If-Range` fields out of its headers, for a proxy that
/// cannot carry them. Several are joined, as fetch() joins them, which never
/// matches a single validator, so the service worker agrees.
pub fn take_if_range(config: &Config, headers: &mut Vec<Header>) -> Option<Vec<u8>> {
    if config.allows("if-range") {
        return None;
    }
    let taken: Vec<Vec<u8>> =
        headers.extract_if(.., |header| header.is("if-range")).map(|header| header.value).collect();
    (!taken.is_empty()).then(|| taken.join(&b", "[..]))
}

/// Whether a response satisfies an `If-Range` condition (RFC 9110 §13.1.5).
///
/// An entity tag must equal the response's strong `ETag`. A date must equal
/// `Last-Modified` exactly, and that `Last-Modified` must be a strong
/// validator: at least one second older than the response's `Date`.
pub fn if_range_matches(if_range: &[u8], response: &[Header]) -> bool {
    let value = if_range.trim_ascii();
    let field = |name| last(response, name).map(<[u8]>::trim_ascii);
    if value.starts_with(b"W/") {
        false
    } else if value.starts_with(b"\"") {
        field("etag") == Some(value)
    } else {
        field("last-modified") == Some(value)
            && matches!((date(value), field("date").and_then(date)),
                (Some(modified), Some(sent)) if sent - modified >= 1)
    }
}

/// What was said already.
#[derive(Default)]
pub struct Said(BTreeSet<String>);

impl Said {
    pub fn is_new(&mut self, message: &str) -> bool {
        self.0.insert(message.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const URL: &str = "https://registry.example/packages/widget?version=1";

    fn config(allowed: &[&str], omits: bool, alias: Option<&str>) -> Config {
        let config = Config {
            url: "https://proxy.example/?".into(),
            allowed: allowed.iter().map(|name| name.to_string()).collect(),
            omits_from_anonymous_get: omits,
            range_alias: alias.map(Into::into),
        };
        config.check().unwrap();
        config
    }

    fn fields(list: &[(&str, &str)]) -> Vec<Header> {
        list.iter().map(|(name, value)| Header::new(name, value.as_bytes())).collect()
    }

    fn refused(config: &Config, method: &str, headers: &[(&str, &str)], body: bool) -> String {
        project(config, method, URL, &fields(headers), body).unwrap_err()
    }

    #[test]
    fn configurations_are_checked() {
        let base = config(&["git-protocol", "Git-Protocol"], true, None);
        let error = |change: &dyn Fn(&mut Config)| {
            let mut config = base.clone();
            change(&mut config);
            config.check().unwrap_err()
        };
        for url in ["", "   "] {
            assert!(error(&|config| config.url = url.into()).contains("must not be empty"));
        }
        for url in ["file:///tmp/cors-proxy", "mailto:proxy@example.test", "https://", "https:///x"] {
            assert!(error(&|config| config.url = url.into()).contains("HTTP(S)"), "{url}");
        }
        for name in ["", "x bad", "x:bad", "x,bad", "x-☃"] {
            assert!(error(&|config| config.allowed[1] = name.into()).contains("at index 1"));
        }
        for (alias, message) in [
            ("x bad", "field-name token"),
            ("GIT-protocol", "must not be an allowed"),
            ("RANGE", "must differ from Range"),
        ] {
            assert!(error(&|config| config.range_alias = Some(alias.into())).contains(message));
        }
    }

    #[test]
    fn allowed_fields_keep_their_order_and_repetitions() {
        let sent = fields(&[("x-repeat", "1"), ("X-Repeat", "2"), ("x-repeat", "1")]);
        let config = config(&["X-REPEAT"], false, None);
        assert_eq!(project(&config, "PATCH", URL, &sent, true).unwrap().headers, sent);
    }

    #[test]
    fn only_an_anonymous_get_without_a_body_loses_other_fields() {
        let config = config(&["x-allowed", "authorization"], true, None);
        let sent = [("X-Zebra", "1"), ("X-Allowed", "kept"), ("x-alpha", "2"), ("X-Zebra", "3")];
        let projection = project(&config, "GET", URL, &fields(&sent), false).unwrap();
        assert_eq!(projection.headers, fields(&[("X-Allowed", "kept")]));
        assert_eq!(
            projection.omission.unwrap(),
            "Browser CORS proxy omitted unsupported request headers for https://registry.example: x-alpha, x-zebra"
        );
        assert_eq!(
            refused(&config, "GET", &sent, true),
            "Browser CORS proxy https://proxy.example/? cannot relay GET request to https://registry.example with unsupported request headers: x-alpha, x-zebra"
        );
        refused(&config, "POST", &sent, false);
        refused(&config, "GET", &[("Authorization", "secret"), ("X-Zebra", "1")], false);
        let strict = Config { omits_from_anonymous_get: false, ..config };
        refused(&strict, "GET", &sent, false);
    }

    #[test]
    fn credentials_are_never_dropped() {
        let config = config(&[], true, None);
        for name in ["Authorization", "Cookie", "Cookie2", "Proxy-Authorization"] {
            let error = refused(&config, "GET", &[(name, "secret")], false);
            assert!(error.ends_with(&name.to_ascii_lowercase()), "{error}");
        }
    }

    #[test]
    fn what_the_browser_sets_itself_is_dropped_without_a_word() {
        let config = config(&["accept", "content-type", "git-protocol"], false, None);
        let sent = fields(&[
            ("Accept", "application/x-git-upload-pack-result"),
            ("User-Agent", "git/2.47.1"),
            ("Accept-Encoding", "deflate, gzip"),
            ("git-protocol", "version=2"),
            ("Content-Length", "179"),
            ("Sec-Fetch-Mode", "cors"),
            ("Proxy-Connection", "keep-alive"),
        ]);
        let projection = project(&config, "POST", URL, &sent, true).unwrap();
        assert_eq!(projection.headers, [sent[0].clone(), sent[3].clone()]);
        assert_eq!(projection.omission, None);
    }

    #[test]
    fn the_range_alias_follows_the_range() {
        let config_ = config(&["range"], true, Some("x-cors-proxy-range"));
        let sent = |list| project(&config_, "GET", URL, &fields(list), false).unwrap();
        assert_eq!(
            sent(&[("Range", "bytes=-22")]).headers,
            fields(&[("Range", "bytes=-22"), ("x-cors-proxy-range", "bytes=-22")])
        );
        assert_eq!(sent(&[]).headers, []);
        let own = sent(&[("X-Cors-Proxy-Range", "bytes=0-0"), ("Range", "bytes=10-19")]);
        assert_eq!(own.headers[1].value, b"bytes=10-19");
        assert!(own.omission.unwrap().ends_with(": x-cors-proxy-range"));
        let without = config(&[], true, Some("x-cors-proxy-range"));
        let ranged = fields(&[("Range", "bytes=0-9")]);
        assert_eq!(project(&without, "GET", URL, &ranged, false).unwrap().headers, []);
    }

    #[test]
    fn if_range_is_taken_from_a_request_whose_proxy_lacks_it() {
        let mut headers = fields(&[("If-Range", "\"a\""), ("Range", "bytes=0-1"), ("if-range", "\"b\"")]);
        let carries = config(&["If-Range"], false, None);
        assert_eq!(take_if_range(&carries, &mut headers), None);
        assert_eq!(headers.len(), 3);
        let lacks = config(&[], false, None);
        assert_eq!(take_if_range(&lacks, &mut headers).unwrap(), b"\"a\", \"b\"");
        assert_eq!(headers, fields(&[("Range", "bytes=0-1")]));
        assert_eq!(take_if_range(&lacks, &mut headers), None);
    }

    #[test]
    fn if_range_needs_a_strong_validator() {
        let modified = "Sun, 28 Sep 2026 12:00:00 GMT";
        let later = "Sun, 28 Sep 2026 12:00:10 GMT";
        for (value, response, matches) in [
            ("\"v1\"", vec![("ETag", "\"v1\"")], true),
            ("\"v1\"", vec![("ETag", "\"v2\"")], false),
            ("\"v1\"", vec![("ETag", "W/\"v1\"")], false),
            ("W/\"v1\"", vec![("ETag", "W/\"v1\"")], false),
            ("\"v1\"", vec![], false),
            (modified, vec![("Last-Modified", modified), ("Date", later)], true),
            (modified, vec![("Last-Modified", modified)], false),
            (modified, vec![("Last-Modified", modified), ("Date", modified)], false),
            (modified, vec![("Last-Modified", later), ("Date", later)], false),
        ] {
            assert_eq!(if_range_matches(value.as_bytes(), &fields(&response)), matches, "{value} {response:?}");
        }
    }

    #[test]
    fn origins_end_at_the_host() {
        for (url, expected) in [
            ("https://a.example/b?c", Some("https://a.example")),
            ("http://a.example:8080?x", Some("http://a.example:8080")),
            ("https://a.example:443/", Some("https://a.example")),
            ("http://a.example:80", Some("http://a.example")),
            ("ftp://a.example/", None),
            ("https://", None),
        ] {
            assert_eq!(origin(url), expected, "{url}");
        }
    }
}
