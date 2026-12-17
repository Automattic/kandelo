//! Existing trusted-group executable declaration, read only for an explicitly
//! selected grouped backend. Ordinary artifact policy still refuses its import.
use crate::{
    ArtifactFacts, ArtifactPolicy,
    policy::{ArtifactPolicyReport, describe_facts_policy_failures_with_extensions},
};
use alloc::{borrow::Cow, format, string::String, vec::Vec};
use serde::Deserialize;
use wasm_posix_program_abi::program_extensions::{
    GROUPED_KERNEL_IMPORTS, memory_group_cow_v1 as cow, memory_group_growth_v1 as growth,
    memory_group_v3 as G,
};
use wasmparser::{Parser, Payload, TypeRef};

const LIMIT: usize = 4096;
/// Every implemented extension plus the grouped-memory modules, as the
/// host's `GROUPED_WORKER_EXTENSIONS` composes them. A grouped executable is
/// fork-instrumented like any program, so it may require
/// `kandelo.fork-tables.v1`.
fn supported_extensions() -> Vec<&'static str> {
    crate::program_extensions::IMPLEMENTED
        .iter()
        .copied()
        .chain([G::MODULE, growth::MODULE, cow::MODULE])
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupedMemoryLayout {
    pub initial_pages: u32,
    pub maximum_pages: u32,
    pub source_sha256: [u8; 32],
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Declaration<'a> {
    version: u32,
    layout: u32,
    thread_attach: u32,
    cooperative_stop: u32,
    execution_barrier: u32,
    ordered_wait_queue: u32,
    kernel_growth: u32,
    kernel_copy_on_write: u32,
    initial_pages: u32,
    maximum_pages: u32,
    #[serde(borrow)]
    access_profile: Cow<'a, str>,
    #[serde(borrow)]
    source_sha256: Cow<'a, str>,
    #[serde(borrow)]
    helpers_sha256: Cow<'a, str>,
}
fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
/// No resource is admitted here. A kernel-owned group/target transaction must
/// still choose limits, reserve a receipt and bind its exact prepared bytes.
pub fn read_layout(bytes: &[u8]) -> Result<GroupedMemoryLayout, String> {
    let mut check = LayoutCheck::default();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(|error| format!("invalid grouped artifact: {error}"))? {
            Payload::CustomSection(section) if section.name() == G::SECTION => {
                check.declaration(section.data())?;
            }
            Payload::ImportSection(section) => {
                for entry in section.into_imports() {
                    check.import(&entry.map_err(|_| String::from("invalid grouped import"))?)?;
                }
            }
            Payload::DataSection(section) => {
                for segment in section {
                    let segment =
                        segment.map_err(|_| String::from("invalid grouped data segment"))?;
                    check.data_segment(matches!(segment.kind, wasmparser::DataKind::Passive))?;
                }
            }
            Payload::MemorySection(_) => LayoutCheck::memory_section()?,
            Payload::StartSection { .. } => LayoutCheck::start_section()?,
            _ => (),
        }
    }
    check.finish()
}

/// The grouped-layout rules, fed one section fact at a time so that a walker
/// holding the whole module ([`read_layout`]) and one streaming it in a
/// fixed window ([`scan_side_module_variant`]) judge by the same code.
#[derive(Default)]
pub struct LayoutCheck {
    declaration: Option<Declared>,
    imported: u32,
    // Each grouped kernel request, counted by its exact function import.
    kernel_imported: [u32; GROUPED_KERNEL_IMPORTS.len()],
}

/// A declaration's values, owned, so a streaming walker can drop the bytes.
struct Declared {
    version: u32,
    layout: u32,
    thread_attach: u32,
    cooperative_stop: u32,
    execution_barrier: u32,
    ordered_wait_queue: u32,
    kernel_growth: u32,
    kernel_copy_on_write: u32,
    initial_pages: u32,
    maximum_pages: u32,
    outlined: bool,
    source_sha256: Option<[u8; 32]>,
    helpers_digest: bool,
}

impl LayoutCheck {
    /// The `G::SECTION` custom section's payload.
    pub fn declaration(&mut self, data: &[u8]) -> Result<(), String> {
        if self.declaration.is_some() || data.len() > LIMIT {
            return Err("duplicate or oversized grouped artifact declaration".into());
        }
        let d = serde_json::from_slice::<Declaration<'_>>(data)
            .map_err(|_| String::from("invalid grouped artifact declaration"))?;
        let source_sha256 = digest(&d.source_sha256).then(|| {
            let mut out = [0u8; 32];
            for (index, byte) in out.iter_mut().enumerate() {
                // `digest` admitted 64 lowercase hex digits.
                *byte = u8::from_str_radix(&d.source_sha256[index * 2..index * 2 + 2], 16)
                    .unwrap_or_default();
            }
            out
        });
        self.declaration = Some(Declared {
            version: d.version,
            layout: d.layout,
            thread_attach: d.thread_attach,
            cooperative_stop: d.cooperative_stop,
            execution_barrier: d.execution_barrier,
            ordered_wait_queue: d.ordered_wait_queue,
            kernel_growth: d.kernel_growth,
            kernel_copy_on_write: d.kernel_copy_on_write,
            initial_pages: d.initial_pages,
            maximum_pages: d.maximum_pages,
            outlined: d.access_profile == "outlined",
            source_sha256,
            helpers_digest: digest(&d.helpers_sha256),
        });
        Ok(())
    }

    /// One import, of any kind.
    pub fn import(&mut self, entry: &wasmparser::Import<'_>) -> Result<(), String> {
        for (count, (module, name)) in self.kernel_imported.iter_mut().zip(GROUPED_KERNEL_IMPORTS) {
            if entry.module == *module && entry.name == *name && matches!(entry.ty, TypeRef::Func(_)) {
                *count += 1;
            }
        }
        if let TypeRef::Memory(memory) = entry.ty {
            self.imported += 1;
            if entry.module != G::MODULE
                || entry.name != G::IMPORT
                || memory.memory64
                || !memory.shared
                || memory.page_size_log2.is_some()
                || memory.initial != 1
                || memory.maximum != Some(65536)
            {
                return Err("incompatible grouped physical memory import".into());
            }
        }
        Ok(())
    }

    /// One data segment, passive or active.
    pub fn data_segment(&mut self, passive: bool) -> Result<(), String> {
        if passive {
            Ok(())
        } else {
            Err("grouped executable must defer active data initialization".into())
        }
    }

    pub fn memory_section() -> Result<(), String> {
        Err("grouped executable must import its physical memory".into())
    }

    pub fn start_section() -> Result<(), String> {
        Err("grouped executable must defer native start".into())
    }

    pub fn finish(self) -> Result<GroupedMemoryLayout, String> {
        let d = self
            .declaration
            .ok_or_else(|| String::from("missing grouped artifact declaration"))?;
        // An artifact translated before copy-on-write fork cannot break an
        // alias, so it is refused here rather than run with stores that would
        // land in a frame another process still reads.
        let source_sha256 = match d.source_sha256 {
            Some(source) if self.imported == 1
                && self.kernel_imported.iter().all(|count| *count == 1)
                && d.kernel_growth == growth::VERSION
                && d.kernel_copy_on_write == cow::VERSION
                && d.version == G::VERSION
                && d.layout == G::LAYOUT
                && d.thread_attach == 2
                && d.cooperative_stop == 3
                && d.execution_barrier == 2
                && d.ordered_wait_queue == 2
                && d.outlined
                && d.initial_pages <= d.maximum_pages
                && d.maximum_pages != 0
                && d.maximum_pages <= 65536
                && d.helpers_digest => source,
            _ => return Err("incompatible grouped artifact layout or virtual limits".into()),
        };
        Ok(GroupedMemoryLayout {
            source_sha256,
            initial_pages: d.initial_pages,
            maximum_pages: d.maximum_pages,
        })
    }
}

/// What a streamed scan of a side-module variant found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VariantScan {
    /// The module has a `dylink.0` custom section: it is a side module.
    pub dylink: bool,
    pub layout: GroupedMemoryLayout,
    /// The answer of the marker body asked for (see
    /// [`scan_side_module_variant`]), when one was found and read.
    pub marker: Option<crate::facts::MarkerAnswer>,
}

/// Why a streamed scan stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanError<E> {
    /// The caller's read failed.
    Read(E),
    /// The bytes are not a grouped side-module translation, or an entry
    /// the scan has to decode is larger than half the window.
    Refused(String),
}

/// Scan a grouped side-module variant of `size` bytes in one pass through a
/// caller-owned `window`, without holding the module: `read(buffer, offset)`
/// fills a part of the window from the file, and `consume` sees every byte
/// exactly once, in file order (the kernel hashes it).
///
/// Why: the kernel admits a variant inside a channel request, and its heap
/// must not grow by the size of whatever file a caller names
/// (`runtime_core::side_module_variant`). The window bounds the memory, and
/// half of it bounds any single entry the scan decodes (an import group, an
/// export, the marker body, a section name): a larger one is refused.
///
/// Facts gathered: the `dylink.0` section, the grouped layout (by
/// [`LayoutCheck`], as [`read_layout`] judges it), and the marker body of
/// function `marker` (a module index), or, when `marker` is `None`, of the
/// function the module exports as `__abi_version`. The ABI epoch is that
/// marker's constant; a wrapper's body answers a `Call`, and the caller scans
/// again for the callee, comparing the bytes it saw both times.
pub fn scan_side_module_variant<E>(
    size: u64,
    window: &mut [u8],
    marker: Option<u32>,
    read: impl FnMut(&mut [u8], u64) -> Result<usize, E>,
    consume: impl FnMut(&[u8]),
) -> Result<VariantScan, ScanError<E>> {
    let refused = |message: &str| ScanError::Refused(String::from(message));
    if window.len() < 1024 {
        return Err(refused("scan window too small"));
    }
    let mut stream = Stream { window, start: 0, end: 0, offset: 0, read_to: 0, size, read, consume };
    let header = stream.entry(size, |reader| reader.read_bytes(8).map(|bytes| bytes == b"\0asm\x01\0\0\0"))?;
    if !header {
        return Err(refused("not a WebAssembly module"));
    }
    let mut check = LayoutCheck::default();
    let mut dylink = false;
    let mut imported_functions = 0u32;
    let mut exported_marker = None;
    let mut answer = None;
    while stream.offset < size {
        let (id, length) =
            stream.entry(size, |reader| Ok((reader.read_u8()?, reader.read_var_u32()?)))?;
        let end = stream.offset + u64::from(length);
        if end > size {
            return Err(refused("a section runs past the end of the module"));
        }
        match id {
            0 => {
                let name = stream.entry(end, |reader| {
                    reader.read_string().map(|name| (name == "dylink.0", name == G::SECTION))
                })?;
                dylink |= name.0;
                if name.1 {
                    let length = end - stream.offset;
                    if length > LIMIT as u64 {
                        return Err(refused("duplicate or oversized grouped artifact declaration"));
                    }
                    stream
                        .entry(end, |reader| Ok(check.declaration(reader.read_bytes(length as usize)?)))?
                        .map_err(ScanError::Refused)?;
                }
            }
            2 => {
                let count = stream.entry(end, |reader| reader.read_var_u32())?;
                for _ in 0..count {
                    stream
                        .entry(end, |reader| {
                            let mut result = Ok(());
                            for entry in reader.read::<wasmparser::Imports<'_>>()? {
                                let (_, import) = entry?;
                                if matches!(import.ty, TypeRef::Func(_) | TypeRef::FuncExact(_)) {
                                    imported_functions += 1;
                                }
                                if result.is_ok() {
                                    result = check.import(&import);
                                }
                            }
                            Ok(result)
                        })?
                        .map_err(ScanError::Refused)?;
                }
            }
            5 => LayoutCheck::memory_section().map_err(ScanError::Refused)?,
            8 => LayoutCheck::start_section().map_err(ScanError::Refused)?,
            7 if marker.is_none() => {
                let count = stream.entry(end, |reader| reader.read_var_u32())?;
                for _ in 0..count {
                    let export = stream.entry(end, |reader| {
                        let export = reader.read::<wasmparser::Export<'_>>()?;
                        Ok((export.kind == wasmparser::ExternalKind::Func
                            && export.name == "__abi_version")
                            .then_some(export.index))
                    })?;
                    // The last export of the name wins, as `read_i32_const_export` reads it.
                    exported_marker = export.or(exported_marker);
                }
            }
            10 => {
                let wanted = marker
                    .or(exported_marker)
                    .and_then(|index| index.checked_sub(imported_functions));
                let count = stream.entry(end, |reader| reader.read_var_u32())?;
                for ordinal in 0..count {
                    let length = stream.entry(end, |reader| reader.read_var_u32())?;
                    if Some(ordinal) == wanted && (length as usize) <= stream.window.len() / 2 {
                        answer = stream.entry(end, |reader| {
                            let body = reader.read_bytes(length as usize)?;
                            Ok(crate::facts::read_marker_body(&wasmparser::FunctionBody::new(
                                wasmparser::BinaryReader::new(body, 0),
                            )))
                        })?;
                    } else {
                        stream.skip(u64::from(length))?;
                    }
                }
            }
            11 => {
                let count = stream.entry(end, |reader| reader.read_var_u32())?;
                for _ in 0..count {
                    match stream.entry(end, |reader| reader.read_var_u32())? {
                        1 => {
                            let length = stream.entry(end, |reader| reader.read_var_u32())?;
                            stream.skip(u64::from(length))?;
                        }
                        0 | 2 => check.data_segment(false).map_err(ScanError::Refused)?,
                        _ => return Err(refused("invalid grouped data segment")),
                    }
                }
            }
            _ => {}
        }
        if stream.offset > end {
            return Err(refused("a section's entries run past its size"));
        }
        stream.skip(end - stream.offset)?;
    }
    let layout = check.finish().map_err(ScanError::Refused)?;
    Ok(VariantScan { dylink, layout, marker: answer })
}

/// A sequential read of a file through a fixed window. Every byte is read
/// once, in order, and handed to `consume` as it arrives.
struct Stream<'w, R, C> {
    window: &'w mut [u8],
    /// The unread part of the window is `window[start..end]`.
    start: usize,
    end: usize,
    /// The file offset of `window[start]`.
    offset: u64,
    /// The file offset of `window[end]`.
    read_to: u64,
    size: u64,
    read: R,
    consume: C,
}

impl<'w, E, R: FnMut(&mut [u8], u64) -> Result<usize, E>, C: FnMut(&[u8])> Stream<'w, R, C> {
    /// Keep at least half a window buffered while the file has it.
    fn top_up(&mut self) -> Result<(), ScanError<E>> {
        if self.end - self.start >= self.window.len() / 2 || self.read_to == self.size {
            return Ok(());
        }
        self.window.copy_within(self.start..self.end, 0);
        self.end -= self.start;
        self.start = 0;
        while self.end < self.window.len() && self.read_to < self.size {
            let want = (self.window.len() - self.end).min((self.size - self.read_to) as usize);
            let filled = self.fill(self.end, want)?;
            self.end += filled;
        }
        Ok(())
    }

    /// Read up to `want` bytes into `window[at..]`, and consume them.
    fn fill(&mut self, at: usize, want: usize) -> Result<usize, ScanError<E>> {
        let read = (self.read)(&mut self.window[at..at + want], self.read_to)
            .map_err(ScanError::Read)?;
        if read == 0 || read > want {
            return Err(ScanError::Refused(String::from("the file ends before its size")));
        }
        (self.consume)(&self.window[at..at + read]);
        self.read_to += read as u64;
        Ok(read)
    }

    /// Decode one entry that ends at or before `limit` from the buffered
    /// bytes. `decode` must not keep borrows of the window.
    fn entry<T>(
        &mut self,
        limit: u64,
        decode: impl FnOnce(&mut wasmparser::BinaryReader<'_>) -> wasmparser::Result<T>,
    ) -> Result<T, ScanError<E>> {
        self.top_up()?;
        let available = (self.end - self.start).min(limit.saturating_sub(self.offset) as usize);
        let mut reader = wasmparser::BinaryReader::new(
            &self.window[self.start..self.start + available],
            self.offset as usize,
        );
        let value = decode(&mut reader)
            .map_err(|error| ScanError::Refused(format!("invalid side-module variant: {error}")))?;
        let used = reader.current_position();
        self.start += used;
        self.offset += used as u64;
        Ok(value)
    }

    /// Pass over `length` bytes, consuming them.
    fn skip(&mut self, mut length: u64) -> Result<(), ScanError<E>> {
        let buffered = (length.min((self.end - self.start) as u64)) as usize;
        self.start += buffered;
        self.offset += buffered as u64;
        length -= buffered as u64;
        if length == 0 {
            return Ok(());
        }
        if self.read_to + length > self.size {
            return Err(ScanError::Refused(String::from("an entry runs past the end of the module")));
        }
        self.start = 0;
        self.end = 0;
        while length > 0 {
            let want = (self.window.len() as u64).min(length) as usize;
            let read = self.fill(0, want)?;
            length -= read as u64;
            self.offset += read as u64;
        }
        Ok(())
    }
}

/// Explicit backend admission combines the ordinary ABI/export checks with
/// the grouped declaration; it never filters refusal strings after the fact.
pub fn describe_failures(
    bytes: &[u8],
    facts: &ArtifactFacts,
    policy: &ArtifactPolicy<'_>,
) -> ArtifactPolicyReport {
    let mut report =
        describe_facts_policy_failures_with_extensions(bytes, facts, policy, &supported_extensions());
    if let Err(error) = read_layout(bytes) {
        report.failures.push(error);
    }
    report.failures.extend(binding_failures(bytes, facts));
    report
}

fn binding_failures(bytes: &[u8], facts: &ArtifactFacts) -> Vec<String> {
    use crate::ValueType::{I32, I64};
    let mut failures = Vec::new();
    for (name, params, results) in [
        ("__vm_checkpoint", &[I32, I32][..], &[][..]),
        (
            "__vm_worker_wait32",
            &[I32, I32, I64, I32, I32][..],
            &[I32][..],
        ),
        ("__vm_initialize", &[I32][..], &[][..]),
        ("__vm_host_span", &[I32, I32, I32, I32][..], &[I32][..]),
    ] {
        if !facts.function_exports.get(name).is_some_and(|entries| {
            entries.len() == 1 && entries[0].params == params && entries[0].results == results
        }) {
            failures.push(format!("incompatible grouped binding function {name}"));
        }
    }
    let mut wanted = Vec::new();
    for name in ["__vm_root", "__vm_scratch", "__vm_replica"] {
        match facts.exports.get(name).map(Vec::as_slice) {
            Some([entry]) if entry.kind == wasmparser::ExternalKind::Global => {
                wanted.push((entry.index, name))
            }
            _ => failures.push(format!(
                "missing or ambiguous grouped binding global {name}"
            )),
        }
    }
    let mut index = 0;
    let mut inspect = |ty: wasmparser::GlobalType| {
        for &(expected, name) in &wanted {
            if expected == index
                && (ty.content_type != wasmparser::ValType::I32 || !ty.mutable || ty.shared)
            {
                failures.push(format!("incompatible grouped binding global {name}"));
            }
        }
        index += 1;
    };
    for payload in Parser::new(0).parse_all(bytes) {
        match payload {
            Ok(Payload::ImportSection(section)) => {
                for entry in section.into_imports().flatten() {
                    if let TypeRef::Global(ty) = entry.ty {
                        inspect(ty);
                    }
                }
            }
            Ok(Payload::GlobalSection(section)) => {
                for global in section.into_iter().flatten() {
                    inspect(global.ty);
                }
            }
            _ => (),
        }
    }
    for &(expected, name) in &wanted {
        if expected >= index {
            failures.push(format!("missing grouped binding global {name}"));
        }
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    fn unsigned(mut value: usize, out: &mut Vec<u8>) {
        loop {
            let byte = (value & 127) as u8;
            value >>= 7;
            out.push(byte | if value > 0 { 128 } else { 0 });
            if value == 0 {
                break;
            }
        }
    }
    fn metadata(patch: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        let mut value = serde_json::json!({"version":3,"layout":3,"threadAttach":2,"cooperativeStop":3,
            "executionBarrier":2,"orderedWaitQueue":2,"kernelGrowth":1,"kernelCopyOnWrite":1,"initialPages":149,"maximumPages":65536,"accessProfile":"outlined",
            "sourceSha256":"0".repeat(64),"helpersSha256":"a".repeat(64)});
        patch(&mut value);
        serde_json::to_vec(&value).unwrap()
    }
    fn append(bytes: &mut Vec<u8>, data: &[u8]) {
        let mut section = Vec::new();
        unsigned(G::SECTION.len(), &mut section);
        section.extend_from_slice(G::SECTION.as_bytes());
        section.extend_from_slice(data);
        bytes.push(0);
        unsigned(section.len(), bytes);
        bytes.extend(section);
    }
    const BINDINGS: &str = r#"
        (global(export "__vm_root")(mut i32)(i32.const 0))
        (global(export "__vm_scratch")(mut i32)(i32.const 0))
        (global(export "__vm_replica")(mut i32)(i32.const 0))
        (func(export "__vm_checkpoint")(param i32 i32))
        (func(export "__vm_worker_wait32")(param i32 i32 i64 i32 i32)(result i32)i32.const 0)
        (func(export "__vm_initialize")(param i32))
        (func(export "__vm_host_span")(param i32 i32 i32 i32)(result i32)i32.const 0)
    "#;
    const GROWTH: &str = r#"(import "kandelo.memory-group-growth.v1" "__kandelo_memory_group_grow_v1" (func(param i32)(result i32)))"#;
    const COW: &str = r#"(import "kandelo.memory-group-cow.v1" "__kandelo_memory_group_break_cow_v1" (func(param i32)(result i32)))"#;
    fn module(shape: &str, data: &[u8]) -> Vec<u8> {
        let mut bytes = wat::parse_str(format!("(module {GROWTH} {COW} {shape} {BINDINGS})")).unwrap();
        append(&mut bytes, data);
        bytes
    }
    const IMPORT: &str = r#"(import "kandelo.memory-group.v3" "memory" (memory 1 65536 shared))"#;
    #[test]
    fn kernel_copy_on_write_requires_its_exact_namespace_kind_count_and_signature() {
        for cow in [
            "",
            r#"(import "env" "__kandelo_memory_group_break_cow_v1" (func(param i32)(result i32)))"#,
            r#"(import "kandelo.memory-group-cow.v2" "__kandelo_memory_group_break_cow_v1" (func(param i32)(result i32)))"#,
            r#"(import "kandelo.memory-group-cow.v1" "wrong" (func(param i32)(result i32)))"#,
            r#"(import "kandelo.memory-group-cow.v1" "__kandelo_memory_group_break_cow_v1" (global i32))"#,
            r#"(import "kandelo.memory-group-cow.v1" "__kandelo_memory_group_break_cow_v1" (func(param i64)(result i32)))"#,
            r#"(import "kandelo.memory-group-cow.v1" "__kandelo_memory_group_break_cow_v1" (func(param i32)))"#,
            r#"(import "kandelo.memory-group-cow.v1" "__kandelo_memory_group_break_cow_v1" (func(param i32)(result i32)))
               (import "kandelo.memory-group-cow.v1" "__kandelo_memory_group_break_cow_v1" (func(param i32)(result i32)))"#,
            r#"(import "kandelo.memory-group-cow.v1" "__kandelo_memory_group_break_cow_v1" (func(param i32)(result i32)))
               (import "kandelo.memory-group-cow.v1" "unknown" (func(param i32)(result i32)))"#,
        ] {
            let mut bytes = wat::parse_str(format!("(module {IMPORT} {GROWTH} {cow} {BINDINGS})")).unwrap();
            append(&mut bytes, &metadata(|_| {}));
            let facts = crate::read_artifact_facts(&bytes).unwrap();
            assert!(!describe_failures(&bytes, &facts, &ArtifactPolicy::default()).is_acceptable(), "{cow}");
        }
        // The exact import is admitted only beside its metadata. An artifact
        // built before copy-on-write fork declares neither and is refused.
        let mut stale = metadata(|_| {});
        let mut value: serde_json::Value = serde_json::from_slice(&stale).unwrap();
        value.as_object_mut().unwrap().remove("kernelCopyOnWrite");
        stale = serde_json::to_vec(&value).unwrap();
        // A helper whose checkpoint parks on a grace request predates
        // execution barrier 2 and is refused too.
        for data in [stale, metadata(|v| v["kernelCopyOnWrite"] = serde_json::json!(2)),
            metadata(|v| v["executionBarrier"] = serde_json::json!(1))]
        {
            let bytes = module(IMPORT, &data);
            let facts = crate::read_artifact_facts(&bytes).unwrap();
            assert!(read_layout(&bytes).is_err());
            assert!(!describe_failures(&bytes, &facts, &ArtifactPolicy::default()).is_acceptable());
        }
    }
    #[test]
    fn kernel_growth_requires_its_exact_namespace_kind_count_and_signature() {
        for growth in [
            "",
            r#"(import "env" "__kandelo_memory_group_grow_v1" (func(param i32)(result i32)))"#,
            r#"(import "kandelo.memory-group-growth.v2" "__kandelo_memory_group_grow_v1" (func(param i32)(result i32)))"#,
            r#"(import "kandelo.memory-group-growth.v1" "wrong" (func(param i32)(result i32)))"#,
            r#"(import "kandelo.memory-group-growth.v1" "__kandelo_memory_group_grow_v1" (global i32))"#,
            r#"(import "kandelo.memory-group-growth.v1" "__kandelo_memory_group_grow_v1" (func(param i64)(result i32)))"#,
            r#"(import "kandelo.memory-group-growth.v1" "__kandelo_memory_group_grow_v1" (func(param i32)))"#,
            r#"(import "kandelo.memory-group-growth.v1" "__kandelo_memory_group_grow_v1" (func(param i32)(result i32)))
               (import "kandelo.memory-group-growth.v1" "__kandelo_memory_group_grow_v1" (func(param i32)(result i32)))"#,
        ] {
            let mut bytes = wat::parse_str(format!("(module {IMPORT} {growth} {COW} {BINDINGS})")).unwrap();
            append(&mut bytes, &metadata(|_| {}));
            let facts = crate::read_artifact_facts(&bytes).unwrap();
            assert!(!describe_failures(&bytes, &facts, &ArtifactPolicy::default()).is_acceptable(), "{growth}");
        }
    }

    #[test]
    fn grouped_support_is_explicit_and_preserves_ordinary_refusal() {
        let bytes = module(IMPORT, &metadata(|_| {}));
        let facts = crate::read_artifact_facts(&bytes).unwrap();
        assert!(
            !crate::describe_artifact_policy_failures(&bytes, &ArtifactPolicy::default())
                .is_acceptable()
        );
        assert!(describe_failures(&bytes, &facts, &ArtifactPolicy::default()).is_acceptable());
        assert_eq!(
            read_layout(&bytes),
            Ok(GroupedMemoryLayout {
                initial_pages: 149,
                maximum_pages: 65536,
                source_sha256: [0; 32],
            })
        );
        let ordinary = wat::parse_str("(module (memory 1))").unwrap();
        assert!(
            crate::describe_artifact_policy_failures(&ordinary, &ArtifactPolicy::default())
                .is_acceptable()
        );
        assert!(read_layout(&ordinary).is_err());
    }
    #[test]
    fn grouped_support_admits_the_fork_tables_extension() {
        // A fork-instrumented grouped executable owns its resume table and
        // imports the fork-tables accessors instead of the ABI-56 env tables.
        let bytes = module(
            &format!(
                r#"{IMPORT}
                (import "kandelo.fork-tables.v1" "__kandelo_fork_resume_peek_v1" (func(param i32)(result i32)))
                (import "kandelo.fork-tables.v1" "__kandelo_fork_gc_transit_get_v1" (func(param i32)(result anyref)))
                (import "kandelo.fork-tables.v1" "__kandelo_fork_gc_transit_set_v1" (func(param i32 anyref)))
                (table(export "__kandelo_fork_resume_table_v1") 0 funcref)"#
            ),
            &metadata(|_| {}),
        );
        let facts = crate::read_artifact_facts(&bytes).unwrap();
        let report = describe_failures(&bytes, &facts, &ArtifactPolicy::default());
        assert!(report.is_acceptable(), "{:?}", report.failures);
    }
    #[test]
    fn rejects_layout_limits_versions_profiles_and_unknown_protocols() {
        for field in [
            "version",
            "layout",
            "threadAttach",
            "cooperativeStop",
            "executionBarrier",
            "orderedWaitQueue",
            "kernelGrowth",
            "kernelCopyOnWrite",
            "maximumPages",
        ] {
            let data = metadata(|v| v[field] = serde_json::json!(0));
            assert!(read_layout(&module(IMPORT, &data)).is_err(), "{field}");
        }
        for (field, value) in [
            ("maximumPages", serde_json::json!(65537)),
            ("initialPages", serde_json::json!(65537)),
            ("initialPages", serde_json::json!(-1)),
            ("accessProfile", serde_json::json!("unverified")),
            ("helpersSha256", serde_json::json!("A".repeat(64))),
            ("sourceSha256", serde_json::json!("short")),
        ] {
            assert!(
                read_layout(&module(IMPORT, &metadata(|v| v[field] = value))).is_err(),
                "{field}"
            );
        }
    }
    #[test]
    fn accepts_json_string_escapes_without_changing_the_declared_profile() {
        let data = String::from_utf8(metadata(|_| {}))
            .unwrap()
            .replace("outlined", r"outl\u0069ned");
        assert!(read_layout(&module(IMPORT, data.as_bytes())).is_ok());
    }
    #[test]
    fn rejects_duplicate_oversized_and_malformed_declarations() {
        let data = metadata(|_| {});
        let mut bytes = module(IMPORT, &data);
        append(&mut bytes, &data);
        assert!(read_layout(&bytes).is_err());
        for data in [vec![b' '; LIMIT + 1], b"{broken}".to_vec(), b"[]".to_vec()] {
            assert!(read_layout(&module(IMPORT, &data)).is_err());
        }
        let duplicated = String::from_utf8(data)
            .unwrap()
            .replacen("{", "{\"version\":3,", 1);
        assert!(read_layout(&module(IMPORT, duplicated.as_bytes())).is_err());
    }
    #[test]
    fn refuses_active_data_and_wrong_binding_types_before_launch() {
        assert!(
            read_layout(&module(
                &format!(r#"{IMPORT} (data(i32.const 0) "x")"#),
                &metadata(|_| {})
            ))
            .is_err()
        );
        for bindings in [
            BINDINGS.replace("(mut i32)(i32.const 0)", "i32(i32.const 0)"),
            BINDINGS.replace("(param i32 i32 i64 i32 i32)", "(param i32)"),
        ] {
            let mut bytes = wat::parse_str(format!("(module {IMPORT} {bindings})")).unwrap();
            append(&mut bytes, &metadata(|_| {}));
            let facts = crate::read_artifact_facts(&bytes).unwrap();
            assert!(!describe_failures(&bytes, &facts, &ArtifactPolicy::default()).is_acceptable());
        }
    }
    #[test]
    fn refuses_unshared_memory64_defined_multiple_and_eager_start() {
        for shape in [
            r#"(import "kandelo.memory-group.v3" "memory" (memory 1 65536))"#,
            r#"(import "kandelo.memory-group.v3" "memory" (memory i64 1 65536 shared))"#,
            r#"(import "env" "memory" (memory 1 65536 shared))"#,
            r#"(memory 1 65536 shared)"#,
            r#"(import "kandelo.memory-group.v3" "memory" (memory 1 65536 shared)) (memory 1)"#,
            r#"(import "kandelo.memory-group.v3" "memory" (memory 1 65536 shared)) (func $s) (start $s)"#,
        ] {
            assert!(
                read_layout(&module(shape, &metadata(|_| {}))).is_err(),
                "{shape}"
            );
        }
    }
}
