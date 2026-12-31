//! The in-thread kernel's hand-written Wasm modules (host/src/direct/*.wat)
//! ship as base64 in the TypeScript that instantiates them: the process Worker
//! bundle cannot assemble text. These tests keep each copy derived
//! from its source.

#[cfg(test)]
mod tests {
    use base64::Engine;
    use std::path::Path;

    fn repo() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
    }

    const ATTACH: &str = "host/src/direct/direct-kernel-instance.ts";
    const SUBMIT: &str = "host/src/program/syscall-submit.ts";

    fn embedded(source: &str, constant: &str) -> String {
        let ts = std::fs::read_to_string(repo().join(source)).unwrap();
        let start = ts.find(&format!("const {constant} =")).unwrap_or_else(|| panic!("no {constant}"));
        let rest = &ts[start..];
        let open = rest.find('"').unwrap() + 1;
        let close = open + rest[open..].find('"').unwrap();
        rest[open..close].to_string()
    }

    fn assembled(file: &str) -> String {
        let text = std::fs::read_to_string(repo().join("host/src/direct").join(file)).unwrap();
        let bytes = wat::parse_str(&text).unwrap_or_else(|e| panic!("{file}: {e}"));
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn the_embedded_direct_modules_match_their_text() {
        for (source, file, constant) in [
            (ATTACH, "trampoline.wat", "TRAMPOLINE_BASE64"),
            (ATTACH, "bridge32.wat", "BRIDGE32_BASE64"),
            (ATTACH, "bridge64.wat", "BRIDGE64_BASE64"),
            (ATTACH, "procslots.wat", "PROCSLOTS_BASE64"),
            (ATTACH, "groupbridge32.wat", "GROUPBRIDGE32_BASE64"),
            (SUBMIT, "groupsubmit.wat", "GROUPSUBMIT_BASE64"),
        ] {
            assert_eq!(
                embedded(source, constant),
                assembled(file),
                "{constant} is stale; replace it with the assembled {file} shown on the right"
            );
        }
    }

    /// groupbridge32.wat passes a host_proc_validate_range access value
    /// straight to the page-table check as a rights mask, and compares both
    /// with literals.
    #[test]
    fn the_grouped_bridge_uses_the_access_values_as_page_rights() {
        use wasm_posix_shared::{program_extensions::memory_group_v3 as layout, Errno, ProcessMemoryAccess};
        assert_eq!((ProcessMemoryAccess::Read as u32, ProcessMemoryAccess::Write as u32), (1, 2));
        assert_eq!((Errno::EFAULT as u32, Errno::EINVAL as u32), (14, 22));
        assert_eq!(layout::PAGE_BYTES, 65536);
        assert_eq!((wasm_posix_shared::group_access::SHARED, wasm_posix_shared::PROCESS_PAGE_SHARED), (-6, -4096));
    }

    /// groupsubmit.wat reads the syscall number and answers with literals.
    #[test]
    fn the_grouped_submit_uses_the_channel_layout_and_direct_answers() {
        use wasm_posix_shared::{channel, direct_entry};
        assert_eq!(channel::SYSCALL_OFFSET, 4);
        assert_eq!((direct_entry::DONE, direct_entry::FALLBACK, direct_entry::EXITED), (0, 1, 2));
    }
}
