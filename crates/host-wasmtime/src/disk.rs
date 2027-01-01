//! The files of a saved computer, in a directory of the host system.
//!
//! The kernel decides which file is the disk and in what order files change
//! (`runtime_core::saved_computer`).

use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use kandelo_shared::Errno;
use kandelo_shared::disk_contract::{DONE_MOUNTED, DONE_STOPPED, STORAGE_ENOUGH, STORAGE_LOW};
use wasmtime::{Caller, Instance, Linker, Store};

use crate::{KernelHost, check, read, write};

enum Ask {
    Open(String, bool),
    Remove(String),
    List,
    Room(u64),
}

#[derive(Default)]
pub struct Disk {
    directory: PathBuf,
    /// The directory itself. Its lock ends with the process.
    lock: Option<File>,
    files: BTreeMap<u32, File>,
    handles: u32,
    asked: VecDeque<(u32, Ask)>,
    /// How the last operation ended, and why.
    ended: Option<(u32, String)>,
}

impl Disk {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            ..Default::default()
        }
    }

    fn answer(&mut self, ask: Ask) -> io::Result<u32> {
        match ask {
            Ask::Open(name, create) => {
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(create)
                    .mode(0o600)
                    .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                    .open(self.directory.join(name))?;
                if file.metadata()?.nlink() != 1 {
                    return Err(io::Error::other("a disk file has a second name"));
                }
                self.handles += 1;
                self.files.insert(self.handles, file);
                Ok(self.handles)
            }
            Ask::Remove(name) => match std::fs::remove_file(self.directory.join(name)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(0),
            },
            Ask::Room(bytes) => {
                let space = rustix::fs::statvfs(&self.directory)?;
                if space.f_bavail.saturating_mul(space.f_frsize) >= bytes { Ok(0) } else { Err(io::ErrorKind::StorageFull.into()) }
            }
            Ask::List => unreachable!("answered in `pump`"),
        }
    }

    fn file(&self, handle: u32) -> io::Result<&File> {
        self.files.get(&handle).ok_or(io::ErrorKind::NotFound.into())
    }
}

fn errno(error: io::Error) -> i32 {
    let known = match error.kind() {
        io::ErrorKind::NotFound => Errno::ENOENT,
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Errno::ENOSPC,
        io::ErrorKind::ReadOnlyFilesystem => Errno::EROFS,
        _ => Errno::EIO,
    };
    eprintln!("host-wasmtime: disk: {error}");
    -(known as i32)
}

fn status(result: io::Result<()>) -> i32 {
    result.map_or_else(errno, |()| 0)
}

/// Have the directory for this program alone.
pub fn lock(disk: &mut Disk) -> Result<()> {
    let lock = File::open(&disk.directory)?;
    lock.try_lock().context("another program uses this saved computer")?;
    disk.lock = Some(lock);
    Ok(())
}

pub fn compact(store: &mut Store<KernelHost>, kernel: &Instance, scratch: u32) -> Result<()> {
    let compact = kernel.get_typed_func::<(), i32>(&mut *store, "kernel_disk_compact")?;
    check("compact the disk", compact.call(&mut *store, ())?)?;
    finish(store, kernel, scratch)
}

/// Answer the kernel until the operation has ended.
pub fn finish(store: &mut Store<KernelHost>, kernel: &Instance, scratch: u32) -> Result<()> {
    pump(store, kernel, scratch)?;
    let (how, reason) = store.data_mut().disk.ended.take().context("the disk operation did not end")?;
    ensure!(how == DONE_MOUNTED, "{reason}");
    Ok(())
}

/// Answer what the kernel asks while it looks after the disk by itself. Called
/// between its entries.
pub fn tend(store: &mut Store<KernelHost>, kernel: &Instance, scratch: u32) -> Result<()> {
    pump(store, kernel, scratch)?;
    // Nobody waits for the end of this compaction.
    store.data_mut().disk.ended = None;
    Ok(())
}

/// Answer the kernel until it asks nothing more.
pub fn pump(store: &mut Store<KernelHost>, kernel: &Instance, scratch: u32) -> Result<()> {
    let reply = kernel.get_typed_func::<(u32, i32), i32>(&mut *store, "kernel_disk_reply")?;
    while let Some((request, ask)) = store.data_mut().disk.asked.pop_front() {
        let answer = match ask {
            Ask::List => {
                let give = kernel
                    .get_typed_func::<(u32, u32, u32), i32>(&mut *store, "kernel_disk_name")?;
                let memory = store.data().memory.clone();
                for entry in std::fs::read_dir(&store.data().disk.directory)? {
                    let name = entry?.file_name();
                    let name = name.to_str().context("a disk file's name must be UTF-8")?;
                    write(&memory, scratch.into(), name.as_bytes())?;
                    check("name", give.call(&mut *store, (request, scratch, name.len() as u32))?)?;
                }
                0
            }
            ask => match store.data_mut().disk.answer(ask) {
                Ok(handle) => handle as i32,
                // The usual answer for a file the disk does not have.
                Err(error) if error.kind() == io::ErrorKind::NotFound => -(Errno::ENOENT as i32),
                Err(error) if error.kind() == io::ErrorKind::StorageFull => -(Errno::ENOSPC as i32),
                Err(error) => errno(error),
            },
        };
        check("answer the kernel", reply.call(&mut *store, (request, answer))?)?;
    }
    match &store.data().disk.ended {
        // A compaction the kernel began by itself.
        Some((how, reason)) if !matches!(*how, DONE_MOUNTED | DONE_STOPPED) => bail!("{reason}"),
        _ => Ok(()),
    }
}

pub fn link(linker: &mut Linker<KernelHost>) -> Result<()> {
    type Kernel<'a> = Caller<'a, KernelHost>;
    const FAULT: i32 = -(Errno::EFAULT as i32);
    fn text(kernel: &Kernel<'_>, at: u32, length: u32) -> wasmtime::Result<String> {
        let bytes = read(&kernel.data().memory, at.into(), length as usize);
        Ok(String::from_utf8(bytes.map_err(wasmtime::Error::from_anyhow)?)?)
    }
    linker.func_wrap(
        "env",
        "host_disk_open",
        |mut kernel: Kernel<'_>, request: u32, at: u32, length: u32, create: u32| -> wasmtime::Result<()> {
            let name = text(&kernel, at, length)?;
            let ask = Ask::Open(name, create != 0);
            kernel.data_mut().disk.asked.push_back((request, ask));
            Ok(())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_disk_remove",
        |mut kernel: Kernel<'_>, request: u32, at: u32, length: u32| -> wasmtime::Result<()> {
            let ask = Ask::Remove(text(&kernel, at, length)?);
            kernel.data_mut().disk.asked.push_back((request, ask));
            Ok(())
        },
    )?;
    linker.func_wrap("env", "host_disk_list", |mut kernel: Kernel<'_>, request: u32| {
        kernel.data_mut().disk.asked.push_back((request, Ask::List));
    })?;
    linker.func_wrap("env", "host_disk_room", |mut kernel: Kernel<'_>, request: u32, _handle: u32, bytes: i64| {
        kernel.data_mut().disk.asked.push_back((request, Ask::Room(bytes as u64)));
    })?;
    linker.func_wrap("env", "host_disk_len", |kernel: Kernel<'_>, handle: u32| -> i64 {
        let length = kernel.data().disk.file(handle).and_then(|file| file.metadata());
        length.map_or_else(|error| errno(error).into(), |file| file.len() as i64)
    })?;
    linker.func_wrap(
        "env",
        "host_disk_read",
        |kernel: Kernel<'_>, handle: u32, offset: i64, at: u32, length: u32| -> i32 {
            let host = kernel.data();
            let mut bytes = vec![0; length as usize];
            let result = host.disk.file(handle).and_then(|file| file.read_exact_at(&mut bytes, offset as u64));
            match result {
                Ok(()) => write(&host.memory, at.into(), &bytes).map_or(FAULT, |()| 0),
                Err(error) => errno(error),
            }
        },
    )?;
    linker.func_wrap(
        "env",
        "host_disk_write",
        |kernel: Kernel<'_>, handle: u32, offset: i64, at: u32, length: u32| -> i32 {
            let host = kernel.data();
            let Ok(bytes) = read(&host.memory, at.into(), length as usize) else { return FAULT };
            status(host.disk.file(handle).and_then(|file| file.write_all_at(&bytes, offset as u64)))
        },
    )?;
    linker.func_wrap("env", "host_disk_flush", |kernel: Kernel<'_>, handle: u32| -> i32 {
        status(kernel.data().disk.file(handle).and_then(File::sync_all))
    })?;
    linker.func_wrap(
        "env",
        "host_disk_truncate",
        |kernel: Kernel<'_>, handle: u32, length: i64| -> i32 {
            status(kernel.data().disk.file(handle).and_then(|file| file.set_len(length as u64)))
        },
    )?;
    linker.func_wrap("env", "host_disk_close", |mut kernel: Kernel<'_>, handle: u32| {
        kernel.data_mut().disk.files.remove(&handle);
    })?;
    linker.func_wrap("env", "host_disk_flush_names", |kernel: Kernel<'_>| -> i32 {
        status(File::open(&kernel.data().disk.directory).and_then(|names| names.sync_all()))
    })?;
    linker.func_wrap(
        "env",
        "host_disk_note",
        |kernel: Kernel<'_>, at: u32, length: u32| -> wasmtime::Result<()> {
            eprintln!("host-wasmtime: {}", text(&kernel, at, length)?);
            Ok(())
        },
    )?;
    linker.func_wrap("env", "host_disk_storage", |left: u32| match left {
        STORAGE_ENOUGH => eprintln!("host-wasmtime: the saved computer has enough storage again"),
        STORAGE_LOW => eprintln!("host-wasmtime: storage for the saved computer is running low"),
        _ => eprintln!("host-wasmtime: storage for the saved computer is full"),
    })?;
    linker.func_wrap(
        "env",
        "host_disk_done",
        |mut kernel: Kernel<'_>, _: u32, how: u32, _: u32, at: u32, length: u32| -> wasmtime::Result<()> {
            let reason = text(&kernel, at, length)?;
            kernel.data_mut().disk.ended = Some((how, reason));
            Ok(())
        },
    )?;
    Ok(())
}
