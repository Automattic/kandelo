use super::{Content, Entry, valid_name};
use runtime_core::rootfs;
use std::collections::BTreeMap;
use wasm_posix_shared::{Errno, mode};

pub(super) enum File {
    Required,
    Prefer,
    Set(String),
}

impl File {
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "required" => Ok(Self::Required),
            "prefer" => Ok(Self::Prefer),
            value => value
                .strip_prefix("set:")
                .filter(|name| valid_name(name, false))
                .map(|name| Self::Set(name.into()))
                .ok_or_else(|| format!("invalid inherit={value}")),
        }
    }
}

fn resident(entry: &Entry) -> Result<bool, String> {
    let path = &entry.path;
    let stat_path = || {
        let resolved = rootfs::resolve_read_symlinks(path.as_bytes())?;
        let stat = rootfs::lstat(&resolved)?;
        let (deferred, ..) = rootfs::lazy_info(&resolved)?;
        Ok((stat, deferred))
    };
    let (stat, deferred) = match stat_path() {
        Ok(info) => info,
        Err(Errno::ENOENT) => return Ok(false),
        Err(error) => return Err(format!("{}: inspect {path}: {error:?}", entry.location)),
    };
    let executable = entry.mode & 0o111 != 0;
    if deferred
        || stat.st_mode & mode::S_IFMT != mode::S_IFREG
        || (executable && stat.st_mode & 0o111 == 0)
    {
        let kind = if executable { "executable" } else { "file" };
        return Err(format!(
            "{}: {path} in the base image must be a resident regular {kind}",
            entry.location,
        ));
    }
    Ok(true)
}

// All decisions are made against the unmodified base. Entries that reuse the
// base still reserve their paths during overlay collision checks.
pub(super) fn resolve(stages: &mut [Vec<Entry>]) -> Result<(), String> {
    let mut sets = BTreeMap::new();
    for entry in stages.iter_mut().flatten() {
        let Some(rule) = &entry.inheritance else {
            continue;
        };
        let keep = resident(entry)?;
        match rule {
            File::Required if !keep => {
                return Err(format!(
                    "{}: base image must provide {}",
                    entry.location, entry.path,
                ));
            }
            File::Set(name) => {
                let prior = sets.insert(name, keep);
                if prior.is_some_and(|prior| prior != keep) {
                    return Err(format!(
                        "{}: base image has an incomplete resident {name} set",
                        entry.location,
                    ));
                }
            }
            _ => {}
        }
        if keep {
            entry.content = Content::InheritedResident;
        }
    }
    Ok(())
}
