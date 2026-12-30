//! Moves DWARF code addresses with code that the guard moved.
//!
//! DWARF addresses code by its offset from the start of the Code section's
//! contents. Given an [`OffsetMap`] from the input module to the output, this
//! rewrites every code address in DWARF 2 to 5 as LLVM and rustc emit it for
//! Wasm:
//!
//! - `.debug_info`: `DW_FORM_addr` code attributes and `DW_AT_high_pc`
//!   lengths, patched in place at their original width;
//! - `.debug_addr`: entries that code attributes and lists name, in place;
//! - `.debug_ranges`, `.debug_loc` and `.debug_aranges`: entries, in place;
//! - `.debug_rnglists` and `.debug_loclists`: re-encoded, because offsets
//!   and lengths are LEB128, with their offset tables and the
//!   `DW_AT_*lists_base` and list references updated to match;
//! - `.debug_line`: each line program's rows, re-encoded after its original
//!   header, with `DW_AT_stmt_list` offsets updated to match.
//!
//! Inserted code belongs to the instruction it was inserted before, because
//! the map sends that instruction's old offset to the start of the inserted
//! code. Removed code belongs to the instruction after it. Addresses outside
//! the input's Code section (wasm-ld's tombstones for discarded code) stay as
//! they are. Data addresses in location expressions are not code and stay
//! too. Anything this cannot rewrite exactly is an error, so the caller can
//! remove DWARF rather than keep a wrong copy.

use std::collections::{BTreeMap, HashMap, HashSet};

use gimli::{DwAt, DwForm, LittleEndian, constants as dw};
use wasmparser::{Parser, Payload};

use crate::OffsetMap;

/// Old to new code offsets, both relative to the Code section's contents.
struct Mapper<'a> {
    offsets: &'a OffsetMap,
    old_start: u64,
    old_len: u64,
    old_first_entry: u64,
    new_start: u64,
}

impl Mapper<'_> {
    /// `None` for an address outside the input's code, which stays as is.
    fn map(&self, address: u64) -> Option<u64> {
        if address > self.old_len {
            return None;
        }
        if address < self.old_first_entry {
            return Some(address);
        }
        Some(self.offsets.translate(self.old_start + address) - self.new_start)
    }

    /// Map a half-open range, which must be entirely inside or outside code.
    fn range(&self, begin: u64, end: u64) -> Result<Option<(u64, u64)>, String> {
        match (self.map(begin), self.map(end)) {
            (Some(begin), Some(end)) => Ok(Some((begin, end))),
            (None, None) => Ok(None),
            _ => Err(format!(
                "DWARF range {begin:#x}..{end:#x} crosses the end of the Code section"
            )),
        }
    }
}

fn code_payload(module: &[u8]) -> Result<(u64, u64, u64), String> {
    for payload in Parser::new(0).parse_all(module) {
        if let Payload::CodeSectionStart { count, range, .. } =
            payload.map_err(|error| error.to_string())?
        {
            let first = crate::leb_len(count as usize) as u64;
            return Ok((range.start as u64, (range.end - range.start) as u64, first));
        }
    }
    Err("module has no Code section".into())
}

/// The input's DWARF sections, in order, with their code addresses moved
/// through `offsets` to match `output`.
pub(crate) fn remap(
    input: &[u8],
    output: &[u8],
    offsets: &OffsetMap,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut sections: Vec<(String, Vec<u8>)> = Vec::new();
    let mut seen_code = false;
    for payload in Parser::new(0).parse_all(input) {
        match payload.map_err(|error| error.to_string())? {
            Payload::CodeSectionStart { .. } => seen_code = true,
            Payload::CustomSection(section) if crate::is_dwarf(section.name()) => {
                if !seen_code {
                    return Err(format!(
                        "DWARF section {} precedes the Code section",
                        section.name()
                    ));
                }
                sections.push((section.name().to_string(), section.data().to_vec()));
            }
            _ => {}
        }
    }
    if sections.is_empty() {
        return Ok(sections);
    }
    for (name, _) in &sections {
        match name.as_str() {
            ".debug_info"
            | ".debug_abbrev"
            | ".debug_str"
            | ".debug_line"
            | ".debug_ranges"
            | ".debug_loc"
            | ".debug_aranges"
            | ".debug_pubnames"
            | ".debug_pubtypes"
            | ".debug_macinfo"
            | ".debug_gnu_pubnames"
            | ".debug_gnu_pubtypes"
            | ".debug_rnglists"
            | ".debug_loclists"
            | ".debug_addr"
            | ".debug_str_offsets"
            | ".debug_line_str"
            | ".debug_names" => {}
            other => return Err(format!("unsupported DWARF section {other}")),
        }
    }
    let (old_start, old_len, old_first_entry) = code_payload(input)?;
    let (new_start, _, _) = code_payload(output)?;
    let mapper = Mapper {
        offsets,
        old_start,
        old_len,
        old_first_entry,
        new_start,
    };

    let find = |name: &str| sections.iter().position(|(section, _)| section == name);
    let empty = Vec::new();
    let get = |name: &str| find(name).map(|index| &sections[index].1).unwrap_or(&empty);

    let mut walk = walk_info(
        Inputs {
            info: get(".debug_info"),
            abbrev: get(".debug_abbrev"),
            addr: get(".debug_addr"),
            rnglists: get(".debug_rnglists"),
            loclists: get(".debug_loclists"),
        },
        &mapper,
    )?;

    let line = remap_lines(get(".debug_line"), &walk.line_programs, &mapper)?;
    for &(position, old) in &walk.stmt_lists {
        let new = *line
            .moved
            .get(&old)
            .ok_or_else(|| format!("DW_AT_stmt_list {old:#x} names no line program"))?;
        put(&mut walk.info, position, 4, new)?;
    }
    let ranges = patch_lists(get(".debug_ranges"), &walk.range_lists, false, &mapper)?;
    let loc = patch_lists(get(".debug_loc"), &walk.loc_lists, true, &mapper)?;
    let aranges = patch_aranges(get(".debug_aranges"), &mapper)?;
    // Code attributes already moved the `.debug_addr` entries they name;
    // lists move the rest, each entry once.
    let mut addresses = Addresses {
        input: get(".debug_addr"),
        output: std::mem::take(&mut walk.addr),
        done: std::mem::take(&mut walk.addr_done),
    };
    let rnglists = rewrite_lists(
        get(".debug_rnglists"),
        &walk.rnglists,
        false,
        &mut addresses,
        &mapper,
    )?;
    let loclists = rewrite_lists(
        get(".debug_loclists"),
        &walk.loclists,
        true,
        &mut addresses,
        &mapper,
    )?;
    for (lists, rewritten) in [(&walk.rnglists, &rnglists), (&walk.loclists, &loclists)] {
        for &(position, old) in &lists.offsets {
            let new = *rewritten
                .moved
                .get(&old)
                .ok_or("list offset names no list")?;
            put(&mut walk.info, position, 4, new)?;
        }
        for &(position, old) in &lists.bases {
            let new = *rewritten
                .bases
                .get(&old)
                .ok_or("list base names no list table")?;
            put(&mut walk.info, position, 4, new)?;
        }
    }

    let mut moved: HashMap<&str, Vec<u8>> = HashMap::from([
        (".debug_info", walk.info),
        (".debug_line", line.section),
        (".debug_ranges", ranges),
        (".debug_loc", loc),
        (".debug_aranges", aranges),
        (".debug_addr", addresses.output),
        (".debug_rnglists", rnglists.section),
        (".debug_loclists", loclists.section),
    ]);
    for (name, data) in sections.iter_mut() {
        if let Some(new) = moved.remove(name.as_str()) {
            *data = new;
        }
    }
    Ok(sections)
}

struct Inputs<'a> {
    info: &'a [u8],
    abbrev: &'a [u8],
    addr: &'a [u8],
    rnglists: &'a [u8],
    loclists: &'a [u8],
}

/// The unit a DWARF 5 list belongs to.
#[derive(Clone, Copy)]
struct Context {
    base: u64,
    addr_base: Option<u64>,
    address_size: u8,
}

#[derive(Default)]
struct ListRefs {
    /// Absolute list offset to the unit that reads it.
    lists: BTreeMap<u64, Context>,
    /// `DW_FORM_sec_offset` list references: (`.debug_info` position, old).
    offsets: Vec<(usize, u64)>,
    /// `DW_AT_rnglists_base` or `DW_AT_loclists_base`: (position, old).
    bases: Vec<(usize, u64)>,
}

struct Walk {
    info: Vec<u8>,
    /// `.debug_addr` with code entries named by attributes moved.
    addr: Vec<u8>,
    addr_done: HashSet<usize>,
    /// Line program offset to the address size of a unit that uses it.
    line_programs: BTreeMap<u64, u8>,
    /// Where each `DW_AT_stmt_list` value sits, and its old value.
    stmt_lists: Vec<(usize, u64)>,
    /// DWARF 4 list offset to (unit base address, address size).
    range_lists: BTreeMap<u64, (u64, u8)>,
    loc_lists: BTreeMap<u64, (u64, u8)>,
    rnglists: ListRefs,
    loclists: ListRefs,
}

#[derive(Clone, Copy)]
enum Value {
    Address(u64),
    /// An index into `.debug_addr`.
    AddressIndex(u64),
    /// A fixed-width unsigned constant.
    Data(u64, usize),
    SecOffset(u64),
    /// An index into a list table's offsets.
    ListIndex(u64),
    Other,
}

fn is_code_address(name: DwAt) -> bool {
    matches!(
        name,
        dw::DW_AT_low_pc
            | dw::DW_AT_high_pc
            | dw::DW_AT_entry_pc
            | dw::DW_AT_call_return_pc
            | dw::DW_AT_call_pc
    )
}

fn is_location_list(name: DwAt) -> bool {
    matches!(
        name,
        dw::DW_AT_location
            | dw::DW_AT_frame_base
            | dw::DW_AT_string_length
            | dw::DW_AT_return_addr
            | dw::DW_AT_data_member_location
            | dw::DW_AT_static_link
            | dw::DW_AT_use_location
            | dw::DW_AT_vtable_elem_location
            | dw::DW_AT_segment
    )
}

/// `.debug_addr` entries, each moved at most once.
struct Addresses<'a> {
    input: &'a [u8],
    output: Vec<u8>,
    done: HashSet<usize>,
}

impl Addresses<'_> {
    /// The old address at `index`, moving the entry if it is code.
    fn code(&mut self, context: Context, index: u64, mapper: &Mapper<'_>) -> Result<u64, String> {
        let base = context
            .addr_base
            .ok_or("address index without DW_AT_addr_base")?;
        let width = context.address_size as usize;
        let position = (base + index * width as u64) as usize;
        let old = get(self.input, position, width)?;
        if self.done.insert(position)
            && let Some(new) = mapper.map(old)
        {
            put(&mut self.output, position, width, new)?;
        }
        Ok(old)
    }
}

fn walk_info(inputs: Inputs<'_>, mapper: &Mapper<'_>) -> Result<Walk, String> {
    let show = |error: gimli::Error| format!("reading DWARF: {error}");
    let info = inputs.info;
    let mut walk = Walk {
        info: info.to_vec(),
        addr: inputs.addr.to_vec(),
        addr_done: HashSet::new(),
        line_programs: BTreeMap::new(),
        stmt_lists: Vec::new(),
        range_lists: BTreeMap::new(),
        loc_lists: BTreeMap::new(),
        rnglists: ListRefs::default(),
        loclists: ListRefs::default(),
    };
    let mut addresses = Addresses {
        input: inputs.addr,
        output: inputs.addr.to_vec(),
        done: HashSet::new(),
    };
    let debug_info = gimli::DebugInfo::new(info, LittleEndian);
    let debug_abbrev = gimli::DebugAbbrev::new(inputs.abbrev, LittleEndian);
    let mut units = debug_info.units();
    while let Some(header) = units.next().map_err(show)? {
        let version = header.version();
        if !(2..=5).contains(&version) {
            return Err(format!("DWARF {version} is not supported"));
        }
        if header.format() != gimli::Format::Dwarf32 {
            return Err("64-bit DWARF is not supported".into());
        }
        if !matches!(
            header.type_(),
            gimli::UnitType::Compilation | gimli::UnitType::Partial
        ) {
            return Err("only compilation and partial units are supported".into());
        }
        let address_size = header.address_size();
        let abbrevs = header.abbreviations(&debug_abbrev).map_err(show)?;
        let unit = header
            .offset()
            .as_debug_info_offset()
            .ok_or("unit outside .debug_info")?
            .0;
        let end = unit + header.length_including_self();
        let mut position = unit + header.size_of_header();
        let mut context: Option<Context> = None;
        let mut rnglists_base = None;
        let mut loclists_base = None;
        while position < end {
            let code = uleb(info, &mut position)?;
            if code == 0 {
                continue;
            }
            let abbreviation = abbrevs
                .get(code)
                .ok_or_else(|| format!("unknown abbreviation {code} at {position:#x}"))?;
            let mut attributes: Vec<(DwAt, usize, Value)> = Vec::new();
            for spec in abbreviation.attributes() {
                let at = position;
                let value = read_form(info, &mut position, spec.form(), address_size, version)?;
                attributes.push((spec.name(), at, value));
            }
            let unit_entry = context.is_none();
            if unit_entry {
                // The unit's own entry: read its bases before anything else.
                let mut addr_base = None;
                // A split unit has its code addresses here and the rest in a
                // .dwo file. A unit that only names a precompiled Clang module,
                // as Swift and -gmodules write, has no addresses to move.
                let has_code = attributes.iter().any(|(name, ..)| {
                    matches!(
                        *name,
                        dw::DW_AT_low_pc
                            | dw::DW_AT_ranges
                            | dw::DW_AT_addr_base
                            | dw::DW_AT_GNU_addr_base
                    )
                });
                for &(name, at, value) in &attributes {
                    match (name, value) {
                        (
                            dw::DW_AT_addr_base | dw::DW_AT_GNU_addr_base,
                            Value::SecOffset(offset),
                        ) => addr_base = Some(offset),
                        (dw::DW_AT_rnglists_base, Value::SecOffset(offset)) => {
                            rnglists_base = Some(offset);
                            walk.rnglists.bases.push((at, offset));
                        }
                        (dw::DW_AT_loclists_base, Value::SecOffset(offset)) => {
                            loclists_base = Some(offset);
                            walk.loclists.bases.push((at, offset));
                        }
                        (dw::DW_AT_dwo_name | dw::DW_AT_GNU_dwo_name, _) if has_code => {
                            return Err("split DWARF is not supported".into());
                        }
                        _ => {}
                    }
                }
                context = Some(Context {
                    base: 0,
                    addr_base,
                    address_size,
                });
            }
            let mut unit_context = context.unwrap();
            let low_pc = attributes
                .iter()
                .find_map(|&(name, _, value)| match (name, value) {
                    (dw::DW_AT_low_pc, Value::Address(address)) => Some(Ok(address)),
                    (dw::DW_AT_low_pc, Value::AddressIndex(index)) => {
                        Some(addresses.code(unit_context, index, mapper))
                    }
                    _ => None,
                });
            let low_pc = low_pc.transpose()?;
            if unit_entry {
                // List offsets in this unit are relative to its low_pc.
                unit_context.base = low_pc.unwrap_or(0);
                context = Some(unit_context);
            }
            for &(name, at, value) in &attributes {
                match (name, value) {
                    (dw::DW_AT_high_pc, Value::Data(length, width)) => {
                        let low = low_pc.ok_or("DW_AT_high_pc length without DW_AT_low_pc")?;
                        if let Some((new_low, new_high)) = mapper.range(low, low + length)? {
                            put(&mut walk.info, at, width, new_high - new_low)?;
                        }
                    }
                    (name, Value::Address(address)) if is_code_address(name) => {
                        if let Some(new) = mapper.map(address) {
                            put(&mut walk.info, at, address_size as usize, new)?;
                        }
                    }
                    (name, Value::AddressIndex(index)) if is_code_address(name) => {
                        addresses.code(unit_context, index, mapper)?;
                    }
                    (
                        name,
                        Value::Data(..) | Value::Other | Value::SecOffset(_) | Value::ListIndex(_),
                    ) if is_code_address(name) => {
                        return Err(format!("unsupported form for {name} at {at:#x}"));
                    }
                    (dw::DW_AT_stmt_list, Value::SecOffset(offset)) => {
                        walk.line_programs.insert(offset, address_size);
                        walk.stmt_lists.push((at, offset));
                    }
                    (dw::DW_AT_ranges, Value::SecOffset(offset)) if version < 5 => {
                        walk.range_lists
                            .insert(offset, (unit_context.base, address_size));
                    }
                    (name, Value::SecOffset(offset)) if version < 5 && is_location_list(name) => {
                        walk.loc_lists
                            .insert(offset, (unit_context.base, address_size));
                    }
                    (dw::DW_AT_ranges, Value::SecOffset(offset)) => {
                        walk.rnglists.lists.insert(offset, unit_context);
                        walk.rnglists.offsets.push((at, offset));
                    }
                    (name, Value::SecOffset(offset)) if is_location_list(name) => {
                        walk.loclists.lists.insert(offset, unit_context);
                        walk.loclists.offsets.push((at, offset));
                    }
                    (dw::DW_AT_ranges, Value::ListIndex(index)) => {
                        let base =
                            rnglists_base.ok_or("DW_FORM_rnglistx without DW_AT_rnglists_base")?;
                        let offset = base + get(inputs.rnglists, (base + 4 * index) as usize, 4)?;
                        walk.rnglists.lists.insert(offset, unit_context);
                    }
                    (name, Value::ListIndex(index)) if is_location_list(name) => {
                        let base =
                            loclists_base.ok_or("DW_FORM_loclistx without DW_AT_loclists_base")?;
                        let offset = base + get(inputs.loclists, (base + 4 * index) as usize, 4)?;
                        walk.loclists.lists.insert(offset, unit_context);
                    }
                    (dw::DW_AT_ranges | dw::DW_AT_stmt_list, _) => {
                        return Err(format!("unsupported form for {name} at {at:#x}"));
                    }
                    _ => {}
                }
            }
        }
    }
    walk.addr = addresses.output;
    walk.addr_done = addresses.done;
    Ok(walk)
}

struct Rewritten {
    section: Vec<u8>,
    /// Old to new absolute list offsets.
    moved: HashMap<u64, u64>,
    /// Old to new offset-table starts (`DW_AT_*lists_base` values).
    bases: HashMap<u64, u64>,
}

/// Re-encode DWARF 5 `.debug_rnglists` (`loc` false) or `.debug_loclists`,
/// moving code addresses. Lengths and offset pairs are LEB128, so lists can
/// change size; offset tables and references are rewritten to match.
fn rewrite_lists(
    section: &[u8],
    refs: &ListRefs,
    loc: bool,
    addresses: &mut Addresses<'_>,
    mapper: &Mapper<'_>,
) -> Result<Rewritten, String> {
    let mut out = Rewritten {
        section: Vec::with_capacity(section.len()),
        moved: HashMap::new(),
        bases: HashMap::new(),
    };
    let mut position = 0;
    while position < section.len() {
        let length = get(section, position, 4)? as usize;
        if length >= 0xffff_fff0 {
            return Err("64-bit DWARF lists are not supported".into());
        }
        let end = position + 4 + length;
        let count = get(section, position + 8, 4)? as usize;
        let table = position + 12;
        let data = table + 4 * count;
        if data > end || end > section.len() {
            return Err("truncated list table".into());
        }
        let start = out.section.len();
        out.section.extend_from_slice(&section[position..data]);
        let new_table = start + 12;
        out.bases.insert(table as u64, new_table as u64);
        let fallback = refs
            .lists
            .range(data as u64..end as u64)
            .next()
            .map(|(_, &context)| context);
        let mut cursor = data;
        let mut context = None;
        let mut base: Option<(u64, Option<u64>)> = None;
        while cursor < end {
            if context.is_none() {
                out.moved.insert(cursor as u64, out.section.len() as u64);
                context = refs.lists.get(&(cursor as u64)).copied().or(fallback);
                let unit = context.ok_or("list in a table no unit references")?;
                base = Some((unit.base, mapper.map(unit.base)));
            }
            let unit = context.unwrap();
            let width = unit.address_size as usize;
            let kind = section[cursor];
            cursor += 1;
            let mut entry = vec![kind];
            let (old_base, new_base) = base.unwrap();
            // Entry kinds shared by both tables, shifted by one in loclists
            // past offset_pair (loclists inserts default_location at 5).
            let kind = match (loc, kind) {
                (true, 5) => 100,
                (true, 6..=8) => kind - 1,
                _ => kind,
            };
            let mut bounded = true;
            match kind {
                0 => {
                    out.section.push(0);
                    context = None;
                    continue;
                }
                1 => {
                    let index = uleb(section, &mut cursor)?;
                    let old = addresses.code(unit, index, mapper)?;
                    base = Some((old, mapper.map(old)));
                    write_uleb(&mut entry, index);
                    bounded = false;
                }
                2 => {
                    let begin = uleb(section, &mut cursor)?;
                    let finish = uleb(section, &mut cursor)?;
                    let (a, b) = (
                        addresses.code(unit, begin, mapper)?,
                        addresses.code(unit, finish, mapper)?,
                    );
                    mapper.range(a, b)?;
                    write_uleb(&mut entry, begin);
                    write_uleb(&mut entry, finish);
                }
                3 => {
                    let index = uleb(section, &mut cursor)?;
                    let length = uleb(section, &mut cursor)?;
                    let begin = addresses.code(unit, index, mapper)?;
                    let length = match mapper.range(begin, begin + length)? {
                        Some((a, b)) => b - a,
                        None => length,
                    };
                    write_uleb(&mut entry, index);
                    write_uleb(&mut entry, length);
                }
                4 => {
                    let mut a = uleb(section, &mut cursor)?;
                    let mut b = uleb(section, &mut cursor)?;
                    if let Some((x, y)) = mapper.range(old_base + a, old_base + b)? {
                        let new_base =
                            new_base.ok_or("offset pair inside code with a base outside it")?;
                        (a, b) = (x - new_base, y - new_base);
                    }
                    write_uleb(&mut entry, a);
                    write_uleb(&mut entry, b);
                }
                5 => {
                    let address = get(section, cursor, width)?;
                    cursor += width;
                    let new = mapper.map(address);
                    base = Some((address, new));
                    entry.extend_from_slice(&new.unwrap_or(address).to_le_bytes()[..width]);
                    bounded = false;
                }
                6 => {
                    let a = get(section, cursor, width)?;
                    let b = get(section, cursor + width, width)?;
                    cursor += 2 * width;
                    let (a, b) = mapper.range(a, b)?.unwrap_or((a, b));
                    entry.extend_from_slice(&a.to_le_bytes()[..width]);
                    entry.extend_from_slice(&b.to_le_bytes()[..width]);
                }
                7 => {
                    let a = get(section, cursor, width)?;
                    cursor += width;
                    let length = uleb(section, &mut cursor)?;
                    let (a, length) = match mapper.range(a, a + length)? {
                        Some((x, y)) => (x, y - x),
                        None => (a, length),
                    };
                    entry.extend_from_slice(&a.to_le_bytes()[..width]);
                    write_uleb(&mut entry, length);
                }
                100 => {}
                other => return Err(format!("unknown list entry kind {other}")),
            }
            if loc && bounded {
                let length = uleb(section, &mut cursor)? as usize;
                write_uleb(&mut entry, length as u64);
                entry.extend_from_slice(
                    section
                        .get(cursor..cursor + length)
                        .ok_or("truncated location")?,
                );
                cursor += length;
            }
            out.section.extend_from_slice(&entry);
        }
        if context.is_some() {
            return Err("list runs past its table".into());
        }
        for index in 0..count {
            let old = table as u64 + get(section, table + 4 * index, 4)?;
            let new = *out.moved.get(&old).ok_or("offset table names no list")?;
            put(
                &mut out.section,
                new_table + 4 * index,
                4,
                new - new_table as u64,
            )?;
        }
        let length = (out.section.len() - start - 4) as u64;
        put(&mut out.section, start, 4, length)?;
        position = end;
    }
    Ok(out)
}

fn read_form(
    data: &[u8],
    position: &mut usize,
    form: DwForm,
    address_size: u8,
    version: u16,
) -> Result<Value, String> {
    match form {
        dw::DW_FORM_addr => {
            let value = get(data, *position, address_size as usize)?;
            *position += address_size as usize;
            Ok(Value::Address(value))
        }
        dw::DW_FORM_data1 | dw::DW_FORM_data2 | dw::DW_FORM_data4 | dw::DW_FORM_data8 => {
            let width = match form {
                dw::DW_FORM_data1 => 1,
                dw::DW_FORM_data2 => 2,
                dw::DW_FORM_data4 => 4,
                _ => 8,
            };
            let value = get(data, *position, width)?;
            *position += width;
            // In DWARF 3, data4 and data8 can also be section offsets.
            if version < 4 && width >= 4 {
                return Ok(Value::Other);
            }
            Ok(Value::Data(value, width))
        }
        dw::DW_FORM_sec_offset => {
            let value = get(data, *position, 4)?;
            *position += 4;
            Ok(Value::SecOffset(value))
        }
        dw::DW_FORM_flag | dw::DW_FORM_ref1 => skip(data, position, 1),
        dw::DW_FORM_ref2 => skip(data, position, 2),
        dw::DW_FORM_ref4
        | dw::DW_FORM_strp
        | dw::DW_FORM_GNU_ref_alt
        | dw::DW_FORM_GNU_strp_alt => skip(data, position, 4),
        dw::DW_FORM_ref_addr => skip(
            data,
            position,
            if version <= 2 {
                address_size as usize
            } else {
                4
            },
        ),
        dw::DW_FORM_ref8 | dw::DW_FORM_ref_sig8 => skip(data, position, 8),
        dw::DW_FORM_flag_present => Ok(Value::Other),
        dw::DW_FORM_udata | dw::DW_FORM_sdata | dw::DW_FORM_ref_udata => {
            uleb(data, position)?;
            Ok(Value::Other)
        }
        dw::DW_FORM_string => {
            let end = data[*position..]
                .iter()
                .position(|&byte| byte == 0)
                .ok_or("unterminated DWARF string")?;
            skip(data, position, end + 1)
        }
        dw::DW_FORM_block1 => {
            let length = get(data, *position, 1)? as usize;
            skip(data, position, 1 + length)
        }
        dw::DW_FORM_block2 => {
            let length = get(data, *position, 2)? as usize;
            skip(data, position, 2 + length)
        }
        dw::DW_FORM_block4 => {
            let length = get(data, *position, 4)? as usize;
            skip(data, position, 4 + length)
        }
        dw::DW_FORM_block | dw::DW_FORM_exprloc => {
            let length = uleb(data, position)? as usize;
            skip(data, position, length)
        }
        dw::DW_FORM_addrx | dw::DW_FORM_GNU_addr_index => {
            Ok(Value::AddressIndex(uleb(data, position)?))
        }
        dw::DW_FORM_addrx1 | dw::DW_FORM_addrx2 | dw::DW_FORM_addrx3 | dw::DW_FORM_addrx4 => {
            let width = match form {
                dw::DW_FORM_addrx1 => 1,
                dw::DW_FORM_addrx2 => 2,
                dw::DW_FORM_addrx3 => 3,
                _ => 4,
            };
            let value = get(data, *position, width)?;
            *position += width;
            Ok(Value::AddressIndex(value))
        }
        dw::DW_FORM_rnglistx | dw::DW_FORM_loclistx => Ok(Value::ListIndex(uleb(data, position)?)),
        dw::DW_FORM_strx | dw::DW_FORM_GNU_str_index => {
            uleb(data, position)?;
            Ok(Value::Other)
        }
        dw::DW_FORM_strx1 => skip(data, position, 1),
        dw::DW_FORM_strx2 => skip(data, position, 2),
        dw::DW_FORM_strx3 => skip(data, position, 3),
        dw::DW_FORM_strx4 | dw::DW_FORM_line_strp | dw::DW_FORM_ref_sup4 | dw::DW_FORM_strp_sup => {
            skip(data, position, 4)
        }
        dw::DW_FORM_ref_sup8 => skip(data, position, 8),
        dw::DW_FORM_data16 => skip(data, position, 16),
        dw::DW_FORM_implicit_const => Ok(Value::Other),
        dw::DW_FORM_indirect => {
            let form = DwForm(uleb(data, position)? as u16);
            read_form(data, position, form, address_size, version)
        }
        other => Err(format!("unsupported DWARF form {other}")),
    }
}

struct Lines {
    section: Vec<u8>,
    moved: HashMap<u64, u64>,
}

fn remap_lines(
    section: &[u8],
    programs: &BTreeMap<u64, u8>,
    mapper: &Mapper<'_>,
) -> Result<Lines, String> {
    let mut lines = Lines {
        section: Vec::with_capacity(section.len()),
        moved: HashMap::new(),
    };
    let mut position = 0;
    while position < section.len() {
        let length = get(section, position, 4)?;
        if length >= 0xffff_fff0 {
            return Err("64-bit DWARF line programs are not supported".into());
        }
        let end = position + 4 + length as usize;
        if end > section.len() {
            return Err("truncated line program".into());
        }
        lines
            .moved
            .insert(position as u64, lines.section.len() as u64);
        // A program no unit names still describes this module's code; read
        // it with the address size the units use.
        let address_size = programs
            .get(&(position as u64))
            .or_else(|| programs.values().next())
            .copied()
            .ok_or("line programs without a unit to give their address size")?;
        let program = remap_program(section, position, address_size, mapper)?;
        lines.section.extend_from_slice(&program);
        position = end;
    }
    Ok(lines)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Row {
    address: u64,
    file: u64,
    line: u64,
    column: u64,
    is_stmt: bool,
    basic_block: bool,
    end_sequence: bool,
    prologue_end: bool,
    epilogue_begin: bool,
    isa: u64,
    discriminator: u64,
}

fn remap_program(
    section: &[u8],
    offset: usize,
    address_size: u8,
    mapper: &Mapper<'_>,
) -> Result<Vec<u8>, String> {
    let show = |error: gimli::Error| format!("reading line program at {offset:#x}: {error}");
    let debug_line = gimli::DebugLine::new(section, LittleEndian);
    let program = debug_line
        .program(gimli::DebugLineOffset(offset), address_size, None, None)
        .map_err(show)?;
    let header = program.header();
    if header.minimum_instruction_length() != 1 || header.maximum_operations_per_instruction() != 1
    {
        return Err("line program with instruction length other than 1".into());
    }
    let mut instructions = header.instructions();
    while let Some(instruction) = instructions.next_instruction(header).map_err(show)? {
        match instruction {
            gimli::LineInstruction::DefineFile(_)
            | gimli::LineInstruction::UnknownExtended(..)
            | gimli::LineInstruction::UnknownStandardN(..) => {
                return Err(format!("unsupported line instruction at {offset:#x}"));
            }
            _ => {}
        }
    }
    let line_base = header.line_base() as i64;
    let line_range = header.line_range() as i64;
    let opcode_base = header.opcode_base() as i64;
    let default_is_stmt = header.default_is_stmt();
    let length = get(section, offset, 4)? as usize;
    let end = offset + 4 + length;
    let opcodes = end - header.raw_program_buf().len();
    let header_bytes = &section[offset..opcodes];

    let mut sequences: Vec<Vec<Row>> = vec![Vec::new()];
    let mut rows = program.rows();
    while let Some((_, row)) = rows.next_row().map_err(show)? {
        let row = Row {
            address: row.address(),
            file: row.file_index(),
            line: row.line().map(|line| line.get()).unwrap_or(0),
            column: match row.column() {
                gimli::ColumnType::LeftEdge => 0,
                gimli::ColumnType::Column(column) => column.get(),
            },
            is_stmt: row.is_stmt(),
            basic_block: row.basic_block(),
            end_sequence: row.end_sequence(),
            prologue_end: row.prologue_end(),
            epilogue_begin: row.epilogue_begin(),
            isa: row.isa(),
            discriminator: row.discriminator(),
        };
        sequences.last_mut().unwrap().push(row);
        if row.end_sequence {
            sequences.push(Vec::new());
        }
    }
    if !sequences.last().unwrap().is_empty() {
        return Err(format!(
            "line program at {offset:#x} ends inside a sequence"
        ));
    }
    sequences.pop();

    let mut out = Vec::with_capacity(section.len());
    out.extend_from_slice(header_bytes);
    for sequence in &mut sequences {
        let mapped: Vec<Option<u64>> = sequence.iter().map(|row| mapper.map(row.address)).collect();
        if mapped.iter().all(Option::is_some) {
            for (row, address) in sequence.iter_mut().zip(mapped) {
                row.address = address.unwrap();
            }
        } else if mapped.iter().any(Option::is_some) {
            return Err(format!(
                "line sequence at {offset:#x} crosses the end of the Code section"
            ));
        }
        let mut state = Row {
            address: 0,
            file: 1,
            line: 1,
            column: 0,
            is_stmt: default_is_stmt,
            basic_block: false,
            end_sequence: false,
            prologue_end: false,
            epilogue_begin: false,
            isa: 0,
            discriminator: 0,
        };
        for (index, row) in sequence.iter().enumerate() {
            if index == 0 {
                out.push(0);
                write_uleb(&mut out, 1 + address_size as u64);
                out.push(dw::DW_LNE_set_address.0);
                out.extend_from_slice(&row.address.to_le_bytes()[..address_size as usize]);
                state.address = row.address;
            }
            let advance = row.address.checked_sub(state.address).ok_or_else(|| {
                format!("line rows at {offset:#x} move backwards after remapping")
            })?;
            if row.end_sequence {
                if advance > 0 {
                    out.push(dw::DW_LNS_advance_pc.0);
                    write_uleb(&mut out, advance);
                }
                out.extend_from_slice(&[0, 1, dw::DW_LNE_end_sequence.0]);
                continue;
            }
            if row.file != state.file {
                out.push(dw::DW_LNS_set_file.0);
                write_uleb(&mut out, row.file);
            }
            if row.column != state.column {
                out.push(dw::DW_LNS_set_column.0);
                write_uleb(&mut out, row.column);
            }
            if row.is_stmt != state.is_stmt {
                out.push(dw::DW_LNS_negate_stmt.0);
            }
            if row.basic_block {
                out.push(dw::DW_LNS_set_basic_block.0);
            }
            if row.prologue_end {
                out.push(dw::DW_LNS_set_prologue_end.0);
            }
            if row.epilogue_begin {
                out.push(dw::DW_LNS_set_epilogue_begin.0);
            }
            if row.isa != state.isa {
                out.push(dw::DW_LNS_set_isa.0);
                write_uleb(&mut out, row.isa);
            }
            if row.discriminator != 0 {
                let mut operand = Vec::new();
                write_uleb(&mut operand, row.discriminator);
                out.push(0);
                write_uleb(&mut out, 1 + operand.len() as u64);
                out.push(dw::DW_LNE_set_discriminator.0);
                out.extend_from_slice(&operand);
            }
            let line_advance = row.line as i64 - state.line as i64;
            let special = (line_advance - line_base)
                .checked_add(line_range * advance as i64)
                .map(|value| value + opcode_base);
            match special {
                Some(opcode)
                    if line_advance >= line_base
                        && line_advance < line_base + line_range
                        && opcode <= 255 =>
                {
                    out.push(opcode as u8);
                }
                _ => {
                    if advance > 0 {
                        out.push(dw::DW_LNS_advance_pc.0);
                        write_uleb(&mut out, advance);
                    }
                    if line_advance != 0 {
                        out.push(dw::DW_LNS_advance_line.0);
                        write_sleb(&mut out, line_advance);
                    }
                    out.push(dw::DW_LNS_copy.0);
                }
            }
            state = Row {
                basic_block: false,
                prologue_end: false,
                epilogue_begin: false,
                discriminator: 0,
                ..*row
            };
        }
    }
    let length = (out.len() - 4) as u64;
    if length >= 0xffff_fff0 {
        return Err("line program too large".into());
    }
    out[..4].copy_from_slice(&(length as u32).to_le_bytes());
    Ok(out)
}

/// Patch `.debug_ranges` (`loc` false) or `.debug_loc` entries in place.
fn patch_lists(
    section: &[u8],
    lists: &BTreeMap<u64, (u64, u8)>,
    loc: bool,
    mapper: &Mapper<'_>,
) -> Result<Vec<u8>, String> {
    let mut out = section.to_vec();
    let mut done = HashSet::new();
    for (&offset, &(unit_base, address_size)) in lists {
        if !done.insert(offset) {
            continue;
        }
        let width = address_size as usize;
        let max = if width == 8 {
            u64::MAX
        } else {
            (1u64 << (8 * width)) - 1
        };
        let mut base = unit_base;
        let mut new_base = mapper.map(unit_base);
        let mut position = offset as usize;
        loop {
            let begin = get(section, position, width)?;
            let end = get(section, position + width, width)?;
            if begin == 0 && end == 0 {
                break;
            }
            if begin == max {
                base = end;
                new_base = mapper.map(end);
                if let Some(new) = new_base {
                    put(&mut out, position + width, width, new)?;
                }
                position += 2 * width;
                continue;
            }
            let absolute = (base.checked_add(begin), base.checked_add(end));
            if let (Some(begin_at), Some(end_at)) = absolute
                && let Some((new_begin, new_end)) = mapper.range(begin_at, end_at)?
            {
                let new_base = new_base.ok_or("list entry inside code with a base outside it")?;
                put(&mut out, position, width, new_begin - new_base)?;
                put(&mut out, position + width, width, new_end - new_base)?;
            }
            position += 2 * width;
            if loc {
                let length = get(section, position, 2)? as usize;
                position += 2 + length;
            }
        }
    }
    Ok(out)
}

fn patch_aranges(section: &[u8], mapper: &Mapper<'_>) -> Result<Vec<u8>, String> {
    let mut out = section.to_vec();
    let mut position = 0;
    while position < section.len() {
        let length = get(section, position, 4)? as usize;
        if length >= 0xffff_fff0 {
            return Err("64-bit .debug_aranges is not supported".into());
        }
        let end = position + 4 + length;
        let width = get(section, position + 10, 1)? as usize;
        let segment = get(section, position + 11, 1)?;
        if segment != 0 || width == 0 {
            return Err("unsupported .debug_aranges header".into());
        }
        let mut entry = position + 12;
        let tuple = 2 * width;
        entry = entry.div_ceil(tuple) * tuple;
        while entry + tuple <= end {
            let address = get(section, entry, width)?;
            let size = get(section, entry + width, width)?;
            if address == 0 && size == 0 {
                break;
            }
            if let Some((begin, finish)) = mapper.range(address, address + size)? {
                put(&mut out, entry, width, begin)?;
                put(&mut out, entry + width, width, finish - begin)?;
            }
            entry += tuple;
        }
        position = end;
    }
    Ok(out)
}

fn skip(data: &[u8], position: &mut usize, count: usize) -> Result<Value, String> {
    *position = position
        .checked_add(count)
        .filter(|&end| end <= data.len())
        .ok_or("truncated DWARF attribute")?;
    Ok(Value::Other)
}

fn get(data: &[u8], position: usize, width: usize) -> Result<u64, String> {
    let bytes = data
        .get(position..position + width)
        .ok_or("truncated DWARF data")?;
    let mut value = [0u8; 8];
    value[..width].copy_from_slice(bytes);
    Ok(u64::from_le_bytes(value))
}

fn put(data: &mut [u8], position: usize, width: usize, value: u64) -> Result<(), String> {
    if width < 8 && value >> (8 * width) != 0 {
        return Err(format!(
            "remapped DWARF value {value:#x} does not fit {width} bytes"
        ));
    }
    data[position..position + width].copy_from_slice(&value.to_le_bytes()[..width]);
    Ok(())
}

pub(crate) fn uleb(data: &[u8], position: &mut usize) -> Result<u64, String> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *data.get(*position).ok_or("truncated LEB128")?;
        *position += 1;
        if shift < 64 {
            value |= u64::from(byte & 0x7f) << shift;
        }
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
}

fn write_uleb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn write_sleb(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        let done = (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            return;
        }
    }
}
