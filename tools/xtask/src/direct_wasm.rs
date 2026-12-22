//! The in-thread kernel's hand-written Wasm modules (host/src/direct/*.wat)
//! ship as base64 in `host/src/direct/direct-kernel-instance.ts`: the process
//! Worker bundle cannot assemble text. These tests keep each copy derived
//! from its source.

#[cfg(test)]
mod tests {
    use base64::Engine;
    use std::path::Path;

    fn repo() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
    }

    fn embedded(constant: &str) -> String {
        let ts = std::fs::read_to_string(repo().join("host/src/direct/direct-kernel-instance.ts")).unwrap();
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
        for (file, constant) in [
            ("trampoline.wat", "TRAMPOLINE_BASE64"),
            ("bridge32.wat", "BRIDGE32_BASE64"),
            ("procslots.wat", "PROCSLOTS_BASE64"),
            ("groupslots.wat", "GROUPSLOTS_BASE64"),
        ] {
            assert_eq!(
                embedded(constant),
                assembled(file),
                "{constant} is stale; replace it with the assembled {file} shown on the right"
            );
        }
    }
}
