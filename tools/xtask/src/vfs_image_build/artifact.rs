use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn text_path(path: &Path) -> Result<&str, String> {
    path.to_str()
        .filter(|value| !value.chars().any(char::is_control))
        .ok_or_else(|| format!("invalid artifact path {}", path.display()))
}

pub(super) fn portable(path: &Path) -> Result<&str, String> {
    let text = text_path(path)?;
    if text.contains('\\')
        || text.as_bytes().get(1) == Some(&b':')
        || !text.split('/').all(|part| !matches!(part, "" | "." | ".."))
    {
        return Err(format!(
            "expected a canonical relative artifact path: {text:?}"
        ));
    }
    Ok(text)
}

pub(super) fn checked_absolute(path: &Path) -> Result<(), String> {
    text_path(path)?;
    if !path.is_absolute() {
        return Err(format!(
            "expected an absolute resolver input: {}",
            path.display()
        ));
    }
    let real = path
        .canonicalize()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if real.as_os_str() != path.as_os_str() {
        return Err(format!(
            "resolver input is not an exact canonical path: {}",
            path.display()
        ));
    }
    Ok(())
}

pub(super) fn dependency_key(package: &str) -> String {
    format!(
        "WASM_POSIX_DEP_{}_DIR",
        package.to_ascii_uppercase().replace('-', "_")
    )
}

pub(super) fn dependency_root(
    package: &str,
    env: impl FnOnce(&str) -> Option<OsString>,
) -> Result<PathBuf, String> {
    let key = dependency_key(package);
    let root = PathBuf::from(env(&key).ok_or_else(|| format!("{key} is required"))?);
    checked_absolute(&root)?;
    if !root.is_dir() {
        return Err(format!("{key} must name a real directory"));
    }
    Ok(root)
}

pub(super) fn resolve(
    path: &Path,
    relative_override: Option<&Path>,
    package: &str,
    env: impl FnOnce(&str) -> Option<OsString>,
) -> Result<PathBuf, String> {
    let resolver_path = portable(path)?;
    let root = dependency_root(package, env)?;
    // Package-scoped runtime files keep their subtree in the output root.
    // Other resolver paths publish a file from the root under its basename.
    let relative = match relative_override {
        Some(path) => portable(path)?,
        None => resolver_path
            .strip_prefix(&format!("programs/{package}/"))
            .unwrap_or_else(|| {
                resolver_path
                    .rsplit('/')
                    .next()
                    .expect("canonical source path")
            }),
    };
    let source = root.join(relative);
    checked_absolute(&source)?;
    let metadata =
        fs::symlink_metadata(&source).map_err(|error| format!("{}: {error}", source.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "resolver output is not a regular file: {}",
            source.display()
        ));
    }
    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn resolves_exact_artifacts_by_owner_and_rejects_fallbacks() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        fs::create_dir(root.join("share")).unwrap();
        fs::write(root.join("tool.wasm"), b"test artifact").unwrap();
        fs::write(root.join("share/table"), b"test data").unwrap();
        symlink(root.join("tool.wasm"), root.join("alias")).unwrap();
        let resolver = |path: &str, source: Option<&str>| {
            resolve(
                Path::new(path),
                source.map(Path::new),
                "demo-tools",
                |key| {
                    assert_eq!(key, "WASM_POSIX_DEP_DEMO_TOOLS_DIR");
                    Some(root.clone().into_os_string())
                },
            )
        };
        assert_eq!(
            resolver("programs/wasm32/demo-tools/tool.wasm", None).unwrap(),
            root.join("tool.wasm")
        );
        assert_eq!(
            resolver("programs/demo-tools/share/table", None).unwrap(),
            root.join("share/table")
        );
        assert_eq!(
            resolver("tools", Some("share/table")).unwrap(),
            root.join("share/table")
        );
        assert!(resolver("tools", Some("../elsewhere")).is_err());
        assert!(resolver("programs/demo-tools/share", None).is_err());
        assert!(resolver("programs/demo-tools/alias", None).is_err());
        assert!(
            resolve(Path::new("tool.wasm"), None, "demo-tools", |_| None)
                .unwrap_err()
                .contains("WASM_POSIX_DEP_DEMO_TOOLS_DIR")
        );
    }
}
