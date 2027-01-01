//! Files the image only names, read from a directory of the host system.
//!
//! As in the other hosts, one request is one try: this hands over the bytes and
//! says how the try ended. `runtime_core::resolved` decides the rest.

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use runtime_core::resolved::{STEP_BYTES, STEP_MORE, STEP_QUIET, STEP_SETTLED};
use wasm_posix_shared::Errno;
use wasmtime::{Caller, Instance, Linker, Store};

use crate::{KernelHost, read, write};

/// The source of this image's deferred files.
#[derive(Clone, Default)]
pub struct Source {
    pub directory: Option<PathBuf>,
    /// Break the connection of each file's first try, for the smoke test.
    pub break_first: bool,
}

#[derive(Default)]
pub struct Deferred {
    source: Source,
    /// Tries the kernel asked for, with the file's address.
    asked: Vec<(u32, String)>,
    broken: Vec<String>,
    /// Bytes the kernel keeps outside its memory.
    kept: Vec<u8>,
    step: bool,
    settled: bool,
    /// Whether a reader may be waiting for one of these files.
    pub busy: bool,
    alarm: Option<Instant>,
}

impl Deferred {
    pub fn new(source: Source) -> Self {
        Self {
            source,
            ..Default::default()
        }
    }

    /// When the kernel wants a background step at the latest.
    pub fn alarm(&self) -> Option<Duration> {
        let now = Instant::now();
        self.alarm.map(|at| at.saturating_duration_since(now))
    }

    /// Whether [`run`] has something to do. A call that the kernel runs again
    /// can ask for a file, or end what other readers wait for.
    pub fn pending(&self) -> bool {
        !self.asked.is_empty() || self.step || self.settled
    }

    /// Note the `host_kernel_wake` bits.
    fn wake(&mut self, events: i32) {
        self.step |= events & STEP_MORE != 0;
        self.settled |= events & (STEP_SETTLED | STEP_QUIET) != 0;
        self.busy = events & STEP_QUIET == 0 && (self.busy || self.step);
    }

    fn open(&mut self, address: &str) -> std::result::Result<File, Errno> {
        if self.source.break_first && !self.broken.iter().any(|known| known == address) {
            self.broken.push(address.to_owned());
            return Err(Errno::ECONNRESET);
        }
        let plain = !address.is_empty() && address != ".." && !address.contains('/');
        let directory = self.source.directory.as_ref().filter(|_| plain);
        File::open(directory.ok_or(Errno::EIO)?.join(address)).map_err(|_| Errno::EIO)
    }
}

/// Do what the kernel asked for, and say whether readers should try again.
/// Called between its entries. `scratch` has room for a piece of `STEP_BYTES`.
pub fn run(store: &mut Store<KernelHost>, kernel: &Instance, scratch: u32) -> Result<bool> {
    let data = kernel.get_typed_func::<(u32, u32, u32), i32>(&mut *store, "kernel_resolve_data")?;
    let end = kernel.get_typed_func::<(u32, i32, u32), i32>(&mut *store, "kernel_resolve_end")?;
    let step = kernel.get_typed_func::<(), i32>(&mut *store, "kernel_background_step")?;
    let memory = store.data().memory.clone();
    let mut piece = vec![0; STEP_BYTES];
    loop {
        for (request, address) in std::mem::take(&mut store.data_mut().deferred.asked) {
            let status = match store.data_mut().deferred.open(&address) {
                Err(error) => -(error as i32),
                Ok(mut file) => loop {
                    let count = file.read(&mut piece)?;
                    if count == 0 {
                        break 0;
                    }
                    write(&memory, scratch.into(), &piece[..count])?;
                    if data.call(&mut *store, (request, scratch, count as u32))? < 0 {
                        // The kernel has already ended this try.
                        break 1;
                    }
                },
            };
            if status <= 0 {
                end.call(&mut *store, (request, status, u32::MAX))?;
            }
        }
        let deferred = &mut store.data_mut().deferred;
        let rang = deferred.alarm.take_if(|at| *at <= Instant::now()).is_some();
        if !std::mem::take(&mut deferred.step) && !rang {
            return Ok(std::mem::take(&mut deferred.settled));
        }
        let events = step.call(&mut *store, ())?;
        store.data_mut().deferred.wake(events);
    }
}

pub fn link(linker: &mut Linker<KernelHost>) -> Result<()> {
    type Kernel<'a> = Caller<'a, KernelHost>;
    const FAULT: i32 = -(Errno::EFAULT as i32);
    let text = |kernel: &Kernel<'_>, at: u32, length: u32| {
        let bytes = read(&kernel.data().memory, at.into(), length as usize).ok()?;
        String::from_utf8(bytes).ok()
    };
    linker.func_wrap(
        "env",
        "host_resolve_resource",
        move |mut kernel: Kernel<'_>,
              request: u32,
              at: u32,
              length: u32,
              _size_lo: u32,
              _size_hi: u32,
              _reload: u32|
              -> i32 {
            let Some(address) = text(&kernel, at, length) else {
                return FAULT;
            };
            let deferred = &mut kernel.data_mut().deferred;
            deferred.asked.push((request, address));
            deferred.busy = true;
            0
        },
    )?;
    linker.func_wrap(
        "env",
        "host_resolve_cancel",
        |mut kernel: Kernel<'_>, request: u32| {
            let asked = &mut kernel.data_mut().deferred.asked;
            asked.retain(|(known, _)| *known != request);
        },
    )?;
    linker.func_wrap(
        "env",
        "host_resolution_failed",
        move |kernel: Kernel<'_>, at: u32, length: u32, errno: u32| {
            let address = text(&kernel, at, length).unwrap_or_default();
            let why = if errno == 0 {
                "its bytes are not those the image names".to_owned()
            } else {
                format!("errno {errno}")
            };
            eprintln!("host-native: could not get {address}: {why}");
        },
    )?;
    linker.func_wrap(
        "env",
        "host_resolved_store_read",
        |kernel: Kernel<'_>, lo: u32, hi: u32, at: u32, length: u32| -> i32 {
            let host = kernel.data();
            let start = (u64::from(hi) << 32 | u64::from(lo)) as usize;
            let kept = host.deferred.kept.get(start..).unwrap_or_default();
            let kept = &kept[..kept.len().min(length as usize)];
            write(&host.memory, at.into(), kept).map_or(FAULT, |()| kept.len() as i32)
        },
    )?;
    linker.func_wrap(
        "env",
        "host_resolved_store_write",
        |mut kernel: Kernel<'_>, lo: u32, hi: u32, at: u32, length: u32| -> i32 {
            let Ok(bytes) = read(&kernel.data().memory, at.into(), length as usize) else {
                return FAULT;
            };
            let start = (u64::from(hi) << 32 | u64::from(lo)) as usize;
            let kept = &mut kernel.data_mut().deferred.kept;
            kept.resize(kept.len().max(start + bytes.len()), 0);
            kept[start..][..bytes.len()].copy_from_slice(&bytes);
            length as i32
        },
    )?;
    linker.func_wrap(
        "env",
        "host_kernel_wake",
        |mut kernel: Kernel<'_>, events: u32| {
            kernel.data_mut().deferred.wake(events as i32);
        },
    )?;
    linker.func_wrap(
        "env",
        "host_kernel_alarm",
        |mut kernel: Kernel<'_>, milliseconds: u32| {
            let at = Instant::now() + Duration::from_millis(milliseconds.into());
            let deferred = &mut kernel.data_mut().deferred;
            deferred.alarm = Some(at);
            deferred.busy = true;
        },
    )?;
    Ok(())
}
