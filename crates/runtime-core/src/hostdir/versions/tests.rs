use super::*;
use crate::hostdir::tests::ScriptedHost;

fn file(ino: u64, changed: i64) -> WasmStat {
    WasmStat {
        st_ino: ino,
        st_mode: S_IFREG | 0o755,
        st_size: 100,
        st_mtime_sec: 50,
        st_ctime_sec: changed,
        ..super::super::zero_stat()
    }
}

fn version(stat: WasmStat) -> Option<NonZeroU64> {
    let mut host = ScriptedHost::new(&[]);
    host.now = 1000;
    content_version(&mut host, &stat)
}

#[test]
fn a_host_file_keeps_its_version_until_anything_about_its_contents_changes() {
    let first = version(file(1, 60)).unwrap();
    assert_eq!(version(file(1, 60)), Some(first));
    let others = [
        file(2, 60),
        WasmStat { st_dev: 9, ..file(1, 60) },
        WasmStat { st_size: 101, ..file(1, 60) },
        WasmStat { st_mtime_nsec: 1, ..file(1, 60) },
        // A program can set the modification time back, but not this one.
        WasmStat { st_ctime_nsec: 1, ..file(1, 60) },
    ];
    let mut seen = alloc::vec![first];
    for other in others {
        let version = version(other).unwrap();
        assert!(!seen.contains(&version));
        seen.push(version);
    }
}

#[test]
fn a_file_that_has_just_changed_has_no_version_yet() {
    // Its next change could leave every time as it is.
    for changed in [998, 1000, 1005] {
        assert_eq!(version(file(3, changed)), None);
    }
    assert!(version(file(3, 997)).is_some());
}

#[test]
fn only_a_regular_file_the_host_identifies_has_a_version() {
    assert_eq!(version(file(0, 60)), None);
    assert_eq!(version(WasmStat { st_mode: wasm_posix_shared::mode::S_IFDIR, ..file(4, 60) }), None);
}
