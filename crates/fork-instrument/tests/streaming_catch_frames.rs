use fork_instrument::streaming::*;
use std::convert::Infallible;
use wasm_encoder::{
    Function, Instruction, ValType,
    reencode::{Reencode, RoundtripReencoder},
};

struct CatchFrameFunction {
    layout: FrameLayout,
    small: LocalKey,
    large: LocalKey,
}
impl Reencode for CatchFrameFunction {
    type Error = Infallible;
}
impl FunctionTransform for CatchFrameFunction {
    fn function_ir_limits(&self) -> Option<IrLimits> {
        Some(Default::default())
    }
    fn transform_ir(&mut self, _: &FunctionIr<'_>, limit: usize) -> anyhow::Result<Function> {
        let layout = &self.layout;
        let mut output = layout.new_function();
        output.instruction(&Instruction::I32Const(111));
        layout.emit_set(self.small, &mut output, limit)?;
        output.instruction(&Instruction::I64Const(222));
        layout.emit_set(self.large, &mut output, limit)?;
        layout.emit_catch_scalars(
            0,
            LocalKey(0),
            &mut output,
            limit,
        )?;
        output.instruction(&Instruction::End);
        Ok(output)
    }
}

#[test]
fn only_the_selected_catch_payload_is_saved() {
    for wide in [false, true] {
        let pointer = if wide { "i64" } else { "i32" };
        let memory = if wide { "i64" } else { "" };
        let input = wat::parse_str(format!(
            r#"(module
          (memory (export "memory") {memory} 1)
          (global (mut {pointer}) ({pointer}.const 512))
          (func (export "save") (param i32)))"#
        ))
        .unwrap();
        let scan = scan(&input).unwrap();
        let body = scan.body_provider(Default::default()).load(0).unwrap();
        let types = SourceTypes::new(&scan);
        let mut map = RoundtripReencoder;
        let environment = FrameEnvironment::discover(&scan, &mut map, 1 << 20).unwrap();
        let mut builder = FrameBuilder::new(
            &scan,
            &body,
            &types,
            &mut map,
            environment,
            Default::default(),
        )
        .unwrap();
        let small = builder.temporary(ValType::I32).unwrap();
        let large = builder.temporary(ValType::I64).unwrap();
        builder.catch_arm(1, vec![small], false).unwrap();
        builder.catch_arm(2, vec![large, small], false).unwrap();
        assert!(builder.catch_arm(1, vec![], false).is_err());
        let layout = builder.finish().unwrap();
        assert_eq!(layout.size, 32);
        let mut short = layout.new_function();
        assert!(
            layout
                .emit_catch_scalars(0, LocalKey(0), &mut short, 1)
                .is_err()
        );
        let mut transform = CatchFrameFunction {
            layout,
            small,
            large,
        };
        let mut output = Vec::new();
        emit_remapped(&scan, &mut transform, &mut output, Default::default()).unwrap();
        wasmparser::Validator::new_with_features(features())
            .validate_all(&output)
            .unwrap();
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), output).unwrap();
        let result = std::process::Command::new("node")
            .arg("-e")
            .arg(
                r#"
          const fs = require('node:fs');
          const assert = require('node:assert/strict');
          const module = new WebAssembly.Module(fs.readFileSync(process.argv[1]));
          const { memory, save } = new WebAssembly.Instance(module).exports;
          const bytes = new Uint8Array(memory.buffer);
          const view = new DataView(memory.buffer);
          // The address of the frame being saved.
          view.setUint32(512, 8192, true);
          function reset() { bytes.fill(0xaa, 8192, 8224); }
          reset();
          save(1);
          assert.equal(view.getUint32(8212, true), 111);
          assert(bytes.slice(8216, 8224).every(value => value === 0xaa));
          reset();
          save(2);
          assert.equal(view.getBigUint64(8212, true), 222n);
          assert.equal(view.getUint32(8220, true), 111);
          reset();
          save(0);
          assert(bytes.slice(8192, 8224).every(value => value === 0xaa));
          assert.throws(() => save(3), WebAssembly.RuntimeError);
          assert(bytes.slice(8192, 8224).every(value => value === 0xaa));
        "#,
            )
            .arg(file.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}
