//! Generate the shell's ScummVM download catalog from its tracked data.

use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::Path;

const USAGE: &str = "usage: xtask vfs-image prepare-shell-scummvm <catalog.json> <demo.json>";
const PLAY_COMMAND: &str = "/usr/bin/scummvm-play ";

#[derive(Deserialize)]
pub(super) struct Catalog {
    version: u32,
    games: Vec<Game>,
    unavailable: Vec<Unavailable>,
}

#[derive(Deserialize)]
struct Game {
    id: String,
    title: String,
    engine: String,
    url: String,
    sha256: String,
    bytes: u64,
}

#[derive(Deserialize)]
struct Unavailable {
    id: String,
    title: String,
    reason: String,
}

impl Catalog {
    pub(super) fn load(path: &Path) -> Result<Self, String> {
        let bytes = crate::local_build::read_stable_file(path, 1, 64 << 10, "ScummVM catalog")?;
        Self::parse(&bytes).map_err(|error| format!("{}: {error}", path.display()))
    }

    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let catalog: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if catalog.version != 1 {
            return Err("ScummVM catalog must be version 1".into());
        }
        let mut ids = BTreeSet::new();
        for (id, title, field, text) in catalog
            .games
            .iter()
            .map(|game| (&game.id, &game.title, "engine", &game.engine))
            .chain(
                catalog
                    .unavailable
                    .iter()
                    .map(|game| (&game.id, &game.title, "reason", &game.reason)),
            )
        {
            if !id.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            }) || !ids.insert(id)
            {
                return Err(format!("invalid or duplicate ScummVM game ID {id:?}"));
            }
            for (field, text) in [("title", title), (field, text)] {
                if text.is_empty() || text.contains(['\t', '\r', '\n']) {
                    return Err(format!("ScummVM {id}.{field} must be one line of text"));
                }
            }
        }
        for game in &catalog.games {
            // Parse locally. The URL is fetched by the guest on request.
            let url = ureq::get(&game.url).request_url();
            if game.url.contains(['\t', '\r', '\n'])
                || !url.is_ok_and(|url| {
                    url.scheme() == "https"
                        && url.host() == "downloads.scummvm.org"
                        && url.path().starts_with("/frs/")
                })
            {
                return Err(format!(
                    "ScummVM {} must download over HTTPS from the project's /frs/ archive",
                    game.id
                ));
            }
            super::digest(&game.sha256).map_err(|error| format!("ScummVM {}: {error}", game.id))?;
            if !(1..(1 << 53)).contains(&game.bytes) {
                return Err(format!(
                    "ScummVM {} needs its archive size in bytes",
                    game.id
                ));
            }
        }
        Ok(catalog)
    }

    pub(super) fn tsv(&self) -> String {
        let mut text = String::new();
        for Game {
            id,
            title,
            url,
            sha256,
            bytes,
            ..
        } in &self.games
        {
            writeln!(
                text,
                "{id}\t{bytes}\t{}\t{sha256}\t{url}\t{title}",
                download_size(*bytes)
            )
            .expect("writing to String");
        }
        text
    }

    pub(super) fn verify_demo_menu(&self, demo: &[u8]) -> Result<(), String> {
        let demo: Value = serde_json::from_slice(demo).map_err(|error| error.to_string())?;
        let Some(profile) = demo["profiles"].get("scummvm") else {
            return Ok(());
        };
        let actions = profile["dockActions"]
            .as_array()
            .ok_or("missing ScummVM dock actions")?;
        let mut menu = None;
        for action in actions {
            if let Some(restart) = action.get("restart")
                && !restart
                    .as_str()
                    .and_then(|command| command.strip_prefix(PLAY_COMMAND))
                    .is_some_and(|id| self.games.iter().any(|game| game.id == id))
            {
                return Err("ScummVM dock restart must name a catalog game".into());
            }
            if action["id"] == "freeware" && menu.replace(&action["menu"]).is_some() {
                return Err("duplicate ScummVM freeware menu".into());
            }
        }
        let expected = self
            .games
            .iter()
            .map(|game| {
                json!({
                    "id": game.id,
                    "label": game.title,
                    "detail": download_size(game.bytes),
                    "restart": format!("{PLAY_COMMAND}{}", game.id),
                })
            })
            .chain(self.unavailable.iter().map(|game| {
                json!({
                    "id": game.id,
                    "label": game.title,
                    "unavailable": game.reason,
                })
            }))
            .collect();
        if menu != Some(&Value::Array(expected)) {
            return Err("ScummVM freeware menu must match the download catalog".into());
        }
        Ok(())
    }
}

fn download_size(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{} MB", (bytes + 500_000) / 1_000_000)
    } else {
        format!("{} KB", ((bytes + 500) / 1000).max(1))
    }
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    let [catalog, demo] = args else {
        return Err(USAGE.into());
    };
    let catalog = Catalog::load(Path::new(catalog))?;
    let demo = crate::local_build::read_stable_file(Path::new(demo), 1, 256 << 10, "shell demo")?;
    catalog.verify_demo_menu(&demo)?;
    io::stdout()
        .lock()
        .write_all(catalog.tsv().as_bytes())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str =
        include_str!("../../../../packages/registry/shell/scummvm-freeware-games.json");
    const DEMO: &str =
        include_str!("../../../../packages/registry/shell/source-rootfs-shell-demo-profiles.json");

    #[test]
    fn generates_the_tracked_catalog_and_checks_its_menu() {
        let catalog = Catalog::parse(SOURCE.as_bytes()).unwrap();
        catalog.verify_demo_menu(DEMO.as_bytes()).unwrap();
        catalog.verify_demo_menu(br#"{"profiles":{}}"#).unwrap();
        assert!(catalog.tsv().starts_with("steel-sky\t69377781\t69 MB\t"));
        let drift = DEMO.replace("69 MB", "70 MB");
        assert!(
            catalog
                .verify_demo_menu(drift.as_bytes())
                .unwrap_err()
                .contains("match")
        );
    }

    #[test]
    fn rejects_duplicate_games_and_invalid_download_locators() {
        let duplicate = SOURCE.replace("\"id\": \"drascula\"", "\"id\": \"steel-sky\"");
        assert!(
            Catalog::parse(duplicate.as_bytes())
                .err()
                .unwrap()
                .contains("duplicate")
        );
        let unverified = SOURCE.replace(
            "downloads.scummvm.org/frs/",
            "downloads.scummvm.org/frs/../",
        );
        assert!(
            Catalog::parse(unverified.as_bytes())
                .err()
                .unwrap()
                .contains("HTTPS")
        );
    }
}
