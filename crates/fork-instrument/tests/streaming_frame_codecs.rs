use fork_instrument::streaming::*;
use wasm_encoder::{
    ExportKind, Function, ValType,
    reencode::{Error, Reencode},
};

/// How many helpers the runtime declares before the codecs.
const RUNTIME: u32 = helper_count(false, false);

struct Transform {
    runtime: NativeRuntime,
    codecs: FrozenFrameCodecs,
    declarations: FrozenDeclarations,
    module: FrozenModuleDeclarations,
}
impl Reencode for Transform {
    type Error = ImportIndexError;
    fn function_index(&mut self, i: u32) -> Result<u32, Error<Self::Error>> {
        self.runtime.function_index(i)
    }
    fn table_index(&mut self, i: u32) -> Result<u32, Error<Self::Error>> {
        self.runtime.table_index(i)
    }
    fn memory_index(&mut self, i: u32) -> Result<u32, Error<Self::Error>> {
        self.runtime.memory_index(i)
    }
    fn global_index(&mut self, i: u32) -> Result<u32, Error<Self::Error>> {
        self.runtime.global_index(i)
    }
    fn tag_index(&mut self, i: u32) -> Result<u32, Error<Self::Error>> {
        self.runtime.tag_index(i)
    }
}
impl FunctionTransform for Transform {
    fn imports(&self) -> Option<&FrozenImports> {
        Some(self.runtime.imports_plan())
    }
    fn declarations(&self) -> Option<&FrozenDeclarations> {
        Some(&self.declarations)
    }
    fn module_declarations(&self) -> Option<&FrozenModuleDeclarations> {
        Some(&self.module)
    }
    fn emit_helper(&mut self, helper: u32, limit: usize) -> anyhow::Result<Function> {
        if helper < RUNTIME {
            self.runtime.emit_control(helper, limit)
        } else {
            self.codecs.emit_helper(helper - RUNTIME, limit)
        }
    }
}

/// The scalars of a frame, widest first, as `FrameLayout` orders them: more
/// than one helper takes.
const SCALARS: [ValType; 19] = [
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::I64,
    ValType::F64,
    ValType::F64,
    ValType::I32,
    ValType::I32,
    ValType::I32,
    ValType::I32,
    ValType::I32,
    ValType::I32,
    ValType::I32,
    ValType::I32,
    ValType::F32,
    ValType::F32,
];

fn artifact(wide: bool, scalars: usize, selector: bool, commits: bool) -> (Vec<u8>, FrameSave) {
    let input = wat::parse_str(if wide {
        r#"(module (memory (export "memory") i64 1))"#
    } else {
        r#"(module (memory (export "memory") 1))"#
    })
    .unwrap();
    let scan = scan(&input).unwrap();
    let runtime = NativeRuntime::plan(&scan, Default::default(), 1 << 20).unwrap();
    let mut map = wasm_encoder::reencode::RoundtripReencoder;
    let environment = FrameEnvironment::discover(&scan, &mut map, 1 << 20).unwrap();
    let mut catalog = FrameCodecCatalog::new(
        environment,
        runtime.indices(),
        scan.types.as_ref().core_type_count_in_module()
            + runtime.function_declarations().type_count(),
        runtime.imports_plan().helper_function_base() + RUNTIME,
        1 << 20,
    )
    .unwrap();
    let shape = FrameCodecShape {
        scalars: SCALARS[SCALARS.len() - scalars..].to_vec(),
        catch_selector: selector,
        commits,
    };
    let save = catalog.request(&shape).unwrap();
    assert_eq!(catalog.request(&shape).unwrap(), save);
    let mut different = shape.clone();
    different.commits = !commits;
    // Only the call with the header differs; the groups are shared.
    let different = catalog.request(&different).unwrap();
    assert_ne!(different.header, save.header);
    assert_eq!(different.groups, save.groups);
    let codecs = catalog.freeze().unwrap();
    assert_eq!(codecs.lookup(&shape).unwrap(), save);
    let mut unknown = shape.clone();
    unknown.scalars = vec![ValType::V128];
    assert!(codecs.lookup(&unknown).is_err());
    assert!(codecs.emit_helper(999, 1 << 20).is_err());
    assert!(codecs.emit_helper(0, 1).is_err());
    let declarations = FrozenDeclarations::concatenate(
        &[runtime.function_declarations(), codecs.declarations()],
        1 << 20,
    )
    .unwrap();
    let mut module = ModuleDeclarationBuilder::from_frozen(
        &scan,
        Some(runtime.imports_plan()),
        runtime.local_declarations().clone(),
        1 << 20,
    )
    .unwrap();
    module
        .export("header", ExportKind::Func, save.header)
        .unwrap();
    for (index, group) in save.groups.iter().enumerate() {
        module
            .export(&format!("group{index}"), ExportKind::Func, group.function)
            .unwrap();
    }
    let mut output = Vec::new();
    emit_remapped(
        &scan,
        &mut Transform {
            runtime,
            codecs,
            declarations,
            module: module.freeze(),
        },
        &mut output,
        Default::default(),
    )
    .unwrap();
    wasmparser::Validator::new_with_features(features())
        .validate_all(&output)
        .unwrap();
    (output, save)
}

#[test]
fn shared_scalar_helpers_save_groups_then_the_header_and_commit_last() {
    for wide in [false, true] {
        for selector in [false, true] {
            for commits in [false, true] {
                for scalars in [0, 1, 6, 7, 8, SCALARS.len()] {
                    let (bytes, save) = artifact(wide, scalars, selector, commits);
                    assert_eq!(bytes, artifact(wide, scalars, selector, commits).0);
                    let file = tempfile::NamedTempFile::new().unwrap();
                    std::fs::write(file.path(), bytes).unwrap();
                    let plan = serde_json::json!({
                        "wide": wide, "selector": selector, "commits": commits,
                        "types": SCALARS[SCALARS.len() - scalars..].iter().map(|ty| format!("{ty:?}")).collect::<Vec<_>>(),
                        "withHeader": save.with_header,
                        "groups": save.groups.iter().map(|group| [group.offset as usize, group.scalars]).collect::<Vec<_>>(),
                    });
                    let result = std::process::Command::new("node")
                        .arg("-e")
                        .arg(SAVE_AND_CHECK)
                        .arg(file.path())
                        .arg(plan.to_string())
                        .output()
                        .unwrap();
                    assert!(
                        result.status.success(),
                        "{plan}\n{}",
                        String::from_utf8_lossy(&result.stderr)
                    );
                }
            }
        }
    }
}

const SAVE_AND_CHECK: &str = r#"
const fs = require('fs'), assert = require('node:assert/strict');
const plan = JSON.parse(process.argv[2]), { wide, selector, commits, types } = plan;
const m = new WebAssembly.Module(fs.readFileSync(process.argv[1])), imports = {}, commit = [];
const FRAME = 8192, ptr = (n) => wide ? BigInt(n) : n;
let d;
const type = { I64: [8, 'BigInt64'], F64: [8, 'Float64'], I32: [4, 'Int32'], F32: [4, 'Float32'] };
const values = types.map((ty, i) => ty === 'I64' ? BigInt(i) - 3n : ty[0] === 'F' ? i + 0.125 : i - 12);
const saved = () => { let at = FRAME + 16; return types.map((ty) => { const [size, name] = type[ty]; at += size; return d[`get${name}`](at - size, true); }); };
for (const x of WebAssembly.Module.imports(m)) {
  const s = imports[x.module] ??= {};
  s[x.name] = x.kind === 'function' ? () => 0 : x.kind === 'table' ? new WebAssembly.Table({ element: 'anyfunc', initial: 1 })
    : x.kind === 'tag' ? new WebAssembly.Tag({ parameters: [] }) : null;
  if (x.name === '__kandelo_fork_frame_commit_v1') s[x.name] = (p) => { commit.push(p, saved()); };
}
const e = new WebAssembly.Instance(m, imports).exports;
for (const [name, f] of Object.entries(e)) if (/^(header|group)/.test(name)) assert.ok(f.length <= 8, `${name} has ${f.length} parameters`);
d = new DataView(e.memory.buffer);
e.kandelo_fork_unwind_begin(ptr(512));
if (wide) d.setBigUint64(512, BigInt(FRAME), true); else d.setUint32(512, FRAME, true);
d.setUint32(FRAME + 4, 777, true);
let next = plan.withHeader;
plan.groups.forEach(([offset, count], i) => { e[`group${i}`](offset, ...values.slice(next, next += count)); });
assert.equal(next, values.length);
assert.deepEqual(commit, []);
e.header(55, ...(selector ? [3] : []), ...values.slice(0, plan.withHeader));
assert.deepEqual(commit, commits ? [ptr(FRAME), values] : []);
assert.deepEqual([0, 4, 8, 12].map((at) => d.getUint32(FRAME + at, true)), [55, 777, selector ? 3 : 0, 0]);
assert.deepEqual(saved(), values);
"#;

#[test]
fn codec_catalog_rejects_metadata_errors_before_freezing() {
    let input = wat::parse_str("(module (memory 1))").unwrap();
    let scan = scan(&input).unwrap();
    let runtime = NativeRuntime::plan(&scan, Default::default(), 8192).unwrap();
    let mut map = wasm_encoder::reencode::RoundtripReencoder;
    let environment = FrameEnvironment::discover(&scan, &mut map, 8192).unwrap();
    let mut catalog = FrameCodecCatalog::new(environment, runtime.indices(), 100, 100, 1).unwrap();
    let shape = FrameCodecShape {
        scalars: vec![ValType::I32],
        catch_selector: false,
        commits: true,
    };
    assert!(catalog.request(&shape).is_err());
    assert_eq!(catalog.freeze().unwrap().declarations().function_count(), 0);
}
