//! In a process of its own: the budget counts what the whole kernel holds.
use runtime_core::rootfs;
use wasm_posix_shared::Errno;

#[path = "support/built_image.rs"]
mod built_image;

/// The list of files stays on the disk, and so do the contents.
#[test]
fn building_on_a_disk_takes_no_memory_for_each_file() {
    rootfs::set_now(1_700_000_000, 0);
    rootfs::build_image(Box::new(built_image::Memory::default()), 0o755, 0, 0).unwrap();
    let mut source = |_, _: &mut [u8]| Err(Errno::EIO);
    for number in 0..5000 {
        let name = format!("/file-with-a-long-name-{number}");
        rootfs::write_file_at(name.as_bytes(), 0, &[1; 3000], 0o644, true, &mut source).unwrap();
    }
    assert!(rootfs::metadata_budget_usage().0 < 16 * 1024, "{:?}", rootfs::metadata_budget_usage());
    assert!(rootfs::io_budget_usage().0 < 4 << 20, "{:?}", rootfs::io_budget_usage());
}
