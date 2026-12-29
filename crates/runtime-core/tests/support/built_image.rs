//! An image in memory, made and started as a builder and a computer do it.
#![allow(dead_code)]
use runtime_core::positioned_storage::PositionedStorage;
use runtime_core::rootfs::{self, ByteReq};
use std::sync::{Arc, Mutex};
use wasm_posix_shared::Errno;

/// A file.
#[derive(Clone, Default)]
pub struct Memory(pub Arc<Mutex<Vec<u8>>>);

impl PositionedStorage for Memory {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.0.lock().unwrap().len() as u64)
    }
    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        bytes.copy_from_slice(&self.0.lock().unwrap()[offset as usize..][..bytes.len()]);
        Ok(())
    }
    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        let mut file = self.0.lock().unwrap();
        let end = offset as usize + bytes.len();
        let length = file.len().max(end);
        file.resize(length, 0);
        file[offset as usize..end].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }
    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        self.0.lock().unwrap().resize(length as usize, 0);
        Ok(())
    }
}

/// Start an unsaved computer from an image with the files that `make` makes.
pub fn start(make: impl FnOnce()) {
    rootfs::build_image(Box::new(Memory::default()), 0o755, 0, 0).unwrap();
    make();
    let image = Memory::default();
    rootfs::export_volume(image.clone(), None).unwrap();
    let bytes = image.0.lock().unwrap().clone();
    let source = |request: ByteReq, output: &mut [u8]| {
        let ByteReq::Image { offset } = request else { return Err(Errno::EIO) };
        output.copy_from_slice(&bytes[offset as usize..][..output.len()]);
        Ok(output.len())
    };
    rootfs::check_image(bytes.len() as u64, source).unwrap();
    rootfs::mount_image_in_memory(Box::new(image)).unwrap();
}
