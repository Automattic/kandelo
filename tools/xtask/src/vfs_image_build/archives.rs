use super::{Content, Entry, canonical_path, parse_replacements, valid_name, write_resident_file};
use runtime_core::{rootfs, seal, zip, zstd as kernel_zstd};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use wasm_posix_shared::Errno;

#[derive(Debug, PartialEq, Eq)]
enum Format {
    EagerZip,
    LazyZip,
    LazyZstd,
}

#[derive(Debug)]
enum ModePolicy {
    Fixed,
    PreserveExecutable,
    Preserve,
}

#[derive(Debug)]
pub(super) struct Archive {
    pub(super) base: String,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) package: Option<String>,
    pub(super) id: Option<String>,
    pub(super) replaces: Vec<String>,
    pub(super) replaces_archive: Option<String>,
    url: String,
    src: Option<String>,
    format: Format,
    /// The file a `format=zstd` archive decompresses to, relative to `base`.
    member: Option<String>,
    file_mode: Option<u32>,
    dir_mode: Option<u32>,
    mode_policy: ModePolicy,
    shared_memory_identity: Option<(usize, [u8; 32])>,
}

fn relative_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    !(bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/")
        && !path.contains(['\\', '\0'])
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

pub(super) fn validate_replaced_archive(value: &str) -> Result<(), String> {
    let reference = value
        .strip_prefix("kandelo-lazy:")
        .filter(|path| relative_path(path))
        .ok_or("expected a kandelo-lazy: archive reference")?;
    super::artifact::portable(Path::new(reference))?;
    Ok(())
}

fn number(value: &str, base: u32, field: &str) -> Result<u32, String> {
    if value.starts_with('+') {
        return Err(format!("invalid {field}={value}"));
    }
    u32::from_str_radix(value, base).map_err(|_| format!("invalid {field}={value}"))
}

impl Archive {
    pub(super) fn is_zstd(&self) -> bool {
        self.format == Format::LazyZstd
    }

    pub(super) fn parse<'a>(
        lazy: bool,
        fields: impl Iterator<Item = &'a str>,
    ) -> Result<Self, String> {
        let mut archive = Self {
            base: "/".into(),
            uid: 0,
            gid: 0,
            package: None,
            id: None,
            replaces: Vec::new(),
            replaces_archive: None,
            url: String::new(),
            src: None,
            format: if lazy {
                Format::LazyZip
            } else {
                Format::EagerZip
            },
            member: None,
            file_mode: (!lazy).then_some(0o644),
            dir_mode: (!lazy).then_some(0o755),
            mode_policy: ModePolicy::Fixed,
            shared_memory_identity: None,
        };
        let mut seen = BTreeSet::new();
        for field in fields {
            let (key, value) = field.split_once('=').ok_or("expected archive key=value")?;
            if value.is_empty() || !seen.insert(key) {
                return Err(format!("empty or duplicate archive field {key:?}"));
            }
            match key {
                "url" => archive.url = value.into(),
                "base" if canonical_path(value) => archive.base = value.into(),
                "base" => {
                    return Err("archive base= must be a canonical absolute POSIX path".into());
                }
                "src" if lazy => archive.src = Some(value.into()),
                "format" if lazy && value == "zstd" => archive.format = Format::LazyZstd,
                "format" if lazy && value == "zip" => {}
                "replaces_archive" if !lazy => {
                    validate_replaced_archive(value)?;
                    archive.replaces_archive = Some(value.into());
                }
                "uid" => archive.uid = number(value, 10, key)?,
                "gid" => archive.gid = number(value, 10, key)?,
                "fmode" => archive.file_mode = Some(number(value, 8, key)?),
                "dmode" => archive.dir_mode = Some(number(value, 8, key)?),
                "fmode_policy" => {
                    archive.mode_policy = match value {
                        "fixed" => ModePolicy::Fixed,
                        "preserve-executable" => ModePolicy::PreserveExecutable,
                        "preserve" => ModePolicy::Preserve,
                        _ => return Err(format!("invalid archive fmode_policy={value}")),
                    };
                }
                "member" if !lazy => return Err("member= requires a lazy archive".into()),
                "member" if relative_path(value) => archive.member = Some(value.into()),
                "member" => {
                    return Err("member= must be a canonical relative path".into());
                }
                "id" if valid_name(value, true) => archive.id = Some(value.into()),
                "package" if valid_name(value, false) => archive.package = Some(value.into()),
                "replaces" => archive.replaces = parse_replacements(value)?,
                _ => return Err(format!("unsupported archive field {field:?}")),
            }
        }
        if archive.url.is_empty() {
            return Err("archive requires url=".into());
        }
        let zstd = archive.format == Format::LazyZstd;
        if (zstd && !archive.url.ends_with(".zst")) || zstd != archive.member.is_some() {
            return Err(
                "format=zstd requires a .zst URL and member=, and only it takes member=".into(),
            );
        }
        if lazy
            && matches!(archive.mode_policy, ModePolicy::PreserveExecutable)
            && (archive.file_mode.is_none() || archive.format == Format::LazyZstd)
        {
            return Err("preserve-executable requires fmode= and a ZIP archive".into());
        }
        Ok(archive)
    }

    /// The directive's declared fields, as `vfs-image entries --json` reports
    /// them: each manifest key in camelCase, with the defaults the builder
    /// applies filled in so a reader does not restate them.
    pub(super) fn describe(&self, out: &mut serde_json::Map<String, serde_json::Value>) {
        use serde_json::Value;
        out.insert("url".into(), self.url.clone().into());
        out.insert("base".into(), self.base.clone().into());
        if let Some(src) = &self.src {
            out.insert("src".into(), src.clone().into());
        }
        if self.format != Format::EagerZip {
            // The resolver path the builder indexes: src=, or the address
            // without its kandelo-lazy: scheme.
            out.insert("artifact".into(), self.source().to_owned().into());
        }
        if self.format != Format::EagerZip {
            let format = if self.is_zstd() { "zstd" } else { "zip" };
            out.insert("format".into(), format.into());
        }
        if let Some(member) = &self.member {
            out.insert("member".into(), member.clone().into());
        }
        if let Some(mode) = self.file_mode {
            out.insert("fmode".into(), mode.into());
        }
        if let Some(mode) = self.dir_mode {
            out.insert("dmode".into(), mode.into());
        }
        let policy = match self.mode_policy {
            ModePolicy::Fixed => "fixed",
            ModePolicy::PreserveExecutable => "preserve-executable",
            ModePolicy::Preserve => "preserve",
        };
        out.insert("fmodePolicy".into(), policy.into());
        out.insert("uid".into(), self.uid.into());
        out.insert("gid".into(), self.gid.into());
        if let Some(reference) = &self.replaces_archive {
            out.insert("replacesArchive".into(), Value::from(reference.clone()));
        }
    }

    pub(super) fn shared_memory(
        base: String,
        package: String,
        url: String,
        source: String,
        size: usize,
        digest: [u8; 32],
    ) -> Self {
        Self {
            base,
            uid: 0,
            gid: 0,
            package: Some(package),
            id: None,
            replaces: Vec::new(),
            replaces_archive: None,
            url,
            src: Some(source),
            format: Format::LazyZip,
            member: None,
            file_mode: Some(0o755),
            dir_mode: None,
            mode_policy: ModePolicy::Fixed,
            shared_memory_identity: Some((size, digest)),
        }
    }

    fn path(&self, member: &str) -> String {
        format!("{}/{}", self.base.trim_end_matches('/'), member)
    }

    /// The address a lazy archive is fetched from; `None` for an eager one.
    pub(super) fn lazy_url(&self) -> Option<&str> {
        (self.format != Format::EagerZip).then_some(self.url.as_str())
    }

    pub(super) fn source(&self) -> &str {
        self.src.as_deref().unwrap_or_else(|| {
            if self.format == Format::EagerZip {
                &self.url
            } else {
                self.url.strip_prefix("kandelo-lazy:").unwrap_or(&self.url)
            }
        })
    }

    pub(super) fn bind_source(&mut self, package: &str) -> Result<(), String> {
        let source = super::artifact::resolve(Path::new(self.source()), None, package, |key| {
            std::env::var_os(key)
        })?;
        self.src = Some(super::artifact::text_path(&source)?.into());
        Ok(())
    }

    pub(super) fn make_eager(&mut self) -> Result<(), String> {
        match self.format {
            Format::EagerZip => Ok(()),
            Format::LazyZip if self.shared_memory_identity.is_none() => {
                self.src = Some(self.source().to_owned());
                self.format = Format::EagerZip;
                Ok(())
            }
            _ => Err("eager overlays require an unpackable ZIP archive".into()),
        }
    }

    fn file_permissions(&self, mode: u32, unix: bool) -> u32 {
        match (&self.mode_policy, self.file_mode) {
            (ModePolicy::Preserve, _) | (_, None) => mode & 0o7777,
            (ModePolicy::PreserveExecutable, Some(base)) if unix => base | (mode & 0o111),
            (_, Some(base)) => base,
        }
    }
}

enum MemberContent {
    Directory,
    Link(Vec<u8>),
    ZipFile(zip::ZipEntry),
    ZstdFile(u64),
}

struct Member {
    path: String,
    mode: u32,
    content: MemberContent,
    skip: bool,
}

impl Member {
    fn is_dir(&self) -> bool {
        matches!(self.content, MemberContent::Directory)
    }

    fn is_regular(&self) -> bool {
        matches!(
            self.content,
            MemberContent::ZipFile(_) | MemberContent::ZstdFile(_)
        )
    }

    fn is_link(&self) -> bool {
        matches!(self.content, MemberContent::Link(_))
    }
}

pub(super) struct PlannedArchive<'a> {
    spec: &'a Archive,
    location: &'a str,
    length: u64,
    sha256: [u8; 32],
    /// The archive itself, if its files are read again after planning. The
    /// others are not kept: an image can have more archives than a 32-bit
    /// build of this tool has memory.
    bytes: Option<Vec<u8>>,
    members: Vec<Member>,
}

impl PlannedArchive<'_> {
    fn extract(&self, entry: &zip::ZipEntry) -> Result<Vec<u8>, String> {
        let bytes = self.bytes.as_deref().ok_or("its archive was not kept")?;
        zip::extract(bytes, entry).map_err(|error| format!("{error:?}"))
    }

    pub(super) fn location(&self) -> &str {
        self.location
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = (&str, bool)> {
        self.members
            .iter()
            .filter(|m| !m.skip)
            .map(|m| (m.path.as_str(), m.is_dir()))
    }

    pub(super) fn replacements(&self) -> &[String] {
        &self.spec.replaces
    }

    pub(super) fn replaced_archive(&self) -> Option<&str> {
        self.spec.replaces_archive.as_deref()
    }

    pub(super) fn id(&self) -> Option<&str> {
        self.spec.id.as_deref()
    }

    pub(super) fn verify_resident_replacements(
        &self,
        mut source: impl FnMut(rootfs::ByteReq, &mut [u8]) -> Result<usize, Errno>,
    ) -> Result<(), String> {
        let replace = self.replacements();
        let files: Vec<_> = self
            .members
            .iter()
            .filter(|member| !member.is_dir())
            .collect();
        if self.spec.format != Format::LazyZip || files.len() != replace.len() || files.is_empty() {
            return Err(format!(
                "{}: archive must contain exactly its replacement files",
                self.location
            ));
        }
        let mut inodes = BTreeSet::new();
        for member in files {
            let path = &member.path;
            let MemberContent::ZipFile(zip_entry) = &member.content else {
                return Err(format!(
                    "{}: replacement {path} must be a regular ZIP member",
                    self.location
                ));
            };
            if !replace.contains(path) {
                return Err(format!(
                    "{}: archive contains undeclared replacement {path}",
                    self.location
                ));
            }
            let bytes = self
                .extract(zip_entry)
                .map_err(|error| format!("extract replacement {path}: {error}"))?;
            let (stat, resident) = super::compose::read_resident(path, bytes.len(), &mut source)?;
            if (stat.st_mode & 0o7777, stat.st_uid, stat.st_gid) != (0o644, 0, 0)
                || resident != bytes
                || !inodes.insert(stat.st_ino)
            {
                return Err(format!(
                    "{}: base file {path} does not match the replacement archive",
                    self.location
                ));
            }
        }
        Ok(())
    }
}

fn zip_member(spec: &Archive, bytes: &[u8], entry: zip::ZipEntry) -> Result<Member, String> {
    let name = std::str::from_utf8(&entry.name).map_err(|_| "invalid UTF-8 ZIP member name")?;
    let directory = name.ends_with('/');
    let member = name.strip_suffix('/').unwrap_or(name);
    if !relative_path(member) {
        return Err(format!("invalid canonical ZIP member name {name:?}"));
    }
    let path = spec.path(member);
    if spec.format != Format::EagerZip
        && (member.len() > runtime_core::sdef::MAX_SOURCE_PATH_LEN as usize
            || path.len() > runtime_core::sdef::MAX_SOURCE_PATH_LEN as usize)
    {
        return Err(format!("lazy archive member path is too long: {path:?}"));
    }
    let unix = entry.creator_os == 3;
    let mode = if unix {
        entry.external_attrs >> 16
    } else if name.starts_with("bin/")
        || name.starts_with("sbin/")
        || name.contains("/bin/")
        || name.contains("/sbin/")
    {
        0o755
    } else {
        0o644
    };
    let symlink = unix && mode & 0o170000 == 0o120000;
    let (mode, content) = match (directory, symlink) {
        (true, true) => {
            return Err(format!(
                "conflicting directory and symlink types for {name:?}"
            ));
        }
        (true, false) => (
            spec.dir_mode.unwrap_or(mode & 0o7777),
            MemberContent::Directory,
        ),
        (false, true) => {
            let target = zip::extract(bytes, &entry)
                .map_err(|error| format!("extract symlink {path:?}: {error:?}"))?;
            if target.is_empty() || target.contains(&0) || std::str::from_utf8(&target).is_err() {
                return Err(format!(
                    "symlink {path:?} requires a nonempty UTF-8 target without NUL"
                ));
            }
            (0o777, MemberContent::Link(target))
        }
        (false, false) => (
            spec.file_permissions(mode, unix),
            MemberContent::ZipFile(entry),
        ),
    };
    Ok(Member {
        path,
        mode,
        content,
        skip: false,
    })
}

pub(super) fn copy_zstd_member(bytes: &[u8], output: &mut impl io::Write) -> Result<u64, String> {
    const MAX_EXPANSION: u64 = 1 << 30;
    let mut decoder = zstd::stream::read::Decoder::new(bytes)
        .map_err(|error| format!("open Zstandard archive: {error}"))?;
    decoder
        .window_log_max(30)
        .map_err(|error| error.to_string())?;
    let size = io::copy(&mut decoder.take(MAX_EXPANSION + 1), output)
        .map_err(|error| format!("decode Zstandard archive: {error}"))?;
    if size > MAX_EXPANSION {
        return Err("Zstandard archive expands beyond 1 GiB".into());
    }
    Ok(size)
}

fn open<'a>(
    spec: &'a Archive,
    location: &'a str,
    repo: &Path,
) -> Result<PlannedArchive<'a>, String> {
    let source = repo.join(spec.source());
    let bytes = if let Some((size, _)) = spec.shared_memory_identity {
        crate::local_build::read_stable_file(&source, size, size, "shared-memory archive")?
    } else {
        fs::read(&source).map_err(|error| format!("{}: {error}", source.display()))?
    };
    let sha256 = <[u8; 32]>::from(Sha256::digest(&bytes));
    if spec
        .shared_memory_identity
        .is_some_and(|(_, expected)| expected != sha256)
    {
        return Err("shared-memory archive differs from the resolver digest".into());
    }
    let window_error = |name: &str| {
        format!("{name}: the kernel cannot decode this Zstandard frame; its window may exceed 8 MiB")
    };
    let members = if spec.format == Format::LazyZstd {
        if !kernel_zstd::accepts_window(&bytes) {
            return Err(window_error(&spec.url));
        }
        let size = copy_zstd_member(&bytes, &mut io::sink())?;
        vec![Member {
            path: spec.path(spec.member.as_deref().expect("format=zstd has member=")),
            mode: spec.file_mode.unwrap_or(0o755),
            content: MemberContent::ZstdFile(size),
            skip: false,
        }]
    } else {
        let entries = zip::read_central_directory(&bytes)
            .map_err(|error| format!("read ZIP central directory: {error:?}"))?;
        // An eager archive's members are decoded by the build itself.
        for entry in entries.iter().filter(|_| spec.format == Format::LazyZip) {
            let name = String::from_utf8_lossy(&entry.name);
            if !zip::accepts_window(&bytes, entry)
                .map_err(|error| format!("read ZIP member {name}: {error:?}"))?
            {
                return Err(window_error(&name));
            }
        }
        entries
            .into_iter()
            .map(|entry| zip_member(spec, &bytes, entry))
            .collect::<Result<Vec<_>, _>>()?
    };
    if spec.shared_memory_identity.is_some()
        && !matches!(members.as_slice(), [only] if only.is_regular() && only.path == spec.path("program.wasm"))
    {
        return Err("shared-memory archive must contain only program.wasm".into());
    }
    if !members.iter().any(|m| m.is_regular() || m.is_link()) {
        return Err("contains no files or symlinks".into());
    }
    Ok(PlannedArchive {
        spec,
        location,
        length: bytes.len() as u64,
        sha256,
        bytes: (spec.format == Format::EagerZip || !spec.replaces.is_empty()).then_some(bytes),
        members,
    })
}

fn parents(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').skip(1).map(|(end, _)| &path[..end])
}

pub(super) fn plan<'a>(
    entries: &'a [Entry],
    repo: &Path,
) -> Result<Vec<PlannedArchive<'a>>, String> {
    let mut archives = Vec::new();
    let mut nodes = BTreeMap::new();
    for entry in entries {
        match &entry.content {
            Content::Archive(archive) => {
                archives.push(open(archive, &entry.location, repo).map_err(|error| {
                    format!("{}: archive {:?}: {error}", entry.location, archive.url)
                })?)
            }
            Content::RetireArchive(_) => {}
            _ => {
                nodes.insert(entry.path.as_str(), entry);
            }
        }
    }

    let mut paths = BTreeMap::<&str, bool>::new();
    for archive in &mut archives {
        let mut local_paths = BTreeSet::new();
        for member in &mut archive.members {
            let path = member.path.as_str();
            let directory = member.is_dir();
            if (!local_paths.insert(path) && archive.spec.format != Format::EagerZip)
                || paths.get(path).is_some_and(|&prior| !directory || !prior)
            {
                return Err(format!(
                    "{}: archive collision at {path:?}",
                    archive.location
                ));
            }
            paths.insert(path, directory);

            if let Some(node) = nodes.get(path) {
                match (&node.content, directory, &archive.spec.format) {
                    (Content::Directory | Content::ImportedDirectory, true, _) => {}
                    (Content::File(Some(source)), false, Format::EagerZip) if !node.materialize => {
                        member.skip = true;
                        eprintln!(
                            "vfs-image: warning: {} src={} overrides archive member {path:?} from {}",
                            node.location,
                            source.display(),
                            archive.location
                        );
                    }
                    _ => {
                        return Err(format!(
                            "{}: archive member {path:?} collides with manifest entry at {}",
                            archive.location, node.location
                        ));
                    }
                }
            }
        }
    }

    for path in paths.keys().copied().chain(nodes.keys().copied()) {
        if let Some(ancestor) = parents(path).find(|ancestor| {
            paths.get(ancestor) == Some(&false)
                || nodes
                    .get(ancestor)
                    .is_some_and(|node| !node.content.is_directory())
        }) {
            return Err(format!(
                "path {path:?} descends through non-directory {ancestor:?}"
            ));
        }
    }
    Ok(archives)
}

pub(super) fn install(
    archives: Vec<PlannedArchive<'_>>,
    archive_id: &mut u32,
) -> Result<(), String> {
    for mut archive in archives {
        let id = if archive.spec.format == Format::EagerZip {
            None
        } else {
            *archive_id = archive_id.checked_add(1).ok_or("archive IDs exhausted")?;
            Some(*archive_id)
        };
        let result = install_archive(&mut archive, id);
        result.map_err(|error| {
            format!(
                "{}: archive {:?}: {error}",
                archive.location, archive.spec.url
            )
        })?;
    }
    Ok(())
}

fn install_archive(
    archive: &mut PlannedArchive<'_>,
    id: Option<u32>,
) -> Result<(), String> {
    let spec = archive.spec;
    let check = |path: &str, result: Result<(), Errno>| {
        result.map_err(|error| format!("{path:?}: {error:?}"))
    };
    if id.is_none() {
        // Stable ordering: directories by depth, then files, then symlinks.
        archive.members.sort_by_key(|member| match member.content {
            MemberContent::Directory => (0, member.path.bytes().filter(|b| *b == b'/').count()),
            MemberContent::Link(_) => (2, 0),
            _ => (1, 0),
        });
    } else {
        // Lazy registration preserves member order after the explicit directories.
        archive.members.sort_by_key(|member| !member.is_dir());
    }
    if let Some(id) = id.filter(|_| archive.members.iter().any(Member::is_regular)) {
        check(
            &spec.base,
            rootfs::declare_archive(id, archive.length),
        )?;
        check(
            &spec.base,
            rootfs::set_archive_source(id, spec.url.as_bytes(), &archive.sha256),
        )?;
        if spec.format == Format::LazyZip {
            let descriptor = serde_json::to_vec(&serde_json::json!({ "mountPrefix": spec.base }))
                .map_err(|error| error.to_string())?;
            let payload = seal::encode_ref(&seal::ArchivePayloadRef {
                descriptor: &descriptor,
                seal: seal::SealStateRef::None,
            })
            .map_err(|error| format!("encode archive descriptor: {error:?}"))?;
            check(&spec.base, rootfs::set_archive_payload(id, &payload))?;
        }
    }
    let mut buffer = Vec::new();
    for member in archive.members.iter().filter(|m| !m.skip) {
        let path = member.path.as_bytes();
        if !member.is_dir() || id.is_some() {
            check(
                &member.path,
                rootfs::mkdir_parents_checked(
                    path,
                    spec.dir_mode.unwrap_or(0o755),
                    spec.uid,
                    spec.gid,
                )
                .map(|_| ()),
            )?;
        }
        let (source, size) = match &member.content {
            MemberContent::Directory => {
                match rootfs::mkdir(path, member.mode, spec.uid, spec.gid) {
                    Ok(()) | Err(Errno::EEXIST) => {}
                    Err(error) => check(&member.path, Err(error))?,
                }
                continue;
            }
            MemberContent::Link(target) => {
                check(
                    &member.path,
                    rootfs::symlink(target, path, spec.uid, spec.gid),
                )?;
                continue;
            }
            MemberContent::ZipFile(entry) if id.is_none() => {
                let bytes = archive
                    .extract(entry)
                    .map_err(|error| format!("extract {:?}: {error}", member.path))?;
                write_resident_file(path, member.mode, spec.uid, spec.gid, &mut &bytes[..], &mut buffer)
                    .map_err(|error| format!("{:?}: {error}", member.path))?;
                continue;
            }
            MemberContent::ZipFile(entry) => {
                (entry.name.as_slice(), u64::from(entry.uncompressed_size))
            }
            MemberContent::ZstdFile(size) => (&path[1..], *size),
        };
        check(
            &member.path,
            rootfs::insert_lazy_file(
                path,
                id.expect("deferred member has an archive"),
                source,
                size,
                member.mode,
                spec.uid,
                spec.gid,
                0,
                b"",
                b"",
                b"",
            ),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs_image_build::{build, read_manifest};
    use ::zip::{ZipWriter, write::SimpleFileOptions};
    use std::io::{Cursor, Write};
    use wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS;

    fn zip_fixture() -> Vec<u8> {
        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        archive
            .start_file(
                "bin/tool",
                SimpleFileOptions::default().unix_permissions(0o755),
            )
            .unwrap();
        archive.write_all(b"ZIP program").unwrap();
        archive.finish().unwrap().into_inner()
    }

    #[test]
    fn records_exact_lazy_archive_identities() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        let zip = zip_fixture();
        let zstd = zstd::bulk::compress(b"Zstandard program", 3).unwrap();
        fs::write(repo.join("bundle.zip"), &zip).unwrap();
        fs::write(repo.join("program.zst"), &zstd).unwrap();
        let manifest = repo.join("image.kandelo-manifest");
        fs::write(&manifest, concat!(
            "/usr d 0755\n",
            "lazy-archive url=kandelo-lazy:bundle.zip base=/usr uid=12 gid=34\n",
            "lazy-archive url=kandelo-lazy:program.zst base=/usr member=libexec/program format=zstd\n",
        )).unwrap();
        let entries = read_manifest(&[manifest.to_str().unwrap()]).unwrap();
        assert!(plan(&entries, repo).unwrap().iter().all(|archive| archive.bytes.is_none()));
        let disk = build(
            &entries,
            repo,
            repo,
            4 << 20,
            KANDELO_REFERENCE_EPOCH_MILLIS,
            b"",
        )
        .unwrap();

        rootfs::open_image(super::super::image_file::ImageFile::from_bytes(&disk).storage()).unwrap();
        for (path, source, uri, bytes, size) in [
            (
                "/usr/bin/tool",
                "bin/tool",
                "kandelo-lazy:bundle.zip",
                &zip,
                11,
            ),
            (
                "/usr/libexec/program",
                "usr/libexec/program",
                "kandelo-lazy:program.zst",
                &zstd,
                17,
            ),
        ] {
            let (deferred, _, decoded_size, id) = rootfs::lazy_info(path.as_bytes()).unwrap();
            assert!(deferred);
            assert_eq!(decoded_size, size);
            assert_eq!(
                rootfs::lazy_member_source(path.as_bytes()).unwrap(),
                (id, source.as_bytes().to_vec())
            );
            assert_eq!(rootfs::archive_size(id), Some(bytes.len() as u64));
            assert_eq!(
                rootfs::archive_source(id),
                Some((uri.as_bytes().to_vec(), Sha256::digest(bytes).into()))
            );
        }
        rootfs::reset();
    }

    #[test]
    fn rejects_a_download_whose_window_the_kernel_refuses() {
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        // Without a pledged size a frame declares its level's full window:
        // 8 MiB, the kernel's limit, at level 19, and 128 MiB at level 22.
        for (level, accepted) in [(19, true), (22, false)] {
            let mut frame = zstd::stream::Encoder::new(Vec::new(), level).unwrap();
            frame.write_all(b"program").unwrap();
            fs::write(repo.join("program.zst"), frame.finish().unwrap()).unwrap();
            let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
            let options = SimpleFileOptions::default()
                .compression_method(::zip::CompressionMethod::Zstd)
                .compression_level(Some(level.into()));
            archive.start_file("bin/tool", options).unwrap();
            archive.write_all(b"program").unwrap();
            fs::write(repo.join("bundle.zip"), archive.finish().unwrap().into_inner()).unwrap();

            for (line, name) in [
                ("url=kandelo-lazy:program.zst format=zstd member=bin/p", "program.zst"),
                ("url=kandelo-lazy:bundle.zip", "bin/tool"),
            ] {
                let archive = Archive::parse(true, line.split_whitespace()).unwrap();
                let opened = open(&archive, "manifest line 1", repo);
                assert_eq!(opened.is_ok(), accepted, "level {level}: {line}");
                if let Err(error) = opened {
                    assert!(error.contains(name) && error.contains("8 MiB"), "{error}");
                }
            }
        }
    }

    #[test]
    fn installs_a_lazy_archive_of_symlinks() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        fs::write(repo.join("bundle.zip"), zip_fixture()).unwrap();
        let mut aliases = ZipWriter::new(Cursor::new(Vec::new()));
        aliases
            .add_symlink("bin/alias", "tool", SimpleFileOptions::default())
            .unwrap();
        fs::write(
            repo.join("aliases.zip"),
            aliases.finish().unwrap().into_inner(),
        )
        .unwrap();
        let manifest = repo.join("image.kandelo-manifest");
        fs::write(
            &manifest,
            concat!(
                "/usr d 0755\n",
                "lazy-archive url=kandelo-lazy:bundle.zip base=/usr\n",
                "lazy-archive url=kandelo-lazy:aliases.zip base=/usr\n",
            ),
        )
        .unwrap();
        let entries = read_manifest(&[manifest.to_str().unwrap()]).unwrap();
        let disk = build(
            &entries,
            repo,
            repo,
            4 << 20,
            KANDELO_REFERENCE_EPOCH_MILLIS,
            b"",
        )
        .unwrap();

        rootfs::open_image(super::super::image_file::ImageFile::from_bytes(&disk).storage()).unwrap();
        // The link is resident; following it opens the deferred target.
        let mut target = [0u8; 16];
        let length = rootfs::readlink(b"/usr/bin/alias", &mut target).unwrap();
        assert_eq!(&target[..length], b"tool");
        assert!(rootfs::lazy_info(b"/usr/bin/tool").unwrap().0);
        rootfs::reset();
    }

    #[test]
    fn refuses_archive_collisions_and_empty_archives() {
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        fs::write(repo.join("bundle.zip"), zip_fixture()).unwrap();
        let mut empty = ZipWriter::new(Cursor::new(Vec::new()));
        empty
            .add_directory("share/", SimpleFileOptions::default())
            .unwrap();
        fs::write(repo.join("empty.zip"), empty.finish().unwrap().into_inner()).unwrap();
        let first = repo.join("base.kandelo-manifest");
        let second = repo.join("extra.kandelo-manifest");
        fs::write(&first, "/usr d 0755\narchive url=bundle.zip base=/usr\n").unwrap();
        let manifests = [first.to_str().unwrap(), second.to_str().unwrap()];
        for (archive, reason) in [
            ("bundle.zip", "collision at \"/usr/bin/tool\""),
            ("empty.zip", "contains no files or symlinks"),
        ] {
            fs::write(&second, format!("lazy-archive url={archive} base=/usr\n")).unwrap();
            let entries = read_manifest(&manifests).unwrap();
            let Err(error) = plan(&entries, repo) else {
                panic!("invalid archive accepted");
            };
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn names_a_zstd_archive_file_with_member_only() {
        let parse = |line: &str| Archive::parse(true, line.split_whitespace());
        assert!(parse("url=kandelo-lazy:p.zst format=zstd member=bin/p").is_ok());
        for line in [
            "url=kandelo-lazy:p.zst format=zstd",
            "url=kandelo-lazy:p.zip format=zstd member=bin/p",
            "url=kandelo-lazy:p.zip member=bin/p",
            "url=kandelo-lazy:p.zst format=zstd member=/bin/p",
            "url=kandelo-lazy:p.zip required=bin/p",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
    }

    fn zip_of(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in members {
            archive
                .start_file(*name, SimpleFileOptions::default().unix_permissions(0o644))
                .unwrap();
            archive.write_all(bytes).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    #[test]
    fn refuses_a_ca_replacement_archive_that_differs_from_the_base() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        let bundle = b"-----BEGIN CERTIFICATE-----\nfixture\n-----END CERTIFICATE-----\n";
        fs::write(repo.join("bundle.pem"), bundle).unwrap();
        let declaration = super::super::parse_entry(
            "lazy-archive url=kandelo-lazy:ca.zip base=/etc/ssl id=ca-certificates replaces=/etc/ssl/cert.pem",
            "archives line 1".into(),
        )
        .unwrap()
        .unwrap();
        let entries = [declaration];
        let verify = |members: &[(&str, &[u8])], base_mode: u32| {
            fs::write(repo.join("ca.zip"), zip_of(members)).unwrap();
            rootfs::reset();
            rootfs::insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
            let base: Vec<_> = [
                "/etc d 0755",
                "/etc/ssl d 0755",
                "/etc/ssl/cert.pem f 0644 src=bundle.pem",
            ]
            .iter()
            .map(|line| {
                super::super::parse_entry(line, "base".into())
                    .unwrap()
                    .unwrap()
            })
            .collect();
            super::super::apply_entries(&base, repo, repo, None).unwrap();
            rootfs::chmod(b"/etc/ssl/cert.pem", base_mode).unwrap();
            let result = plan(&entries, repo).and_then(|planned| {
                planned[0].verify_resident_replacements(|_, _| Err(Errno::EIO))
            });
            rootfs::reset();
            result
        };
        verify(&[("cert.pem", bundle)], 0o644).unwrap();
        let mismatch =
            "archives line 1: base file /etc/ssl/cert.pem does not match the replacement archive";
        let changed = b"-----BEGIN CERTIFICATE-----\nchanged\n-----END CERTIFICATE-----\n";
        let error = verify(&[("cert.pem", changed)], 0o644).unwrap_err();
        assert_eq!(error, mismatch);
        let longer = [&bundle[..], b"extra\n"].concat();
        let error = verify(&[("cert.pem", &longer)], 0o644).unwrap_err();
        assert_eq!(error, mismatch);
        let error = verify(&[("cert.pem", bundle)], 0o600).unwrap_err();
        assert_eq!(error, mismatch);
        let error = verify(&[("cert.pem", bundle), ("extra.pem", bundle)], 0o644).unwrap_err();
        assert!(
            error.contains("archive must contain exactly its replacement files"),
            "{error}"
        );
        let error = verify(&[("other.pem", bundle)], 0o644).unwrap_err();
        assert!(
            error.contains("archive contains undeclared replacement /etc/ssl/other.pem"),
            "{error}"
        );
    }

    #[test]
    fn a_shared_memory_archive_holds_only_its_program() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let path = root.join("variant.zip");
        let open_variant = |members: &[(&str, &[u8])]| {
            let bytes = zip_of(members);
            fs::write(&path, &bytes).unwrap();
            let spec = Archive::shared_memory(
                "/usr/libexec/kandelo/memory-group/fixture".into(),
                "producer".into(),
                "kandelo-lazy:programs/wasm32/producer/variant.zip".into(),
                path.to_str().unwrap().into(),
                bytes.len(),
                Sha256::digest(&bytes).into(),
            );
            open(&spec, "fixture", &root).map(|planned| {
                planned
                    .paths()
                    .map(|(path, directory)| (path.to_owned(), directory))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            open_variant(&[("program.wasm", b"\0asm")]).unwrap(),
            [(
                "/usr/libexec/kandelo/memory-group/fixture/program.wasm".to_owned(),
                false
            )]
        );
        for members in [
            &[("program.wasm", &b"\0asm"[..]), ("extra.wasm", b"\0asm")][..],
            &[("other.wasm", b"\0asm")],
            &[("bin/program.wasm", b"\0asm")],
        ] {
            let error = open_variant(members).unwrap_err();
            assert_eq!(
                error,
                "shared-memory archive must contain only program.wasm"
            );
        }
    }
}
