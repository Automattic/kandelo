use super::{Content, Entry, canonical_path, parse_replacements, valid_name, write_resident_file};
use runtime_core::{rootfs, seal, zip};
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
    required: Vec<String>,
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
            required: Vec::new(),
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
                "required" => {
                    let mut names = BTreeSet::new();
                    for part in value.split(',') {
                        if !relative_path(part) || !names.insert(part) {
                            return Err(
                                "required= must list unique canonical relative member paths".into(),
                            );
                        }
                        archive.required.push(part.into());
                    }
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
        if lazy && archive.required.is_empty() {
            return Err("lazy-archive requires required=".into());
        }
        if archive.format == Format::LazyZstd
            && (archive.required.len() != 1 || !archive.url.ends_with(".zst"))
        {
            return Err("format=zstd requires a .zst URL and exactly one required member".into());
        }
        if lazy
            && matches!(archive.mode_policy, ModePolicy::PreserveExecutable)
            && (archive.file_mode.is_none() || archive.format == Format::LazyZstd)
        {
            return Err("preserve-executable requires fmode= and a ZIP archive".into());
        }
        Ok(archive)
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
            required: vec!["program.wasm".into()],
            file_mode: Some(0o755),
            dir_mode: None,
            mode_policy: ModePolicy::Fixed,
            shared_memory_identity: Some((size, digest)),
        }
    }

    fn path(&self, member: &str) -> String {
        format!("{}/{}", self.base.trim_end_matches('/'), member)
    }

    pub(super) fn required_deferred_paths(&self) -> impl Iterator<Item = String> + '_ {
        self.required
            .iter()
            .filter(|_| self.format != Format::EagerZip)
            .map(|member| self.path(member))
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
    Link(zip::ZipEntry),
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
    bytes: Vec<u8>,
    members: Vec<Member>,
}

impl PlannedArchive<'_> {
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
            let bytes = zip::extract(&self.bytes, zip_entry)
                .map_err(|error| format!("extract replacement {path}: {error:?}"))?;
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

fn zip_member(spec: &Archive, entry: zip::ZipEntry) -> Result<Member, String> {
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
        (false, true) => (0o777, MemberContent::Link(entry)),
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
    let bytes = if let Some((size, digest)) = spec.shared_memory_identity {
        let bytes =
            crate::local_build::read_stable_file(&source, size, size, "shared-memory archive")?;
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != digest {
            return Err("shared-memory archive differs from the resolver digest".into());
        }
        bytes
    } else {
        fs::read(&source).map_err(|error| format!("{}: {error}", source.display()))?
    };
    let members = if spec.format == Format::LazyZstd {
        let size = copy_zstd_member(&bytes, &mut io::sink())?;
        vec![Member {
            path: spec.path(&spec.required[0]),
            mode: spec.file_mode.unwrap_or(0o755),
            content: MemberContent::ZstdFile(size),
            skip: false,
        }]
    } else {
        zip::read_central_directory(&bytes)
            .map_err(|error| format!("read ZIP central directory: {error:?}"))?
            .into_iter()
            .map(|entry| zip_member(spec, entry))
            .collect::<Result<Vec<_>, _>>()?
    };
    if spec.shared_memory_identity.is_some() && members.len() != 1 {
        return Err("shared-memory archive must contain only program.wasm".into());
    }
    for name in &spec.required {
        let path = spec.path(name);
        let count = members
            .iter()
            .filter(|m| (m.is_regular() || m.is_link()) && m.path == path)
            .count();
        if count != 1 {
            return Err(format!(
                "requires exactly one regular or symlink member {name:?}, found {count}"
            ));
        }
    }
    Ok(PlannedArchive {
        spec,
        location,
        bytes,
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
    lazy_inode: &mut u64,
    archive_id: &mut u32,
) -> Result<(), String> {
    for mut archive in archives {
        let id = if archive.spec.format == Format::EagerZip {
            None
        } else {
            *archive_id = archive_id.checked_add(1).ok_or("archive IDs exhausted")?;
            Some(*archive_id)
        };
        let result = install_archive(&mut archive, id, lazy_inode);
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
    lazy_inode: &mut u64,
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
        let sha256 = Sha256::digest(&archive.bytes);
        check(
            &spec.base,
            rootfs::declare_archive(id, archive.bytes.len() as u64),
        )?;
        check(
            &spec.base,
            rootfs::set_archive_source(id, spec.url.as_bytes(), &sha256),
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
            MemberContent::Link(entry) => {
                let target = zip::extract(&archive.bytes, entry)
                    .map_err(|error| format!("extract symlink {:?}: {error:?}", member.path))?;
                if target.is_empty() || target.contains(&0) || std::str::from_utf8(&target).is_err()
                {
                    return Err(format!(
                        "symlink {:?} requires a nonempty UTF-8 target without NUL",
                        member.path
                    ));
                }
                check(
                    &member.path,
                    rootfs::symlink(&target, path, spec.uid, spec.gid),
                )?;
                continue;
            }
            MemberContent::ZipFile(entry) if id.is_none() => {
                let bytes = zip::extract(&archive.bytes, entry)
                    .map_err(|error| format!("extract {:?}: {error:?}", member.path))?;
                check(
                    &member.path,
                    write_resident_file(path, member.mode, spec.uid, spec.gid, &bytes),
                )?;
                continue;
            }
            MemberContent::ZipFile(entry) => {
                (entry.name.as_slice(), u64::from(entry.uncompressed_size))
            }
            MemberContent::ZstdFile(size) => (&path[1..], *size),
        };
        *lazy_inode += 1;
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
                *lazy_inode,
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
            "lazy-archive url=kandelo-lazy:bundle.zip base=/usr required=bin/tool uid=12 gid=34\n",
            "lazy-archive url=kandelo-lazy:program.zst base=/usr required=libexec/program format=zstd\n",
        )).unwrap();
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

        rootfs::load_image_for_composition(disk.len() as u64, |request, dst| match request {
            rootfs::ByteReq::Image { offset } => {
                let bytes = disk.get(offset as usize..).ok_or(Errno::EIO)?;
                let count = bytes.len().min(dst.len());
                dst[..count].copy_from_slice(&bytes[..count]);
                Ok(count)
            }
            _ => Err(Errno::EIO),
        })
        .unwrap();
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
    fn accepts_a_symlink_as_a_required_lazy_member() {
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
        fs::write(&manifest, concat!(
            "/usr d 0755\n",
            "lazy-archive url=kandelo-lazy:bundle.zip base=/usr required=bin/tool\n",
            "lazy-archive url=kandelo-lazy:aliases.zip base=/usr required=bin/alias\n",
        )).unwrap();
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

        rootfs::load_image_for_composition(disk.len() as u64, |request, dst| match request {
            rootfs::ByteReq::Image { offset } => {
                let bytes = disk.get(offset as usize..).ok_or(Errno::EIO)?;
                let count = bytes.len().min(dst.len());
                dst[..count].copy_from_slice(&bytes[..count]);
                Ok(count)
            }
            _ => Err(Errno::EIO),
        })
        .unwrap();
        // The link is resident; following it opens the deferred target.
        let mut target = [0u8; 16];
        let length = rootfs::readlink(b"/usr/bin/alias", &mut target).unwrap();
        assert_eq!(&target[..length], b"tool");
        assert!(rootfs::lazy_info(b"/usr/bin/tool").unwrap().0);
        rootfs::reset();
    }

    #[test]
    fn refuses_archive_collisions_and_missing_members() {
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        fs::write(repo.join("bundle.zip"), zip_fixture()).unwrap();
        let first = repo.join("base.kandelo-manifest");
        let second = repo.join("extra.kandelo-manifest");
        fs::write(&first, "/usr d 0755\narchive url=bundle.zip base=/usr\n").unwrap();
        let manifests = [first.to_str().unwrap(), second.to_str().unwrap()];
        for (member, reason) in [
            ("bin/tool", "collision at \"/usr/bin/tool\""),
            (
                "bin/missing",
                "requires exactly one regular or symlink member \"bin/missing\"",
            ),
        ] {
            fs::write(
                &second,
                format!("lazy-archive url=bundle.zip base=/usr required={member}\n"),
            )
            .unwrap();
            let entries = read_manifest(&manifests).unwrap();
            let Err(error) = plan(&entries, repo) else {
                panic!("invalid archive accepted");
            };
            assert!(error.contains(reason), "{error}");
        }
    }
}
