//! Images in files. Neither an image nor what goes into one has to fit in
//! memory.

use runtime_core::block_source::BlockSource;
use runtime_core::positioned_storage::PositionedStorage;
use runtime_core::rootfs::ByteReq;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use tempfile::{NamedTempFile, TempPath};
use wasm_posix_shared::Errno;

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// What a compressed image may expand to: the limit of the browser's stager.
const MAX_DECODED_BYTES: u64 = 64 << 30;
const COPY_BYTES: usize = 1 << 20;

/// An open image. Copies are the same file.
#[derive(Clone, Debug)]
pub(crate) struct ImageFile {
    file: Arc<File>,
    /// The name it has until [`Self::save`] gives it another.
    name: Option<Arc<TempPath>>,
}

fn directory(path: &Path) -> &Path {
    path.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

/// An empty file without a name, on the disk where `beside` is or will be:
/// `/tmp` can be memory.
fn work_file(beside: &Path) -> Result<File, String> {
    // What is beside an input can be read-only.
    tempfile::tempfile_in(directory(beside))
        .or_else(|_| tempfile::tempfile())
        .map_err(|error| format!("create a work file for {}: {error}", beside.display()))
}

/// Storage for an image that is being built for `output`.
pub(crate) fn work_disk(output: &Path) -> Result<Box<dyn PositionedStorage + Send>, String> {
    let file = ImageFile::from(work_file(output)?);
    Ok(Box::new(WorkDisk { file, start: 0, added: Vec::with_capacity(COPY_BYTES) }))
}

impl From<File> for ImageFile {
    fn from(file: File) -> Self {
        Self { file: Arc::new(file), name: None }
    }
}

impl ImageFile {
    /// An empty file that will become `output`.
    pub(crate) fn create(output: &Path) -> Result<Self, String> {
        let file = NamedTempFile::new_in(directory(output))
            .map_err(|error| format!("create {}: {error}", output.display()))?;
        let (file, name) = file.into_parts();
        Ok(Self { file: Arc::new(file), name: Some(Arc::new(name)) })
    }

    /// Open an image as it is stored: decompressed if it is compressed.
    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        let error = |error: io::Error| format!("{}: {error}", path.display());
        let input = File::open(path).map_err(error)?;
        if !is_compressed(&input).map_err(error)? {
            return Ok(input.into());
        }
        let image = Self::from(work_file(path)?);
        let decode = || {
            let mut decoder = zstd::stream::Decoder::new(input)?;
            decoder.window_log_max(30)?;
            let mut output = BufWriter::with_capacity(COPY_BYTES, &*image.file);
            let length = io::copy(&mut decoder.take(MAX_DECODED_BYTES + 1), &mut output)?;
            output.flush()?;
            if length > MAX_DECODED_BYTES {
                return Err(io::Error::other("the image exceeds the size limit"));
            }
            Ok(())
        };
        decode().map_err(|cause: io::Error| format!("{}: zstd decode: {cause}", path.display()))?;
        Ok(image)
    }

    pub(crate) fn length(&self) -> Result<u64, String> {
        Ok(self.file.metadata().map_err(|error| format!("size of an image: {error}"))?.len())
    }

    pub(crate) fn storage(&self) -> Box<dyn PositionedStorage + Send> {
        Box::new(self.clone())
    }

    /// Its bytes in order, whoever else reads it.
    pub(crate) fn reader(&self) -> Section {
        Section { file: self.file.clone(), offset: 0, left: u64::MAX }
    }

    /// Write the image to `output`, which is replaced when the image is whole
    /// and `check` accepts the size it is stored with.
    pub(crate) fn save(
        self,
        output: &Path,
        compress: bool,
        check: impl FnOnce(u64) -> Result<(), String>,
    ) -> Result<(), String> {
        let stored = self.stage(output, compress)?;
        let length = stored.as_file().metadata().map_err(|error| format!("{}: {error}", output.display()))?;
        check(length.len())?;
        stored.persist(output).map_err(|error| format!("{}: {}", output.display(), error.error))?;
        Ok(())
    }

    /// The image as [`Self::save`] stores it, in a file beside `output`.
    pub(crate) fn stage(self, output: &Path, compress: bool) -> Result<NamedTempFile, String> {
        let length = self.length()?;
        let write = || {
            let mode = fs::Permissions::from_mode(0o644);
            let Self { file, name } = self;
            let image = match (Arc::try_unwrap(file), name.map(Arc::try_unwrap)) {
                (Ok(file), Some(Ok(name))) if !compress => {
                    file.set_permissions(mode)?;
                    return Ok(NamedTempFile::from_parts(file, name));
                }
                (Ok(file), _) => Self::from(file),
                (Err(file), _) => Self { file, name: None },
            };
            let file = NamedTempFile::new_in(directory(output))?;
            if compress {
                compress_image(image.reader(), length, file.as_file())?;
            } else {
                io::copy(&mut BufReader::with_capacity(COPY_BYTES, image.reader()), &mut file.as_file())?;
            }
            file.as_file().set_permissions(mode)?;
            Ok(file)
        };
        write().map_err(|error: io::Error| format!("{}: {error}", output.display()))
    }

    #[cfg(test)]
    pub(crate) fn from_bytes(bytes: &[u8]) -> Self {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.into()
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.reader().read_to_end(&mut bytes).unwrap();
        bytes
    }
}

pub(crate) fn is_compressed(file: &File) -> io::Result<bool> {
    let mut magic = [0; 4];
    match file.read_exact_at(&mut magic, 0) {
        Ok(()) => Ok(magic == ZSTD_MAGIC),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

/// Compress `length` bytes the way published images are.
pub(crate) fn compress_image(input: impl Read, length: u64, output: impl Write) -> io::Result<()> {
    // A streaming frame with a known source length, the encoding published
    // images have always used; the bulk encoder can choose different blocks.
    let mut encoder = zstd::stream::Encoder::new(output, 19)?;
    encoder.set_pledged_src_size(Some(length))?;
    io::copy(&mut BufReader::with_capacity(COPY_BYTES, input), &mut encoder)?;
    encoder.finish()?.flush()
}

/// The size and SHA-256 of what `input` holds.
pub(super) fn digest(mut input: impl Read) -> io::Result<(u64, [u8; 32])> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; COPY_BYTES];
    let mut length = 0;
    loop {
        match input.read(&mut buffer) {
            Ok(0) => return Ok((length, hasher.finalize().into())),
            Ok(count) => {
                hasher.update(&buffer[..count]);
                length += count as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Part of a file, read on its own.
#[derive(Clone, Debug)]
pub(crate) struct Section {
    file: Arc<File>,
    offset: u64,
    left: u64,
}

impl Section {
    pub(super) fn length(&self) -> u64 {
        self.left
    }
}

impl Read for Section {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let wanted = buffer.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let count = self.file.read_at(&mut buffer[..wanted], self.offset)?;
        self.offset += count as u64;
        self.left -= count as u64;
        Ok(count)
    }
}

/// Contents taken out of an image that is not open any more when they are used.
pub(super) struct Spool {
    file: Arc<File>,
    length: u64,
}

impl Spool {
    pub(super) fn create() -> Result<Self, String> {
        let file = tempfile::tempfile().map_err(|error| format!("create a work file: {error}"))?;
        Ok(Self { file: Arc::new(file), length: 0 })
    }

    pub(super) fn add(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all_at(bytes, self.length)?;
        self.length += bytes.len() as u64;
        Ok(())
    }

    pub(super) fn length(&self) -> u64 {
        self.length
    }

    /// What was added since `start`.
    pub(super) fn since(&self, start: u64) -> Section {
        Section { file: self.file.clone(), offset: start, left: self.length - start }
    }
}

/// For a mounted image, which reads its own files.
pub(crate) fn no_source(_: ByteReq, _: &mut [u8]) -> Result<usize, Errno> {
    Err(Errno::EIO)
}

fn errno(error: io::Error) -> Errno {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Errno::ENOSPC,
        _ => Errno::EIO,
    }
}

impl PositionedStorage for ImageFile {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.file.metadata().map_err(errno)?.len())
    }

    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        self.file.read_exact_at(bytes, offset).map_err(errno)
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        self.file.write_all_at(bytes, offset).map_err(errno)
    }

    /// Nobody opens this file after a crash.
    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        self.file.set_len(length).map_err(errno)
    }
}

/// The disk of an image that is being built. Nearly every write goes to its
/// end, a few bytes at a time, so what is new waits here until it is worth a
/// call.
struct WorkDisk {
    file: ImageFile,
    /// Where `added` belongs. Nothing in the file is past this.
    start: u64,
    added: Vec<u8>,
}

impl WorkDisk {
    fn store(&mut self) -> Result<(), Errno> {
        self.file.write_all_at(self.start, &self.added)?;
        self.start += self.added.len() as u64;
        self.added.clear();
        Ok(())
    }
}

impl PositionedStorage for WorkDisk {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.start + self.added.len() as u64)
    }

    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        let stored = self.start.saturating_sub(offset).min(bytes.len() as u64) as usize;
        let (stored, added) = bytes.split_at_mut(stored);
        if !stored.is_empty() {
            PositionedStorage::read_exact_at(&mut self.file, offset, stored)?;
        }
        if !added.is_empty() {
            let at = (offset + stored.len() as u64 - self.start) as usize;
            added.copy_from_slice(self.added.get(at..at + added.len()).ok_or(Errno::EIO)?);
        }
        Ok(())
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        let end = offset + bytes.len() as u64;
        if end <= self.start {
            return self.file.write_all_at(offset, bytes);
        }
        if offset > self.start + self.added.len() as u64 {
            // The superblocks are written after what they cover.
            self.store()?;
            self.start = offset;
        }
        let at = offset.checked_sub(self.start).ok_or(Errno::EIO)? as usize;
        let known = bytes.len().min(self.added.len() - at);
        self.added[at..at + known].copy_from_slice(&bytes[..known]);
        self.added.extend_from_slice(&bytes[known..]);
        if self.added.len() >= COPY_BYTES {
            self.store()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn truncate(&mut self, _: u64) -> Result<(), Errno> {
        Err(Errno::ENOSYS)
    }
}

impl BlockSource for ImageFile {
    fn len(&self) -> u64 {
        self.file.metadata().map_or(0, |metadata| metadata.len())
    }

    fn read_exact_at(&self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        self.file.read_exact_at(bytes, offset).map_err(|error| match error.kind() {
            io::ErrorKind::UnexpectedEof => Errno::EINVAL,
            _ => errno(error),
        })
    }
}
