//! Running an SDK tool natively for a Kandelo guest (SDK tool delegation).
//!
//! A Node host operator can let guest processes that run the SDK driver
//! (`cc`, `c++`, `clang`, `wasm32-kandelo-ar`, ...) have the build machine run
//! the same SDK tool natively instead. The two SDKs are built from the same
//! sources and produce the same bytes (`host/test/guest-sdk-equivalence.test.ts`),
//! so the substitution changes how long a build takes, not what it builds.
//! See docs/sdk-guide.md, "Running SDK tools natively".
//!
//! The pieces, each in the program that owns the decision:
//!
//! - `client` (inside Kandelo): the guest driver asks a computer-local host
//!   service whether it may run natively. A refused or absent service means
//!   it runs in the guest exactly as before. When the host accepts, the guest
//!   process stays an ordinary process: it relays its standard streams,
//!   forwards the signals it receives, and exits with the native tool's
//!   status.
//! - `mapping`: whether every path the command names can be translated to a
//!   host path on a host-backed mount, and the translated command. It refuses
//!   instead of guessing.
//! - `supervisor` (on the build machine): answers the guest. It checks the
//!   program against the operator's list, applies the mapping, runs the tool
//!   with the guest's umask and resource limits inside an operating system
//!   sandbox (`sandbox`) that lets it reach only what the guest could,
//!   forwards the guest's signals, and rewrites the host paths a tool
//!   prints (diagnostics, preprocessor line markers, dependency files) back
//!   to the guest paths the guest tool would have printed.
//! - `rustc`: the same for the Rust compiler, which runs macros and the
//!   linker in the guest.
//! - `go`: the same for Go's compiler, assembler and linker.
//! - `service` (on the build machine): runs for as long as the computer does.
//!   It copies the guest's SDK out of the guest filesystem, starts a
//!   supervisor for each connection, and cleans up.
//!
//! `host/src/owner/sdk-tool-delegation.ts` provides what only the host has: the
//! guest's connections, whose bytes it passes through without reading them,
//! the guest's files, and the operator's configuration.

pub mod go;
pub mod mapping;
pub mod rustc;
pub mod translate;

#[cfg(target_os = "kandelo")]
pub mod client;
#[cfg(not(target_os = "kandelo"))]
pub mod sandbox;
#[cfg(not(target_os = "kandelo"))]
pub mod service;
#[cfg(not(target_os = "kandelo"))]
pub mod supervisor;

/// The service's TEST-NET-1 address and port (host TCP services,
/// host/src/networking/host-tcp-service.ts). Only a host that enabled
/// delegation answers it; everywhere else a connect is refused.
pub const SERVICE_ADDRESS: [u8; 4] = [192, 0, 2, 1];
pub const SERVICE_PORT: u16 = 7024;

/// Protocol version the client announces in its OPEN request. A guest
/// driver speaking another version is refused and runs its tool itself.
/// Version 3 added `searched-dir`: a guest driver that searches its local
/// directories says which of them hold files.
pub const PROTOCOL_VERSION: &str = "3";

/// Frame types. Every frame is a type byte, a little-endian u32 payload
/// length, and the payload.
pub mod frame {
    /// Client: the request, as encoded fields.
    pub const OPEN: u8 = 1;
    /// Client: bytes for the native tool's standard input.
    pub const STDIN: u8 = 2;
    /// Client: the guest's standard input reached end of file.
    pub const STDIN_EOF: u8 = 3;
    /// Client: a signal the guest process received (u32 LE, guest number).
    pub const SIGNAL: u8 = 4;
    /// Client: the guest's standard output (1) or error (2), one byte, can
    /// no longer be written: its reader is gone.
    pub const CLOSED: u8 = 5;
    /// Client: bytes for the native rustc's stream to the guest (`rustc`).
    pub const ANSWER: u8 = 6;
    /// Server: the tool runs natively; payload fields (`stdin=consume|none`).
    pub const ACCEPT: u8 = 16;
    /// Server: run in the guest; payload is the reason, for diagnostics.
    pub const REFUSE: u8 = 17;
    /// Server: bytes the tool wrote to standard output.
    pub const STDOUT: u8 = 18;
    /// Server: bytes the tool wrote to standard error.
    pub const STDERR: u8 = 19;
    /// Server: how the tool ended: a mode byte (0 exit, 1 signal) and a
    /// u32 LE exit status or guest signal number.
    pub const EXIT: u8 = 20;
    /// Server: bytes from the native rustc's stream to the guest (`rustc`).
    pub const REQUEST: u8 = 21;
}

/// Largest payload either side sends or accepts in one frame.
pub const MAX_FRAME_PAYLOAD: usize = 4 * 1024 * 1024;

/// The tools the native SDK may run for a guest.
///
/// Only the SDK driver's compile, link and archive tools, rustc and Go's
/// tools: their native and guest builds are shown to produce the same bytes. `configure` and
/// `pkg-config` are SDK tools too, but they run or read the system the build
/// is for, so they always run in the guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Cc,
    Cxx,
    Ar,
    Ranlib,
    Nm,
    Rustc,
    /// Go's compiler, assembler or linker.
    Go,
}

/// The driver names a Kandelo SDK image installs in /usr/bin that select a
/// delegable tool.
pub const SERVICE_PROGRAMS: &[&str] = &[
    "cc", "c89", "c99", "c++", "clang", "clang++", "gcc", "g++", "wasm32-kandelo-cc", "wasm32-kandelo-c++",
    "wasm32-kandelo-gcc", "wasm32-kandelo-g++", "wasm32-kandelo-ar", "wasm32-kandelo-ranlib", "wasm32-kandelo-nm",
    rustc::WRAPPER, go::WRAPPER,
];

impl Tool {
    /// The tool a driver name selects, if it may be delegated. Only the
    /// wasm32 names: the guest SDK ships no wasm64 sysroot.
    pub fn from_driver_name(name: &str) -> Option<Tool> {
        match name {
            "cc" | "c89" | "c99" | "clang" | "gcc" | "wasm32-kandelo-cc" | "wasm32-kandelo-gcc" => Some(Tool::Cc),
            "c++" | "clang++" | "g++" | "wasm32-kandelo-c++" | "wasm32-kandelo-g++" => Some(Tool::Cxx),
            "wasm32-kandelo-ar" => Some(Tool::Ar),
            "wasm32-kandelo-ranlib" => Some(Tool::Ranlib),
            "wasm32-kandelo-nm" => Some(Tool::Nm),
            rustc::WRAPPER => Some(Tool::Rustc),
            go::WRAPPER => Some(Tool::Go),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Tool::Cc => "cc",
            Tool::Cxx => "c++",
            Tool::Ar => "ar",
            Tool::Ranlib => "ranlib",
            Tool::Nm => "nm",
            Tool::Rustc => "rustc",
            Tool::Go => "go",
        }
    }
}

/// Encode `key=value` fields, each terminated by NUL. Neither may contain
/// NUL; keys may not contain `=`.
pub fn encode_fields<'a>(fields: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<u8> {
    let mut out = Vec::new();
    for (key, value) in fields {
        debug_assert!(!key.contains(['=', '\0']) && !value.contains('\0'));
        out.extend_from_slice(key.as_bytes());
        out.push(b'=');
        out.extend_from_slice(value.as_bytes());
        out.push(0);
    }
    out
}

/// Decode fields written by `encode_fields`, in order.
pub fn decode_fields(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.last() != Some(&0) {
        return Err("unterminated request field".into());
    }
    bytes[..bytes.len() - 1]
        .split(|&b| b == 0)
        .map(|field| {
            let text = std::str::from_utf8(field).map_err(|_| "request field is not UTF-8")?;
            let (key, value) = text.split_once('=').ok_or("request field has no '='")?;
            Ok((key.to_string(), value.to_string()))
        })
        .collect()
}

/// Encode one frame.
pub fn encode_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Signals by name, with the Kandelo (Linux-numbered) guest number. The
/// supervisor reports a native signal by name, since the build machine may
/// number them differently.
pub const GUEST_SIGNALS: &[(&str, u32)] = &[
    ("HUP", 1),
    ("INT", 2),
    ("QUIT", 3),
    ("ILL", 4),
    ("TRAP", 5),
    ("ABRT", 6),
    ("BUS", 7),
    ("FPE", 8),
    ("KILL", 9),
    ("USR1", 10),
    ("SEGV", 11),
    ("USR2", 12),
    ("PIPE", 13),
    ("ALRM", 14),
    ("TERM", 15),
    ("XCPU", 24),
    ("XFSZ", 25),
    ("SYS", 31),
];

pub fn guest_signal_number(name: &str) -> Option<u32> {
    GUEST_SIGNALS.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

pub fn guest_signal_name(number: u32) -> Option<&'static str> {
    GUEST_SIGNALS.iter().find(|(_, v)| *v == number).map(|(n, _)| *n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_round_trip_in_order() {
        let encoded = encode_fields([("arg", "-o"), ("arg", "a=b c"), ("env", "X=1")]);
        assert_eq!(
            decode_fields(&encoded).unwrap(),
            [("arg", "-o"), ("arg", "a=b c"), ("env", "X=1")]
                .map(|(k, v)| (k.to_string(), v.to_string()))
        );
        assert!(decode_fields(b"arg=x").is_err());
        assert!(decode_fields(b"argx\0").is_err());
    }

    #[test]
    fn only_compilers_and_wasm32_archive_tools_are_delegable() {
        assert_eq!(Tool::from_driver_name("clang"), Some(Tool::Cc));
        assert_eq!(Tool::from_driver_name("clang++"), Some(Tool::Cxx));
        assert_eq!(Tool::from_driver_name("gcc"), Some(Tool::Cc));
        assert_eq!(Tool::from_driver_name("g++"), Some(Tool::Cxx));
        assert_eq!(Tool::from_driver_name("wasm32-kandelo-gcc"), Some(Tool::Cc));
        assert_eq!(Tool::from_driver_name("wasm32-kandelo-g++"), Some(Tool::Cxx));
        assert_eq!(Tool::from_driver_name("wasm32-kandelo-ar"), Some(Tool::Ar));
        assert_eq!(Tool::from_driver_name("kandelo-rustc-wrapper"), Some(Tool::Rustc));
        assert_eq!(Tool::from_driver_name("kandelo-go-tool"), Some(Tool::Go));
        for name in [
            "wasm32-kandelo-configure",
            "wasm32-kandelo-pkg-config",
            "wasm32-kandelo-strip",
            "wasm64-kandelo-cc",
            "kandelo-cc",
            "rustc",
        ] {
            assert_eq!(Tool::from_driver_name(name), None, "{name}");
        }
    }
}
