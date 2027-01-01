//! Writing the program with its polls.

use stack_check::{OffsetMap, is_dwarf};
use wasm_encoder::reencode::{Error, Reencode, utils};
use wasm_encoder::{BlockType, CodeSection, Encode, Function, Instruction, MemArg, Module, ValType};
use wasm_posix_program_abi::program_extensions::signal_poll_v1::WORD_OFFSET;
use wasmparser::{FunctionBody, Operator, Parser};

use crate::Polled;
use crate::passes::without_longjmp;
use crate::scan::{Scanned, catches};

pub(crate) fn emit(module: &[u8], scanned: &Scanned) -> Result<Polled, String> {
    let mut emitter = Emitter { scanned, next: 0, polls: 0, outside_setjmp: Vec::new(), bodies: Vec::new() };
    let mut output = Module::new();
    utils::parse_core_module(&mut emitter, &mut output, Parser::new(0), module).map_err(|error| match error {
        Error::UserError(error) => error,
        error => error.to_string(),
    })?;
    let Emitter { polls, outside_setjmp, bodies, .. } = emitter;
    let moved = stack_check::place(module, output.finish(), &bodies, scanned.dwarf)?;
    Ok(Polled { module: moved.module, offsets: moved.offsets, dwarf_removed: moved.dwarf_removed, polls, outside_setjmp })
}

struct Emitter<'s> {
    scanned: &'s Scanned,
    /// The next function body.
    next: usize,
    polls: usize,
    outside_setjmp: Vec<String>,
    bodies: Vec<OffsetMap>,
}

/// An open block of the input.
struct Open {
    /// How deep the block that stands for it lies in the output.
    depth: u32,
    what: Block,
}

#[derive(Clone, Copy, PartialEq)]
enum Block {
    Plain,
    /// A `longjmp` that leaves it arrives in this function.
    Lands,
    /// A loop in its two blocks and the loop that runs it again.
    Polled,
    /// A loop that polls inside.
    Loop,
    /// A loop without a poll.
    Bare,
}

/// One body on its way to the output.
struct Writer<'s> {
    scanned: &'s Scanned,
    out: Function,
    open: Vec<Open>,
    depth: u32,
    /// The local that the checks in loops chain through.
    link: u32,
}

impl Writer<'_> {
    fn pointer(&self) -> ValType {
        if self.scanned.memory64 { ValType::I64 } else { ValType::I32 }
    }

    fn add(&mut self, instruction: Instruction<'_>) {
        self.out.instruction(&instruction);
    }

    fn inside(&self, what: impl Fn(Block) -> bool) -> bool {
        self.open.iter().any(|open| what(open.what))
    }

    /// The word of the channel whose address is on the stack.
    fn load(&mut self, atomic: bool) {
        let at = |align| MemArg { offset: WORD_OFFSET as u64, align, memory_index: 0 };
        self.add(match (self.scanned.memory64, atomic) {
            (false, false) => Instruction::I32Load(at(2)),
            (false, true) => Instruction::I32AtomicLoad(at(2)),
            (true, false) => Instruction::I64Load(at(3)),
            (true, true) => Instruction::I64AtomicLoad(at(3)),
        });
    }

    fn is_zero(&mut self) {
        self.add(if self.scanned.memory64 { Instruction::I64Eqz } else { Instruction::I32Eqz });
    }

    fn start_link(&mut self) {
        self.add(Instruction::GlobalGet(self.scanned.channel));
        self.add(Instruction::LocalSet(self.link));
    }

    /// Poll, and go on from this thread's channel: a child that `fork` made in
    /// another thread than its main one has a link to that thread's.
    fn poll_and_link(&mut self) {
        self.add(Instruction::Call(self.scanned.poll));
        self.start_link();
    }

    /// `link = poll word of link`, and whether it was clear.
    ///
    /// WHY the chain: see `retirement_checks`' `write_loop_check`.
    fn check_link(&mut self) {
        self.add(Instruction::LocalGet(self.link));
        self.load(false);
        self.add(Instruction::LocalTee(self.link));
        self.is_zero();
    }

    /// Begin a loop that polls.
    ///
    /// WHY the call is outside the loop: inside, engines give up registers
    /// and what they know of memory for the whole loop. That doubled the cost
    /// of the check on V8 and JavaScriptCore.
    fn begin_loop(&mut self, ty: BlockType, has_params: bool) {
        if !self.inside(|what| matches!(what, Block::Loop | Block::Polled)) {
            self.start_link();
        }
        if has_params {
            // They are on the stack where the loop would begin again.
            self.push(Block::Loop, Instruction::Loop(ty));
            self.check_link();
            self.add(Instruction::If(BlockType::Empty));
            self.poll_and_link();
            self.add(Instruction::End);
            return;
        }
        self.add(Instruction::Block(ty));
        self.add(Instruction::Loop(BlockType::Empty));
        self.add(Instruction::Block(BlockType::Empty));
        self.depth += 3;
        self.push(Block::Polled, Instruction::Loop(ty));
        self.check_link();
        self.add(Instruction::BrIf(1));
    }

    fn end_polled_loop(&mut self) {
        self.add(Instruction::End);
        self.add(Instruction::Br(2));
        self.add(Instruction::End);
        self.poll_and_link();
        self.add(Instruction::Br(0));
        self.add(Instruction::End);
        self.add(Instruction::Unreachable);
        self.add(Instruction::End);
        self.depth -= 3;
    }

    /// Poll before a call outside every loop.
    ///
    /// An ordinary load does: each pass through a cycle of calls enters the
    /// function again. An engine may compile a tail call as a loop.
    fn check_call(&mut self, tail: bool) {
        self.add(Instruction::GlobalGet(self.scanned.channel));
        self.load(tail);
        self.is_zero();
        self.add(Instruction::If(BlockType::Empty));
        self.add(Instruction::Call(self.scanned.poll));
        self.add(Instruction::End);
    }

    fn push(&mut self, what: Block, instruction: Instruction<'_>) {
        self.add(instruction);
        self.depth += 1;
        self.open.push(Open { depth: self.depth, what });
    }

    fn pop(&mut self) -> Option<Block> {
        let open = self.open.pop()?;
        self.depth -= 1;
        Some(open.what)
    }

    /// The output's distance to the label that `relative` names in the input.
    fn label(&self, relative: u32) -> u32 {
        let outer = self.open.len().checked_sub(1 + relative as usize);
        self.depth - outer.map_or(0, |at| self.open[at].depth)
    }

    /// `operator` with the output's labels.
    fn relabel(&self, operator: &mut Operator<'_>) {
        match operator {
            Operator::Br { relative_depth }
            | Operator::BrIf { relative_depth }
            | Operator::BrOnNull { relative_depth }
            | Operator::BrOnNonNull { relative_depth }
            | Operator::BrOnCast { relative_depth, .. }
            | Operator::BrOnCastFail { relative_depth, .. }
            | Operator::Rethrow { relative_depth } => *relative_depth = self.label(*relative_depth),
            _ => {}
        }
    }
}

impl Emitter<'_> {
    fn name(&self, index: usize) -> String {
        let index = self.scanned.imported_functions + index as u32;
        self.scanned.names.get(&index).cloned().unwrap_or_else(|| format!("function {index}"))
    }

    fn type_has_params(&self, ty: wasmparser::BlockType) -> bool {
        match ty {
            wasmparser::BlockType::FuncType(index) => self.scanned.params.get(index as usize).is_none_or(|&count| count > 0),
            _ => false,
        }
    }
}

impl Reencode for Emitter<'_> {
    type Error = String;

    fn parse_custom_section(
        &mut self,
        module: &mut Module,
        section: wasmparser::CustomSectionReader<'_>,
    ) -> Result<(), Error<String>> {
        // DWARF is moved and put back by `stack_check::place`. Compilation
        // hints name offsets in function bodies, and are optional.
        if is_dwarf(section.name()) || section.name().starts_with("metadata.code.") {
            return Ok(());
        }
        utils::parse_custom_section(self, module, section)
    }

    fn parse_function_body(&mut self, code: &mut CodeSection, body: FunctionBody<'_>) -> Result<(), Error<String>> {
        let index = self.next;
        self.next += 1;
        let scanned = self.scanned;
        let function = scanned.functions.get(index).ok_or_else(|| Error::UserError("a body without a function".into()))?;
        let range = body.range();
        let mut declared = 0u32;
        let mut locals = Vec::new();
        for local in body.get_locals_reader()? {
            let (count, ty) = local?;
            declared += count;
            locals.push((count, self.val_type(ty)?));
        }
        let polled = !function.excluded;
        let mut has_loop = false;
        let mut operators = body.get_operators_reader()?;
        while polled && !has_loop && !operators.eof() {
            has_loop = matches!(operators.read()?, Operator::Loop { .. });
        }
        let pointer = if scanned.memory64 { ValType::I64 } else { ValType::I32 };
        if has_loop {
            locals.push((1, pointer));
        }
        let mut writer = Writer {
            scanned,
            out: Function::new(locals),
            open: Vec::new(),
            depth: 0,
            link: function.params + declared,
        };
        debug_assert!(writer.pointer() == pointer);
        let before = self.polls;
        // Of a function with `setjmp`, the loops so far, and those that need a
        // poll.
        let mut loops = 0;
        let mut passes = Vec::new();
        if polled && function.sets_jump {
            passes = without_longjmp(&body, scanned.longjmp_tag).map_err(Error::UserError)?;
        }
        let mut left_out = false;
        let mut checked = function.checked.iter();
        // Positions in the body until its length prefix is known.
        let mut moved = Vec::new();
        let mut operators = body.get_operators_reader()?;
        while !operators.eof() {
            let old = operators.original_position();
            moved.push((old as u64, writer.out.byte_len() as u64));
            let mut operator = operators.read()?;
            // A handler may leave with `siglongjmp`, for which the poll has to
            // be where a `longjmp` arrives in this function.
            let lands = polled && (!function.sets_jump || writer.inside(|what| what == Block::Lands));
            let in_polled = writer.inside(|what| matches!(what, Block::Loop | Block::Polled));
            let in_loop = in_polled || writer.inside(|what| what == Block::Bare);
            match &operator {
                Operator::Loop { blockty } => {
                    let ty = self.block_type(*blockty)?;
                    let needs_poll = passes.get(loops).is_none_or(|&passes| passes);
                    loops += 1;
                    if lands {
                        writer.begin_loop(ty, self.type_has_params(*blockty));
                        self.polls += 1;
                    } else {
                        left_out |= polled && needs_poll;
                        writer.push(Block::Bare, Instruction::Loop(ty));
                    }
                    continue;
                }
                Operator::Block { blockty } => {
                    writer.push(Block::Plain, Instruction::Block(self.block_type(*blockty)?));
                    continue;
                }
                Operator::If { blockty } => {
                    writer.push(Block::Plain, Instruction::If(self.block_type(*blockty)?));
                    continue;
                }
                Operator::Try { blockty } => {
                    writer.push(Block::Plain, Instruction::Try(self.block_type(*blockty)?));
                    continue;
                }
                Operator::TryTable { try_table } => {
                    let mut table = try_table.clone();
                    for catch in &mut table.catches {
                        use wasmparser::Catch::{All, AllRef, One, OneRef};
                        let (One { label, .. } | OneRef { label, .. } | All { label } | AllRef { label }) = catch;
                        *label = writer.label(*label);
                    }
                    let what = if catches(&table.catches, scanned.longjmp_tag) { Block::Lands } else { Block::Plain };
                    let instruction = self.instruction(Operator::TryTable { try_table: table })?;
                    writer.push(what, instruction);
                    continue;
                }
                Operator::BrTable { targets } => {
                    let labels = targets.targets().map(|label| label.map(|label| writer.label(label)));
                    let labels = labels.collect::<Result<Vec<_>, _>>()?;
                    writer.add(Instruction::BrTable(labels.into(), writer.label(targets.default())));
                    continue;
                }
                Operator::Delegate { relative_depth } => {
                    // It names a label outside the block that it ends.
                    let _ = writer.pop();
                    writer.add(Instruction::Delegate(writer.label(*relative_depth)));
                    continue;
                }
                Operator::End => {
                    if writer.pop() == Some(Block::Polled) {
                        writer.end_polled_loop();
                        continue;
                    }
                }
                Operator::Call { function_index } | Operator::ReturnCall { function_index } if !in_loop => {
                    let callee = function_index.checked_sub(scanned.imported_functions);
                    if let Some(callee) = callee
                        && retirement_checks::graph::may_close_a_cycle(index, callee as usize)
                        && checked.next() == Some(&true)
                        && polled
                    {
                        if lands {
                            writer.check_call(matches!(operator, Operator::ReturnCall { .. }));
                            self.polls += 1;
                        } else {
                            left_out = true;
                        }
                    }
                }
                Operator::CallIndirect { .. }
                | Operator::ReturnCallIndirect { .. }
                | Operator::CallRef { .. }
                | Operator::ReturnCallRef { .. }
                    if !in_polled && lands =>
                {
                    use Operator::{ReturnCallIndirect, ReturnCallRef};
                    writer.check_call(matches!(operator, ReturnCallIndirect { .. } | ReturnCallRef { .. }));
                    self.polls += 1;
                }
                _ => {}
            }
            writer.relabel(&mut operator);
            let instruction = self.instruction(operator)?;
            writer.add(instruction);
        }
        if left_out {
            self.outside_setjmp.push(self.name(index));
        }
        let (content, moved) = if self.polls == before {
            // Left as the linker wrote it.
            (body.as_bytes().to_vec(), vec![(range.start as u64, 0)])
        } else {
            let mut encoded = Vec::new();
            writer.out.encode(&mut encoded);
            let prefix = encoded.len() - writer.out.byte_len();
            (encoded.split_off(prefix), moved)
        };
        let mut length = Vec::new();
        content.len().encode(&mut length);
        let start = (code.byte_len() + length.len()) as u64;
        let mut offsets = OffsetMap::default();
        offsets.push(range.start as u64, start);
        for (old, new) in moved {
            offsets.push(old, start + new);
        }
        offsets.push(range.end as u64, start + content.len() as u64);
        code.raw(&content);
        self.bodies.push(offsets);
        Ok(())
    }
}
