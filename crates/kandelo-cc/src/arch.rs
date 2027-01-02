//! Target architecture and tool identity.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmArch {
    Wasm32,
    Wasm64,
}

impl WasmArch {
    pub fn as_str(self) -> &'static str {
        match self {
            WasmArch::Wasm32 => "wasm32",
            WasmArch::Wasm64 => "wasm64",
        }
    }

    /// Kandelo's canonical GNU name, which `config.sub` makes of what
    /// `configure` got as `--host`. It names the kernel and the
    /// C library, as `linux-musl` does on Linux, because Autoconf and gnulib
    /// tell a musl libc only from a host matching `*-musl*`.
    pub fn kandelo_host_triple(self) -> String {
        format!("{}-unknown-kandelo-musl", self.as_str())
    }
}

/// Which compiler driver an invocation names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    C,
    Cxx,
}

/// The arch and language an invocation name selects.
///
/// The SDK wrappers export `KANDELO_INVOKED_AS` with the name they were
/// called as (for example `wasm64-kandelo-c++`); otherwise the program's own
/// name decides, which is how the Kandelo SDK's `cc`, `c99` and `c++` links
/// reach the same driver. A `wasm64-kandelo-` prefix selects wasm64; a name
/// ending in `++` selects C++.
pub fn detect(invoked_as: &str) -> (WasmArch, Language) {
    let name = invoked_as.rsplit('/').next().unwrap_or(invoked_as);
    let arch = split_tool_name(name).map_or(WasmArch::Wasm32, |(arch, _)| arch);
    let language = if name.ends_with("++") {
        Language::Cxx
    } else {
        Language::C
    };
    (arch, language)
}

pub fn target_triple(arch: WasmArch) -> String {
    format!("{}-unknown-unknown", arch.as_str())
}

/// What the names of the SDK's commands for `arch` begin with, before the
/// hyphen.
pub fn tool_prefix(arch: WasmArch) -> &'static str {
    match arch {
        WasmArch::Wasm32 => "wasm32-kandelo",
        WasmArch::Wasm64 => "wasm64-kandelo",
    }
}

/// The architecture and the tool in a name such as `wasm64-kandelo-c++`.
pub fn split_tool_name(name: &str) -> Option<(WasmArch, &str)> {
    [WasmArch::Wasm32, WasmArch::Wasm64].into_iter().find_map(|arch| {
        let tool = name.strip_prefix(tool_prefix(arch))?.strip_prefix('-')?;
        Some((arch, tool))
    })
}

pub fn sysroot_dir(arch: WasmArch) -> &'static str {
    match arch {
        WasmArch::Wasm32 => "sysroot",
        WasmArch::Wasm64 => "sysroot64",
    }
}
