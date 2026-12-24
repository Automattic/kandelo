//! Decoder for `kandelo.wpk_fork.resume_map` (format next to
//! `WPK_FORK_RESUME_MAP_SECTION` in `wasm-posix-program-abi`).
use alloc::{vec, vec::Vec};
use anyhow::{Context, Result, bail, ensure};
use wasm_posix_program_abi::abi;
use wasmparser::ValType;

/// Where a restored value goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Local(u32),
    /// A byte offset from the activation's scratch base.
    Scratch(u32),
}

/// One saved scalar: its slot, type and payload offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub slot: Slot,
    pub ty: ValType,
    pub offset: u32,
}

/// The payload a catch arm saves, restored when the selector equals
/// `selector`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatchArm {
    pub selector: u32,
    pub fields: Vec<Field>,
}

/// Scratch spill storage: the bytes at `offset` in the payload go back to
/// the address in local `base`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scratch {
    pub base: u32,
    pub offset: u32,
    pub bytes: u32,
}

/// One on-demand activation. Offsets are relative to its function body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activation {
    pub ordinal: u32,
    pub function: u32,
    pub payload_size: u32,
    pub flags: u32,
    pub scratch: Option<Scratch>,
    /// The catch selector, saved at payload offset 8.
    pub selector: Option<Slot>,
    /// Fields held in Wasm locals.
    pub fields: Vec<Field>,
    /// `[restore_start, call_start, call_end]` per call ordinal.
    pub calls: Vec<[u32; 3]>,
    /// `[restore_start, enter_start]` per region landing.
    pub regions: Vec<[u32; 2]>,
    pub catch_arms: Vec<CatchArm>,
    pub references: Option<References>,
}

/// How each call's reference locals come back from the frame's reference
/// vector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct References {
    /// Function index of the vector getter `(ordinal i32, position i32)`.
    pub vector_get: u32,
    /// Indexed by call ordinal.
    pub calls: Vec<ReferenceLanding>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferenceLanding {
    /// `(local, decoder function)` per vector position.
    pub slots: Vec<(u32, u32)>,
    pub nulls: Vec<u32>,
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

// The smallest encoding of each repeated record, which bounds how many of
// them a section can hold.
const MIN_ENTRY: usize = 8;
const MIN_FIELD: usize = 4;
const MIN_CALL: usize = 3;
const MIN_REGION: usize = 2;
const MIN_ARM: usize = 2;
const MIN_REFERENCE_SLOT: usize = 2;
const MIN_NULL: usize = 1;

impl Reader<'_> {
    fn bytes(&mut self, n: usize) -> Result<&[u8]> {
        let end = self.at.checked_add(n).context("resume map overflow")?;
        let slice = self
            .data
            .get(self.at..end)
            .context("truncated resume map")?;
        self.at = end;
        Ok(slice)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into().unwrap()))
    }
    /// An unsigned LEB128 u32.
    fn u32(&mut self) -> Result<u32> {
        let mut value = 0u32;
        for shift in (0..35).step_by(7) {
            let byte = self.byte()?;
            ensure!(
                shift < 28 || byte & 0x70 == 0,
                "resume map integer overflows u32"
            );
            value |= u32::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        bail!("resume map integer is longer than five bytes")
    }
    fn field(&mut self, payload_size: u32, scratch: Option<Scratch>) -> Result<Field> {
        let slot = self.u32()?;
        let ty = value_type(self.byte()?)?;
        let slot = match self.byte()? {
            abi::WPK_FORK_RESUME_SLOT_LOCAL => Slot::Local(slot),
            abi::WPK_FORK_RESUME_SLOT_SCRATCH => {
                ensure!(
                    scratch.is_some(),
                    "resume map scratch slot without scratch storage"
                );
                Slot::Scratch(slot)
            }
            other => bail!("unknown resume map slot kind {other}"),
        };
        let offset = self.u32()?;
        ensure!(
            offset
                .checked_add(width(ty))
                .is_some_and(|end| end <= payload_size),
            "resume map field lies outside its payload"
        );
        Ok(Field { slot, ty, offset })
    }
    /// A count of records of at least `unit` bytes each.
    fn count(&mut self, unit: usize) -> Result<usize> {
        let count = self.u32()? as usize;
        // Bound allocation by what the section can actually hold.
        ensure!(
            count
                .checked_mul(unit)
                .is_some_and(|bytes| bytes <= self.data.len() - self.at.min(self.data.len())),
            "resume map count exceeds its section"
        );
        Ok(count)
    }
}

pub(crate) fn width(ty: ValType) -> u32 {
    match ty {
        ValType::I32 | ValType::F32 => 4,
        ValType::V128 => 16,
        _ => 8,
    }
}

fn value_type(byte: u8) -> Result<ValType> {
    Ok(match byte {
        0x7f => ValType::I32,
        0x7e => ValType::I64,
        0x7d => ValType::F32,
        0x7c => ValType::F64,
        0x7b => ValType::V128,
        other => bail!("unknown resume map value type {other:#x}"),
    })
}

/// Encode a resume map section's contents: the inverse of
/// [`decode_each`]. `activations` must be in increasing ordinal order. The
/// instrumenter writes the map this way, and a rewrite that moves a
/// program's code (shared-memory translation) decodes the map, moves its
/// offsets and indices, and encodes it again.
pub fn encode(functions: &Functions, activations: &[Activation]) -> Result<Vec<u8>> {
    let mut out = abi::WPK_FORK_RESUME_MAP_MAGIC.to_vec();
    out.extend_from_slice(&abi::WPK_FORK_RESUME_MAP_VERSION.to_le_bytes());
    let library = functions.continuations.is_some_and(|c| c.dispatcher.is_none());
    let flags = match functions.continuations.map(|c| c.resume) {
        None => 0,
        Some(ContinuationResume::Stack { .. }) => abi::WPK_FORK_RESUME_MAP_FLAG_CONTINUATIONS,
        Some(ContinuationResume::Frame { .. }) if library => {
            abi::WPK_FORK_RESUME_MAP_FLAG_LIBRARY_CONTINUATIONS
        }
        Some(ContinuationResume::Frame { .. }) => {
            abi::WPK_FORK_RESUME_MAP_FLAG_FRAME_CONTINUATIONS
        }
    };
    out.extend_from_slice(&flags.to_le_bytes());
    let mut write = Writer(&mut out);
    for &accessor in &functions.accessors {
        write.u32(accessor);
    }
    if let Some(c) = &functions.continuations {
        let dispatcher = c.dispatcher.map(|d| [d.enter, d.run]);
        ensure!(
            dispatcher.is_some() || library && matches!(c.resume, ContinuationResume::Frame { .. }),
            "continuations that resume a whole stack need a dispatcher"
        );
        let rest = match c.resume {
            ContinuationResume::Stack { suspend } => vec![suspend, c.sites, c.cursor],
            ContinuationResume::Frame { restored, leave, unwind } => {
                vec![c.sites, c.cursor, restored, leave, unwind]
            }
        };
        for index in dispatcher.into_iter().flatten().chain(rest) {
            write.u32(index);
        }
    }
    write.count(functions.callable.len())?;
    let mut next = 0u32;
    for &function in &functions.callable {
        let gap = function
            .checked_sub(next)
            .context("resume map callable functions are not in increasing order")?;
        write.u32(gap);
        next = function.checked_add(1).context("resume map function overflow")?;
    }
    write.count(activations.len())?;
    let mut next_ordinal = 0u32;
    for activation in activations {
        let gap = activation
            .ordinal
            .checked_sub(next_ordinal)
            .context("resume map activations are not in ordinal order")?;
        next_ordinal = activation.ordinal + 1;
        let flags = activation.flags;
        ensure!(
            (flags & abi::WPK_FORK_RESUME_FLAG_SCRATCH != 0) == activation.scratch.is_some()
                && (flags & abi::WPK_FORK_RESUME_FLAG_CATCH_SELECTOR != 0)
                    == activation.selector.is_some()
                && (flags & abi::WPK_FORK_RESUME_FLAG_REFERENCES != 0)
                    == activation.references.is_some(),
            "resume map entry flags do not match its contents"
        );
        write.u32(gap);
        write.u32(activation.function);
        write.u32(activation.payload_size);
        write.u32(flags);
        if let Some(scratch) = activation.scratch {
            write.u32(scratch.base);
            write.u32(scratch.offset);
            write.u32(scratch.bytes);
        }
        write.count(activation.fields.len())?;
        write.count(activation.calls.len())?;
        write.count(activation.regions.len())?;
        write.count(activation.catch_arms.len())?;
        if let Some(slot) = activation.selector {
            write.field(&Field {
                slot,
                ty: ValType::I32,
                offset: 8,
            })?;
        }
        if let Some(references) = &activation.references {
            write.u32(references.vector_get);
        }
        for field in &activation.fields {
            write.field(field)?;
        }
        // Each call starts after the previous one ends, and each region
        // after the previous one's entry, so each counts from there.
        let mut previous = 0;
        for &[restore, start, end] in &activation.calls {
            ensure!(
                previous <= restore && restore <= start && start < end,
                "resume map call offsets are out of order"
            );
            write.u32(restore - previous);
            write.u32(start - restore);
            write.u32(end - start);
            previous = end;
        }
        let mut previous = 0;
        for &[restore, enter] in &activation.regions {
            ensure!(
                previous <= restore && restore <= enter,
                "resume map region offsets are out of order"
            );
            write.u32(restore - previous);
            write.u32(enter - restore);
            previous = enter;
        }
        if let Some(references) = &activation.references {
            ensure!(
                references.calls.len() == activation.calls.len(),
                "reference landings do not match the calls"
            );
            for landing in &references.calls {
                write.count(landing.slots.len())?;
                write.count(landing.nulls.len())?;
                for &(local, decoder) in &landing.slots {
                    write.u32(local);
                    write.u32(decoder);
                }
                for &local in &landing.nulls {
                    write.u32(local);
                }
            }
        }
        for arm in &activation.catch_arms {
            write.u32(arm.selector);
            write.count(arm.fields.len())?;
            for field in &arm.fields {
                write.field(field)?;
            }
        }
    }
    Ok(out)
}

struct Writer<'a>(&'a mut Vec<u8>);

impl Writer<'_> {
    /// An unsigned LEB128 u32.
    fn u32(&mut self, mut value: u32) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                self.0.push(byte);
                return;
            }
            self.0.push(byte | 0x80);
        }
    }
    fn count(&mut self, n: usize) -> Result<()> {
        self.u32(u32::try_from(n).context("resume map count overflow")?);
        Ok(())
    }
    fn field(&mut self, field: &Field) -> Result<()> {
        let (slot, kind) = match field.slot {
            Slot::Local(local) => (local, abi::WPK_FORK_RESUME_SLOT_LOCAL),
            Slot::Scratch(offset) => (offset, abi::WPK_FORK_RESUME_SLOT_SCRATCH),
        };
        self.u32(slot);
        self.0.push(match field.ty {
            ValType::I32 => 0x7f,
            ValType::I64 => 0x7e,
            ValType::F32 => 0x7d,
            ValType::F64 => 0x7c,
            ValType::V128 => 0x7b,
            ValType::Ref(_) => bail!("reference field in scalar frame"),
        });
        self.0.push(kind);
        self.u32(field.offset);
        Ok(())
    }
}

/// Decode a resume map section's contents, in increasing ordinal order,
/// which the format's ordinal gaps encode.
#[cfg(test)]
pub fn decode(data: &[u8]) -> Result<Vec<Activation>> {
    let mut activations = Vec::new();
    decode_each(data, |activation, _, _| {
        activations.push(activation);
        Ok(())
    })?;
    Ok(activations)
}

/// The function indices of the program's memory accessors, in the order
/// of the map's header: load i32, load i64, copy.
pub type Accessors = [u32; abi::WPK_FORK_RESUME_MAP_ACCESSORS];

/// What the program's guest-local continuations resume through, by final
/// index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Continuations {
    /// Absent in a side module: the program's dispatcher runs them.
    pub dispatcher: Option<Dispatcher>,
    /// The site table.
    pub sites: u32,
    /// The global holding the node of the next frame to resume.
    pub cursor: u32,
    pub resume: ContinuationResume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dispatcher {
    /// The transport of the dispatcher's one call. A fork that saved the
    /// dispatcher's frame resumes the frame below it through `run`.
    pub enter: u32,
    /// `(slot i32) -> i32`: call the function in that site table slot and
    /// end a local capture that unwinds out of it.
    pub run: u32,
}

/// How much of a suspended continuation a resume brings back at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContinuationResume {
    /// Every saved frame, each function calling the next inward. Programs of
    /// `__kandelo_continuation_sites_v1` and
    /// `kandelo.continuation-resume.v1`.
    Stack {
        /// `() -> ()`: what the innermost saved frame called. On a resume it
        /// ends the resume and returns.
        suspend: u32,
    },
    /// The innermost saved frame. Each caller follows when control returns
    /// to it. Programs of `kandelo.continuation-resume.v2` and later.
    Frame {
        /// `() -> ()`: a saved frame's locals are restored, so free it.
        restored: u32,
        /// `() -> i32`: a resumed function is done. Point the cursor at the
        /// saved frame of its caller and return that frame's site table slot,
        /// or zero when no caller is saved.
        leave: u32,
        /// The tag that unwinds a capture.
        unwind: u32,
    },
}

impl Continuations {
    /// The functions generated code calls by name.
    pub(crate) fn callable(&self) -> Vec<u32> {
        let mut functions: Vec<u32> = self.dispatcher.iter().map(|d| d.run).collect();
        match self.resume {
            ContinuationResume::Stack { suspend } => functions.push(suspend),
            ContinuationResume::Frame { restored, leave, .. } => {
                functions.extend([restored, leave]);
            }
        }
        functions
    }
}

/// The program functions a map names before its entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Functions {
    pub accessors: Accessors,
    pub continuations: Option<Continuations>,
    /// Every function generated code may call, in increasing index order:
    /// the program's `__wpk_fork_resume_functions` table holds them in
    /// this order, so slot `k` holds `callable[k]`.
    pub callable: Vec<u32>,
}

impl Functions {
    /// The functions table slot holding function `function`.
    pub fn slot(&self, function: u32) -> Option<u32> {
        self.callable
            .binary_search(&function)
            .ok()
            .map(|slot| slot as u32)
    }
}

/// Decode and check every entry of a resume map section's contents, in
/// increasing ordinal order, and return the functions it names first.
/// `visit` gets each entry with its offset in `data` and the ordinal its
/// gap counts from, which [`decode_at`] takes to decode it again.
pub fn decode_each(
    data: &[u8],
    mut visit: impl FnMut(Activation, usize, u32) -> Result<()>,
) -> Result<Functions> {
    let mut reader = Reader { data, at: 0 };
    ensure!(
        reader.bytes(4)? == abi::WPK_FORK_RESUME_MAP_MAGIC,
        "resume map has the wrong magic"
    );
    let version = reader.u16()?;
    ensure!(
        version == abi::WPK_FORK_RESUME_MAP_VERSION,
        "resume map version {version} is not {}",
        abi::WPK_FORK_RESUME_MAP_VERSION
    );
    let flags = reader.u16()?;
    let by_stack = flags & abi::WPK_FORK_RESUME_MAP_FLAG_CONTINUATIONS != 0;
    let in_library = flags & abi::WPK_FORK_RESUME_MAP_FLAG_LIBRARY_CONTINUATIONS != 0;
    let by_frame = in_library || flags & abi::WPK_FORK_RESUME_MAP_FLAG_FRAME_CONTINUATIONS != 0;
    ensure!(
        [
            0,
            abi::WPK_FORK_RESUME_MAP_FLAG_CONTINUATIONS,
            abi::WPK_FORK_RESUME_MAP_FLAG_FRAME_CONTINUATIONS,
            abi::WPK_FORK_RESUME_MAP_FLAG_LIBRARY_CONTINUATIONS,
        ]
        .contains(&flags),
        "resume map has unknown flags"
    );
    debug_assert_eq!(reader.at, abi::WPK_FORK_RESUME_MAP_HEADER_SIZE);
    let mut accessors = [0; abi::WPK_FORK_RESUME_MAP_ACCESSORS];
    for accessor in &mut accessors {
        *accessor = reader.u32()?;
    }
    let continuations = if by_stack {
        let (enter, run, suspend) = (reader.u32()?, reader.u32()?, reader.u32()?);
        Some(Continuations {
            dispatcher: Some(Dispatcher { enter, run }),
            sites: reader.u32()?,
            cursor: reader.u32()?,
            resume: ContinuationResume::Stack { suspend },
        })
    } else if by_frame {
        let dispatcher = (!in_library)
            .then(|| anyhow::Ok(Dispatcher { enter: reader.u32()?, run: reader.u32()? }))
            .transpose()?;
        Some(Continuations {
            dispatcher,
            sites: reader.u32()?,
            cursor: reader.u32()?,
            resume: ContinuationResume::Frame {
                restored: reader.u32()?,
                leave: reader.u32()?,
                unwind: reader.u32()?,
            },
        })
    } else {
        None
    };
    let callable_count = reader.count(1)?;
    let mut callable = Vec::with_capacity(callable_count);
    let mut next = 0u32;
    for _ in 0..callable_count {
        let function = next
            .checked_add(reader.u32()?)
            .context("resume map function overflow")?;
        callable.push(function);
        next = function.checked_add(1).context("resume map function overflow")?;
    }
    let count = reader.count(MIN_ENTRY)?;
    let mut next_ordinal = 0u32;
    for _ in 0..count {
        let offset = reader.at;
        let activation = entry(&mut reader, next_ordinal)?;
        let base = next_ordinal;
        next_ordinal = activation
            .ordinal
            .checked_add(1)
            .context("resume map ordinal overflow")?;
        visit(activation, offset, base)?;
    }
    ensure!(reader.at == data.len(), "resume map has trailing bytes");
    Ok(Functions {
        accessors,
        continuations,
        callable,
    })
}

/// The largest payload a `WPK_FORK_RESUME_HEADER_SECTION` declares.
pub fn header_largest_payload(data: &[u8]) -> Result<u32> {
    ensure!(
        data.len() == abi::WPK_FORK_RESUME_HEADER_SIZE,
        "resume header has {} bytes, not {}",
        data.len(),
        abi::WPK_FORK_RESUME_HEADER_SIZE
    );
    ensure!(
        data[..4] == abi::WPK_FORK_RESUME_HEADER_MAGIC,
        "resume header has the wrong magic"
    );
    let version = u16::from_le_bytes([data[4], data[5]]);
    ensure!(
        version == abi::WPK_FORK_RESUME_HEADER_VERSION,
        "resume header version {version} is not {}",
        abi::WPK_FORK_RESUME_HEADER_VERSION
    );
    ensure!(data[6..8] == [0, 0], "resume header has unknown flags");
    let at = abi::WPK_FORK_RESUME_HEADER_MAX_PAYLOAD_OFFSET;
    Ok(u32::from_le_bytes(data[at..at + 4].try_into().unwrap()))
}

/// Decode the entry at `offset` in a resume map section's contents, whose
/// ordinal gap counts from `base`.
pub fn decode_at(data: &[u8], offset: usize, base: u32) -> Result<Activation> {
    entry(&mut Reader { data, at: offset }, base)
}

fn entry(reader: &mut Reader<'_>, next_ordinal: u32) -> Result<Activation> {
    let ordinal = next_ordinal
        .checked_add(reader.u32()?)
        .context("resume map ordinal overflow")?;
    let function = reader.u32()?;
    let payload_size = reader.u32()?;
    let flags = reader.u32()?;
    ensure!(
        flags & !abi::WPK_FORK_RESUME_FLAG_KNOWN_MASK == 0,
        "resume map entry has unknown flags"
    );
    let scratch = if flags & abi::WPK_FORK_RESUME_FLAG_SCRATCH != 0 {
        Some(Scratch {
            base: reader.u32()?,
            offset: reader.u32()?,
            bytes: reader.u32()?,
        })
    } else {
        None
    };
    let fields = reader.count(MIN_FIELD)?;
    let calls = reader.count(MIN_CALL)?;
    let regions = reader.count(MIN_REGION)?;
    let arms = reader.count(MIN_ARM)?;
    ensure!(
        arms == 0 || flags & abi::WPK_FORK_RESUME_FLAG_CATCH_SELECTOR != 0,
        "resume map catch arms without a catch selector"
    );
    let mut activation = Activation {
        ordinal,
        function,
        payload_size,
        flags,
        scratch,
        fields: Vec::with_capacity(fields),
        calls: Vec::with_capacity(calls),
        regions: Vec::with_capacity(regions),
        selector: None,
        catch_arms: Vec::with_capacity(arms),
        references: None,
    };
    if flags & abi::WPK_FORK_RESUME_FLAG_CATCH_SELECTOR != 0 {
        let field = reader.field(payload_size, scratch)?;
        ensure!(
            field.ty == ValType::I32 && field.offset == 8,
            "resume map catch selector is not the i32 at payload offset 8"
        );
        activation.selector = Some(field.slot);
    }
    let vector_get = if flags & abi::WPK_FORK_RESUME_FLAG_REFERENCES != 0 {
        Some(reader.u32()?)
    } else {
        None
    };
    for _ in 0..fields {
        let field = reader.field(payload_size, scratch)?;
        ensure!(
            matches!(field.slot, Slot::Local(_)),
            "resume map scalar field is not a local"
        );
        activation.fields.push(field);
    }
    let after = |base: u32, delta: u32| {
        base.checked_add(delta)
            .context("resume map code offset overflow")
    };
    let mut previous = 0;
    for _ in 0..calls {
        let restore = after(previous, reader.u32()?)?;
        let start = after(restore, reader.u32()?)?;
        let length = reader.u32()?;
        ensure!(length > 0, "resume map call is empty");
        previous = after(start, length)?;
        activation.calls.push([restore, start, previous]);
    }
    let mut previous = 0;
    for _ in 0..regions {
        let restore = after(previous, reader.u32()?)?;
        previous = after(restore, reader.u32()?)?;
        activation.regions.push([restore, previous]);
    }
    if let Some(vector_get) = vector_get {
        let mut landings = Vec::with_capacity(calls);
        for _ in 0..calls {
            let slots = reader.count(MIN_REFERENCE_SLOT)?;
            let nulls = reader.count(MIN_NULL)?;
            let mut landing = ReferenceLanding {
                slots: Vec::with_capacity(slots),
                nulls: Vec::with_capacity(nulls),
            };
            for _ in 0..slots {
                landing.slots.push((reader.u32()?, reader.u32()?));
            }
            for _ in 0..nulls {
                landing.nulls.push(reader.u32()?);
            }
            landings.push(landing);
        }
        activation.references = Some(References {
            vector_get,
            calls: landings,
        });
    }
    for _ in 0..arms {
        let selector = reader.u32()?;
        ensure!(selector != 0, "resume map catch arm has selector zero");
        let count = reader.count(MIN_FIELD)?;
        let mut fields = Vec::with_capacity(count);
        for _ in 0..count {
            fields.push(reader.field(payload_size, scratch)?);
        }
        activation.catch_arms.push(CatchArm { selector, fields });
    }
    Ok(activation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// A map with accessors 1, 2 and 3, callable functions 1, 2, 3 and 7,
    /// and the entries in `rest`.
    fn header(rest: &[u8]) -> Vec<u8> {
        let mut data = abi::WPK_FORK_RESUME_MAP_MAGIC.to_vec();
        data.extend_from_slice(&abi::WPK_FORK_RESUME_MAP_VERSION.to_le_bytes());
        data.extend_from_slice(&[0, 0]);
        data.extend_from_slice(&[1, 2, 3]); // accessors
        data.extend_from_slice(&[4, 1, 0, 0, 3]); // callable: 1, 2, 3, 7
        data.extend_from_slice(rest);
        data
    }

    fn functions() -> Functions {
        Functions {
            accessors: [1, 2, 3],
            continuations: None,
            callable: vec![1, 2, 3, 7],
        }
    }

    fn error(data: &[u8]) -> alloc::string::String {
        alloc::format!("{:#}", decode(data).unwrap_err())
    }

    #[test]
    fn decodes_ordinal_gaps_and_code_deltas() {
        // Two entries: ordinal 0 and ordinal 3 (gap 2), each with one call.
        let entry = |gap: u8| {
            vec![
                gap, 5, 16, 0, // gap, function, payload size, flags
                0, 2, 2, 0, // fields, calls, regions, arms
                0x80, 0x01, 3, 2, // call: restore 128, start +3, end +2
                4, 1, 1, // call: restore 133 + 4, start +1, end +1
                10, 4, // region: restore 10, enter +4
                0, 2, // region: restore 14 + 0, enter +2
            ]
        };
        let mut rest = vec![2];
        rest.extend(entry(0));
        rest.extend(entry(2));
        let data = header(&rest);
        let mut activations = Vec::new();
        let named = decode_each(&data, |activation, _, _| {
            activations.push(activation);
            Ok(())
        })
        .unwrap();
        assert_eq!(named, functions());
        assert_eq!(named.slot(7), Some(3));
        assert_eq!(named.slot(4), None);
        assert_eq!(
            activations.iter().map(|a| a.ordinal).collect::<Vec<_>>(),
            [0, 3]
        );
        assert_eq!(activations[1].calls, [[128, 131, 133], [137, 138, 139]]);
        assert_eq!(activations[1].regions, [[10, 14], [14, 16]]);
        // Encoding is the inverse.
        assert_eq!(encode(&named, &activations).unwrap(), data);
        // Calls and regions must come in code order, and callable
        // functions in increasing order.
        let mut backwards = activations[1].clone();
        backwards.calls.reverse();
        assert!(alloc::format!("{:#}", encode(&named, &[backwards]).unwrap_err())
            .contains("call offsets are out of order"));
        let unsorted = Functions {
            callable: vec![3, 1],
            ..functions()
        };
        assert!(alloc::format!("{:#}", encode(&unsorted, &[]).unwrap_err())
            .contains("not in increasing order"));
    }

    #[test]
    fn encodes_every_record_kind() {
        let field = |slot, ty, offset| Field { slot, ty, offset };
        let activation = Activation {
            ordinal: 4,
            function: 9,
            payload_size: 64,
            flags: abi::WPK_FORK_RESUME_FLAG_KNOWN_MASK,
            scratch: Some(Scratch {
                base: 2,
                offset: 40,
                bytes: 16,
            }),
            selector: Some(Slot::Scratch(4)),
            fields: vec![
                field(Slot::Local(0), ValType::I64, 16),
                field(Slot::Local(1), ValType::V128, 24),
            ],
            calls: vec![[5, 9, 12], [20, 20, 25]],
            regions: vec![[1, 3]],
            catch_arms: vec![CatchArm {
                selector: 1,
                fields: vec![field(Slot::Scratch(8), ValType::F32, 12)],
            }],
            references: Some(References {
                vector_get: 7,
                calls: vec![
                    ReferenceLanding {
                        slots: vec![(3, 11)],
                        nulls: vec![],
                    },
                    ReferenceLanding {
                        slots: vec![],
                        nulls: vec![3],
                    },
                ],
            }),
        };
        let named = Functions {
            accessors: [200, 201, 202],
            continuations: None,
            callable: vec![0, 7, 11, 200, 201, 202],
        };
        let data = encode(&named, core::slice::from_ref(&activation)).unwrap();
        let mut decoded = Vec::new();
        let decoded_named = decode_each(&data, |activation, _, _| {
            decoded.push(activation);
            Ok(())
        })
        .unwrap();
        assert_eq!(decoded_named, named);
        assert_eq!(decoded, [activation]);
    }

    /// Both ways a continuation resumes, each under its own flag, so that
    /// programs built for the older one keep their meaning.
    #[test]
    fn names_what_each_kind_of_continuation_resume_uses() {
        let with = |flags: u16, indices: &[u8]| {
            let mut data = header(&[]);
            data[6..8].copy_from_slice(&flags.to_le_bytes());
            let callable = data.split_off(abi::WPK_FORK_RESUME_MAP_HEADER_SIZE + 3);
            data.extend_from_slice(indices);
            data.extend(callable);
            data.push(0); // entries
            data
        };
        let stack = abi::WPK_FORK_RESUME_MAP_FLAG_CONTINUATIONS;
        let frame = abi::WPK_FORK_RESUME_MAP_FLAG_FRAME_CONTINUATIONS;
        let library = abi::WPK_FORK_RESUME_MAP_FLAG_LIBRARY_CONTINUATIONS;
        for (data, expected) in [
            (
                with(stack, &[7, 2, 3, 4, 5]),
                Continuations {
                    dispatcher: Some(Dispatcher { enter: 7, run: 2 }),
                    sites: 4,
                    cursor: 5,
                    resume: ContinuationResume::Stack { suspend: 3 },
                },
            ),
            (
                with(frame, &[7, 1, 4, 5, 2, 3, 6]),
                Continuations {
                    dispatcher: Some(Dispatcher { enter: 7, run: 1 }),
                    sites: 4,
                    cursor: 5,
                    resume: ContinuationResume::Frame {
                        restored: 2,
                        leave: 3,
                        unwind: 6,
                    },
                },
            ),
            (
                with(library, &[4, 5, 2, 3, 6]),
                Continuations {
                    dispatcher: None,
                    sites: 4,
                    cursor: 5,
                    resume: ContinuationResume::Frame {
                        restored: 2,
                        leave: 3,
                        unwind: 6,
                    },
                },
            ),
        ] {
            let named = decode_each(&data, |_, _, _| Ok(())).unwrap();
            assert_eq!(named.continuations, Some(expected));
            assert_eq!(encode(&named, &[]).unwrap(), data);
        }
        for flags in [stack | frame, frame | library, 1 << 3] {
            assert!(error(&with(flags, &[7, 2, 3, 4, 5])).contains("unknown flags"));
        }
    }

    #[test]
    fn rejects_malformed_integers_and_counts() {
        assert!(error(&header(&[0xff, 0xff, 0xff, 0xff, 0x7f])).contains("overflows u32"));
        assert!(error(&header(&[0x80, 0x80, 0x80, 0x80, 0x80, 0])).contains("longer than five"));
        assert!(error(&header(&[0x80])).contains("truncated"));
        assert!(error(&header(&[100])).contains("exceeds its section"));
        // A call whose end equals its start.
        let rest = [1, 0, 5, 16, 0, 0, 1, 0, 0, 0, 3, 0];
        assert!(error(&header(&rest)).contains("call is empty"));
    }

    #[test]
    fn reads_the_resume_header() {
        let mut data = abi::WPK_FORK_RESUME_HEADER_MAGIC.to_vec();
        data.extend_from_slice(&abi::WPK_FORK_RESUME_HEADER_VERSION.to_le_bytes());
        data.extend_from_slice(&[0, 0]);
        data.extend_from_slice(&48u32.to_le_bytes());
        assert_eq!(header_largest_payload(&data).unwrap(), 48);
        let fails = |data: &[u8]| alloc::format!("{:#}", header_largest_payload(data).unwrap_err());
        assert!(fails(&data[..11]).contains("has 11 bytes"));
        let mut flagged = data.clone();
        flagged[6] = 1;
        assert!(fails(&flagged).contains("unknown flags"));
        let mut magic = data.clone();
        magic[0] = 0;
        assert!(fails(&magic).contains("wrong magic"));
        let mut version = data;
        version[4] = 9;
        assert!(fails(&version).contains("version 9"));
    }
}
