//! The names artifacts are asked for by.
//!
//! A resolver path is a portable, slash-separated name such as
//! `programs/bash/bash.wasm`, not a host path. Aliases (`pkg/../pkg`) are
//! refused rather than normalized, so a name cannot reach a package's file
//! without passing that package's checks.

pub const ARCHES: [&str; 2] = ["wasm32", "wasm64"];

pub fn is_portable(path: &str) -> bool {
    let drive = path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic();
    !drive
        && !path.contains(['\\', '\0'])
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

pub(crate) fn is_package_name(name: &str) -> bool {
    is_portable(name) && !name.contains(['/', '@'])
}

/// `programs/<x>` means `programs/wasm32/<x>`: most callers run wasm32
/// programs, and one that wants the wasm64 build names it.
pub fn with_default_arch(path: &str) -> Result<String, String> {
    if !is_portable(path) {
        return Err(format!(
            "Binary resolver path must be a normalized portable relative path: {path:?}"
        ));
    }
    Ok(match path.strip_prefix("programs/") {
        Some(tail) if !ARCHES.contains(&tail.split('/').next().unwrap_or("")) => {
            format!("programs/wasm32/{tail}")
        }
        _ => path.to_string(),
    })
}

/// The parts of `programs/<arch>/<rest>`.
pub(crate) fn program_parts(adjusted: &str) -> Option<(&str, &str)> {
    let (arch, rest) = adjusted.strip_prefix("programs/")?.split_once('/')?;
    ARCHES.contains(&arch).then_some((arch, rest))
}

/// Where a package's retained original program is mirrored.
pub fn original_companion(package: &str, arch: &str, cache_key: &str, artifact: &str) -> String {
    format!("programs/{arch}/.originals/{package}/{cache_key}/{artifact}")
}

pub(crate) fn is_original_companion(adjusted: &str) -> bool {
    program_parts(adjusted).is_some_and(|(_, rest)| rest.starts_with(".originals/"))
}

/// What a lazy address recorded in an image asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LazyAsset {
    /// `binaries/<path>` or `kandelo-lazy:programs/<path>`.
    Artifact(String),
    /// Any other relative address: a file below the repository root.
    Literal(String),
}

/// Read a lazy address. Images are untrusted input, so an address that would
/// leave the repository is an error.
pub(crate) fn lazy_asset(url: &str) -> Result<LazyAsset, String> {
    let relative = url.trim_start_matches('/');
    if let Some(path) = lazy_artifact_path(relative) {
        return Ok(LazyAsset::Artifact(path));
    }
    if relative.contains('\0') || relative.split(['/', '\\']).any(|part| part == "..") {
        return Err(format!(
            "Lazy asset URL must name a path inside the repository root: {url:?}"
        ));
    }
    Ok(LazyAsset::Literal(relative.to_string()))
}

fn lazy_artifact_path(relative: &str) -> Option<String> {
    let decoded = if let Some(encoded) = relative.strip_prefix("binaries/") {
        encoded.split('/').map(percent_decode).collect::<Option<Vec<_>>>()?.join("/")
    } else {
        let member = relative.strip_prefix("kandelo-lazy:programs/")?;
        let parts = member.split('/').map(percent_decode).collect::<Option<Vec<_>>>()?;
        // An encoded separator, or an escape left after decoding, would give
        // one file two names.
        let one_name = member.len() <= 4096
            && !member.contains(['?', '#'])
            && parts.iter().all(|part| !part.contains(['/', '\\']) && !has_escape(part));
        if !one_name {
            return None;
        }
        with_default_arch(&format!("programs/{}", parts.join("/"))).ok()?
    };
    is_portable(&decoded).then_some(decoded)
}

fn escaped_byte(text: &[u8]) -> Option<u8> {
    let [b'%', high, low, ..] = text else { return None };
    let digit = |byte: &u8| (*byte as char).to_digit(16);
    Some((digit(high)? * 16 + digit(low)?) as u8)
}

fn has_escape(text: &str) -> bool {
    let bytes = text.as_bytes();
    (0..bytes.len()).any(|at| escaped_byte(&bytes[at..]).is_some())
}

fn percent_decode(text: &str) -> Option<String> {
    let mut rest = text.as_bytes();
    let mut decoded = Vec::with_capacity(rest.len());
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            decoded.push(escaped_byte(rest)?);
            rest = &rest[3..];
        } else {
            decoded.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(decoded).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(path: &str) -> Result<LazyAsset, String> {
        Ok(LazyAsset::Artifact(path.into()))
    }

    fn literal(path: &str) -> Result<LazyAsset, String> {
        Ok(LazyAsset::Literal(path.into()))
    }

    #[test]
    fn a_program_path_without_an_architecture_is_wasm32() {
        assert_eq!(with_default_arch("programs/a.wasm").unwrap(), "programs/wasm32/a.wasm");
        assert_eq!(with_default_arch("programs/wasm64/a.wasm").unwrap(), "programs/wasm64/a.wasm");
        assert_eq!(with_default_arch("kernel.wasm").unwrap(), "kernel.wasm");
    }

    #[test]
    fn aliases_are_refused() {
        for path in [
            "", "/a", "a//b", "a/", "./a", "a/./b", "a/../b", "..", "a\\b", "a\0b", "C:/a", "c:a",
        ] {
            assert!(with_default_arch(path).is_err(), "{path:?}");
        }
    }

    #[test]
    fn lazy_addresses_name_artifacts() {
        assert_eq!(lazy_asset("binaries/programs/a%20b.wasm"), artifact("programs/a b.wasm"));
        assert_eq!(lazy_asset("//binaries/kernel.wasm"), artifact("kernel.wasm"));
        assert_eq!(
            lazy_asset("kandelo-lazy:programs/git/git.wasm"),
            artifact("programs/wasm32/git/git.wasm")
        );
        assert_eq!(
            lazy_asset("kandelo-lazy:programs/wasm64/x.zip"),
            artifact("programs/wasm64/x.zip")
        );
    }

    #[test]
    fn other_relative_addresses_are_files_in_the_repository() {
        for url in [
            "assets/x.bin",
            "binaries/bad%zz",
            "binaries/a%ff",
            "kandelo-lazy:programs/a%2Fb",
            "kandelo-lazy:programs/a%2541",
            "kandelo-lazy:other/x",
        ] {
            assert_eq!(lazy_asset(url), literal(url), "{url}");
        }
    }

    #[test]
    fn a_lazy_address_cannot_leave_the_repository() {
        for url in ["../x", "a/../../x", "a\\..\\x", "binaries/../../x", "/a\0b"] {
            assert!(lazy_asset(url).is_err(), "{url:?}");
        }
        assert_eq!(lazy_asset("binaries/%2e%2e/x"), literal("binaries/%2e%2e/x"));
    }
}
