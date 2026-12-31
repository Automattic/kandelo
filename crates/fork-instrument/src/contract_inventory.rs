//! What the build tools ask of a file before they install it, except for its
//! support of `fork` (`wasm_artifact::fork_support`): its identity, the
//! imports that a link should have resolved, and legacy Asyncify.
//!
//! The identity includes the ABI version by its exact instructions. That
//! decodes only the function that returns it and the one it may call: large
//! executables should not need a decode of all code for these checks.

use anyhow::{Context, Result, anyhow, bail};
use std::fmt;
use wasm_posix_program_abi::abi::{ABI_KERNEL_EXPORT, KANDELO_FORK_REQUIRED_EXPORTS};
use wasmparser::{
    CompositeInnerType, Dylink0SectionReader, Dylink0Subsection, Encoding, ExternalKind, FuncType,
    FunctionBody, KnownCustom, Operator, Parser, Payload, TypeRef, ValType,
};

/// One import from a namespace Kandelo reserves for itself: the
/// private helpers of libc ([`LIBC_HELPERS`]), or an entry point that
/// belongs to a sysroot platform library (`libdrm`, `libgbm`, `libEGL`,
/// `libGLESv2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservedEnvImport {
    pub kind: &'static str,
    pub identity: String,
}

/// What libc and its glue (`libc/`) define for themselves. A program that
/// imports one was linked against an old sysroot.
///
/// WHY names and not the prefix `__kandelo_`: programs that fork, and shared
/// libraries, import others with that prefix, which the host or the program has.
/// The fallback in `scripts/wasm-artifact-guards.sh` has the same list.
const LIBC_HELPERS: &[&str] = &[
    "__kandelo_after_fork",
    "__kandelo_after_fork_child",
    "__kandelo_before_fork",
    "__kandelo_finish_vfork",
    "__kandelo_native_fork_epoch",
    "__kandelo_signal_checkpoint",
    "__kandelo_thread_slots",
    "__kandelo_user_abi_version",
    "__kandelo_vm_interrupt_after",
];

/// True for an `env` import name Kandelo owns and the host never provides.
///
/// Two families, both of which can only reach the import section by escaping
/// a static archive that should have defined them:
///
/// * [`LIBC_HELPERS`].
/// * `drmFoo` / `gbm_foo` / `eglFoo` / `glFoo` — the sysroot platform
///   libraries: `scripts/build-dri-stubs.sh`'s libdrm and libgbm, and the
///   Rust GL driver `scripts/build-musl.sh` installs as libEGL and
///   libGLESv2. The host implements none of these by name; guests reach
///   the real implementations through `/dev/dri/*` ioctls and the kgpu
///   extension, so an import here is an unresolved symbol. The one
///   exception is a library that is linked against the shared GL driver
///   ([`GL_DRIVER_SONAME`]): its EGL and GLES imports are how it reaches it.
///
/// The library families match on an uppercase letter (or `_` for GBM) after
/// the prefix, which is how their upstream naming works and which keeps
/// ordinary lowercase symbols such as `glob` or `drmgetenv`-shaped names out
/// of the set.
fn is_reserved_env_import_name(name: &str) -> bool {
    LIBC_HELPERS.contains(&name)
        || name.starts_with("gbm_")
        || tail_starts_upper(name, "drm")
        || is_gl_driver_name(name)
}

fn is_gl_driver_name(name: &str) -> bool {
    tail_starts_upper(name, "egl") || tail_starts_upper(name, "gl")
}

fn tail_starts_upper(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|tail| tail.starts_with(|c: char| c.is_ascii_uppercase()))
}

/// The `-soname` of the shared GL driver (`packages/registry/kandelo-gl`),
/// which a library linked against it names in its `dylink.0` section.
const GL_DRIVER_SONAME: &str = "libkandelo-gl.so.1";

fn needs_gl_driver(dylink: Dylink0SectionReader<'_>) -> Result<bool> {
    for subsection in dylink {
        if let Dylink0Subsection::Needed(names) =
            subsection.context("parsing dylink.0 for reserved import inventory")?
        {
            if names.contains(&GL_DRIVER_SONAME) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Strict status of the optional `__abi_version` artifact export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactAbiVersion {
    Missing,
    Invalid,
    Present(u32),
}

/// Structural identity needed by executable and side-module publication guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactIdentity {
    pub relocatable: usize,
    pub memory_count: usize,
    pub memory64_count: usize,
    pub abi_version: ArtifactAbiVersion,
    pub imports_kernel_fork: usize,
    pub imports_side_fork: usize,
    pub has_fork_exports: usize,
    pub dylink_section_count: usize,
    pub dylink_is_first_section: usize,
    pub env_memory_count: usize,
    pub unsupported_side_import_count: usize,
}

impl fmt::Display for ArtifactIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (status, version) = match self.abi_version {
            ArtifactAbiVersion::Missing => ("missing", "-".to_string()),
            ArtifactAbiVersion::Invalid => ("invalid", "-".to_string()),
            ArtifactAbiVersion::Present(version) => ("present", version.to_string()),
        };
        write!(
            f,
            "{}\t{}\t{}\t{status}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            self.relocatable,
            self.memory_count,
            self.memory64_count,
            version,
            self.imports_kernel_fork,
            self.imports_side_fork,
            self.has_fork_exports,
            self.dylink_section_count,
            self.dylink_is_first_section,
            self.env_memory_count,
            self.unsupported_side_import_count,
        )
    }
}

/// Inspect the object kind, memory width, and strict constant ABI export in
/// one wasmparser-backed CLI request.
///
/// WHY: ABI 43's generated reference/exception helpers use proposal features
/// that older WABT releases cannot disassemble. Publication must not confuse a
/// text-decoder limitation with an unsafe artifact, and it must not weaken the
/// exact constant-return ABI contract to work around that limitation.
pub fn artifact_identity(bytes: &[u8]) -> Result<ArtifactIdentity> {
    let facts = wasm_artifact::read_artifact_facts(bytes)
        .map_err(|error| anyhow!("parsing wasm structure for artifact identity: {error}"))?;
    let loader = artifact_loader_identity(bytes)?;
    let imported = |identity| facts.function_imports.get(identity).map_or(0, Vec::len);
    Ok(ArtifactIdentity {
        relocatable: usize::from(facts.is_relocatable_object),
        memory_count: facts.memory_pointer_widths.len(),
        memory64_count: facts.memory_pointer_widths.iter().filter(|width| **width == 8).count(),
        abi_version: artifact_abi_version(bytes)?,
        imports_kernel_fork: imported("kernel.kernel_fork"),
        imports_side_fork: imported("env.fork"),
        has_fork_exports: usize::from(
            KANDELO_FORK_REQUIRED_EXPORTS.iter().any(|export| facts.function_exports.contains_key(export.name)),
        ),
        dylink_section_count: loader.dylink_section_count,
        dylink_is_first_section: loader.dylink_is_first_section,
        env_memory_count: loader.env_memory_count,
        unsupported_side_import_count: loader.unsupported_side_import_count,
    })
}

/// Inventory imports from the namespaces Kandelo reserves, without decoding
/// function bodies.
///
/// WHY: compiler-generated ABI 43 reference types are newer than the WABT
/// decoder available on package builders. Publication still has to reject a
/// private libc helper — or a sysroot platform-library entry point — that
/// escaped as an import, so the same wasmparser boundary used for artifact
/// identity owns this structural check as well.
pub fn reserved_env_imports(bytes: &[u8]) -> Result<Vec<ReservedEnvImport>> {
    let mut reserved = Vec::new();
    // `dylink.0` is a side module's first section, so it is read before the
    // imports.
    let mut has_gl_driver = false;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.context("parsing wasm structure for reserved import inventory")? {
            Payload::Version { encoding, .. } => {
                if encoding != Encoding::Module {
                    bail!("reserved import inventory requires a core wasm module");
                }
            }
            Payload::CustomSection(section) => {
                if let KnownCustom::Dylink0(dylink) = section.as_known() {
                    has_gl_driver |= needs_gl_driver(dylink)?;
                }
            }
            Payload::ImportSection(imports) => {
                for import in imports.into_imports() {
                    let import = import.context("parsing reserved import section")?;
                    if import.module != "env"
                        || !is_reserved_env_import_name(import.name)
                        || (has_gl_driver && is_gl_driver_name(import.name))
                    {
                        continue;
                    }
                    if import.name.bytes().any(|byte| matches!(byte, b'\t' | b'\n' | b'\r')) {
                        bail!("reserved import name contains a control separator");
                    }
                    let kind = match import.ty {
                        TypeRef::Func(_) | TypeRef::FuncExact(_) => "func",
                        TypeRef::Table(_) => "table",
                        TypeRef::Memory(_) => "memory",
                        TypeRef::Global(_) => "global",
                        TypeRef::Tag(_) => "tag",
                    };
                    reserved.push(ReservedEnvImport {
                        kind,
                        identity: format!("{}.{}", import.module, import.name),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(reserved)
}

/// Export names beginning with `asyncify_`, in declaration order.
///
/// WHY exports and not bytes: the retired Asyncify transform is identified by
/// what it exports (`asyncify_start_unwind` and its siblings,
/// docs/fork-instrumentation.md). A byte search also matched programs that
/// only contain the text, such as Binaryen's wasm-opt, which implements the
/// transform, and refused to install them.
pub fn legacy_asyncify_exports(bytes: &[u8]) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for payload in Parser::new(0).parse_all(bytes) {
        if let Payload::ExportSection(exports) =
            payload.context("parsing wasm structure for legacy Asyncify exports")?
        {
            for export in exports {
                let export = export.context("parsing export section")?;
                if export.name.starts_with("asyncify_") {
                    if export.name.bytes().any(|byte| matches!(byte, b'\n' | b'\r')) {
                        bail!("export name contains a line separator");
                    }
                    names.push(export.name.to_string());
                }
            }
        }
    }
    Ok(names)
}

#[derive(Debug, Default, Clone, Copy)]
struct ArtifactLoaderIdentity {
    dylink_section_count: usize,
    dylink_is_first_section: usize,
    env_memory_count: usize,
    unsupported_side_import_count: usize,
}

fn artifact_loader_identity(bytes: &[u8]) -> Result<ArtifactLoaderIdentity> {
    let mut identity = ArtifactLoaderIdentity::default();
    let mut section_count = 0usize;

    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.context("parsing wasm structure for artifact loader identity")?;
        if payload.as_section().is_some() {
            section_count += 1;
        }
        match payload {
            Payload::Version { encoding, .. } => {
                if encoding != Encoding::Module {
                    bail!("artifact loader identity requires a core wasm module");
                }
            }
            Payload::ImportSection(imports) => {
                for import in imports.into_imports() {
                    let import = import.context("parsing artifact loader import section")?;
                    if matches!(import.ty, TypeRef::Memory(_))
                        && import.module == "env"
                        && import.name == "memory"
                    {
                        identity.env_memory_count += 1;
                    }
                    if !matches!(import.module, "env" | "GOT.mem" | "GOT.func") {
                        identity.unsupported_side_import_count += 1;
                    }
                }
            }
            Payload::CustomSection(section) if section.name() == "dylink.0" => {
                identity.dylink_section_count += 1;
                if section_count == 1 {
                    identity.dylink_is_first_section = 1;
                }
            }
            _ => {}
        }
    }

    Ok(identity)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AbiOperator {
    I32Const(i32),
    Call(u32),
    Return,
    End,
}

#[derive(Debug, Clone, Copy)]
struct AbiBody {
    operators: [Option<AbiOperator>; 3],
    operator_count: usize,
    exact: bool,
}

impl AbiBody {
    fn pure_constant(self) -> Option<u32> {
        let value = match (self.exact, self.operator_count, self.operators) {
            (
                true,
                2,
                [Some(AbiOperator::I32Const(value)), Some(AbiOperator::End), None],
            )
            | (
                true,
                3,
                [
                    Some(AbiOperator::I32Const(value)),
                    Some(AbiOperator::Return),
                    Some(AbiOperator::End),
                ],
            ) => value,
            _ => return None,
        };
        u32::try_from(value).ok()
    }
}

fn parse_abi_body(body: FunctionBody<'_>) -> Result<AbiBody> {
    for local in body
        .get_locals_reader()
        .context("reading ABI candidate locals")?
    {
        local.context("reading ABI candidate local")?;
    }

    let mut operators = [None; 3];
    let mut operator_count = 0usize;
    let mut exact = true;
    let mut reader = body
        .get_operators_reader()
        .context("reading ABI candidate operators")?;
    while !reader.eof() {
        let operator = match reader
            .read()
            .context("decoding ABI candidate operator")?
        {
            Operator::I32Const { value } => Some(AbiOperator::I32Const(value)),
            Operator::Call { function_index } => Some(AbiOperator::Call(function_index)),
            Operator::Return => Some(AbiOperator::Return),
            Operator::End => Some(AbiOperator::End),
            _ => None,
        };
        if operator_count < operators.len() {
            operators[operator_count] = operator;
        } else {
            exact = false;
        }
        exact &= operator.is_some();
        operator_count += 1;
    }
    Ok(AbiBody {
        operators,
        operator_count,
        exact,
    })
}

fn function_signature<'a>(
    types: &'a [Option<FuncType>],
    function_type_indices: &[u32],
    function_index: u32,
) -> Option<&'a FuncType> {
    function_type_indices
        .get(function_index as usize)
        .and_then(|type_index| types.get(*type_index as usize))
        .and_then(Option::as_ref)
}

fn signature_is(signature: Option<&FuncType>, params: &[ValType], results: &[ValType]) -> bool {
    signature.is_some_and(|signature| {
        signature.params() == params && signature.results() == results
    })
}

fn body_for(
    bytes: &[u8],
    imported_function_count: usize,
    function_index: u32,
) -> Result<Option<AbiBody>> {
    let Some(local_index) = (function_index as usize).checked_sub(imported_function_count) else {
        return Ok(None);
    };
    let mut current_local_index = 0usize;
    for payload in Parser::new(0).parse_all(bytes) {
        if let Payload::CodeSectionEntry(body) =
            payload.context("parsing wasm structure for ABI candidate")?
        {
            if current_local_index == local_index {
                return parse_abi_body(body).map(Some);
            }
            current_local_index += 1;
        }
    }
    Ok(None)
}

fn artifact_abi_version(bytes: &[u8]) -> Result<ArtifactAbiVersion> {
    let mut types: Vec<Option<FuncType>> = Vec::new();
    let mut function_type_indices = Vec::new();
    let mut imported_function_count = 0usize;
    let mut code_body_count = None;
    let mut abi_export_count = 0usize;
    let mut abi_function = None;

    for payload in Parser::new(0).parse_all(bytes) {
        match payload.context("parsing wasm structure for artifact identity")? {
            Payload::Version { encoding, .. } => {
                if encoding != Encoding::Module {
                    bail!("artifact identity requires a core wasm module");
                }
            }
            Payload::TypeSection(groups) => {
                for group in groups {
                    let group = group.context("parsing artifact type section")?;
                    types.extend(group.into_types().map(
                        |subtype| match subtype.composite_type.inner {
                            CompositeInnerType::Func(function) => Some(function),
                            CompositeInnerType::Array(_)
                            | CompositeInnerType::Struct(_)
                            | CompositeInnerType::Cont(_) => None,
                        },
                    ));
                }
            }
            Payload::ImportSection(imports) => {
                for import in imports.into_imports() {
                    let import = import.context("parsing artifact import section")?;
                    if let TypeRef::Func(type_index) | TypeRef::FuncExact(type_index) = import.ty {
                        function_type_indices.push(type_index);
                        imported_function_count += 1;
                    }
                }
            }
            Payload::FunctionSection(functions) => {
                for type_index in functions {
                    function_type_indices
                        .push(type_index.context("parsing artifact function section")?);
                }
            }
            Payload::ExportSection(exports) => {
                for export in exports {
                    let export = export.context("parsing artifact export section")?;
                    if export.name != ABI_KERNEL_EXPORT {
                        continue;
                    }
                    abi_export_count += 1;
                    if export.kind == ExternalKind::Func {
                        abi_function = Some(export.index);
                    }
                }
            }
            Payload::CodeSectionStart { count, .. } => {
                if code_body_count.replace(count as usize).is_some() {
                    return Ok(ArtifactAbiVersion::Invalid);
                }
            }
            _ => {}
        }
    }

    if abi_export_count == 0 {
        return Ok(ArtifactAbiVersion::Missing);
    }
    if abi_export_count != 1 {
        return Ok(ArtifactAbiVersion::Invalid);
    }
    let Some(target) = abi_function else {
        return Ok(ArtifactAbiVersion::Invalid);
    };
    if code_body_count.unwrap_or(0) + imported_function_count != function_type_indices.len()
        || !signature_is(
            function_signature(&types, &function_type_indices, target),
            &[],
            &[ValType::I32],
        )
    {
        return Ok(ArtifactAbiVersion::Invalid);
    }

    // WHY: publication checks run over very large package executables. The
    // export and signatures are known before the code section, so decode only
    // the ABI thunk rather than every unrelated compiler-generated body.
    let Some(target_body) = body_for(bytes, imported_function_count, target)? else {
        return Ok(ArtifactAbiVersion::Invalid);
    };
    if let Some(version) = target_body.pure_constant() {
        return Ok(ArtifactAbiVersion::Present(version));
    }

    match (
        target_body.exact,
        target_body.operator_count,
        target_body.operators,
    ) {
        (
            true,
            3,
            [
                Some(AbiOperator::Call(leading)),
                Some(AbiOperator::I32Const(version)),
                Some(AbiOperator::End),
            ],
        ) if signature_is(
            function_signature(&types, &function_type_indices, leading),
            &[],
            &[],
        ) => Ok(u32::try_from(version)
            .map(ArtifactAbiVersion::Present)
            .unwrap_or(ArtifactAbiVersion::Invalid)),
        (
            true,
            3,
            [
                Some(AbiOperator::Call(leading)),
                Some(AbiOperator::Call(delegate)),
                Some(AbiOperator::End),
            ],
        ) if signature_is(
            function_signature(&types, &function_type_indices, leading),
            &[],
            &[],
        ) && signature_is(
            function_signature(&types, &function_type_indices, delegate),
            &[],
            &[ValType::I32],
        ) => Ok(body_for(bytes, imported_function_count, delegate)?
            .and_then(AbiBody::pure_constant)
            .map(ArtifactAbiVersion::Present)
            .unwrap_or(ArtifactAbiVersion::Invalid)),
        _ => Ok(ArtifactAbiVersion::Invalid),
    }
}
