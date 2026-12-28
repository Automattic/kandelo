//! Disk-backed fork closure and child-continuation sink fixed points.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use rusqlite::params;
use wasmparser::Operator;

use super::engine::FrozenSinkInterpreter;
use super::{
    ALL_TAGS, CallEffect, Environment, Evaluation, Injection, InterpreterLimits, Invocation,
    Options, PolicyLimits, PolicyPlan, Program, SinkInterpreter, State, SummaryLimits, Tags, Value,
    evaluate, join_value,
};
use crate::{
    sink::SinkPolicy,
    streaming::{FunctionIr, HandlerKind, ProgramPoint, ReachingPlan, RegionId, RegionKind},
};

const EXT: u32 = u32::MAX - 1;
const PROBE: Tags = 1 << 62;
/// Ordinary runs kept for one function while its handlers are checked.
const CATCHER_RUN_BYTES: usize = 16 * 1024 * 1024;
/// Ordinary runs kept while children are planned.
const CHILD_RUN_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct SinkLimits {
    pub policy: PolicyLimits,
    pub interpreter: InterpreterLimits,
    pub summaries: SummaryLimits,
    pub metadata_bytes: usize,
    pub work: crate::limits::Work,
    pub evaluations_per_function: usize,
}

impl Default for SinkLimits {
    fn default() -> Self {
        Self {
            policy: PolicyLimits::default(),
            interpreter: InterpreterLimits::default(),
            summaries: SummaryLimits::default(),
            metadata_bytes: 128 * 1024 * 1024,
            work: crate::limits::TOTAL_WORK,
            evaluations_per_function: 50,
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct NativeSinkPlan {
    pub activations: BTreeSet<u32>,
    pub control_reachable: BTreeSet<u32>,
    pub boundaries: BTreeSet<u32>,
    pub fork_returning: BTreeSet<u32>,
    pub required_signal_gates: BTreeSet<u32>,
}

/// A main-module kernel_fork sink plan over exact original bytes. None means
/// that sink refinement is unavailable; the caller must keep its conservative
/// closure. Legacy import
/// normalization and production runtime/continuation emission are separate.
pub fn plan_sinks(
    program: &mut Program<'_, '_>,
    seed: u32,
    today: &ReachingPlan,
    policy: SinkPolicy,
    limits: SinkLimits,
) -> Result<Option<NativeSinkPlan>> {
    let scan = program.original_scan();
    let source = scan
        .functions
        .get(seed as usize)
        .context("unknown native sink seed")?;
    if !source
        .import
        .as_ref()
        .is_some_and(|(module, name)| module == "kernel" && name == "kernel_fork")
    {
        return Ok(None);
    }
    if scan
        .functions
        .iter()
        .filter_map(|f| f.import.as_ref())
        .any(|(_, name)| matches!(name.as_str(), "__wasm_dlopen" | "__wasm_longjmp"))
    {
        return Ok(None);
    }
    if program.dynamic_linking && !program.store.calls_ready.get() {
        return Ok(None);
    }
    let n = scan.functions.len();
    ensure!(
        n <= limits.metadata_bytes / 192,
        "native sink plan exceeds resident metadata budget"
    );
    let progress = crate::progress::Progress::new("sinks");
    progress.note(format_args!("policy"));
    let plan = PolicyPlan::build(program, policy, limits.policy)?;
    if !plan.supports_tag_masks() {
        return Ok(None);
    }
    let mut engine = SinkInterpreter::new(&plan, limits.interpreter)?;
    progress.note(format_args!("normal summaries"));
    let summaries = engine.normal_summaries(SummaryLimits {
        work: limits.summaries.work.min(limits.work),
        ..limits.summaries
    })?;
    if !summaries.unsupported.is_empty() {
        return Ok(None);
    }
    let work = summaries.work_steps;
    let evaluations = summaries.evaluations;
    let engine = engine.freeze(summaries.functions)?;
    let mut planner = Planner {
        plan: &plan,
        engine,
        limits,
        work,
        evaluations,
        max_evaluations: n
            .max(1)
            .checked_mul(limits.evaluations_per_function)
            .context("sink evaluation budget overflow")?,
        seed,
        n,
        reaching: vec![false; n + 1],
        below: vec![0; n + 1],
        above: vec![0; n + 1],
        via_side: vec![false; n + 1],
        vfork: vec![false; n],
        longjmp: plan.longjmp_buffer_bits(),
    };
    progress.note(format_args!("targets"));
    if !planner.targets()? {
        return Ok(None);
    }
    progress.note(format_args!("closure"));
    planner.closure()?;
    progress.note(format_args!("vforks"));
    planner.vforks()?;
    progress.note(format_args!("catchers"));
    planner.catchers()?;
    progress.note(format_args!("children"));
    let result = planner.children(today)?;
    progress.note(format_args!("complete"));
    Ok(Some(result))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct Child {
    returned: Option<Value>,
    thrown: Tags,
}

/// States an ordinary run of a function reaches after chosen instructions.
/// WHY: a child's run starts from them, and the fixed points below run each
/// function several times with different injections.
struct NormalRun {
    /// Newly escaped frames change how calls are specialized.
    generation: usize,
    points: BTreeSet<usize>,
    states: BTreeMap<usize, State>,
}

impl NormalRun {
    fn bytes(&self) -> usize {
        let states = self.states.values().map(|state| {
            let values = state.locals.len() + state.stack.len() + 2 * state.memory.len();
            256 + values * size_of::<Value>()
        });
        256 + self.points.len() * 16 + states.sum::<usize>()
    }
}

struct NormalRuns {
    functions: BTreeMap<u32, NormalRun>,
    bytes: usize,
    limit: usize,
}

impl NormalRuns {
    fn new(limit: usize) -> Self {
        Self {
            functions: BTreeMap::new(),
            bytes: 0,
            limit,
        }
    }

    fn take(&mut self, function: u32) -> Option<NormalRun> {
        let run = self.functions.remove(&function)?;
        self.bytes -= run.bytes();
        Some(run)
    }

    /// WHY: the work list goes round the functions, so dropping old runs for
    /// new ones would drop each just before its next use. Keep those that fit.
    fn put(&mut self, function: u32, run: NormalRun) {
        let bytes = run.bytes();
        if bytes <= self.limit.saturating_sub(self.bytes) {
            self.bytes += bytes;
            self.functions.insert(function, run);
        }
    }
}

struct Planner<'p, 's, 'a> {
    plan: &'p PolicyPlan<'p, 's, 'a>,
    engine: FrozenSinkInterpreter<'p, 's, 'a>,
    limits: SinkLimits,
    work: crate::limits::Work,
    evaluations: usize,
    max_evaluations: usize,
    seed: u32,
    n: usize,
    reaching: Vec<bool>,
    below: Vec<Tags>,
    above: Vec<Tags>,
    via_side: Vec<bool>,
    vfork: Vec<bool>,
    longjmp: Tags,
}

impl<'a> Planner<'_, '_, 'a> {
    fn ix(&self, function: u32) -> usize {
        if function == EXT {
            self.n
        } else {
            function as usize
        }
    }
    fn remaining(&mut self) -> Result<crate::limits::Work> {
        ensure!(
            self.evaluations < self.max_evaluations,
            "native sink plan exceeds evaluation budget"
        );
        self.evaluations += 1;
        self.limits
            .work
            .checked_sub(self.work)
            .context("native sink plan exceeds work budget")
    }
    fn charged(&mut self, result: &Evaluation) -> Result<()> {
        self.work = self
            .work
            .checked_add(result.work_steps)
            .context("native sink work overflow")?;
        ensure!(
            self.work <= self.limits.work,
            "native sink plan exceeds work budget"
        );
        Ok(())
    }
    fn normal(
        &mut self,
        body: &FunctionIr<'a>,
        states: Option<&BTreeSet<usize>>,
        disabled: bool,
    ) -> Result<Evaluation> {
        let work = self.remaining()?;
        let result = self.engine.evaluate_stable(
            body,
            Options {
                record_states: states,
                disable_frame_tracking: disabled,
                ..Default::default()
            },
            true,
            work,
        )?;
        self.charged(&result)?;
        Ok(result)
    }
    fn child(
        &mut self,
        body: &FunctionIr<'a>,
        injections: &BTreeMap<usize, Injection>,
        points: &BTreeSet<usize>,
        runs: &mut NormalRuns,
    ) -> Result<Evaluation> {
        let function = body.function;
        loop {
            let generation = self.engine.escape_generation();
            let known = runs
                .take(function)
                .filter(|run| run.generation == generation && points.is_subset(&run.points));
            let normal = if let Some(run) = known {
                run
            } else {
                let disabled = self.engine.frame_escaped()[function as usize];
                let normal = self.normal(body, Some(points), disabled)?;
                if normal.unsupported {
                    return Ok(normal);
                }
                NormalRun {
                    generation: self.engine.escape_generation(),
                    points: points.clone(),
                    states: normal.states,
                }
            };
            let disabled = self.engine.frame_escaped()[function as usize];
            let work = self.remaining()?;
            let result = self.engine.evaluate(
                body,
                Options {
                    child: true,
                    injections: Some(injections),
                    normal_states: Some(&normal.states),
                    disable_frame_tracking: disabled,
                    ..Default::default()
                },
                true,
                work,
            )?;
            self.charged(&result)?;
            if result.frame_escaped && !disabled {
                continue;
            }
            runs.put(function, normal);
            return Ok(result);
        }
    }
    fn indices(&self, sql: &str, parameters: impl rusqlite::Params) -> Result<Vec<u32>> {
        let store = self.plan.original_program().store;
        store.charge_work(1)?;
        let mut query = store.db.prepare_cached(sql)?;
        let mut rows = query.query(parameters)?;
        let mut output = Vec::new();
        while let Some(row) = rows.next()? {
            ensure!(
                output.len() < self.limits.metadata_bytes / 8,
                "sink dependency group exceeds resident budget"
            );
            output.push(row.get(0)?);
        }
        Ok(output)
    }
    fn callers(&self, function: u32) -> Result<Vec<u32>> {
        self.indices(
            "SELECT DISTINCT caller FROM sink_rdep WHERE callee=? ORDER BY caller",
            [function],
        )
    }
    fn callees(&self, function: u32) -> Result<Vec<u32>> {
        self.indices(
            "SELECT DISTINCT callee FROM sink_rdep WHERE caller=? ORDER BY callee",
            [function],
        )
    }

    fn targets(&mut self) -> Result<bool> {
        let progress = crate::progress::Progress::new("sink targets");
        let plan = self.plan;
        let program = plan.original_program();
        let store = program.store;
        store.db.execute_batch(include_str!("planner.sql"))?;
        // WHY: no consumer reads the target tables until this phase returns.
        // Batch writes across bodies; dirty pages can still spill to disk.
        let transaction = store.write_batch()?;
        let mut provider = program
            .original_scan()
            .body_provider(self.limits.interpreter.ir);
        for function in 0..self.n as u32 {
            if function % 10_000 == 0 {
                progress.note(format_args!("function {function}"));
            }
            if program.functions[function as usize].imported {
                continue;
            }
            let body = provider.load(function)?;
            if program.original_scan().functions[function as usize]
                .name
                .as_deref()
                == Some("__wasm_longjmp")
            {
                for instruction in &body.instructions {
                    if let Operator::Throw { tag_index } = instruction.operation {
                        self.longjmp |= 1u64 << tag_index.min(63);
                    }
                }
            }
            let work = self.remaining()?;
            let result = self.engine.evaluate_stable(
                &body,
                Options {
                    record_targets: true,
                    ..Default::default()
                },
                true,
                work,
            )?;
            self.charged(&result)?;
            if result.unsupported {
                return Ok(false);
            }
            // The evaluator has already shared equal lists. Resolve each one
            // once per body instead of reading its database members per site.
            let mut groups = BTreeMap::new();
            for (instruction, targets) in result.targets {
                let source = &body.instructions[instruction];
                let tail = matches!(
                    source.operation,
                    Operator::ReturnCall { .. }
                        | Operator::ReturnCallIndirect { .. }
                        | Operator::ReturnCallRef { .. }
                );
                let point = i64::try_from(source.point.offset)?;
                let group = match groups.entry(targets) {
                    std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let group = super::target_groups::intern(store, entry.key())?;
                        entry.insert(group);
                        group
                    }
                };
                store.execute(
                    "INSERT INTO sink_site VALUES(?,?,?,?,?)",
                    params![function, point, instruction as u32, tail, group],
                )?;
                store.execute(
                    "INSERT OR IGNORE INTO sink_caller_group VALUES(?,?)",
                    params![function, group],
                )?;
            }
        }
        transaction.commit()?;
        Ok(true)
    }
    fn closure(&mut self) -> Result<()> {
        let store = self.plan.original_program().store;
        // WHY: a call site can name EXT because external code returns to it
        // normally. EXT is a fork path only when that code may also return
        // through a fork child; otherwise it neither reaches the seed nor
        // makes its callers return in the child.
        let external = self
            .plan
            .original_program()
            .external_may_fork_return()
            .then_some(EXT);
        super::target_groups::reaching(store, self.seed, external)?;
        for f in self.indices("SELECT function FROM sink_reaching ORDER BY function", [])? {
            let i = self.ix(f);
            self.reaching[i] = true;
        }
        let mut queue = VecDeque::from_iter(external);
        while let Some(g) = queue.pop_front() {
            for f in self.callers(g)? {
                let i = self.ix(f);
                if !self.via_side[i] {
                    self.via_side[i] = true;
                    queue.push_back(f);
                }
            }
        }
        Ok(())
    }
    fn vforks(&mut self) -> Result<()> {
        let plan = self.plan;
        let program = plan.original_program();
        let mut provider = program
            .original_scan()
            .body_provider(self.limits.interpreter.ir);
        for function in program.direct_callers(self.seed)? {
            let body = provider.load(function)?;
            let mut disabled = false;
            let modes = loop {
                let work = self.remaining()?;
                let mut env = Modes {
                    plan,
                    seed: self.seed,
                    values: BTreeSet::new(),
                    limit: self.limits.interpreter.evaluation.call_targets,
                };
                let result = evaluate(
                    program.original_scan(),
                    &body,
                    &mut env,
                    Options {
                        disable_frame_tracking: disabled,
                        ..Default::default()
                    },
                    super::Limits {
                        work: self.limits.interpreter.evaluation.work.min(work),
                        ..self.limits.interpreter.evaluation
                    },
                )?;
                self.charged(&result)?;
                if result.frame_escaped && !disabled {
                    disabled = true;
                    continue;
                }
                if result.unsupported {
                    break BTreeSet::new();
                }
                break env.values;
            };
            self.vfork[function as usize] =
                !modes.is_empty() && modes.iter().all(|v| *v == Value::Constant(1));
        }
        Ok(())
    }
    fn catchers(&mut self) -> Result<()> {
        let plan = self.plan;
        let program = plan.original_program();
        let mut provider = program
            .original_scan()
            .body_provider(self.limits.interpreter.ir);
        let mut catches = vec![0u64; self.n + 1];
        for function in 0..self.n as u32 {
            // Only a function that can reach the fork catches what a fork
            // child throws, and evaluating each handler takes long.
            if program.functions[function as usize].imported || !self.reaching[function as usize] {
                continue;
            }
            let body = provider.load(function)?;
            let mut bits = 0;
            let mut landings = Vec::new();
            for region in &body.regions {
                if region.kind == RegionKind::LegacyTry {
                    bits = ALL_TAGS;
                }
                if region.kind != RegionKind::TryTable {
                    continue;
                }
                for handler in &region.handlers {
                    let payload_len = handler.tag.map_or(0, |tag| {
                        let types = program.original_scan().types.as_ref();
                        types
                            .get(types.tag_at(tag))
                            .unwrap()
                            .composite_type
                            .unwrap_func()
                            .params()
                            .len()
                    });
                    let reference = matches!(
                        handler.kind,
                        HandlerKind::CatchRef | HandlerKind::CatchAllRef
                    );
                    let caught = handler
                        .tag
                        .map_or(ALL_TAGS & !PROBE & !self.longjmp, |tag| {
                            plan.catch_bits(function, tag)
                        });
                    let target = &body.regions[handler.target.unwrap().0];
                    if target.kind != RegionKind::Block || payload_len + usize::from(reference) > 4
                    {
                        bits |= caught;
                        continue;
                    }
                    if next_terminates(program, &body, handler.target.unwrap()) {
                        continue;
                    }
                    let mut payload = vec![Value::Unknown; payload_len];
                    if reference {
                        payload.push(Value::Exception(PROBE));
                    }
                    let key = target.opener.unwrap();
                    landings.push((key, payload, caught));
                }
            }
            // One ordinary run serves every handler of the function.
            let points = landings.iter().map(|(key, ..)| *key).collect();
            let mut runs = NormalRuns::new(CATCHER_RUN_BYTES);
            for (key, payload, caught) in landings {
                if caught & !bits & !PROBE == 0 {
                    continue;
                }
                let injections = BTreeMap::from([(
                    key,
                    Injection {
                        returned: None,
                        thrown: 0,
                        payload: Some(payload),
                    },
                )]);
                let result = self.child(&body, &injections, &points, &mut runs)?;
                if result.unsupported || result.returned.is_some() || result.thrown & PROBE == 0 {
                    bits |= caught;
                }
            }
            catches[function as usize] = bits & !PROBE;
        }
        let mut queue = VecDeque::new();
        let mut queued = vec![false; self.n + 1];
        for f in 0..self.n {
            if self.reaching[f] && catches[f] != 0 {
                self.below[f] = catches[f];
                queue.push_back(f as u32);
                queued[f] = true;
            }
        }
        while let Some(g) = queue.pop_front() {
            let i = self.ix(g);
            queued[i] = false;
            for h in self.callees(g)? {
                let j = self.ix(h);
                let next = self.below[j] | self.below[i];
                if next != self.below[j] {
                    self.below[j] = next;
                    if !queued[j] {
                        queued[j] = true;
                        queue.push_back(h);
                    }
                }
            }
        }
        for g in 0..=self.n {
            let function = if g == self.n { EXT } else { g as u32 };
            for caller in self.callers(function)? {
                self.above[g] |= self.below[caller as usize];
            }
        }
        Ok(())
    }
    fn closed(&self, child: &Child, function: u32) -> bool {
        child.returned.is_none()
            && (child.thrown == 0 || self.above[self.ix(function)] & child.thrown == 0)
    }

    fn children(&mut self, today: &ReachingPlan) -> Result<NativeSinkPlan> {
        let plan = self.plan;
        let program = plan.original_program();
        let store = program.store;
        let mut child = vec![None; self.n + 1];
        child[self.seed as usize] = Some(Child {
            returned: Some(Value::Constant(0)),
            thrown: 0,
        });
        if self.reaching[self.n] {
            child[self.n] = Some(Child {
                returned: Some(Value::Unknown),
                thrown: ALL_TAGS,
            });
        }
        let mut queue = VecDeque::new();
        let mut queued = vec![false; self.n];
        for root in std::iter::once(self.seed).chain(self.reaching[self.n].then_some(EXT)) {
            for f in self.callers(root)? {
                if !queued[f as usize] {
                    queued[f as usize] = true;
                    queue.push_back(f);
                }
            }
        }
        let mut provider = program
            .original_scan()
            .body_provider(self.limits.interpreter.ir);
        // The reaching relation stays fixed during this phase. Large groups
        // can be shared by thousands of callers, so keep their ordered rows
        // within the planner's remaining resident budget.
        let cache_budget = (self.limits.metadata_bytes - self.n * 192).min(4 * 1024 * 1024);
        let effect_limit = cache_budget / 256;
        let mut target_budget = cache_budget / 2;
        let mut target_groups = BTreeMap::<i64, Vec<u32>>::new();
        let mut runs = NormalRuns::new(CHILD_RUN_BYTES);
        while let Some(function) = queue.pop_front() {
            queued[function as usize] = false;
            let mut injections = BTreeMap::new();
            let mut needed = false;
            // Child results stay fixed while evaluating this caller.
            // Many instructions share a target group and the same child effect.
            let mut effects = BTreeMap::new();
            store.charge_work(1)?;
            let mut query = store.db.prepare_cached(
                "SELECT instruction,group_id FROM sink_site WHERE caller=? ORDER BY point",
            )?;
            let mut members = store.db.prepare_cached(
                "SELECT m.target FROM sink_target_member m
                 JOIN sink_reaching r ON r.function=m.target
                 WHERE m.group_id=? ORDER BY m.target",
            )?;
            let mut rows = query.query([function])?;
            let mut targets = Vec::new();
            // Its other calls may gain injections in a later run.
            let mut points = BTreeSet::new();
            while let Some(row) = rows.next()? {
                let instruction: usize = row.get(0)?;
                points.insert(instruction);
                let group: i64 = row.get(1)?;
                let (effect, vfork) = if let Some(&effect) = effects.get(&group) {
                    effect
                } else {
                    store.charge_work(1)?;
                    let effect = if let Some(targets) = target_groups.get(&group) {
                        self.child_effect(function, targets, &child)
                    } else {
                        targets.clear();
                        let mut members = members.query([group])?;
                        while let Some(member) = members.next()? {
                            ensure!(
                                targets.len() < self.limits.interpreter.evaluation.call_targets,
                                "child target group exceeds budget"
                            );
                            targets.push(member.get(0)?);
                        }
                        let effect = self.child_effect(function, &targets, &child);
                        let bytes = targets.capacity() * size_of::<u32>() + 192;
                        if targets.len() >= 32 && bytes <= target_budget {
                            target_groups.insert(group, std::mem::take(&mut targets));
                            target_budget -= bytes;
                        }
                        effect
                    };
                    if effects.len() < effect_limit {
                        effects.insert(group, effect);
                    }
                    effect
                };
                needed |= vfork;
                if effect.returned.is_some() || effect.thrown != 0 {
                    ensure!(
                        injections.len() < self.limits.interpreter.evaluation.call_targets,
                        "child injection count exceeds budget"
                    );
                    injections.insert(
                        instruction,
                        Injection {
                            returned: effect.returned,
                            thrown: effect.thrown,
                            payload: None,
                        },
                    );
                }
            }
            drop(rows);
            drop(query);
            drop(members);
            let mut result = if injections.is_empty() {
                if !needed {
                    continue;
                }
                Child::default()
            } else {
                let body = provider.load(function)?;
                let output = self.child(&body, &injections, &points, &mut runs)?;
                if output.unsupported {
                    Child {
                        returned: Some(Value::Unknown),
                        thrown: ALL_TAGS,
                    }
                } else {
                    Child {
                        returned: output.returned,
                        thrown: output.thrown,
                    }
                }
            };
            if self.via_side[function as usize] {
                result.returned = Some(Value::Unknown);
            }
            let old = child[function as usize];
            let previous = old.unwrap_or_default();
            let next = Child {
                returned: match (previous.returned, result.returned) {
                    (None, x) | (x, None) => x,
                    (Some(a), Some(b)) => Some(join_value(a, b)),
                },
                thrown: previous.thrown | result.thrown,
            };
            if old != Some(next) {
                child[function as usize] = Some(next);
                for caller in self.callers(function)? {
                    if !queued[caller as usize] {
                        queued[caller as usize] = true;
                        queue.push_back(caller);
                    }
                }
            }
        }
        let mut keep: BTreeSet<_> = child
            .iter()
            .enumerate()
            .filter_map(|(f, c)| (f < self.n && c.is_some()).then_some(f as u32))
            .collect();
        keep.insert(self.seed);
        let handler = program.functions.iter().enumerate().any(|(f, info)| {
            info.escaping && plan.handler_signature(info.signature) && child[f].is_some()
        });
        let gates: BTreeSet<_> = if handler {
            plan.required_signal_gates().collect()
        } else {
            BTreeSet::new()
        };
        keep.extend(gates.iter().copied());
        let mut output = NativeSinkPlan {
            activations: today.activations.intersection(&keep).copied().collect(),
            control_reachable: today
                .control_reachable
                .intersection(&keep)
                .copied()
                .collect(),
            required_signal_gates: gates,
            ..Default::default()
        };
        for (f, c) in child[..self.n].iter().enumerate() {
            if f == self.seed as usize {
                continue;
            }
            if let Some(c) = c {
                if self.closed(c, f as u32) {
                    if output.activations.contains(&(f as u32)) {
                        output.boundaries.insert(f as u32);
                    }
                } else {
                    output.fork_returning.insert(f as u32);
                }
            }
        }
        Ok(output)
    }
    fn child_effect(
        &self,
        function: u32,
        targets: &[u32],
        child: &[Option<Child>],
    ) -> (Child, bool) {
        let mut returned = None;
        let mut thrown = 0;
        let mut vfork = false;
        for &target in targets {
            if target != EXT && self.vfork[target as usize] {
                vfork = true;
                continue;
            }
            if let Some(c) = child[self.ix(target)] {
                if !self.closed(&c, target) {
                    if let Some(value) = c.returned {
                        // Parameters and frame-relative addresses belong to
                        // the callee. Never reinterpret them as caller locals.
                        let value = if matches!(value, Value::Parameter(_) | Value::StackAddress(_))
                        {
                            Value::Unknown
                        } else {
                            value
                        };
                        returned = Some(returned.map_or(value, |old| join_value(old, value)));
                    }
                    thrown |= c.thrown;
                }
            }
        }
        thrown = self
            .plan
            .remap_longjmp(function, targets, targets.contains(&EXT), thrown);
        (Child { returned, thrown }, vfork)
    }
}

struct Modes<'p, 's, 'a> {
    plan: &'p PolicyPlan<'p, 's, 'a>,
    seed: u32,
    values: BTreeSet<Value>,
    limit: usize,
}
impl Environment for Modes<'_, '_, '_> {
    fn call(
        &mut self,
        point: ProgramPoint,
        invocation: Invocation,
        selector: Value,
        arguments: &[Value],
        tail: bool,
    ) -> Result<CallEffect> {
        let selected = self.plan.resolve(point, invocation, selector, tail)?;
        if selected.external || selected.functions.contains(&self.seed) {
            let value = if selected.external {
                Value::Unknown
            } else {
                arguments.first().copied().unwrap_or(Value::Unknown)
            };
            if !self.values.contains(&value) {
                ensure!(
                    self.values.len() < self.limit,
                    "vfork argument values exceed budget"
                );
                self.values.insert(value);
            }
        }
        Ok(CallEffect {
            returned: (!selected.cut).then_some(Value::Unknown),
            thrown: if selected.cut { 0 } else { ALL_TAGS },
            targets: Arc::default(),
            external: false,
        })
    }
    fn global_constant(&self, index: u32) -> Option<i64> {
        self.plan.original_program().global_constants[index as usize]
    }
    fn stack_pointer_global(&self) -> Option<u32> {
        self.plan.original_program().stack_pointer_global
    }
}

fn next_terminates(program: &Program<'_, '_>, body: &FunctionIr<'_>, label: RegionId) -> bool {
    let region = &body.regions[label.0];
    let end = region
        .parent
        .map_or(body.instructions.len(), |p| body.regions[p.0].end);
    for i in region.end + 1..end {
        match body.instructions[i].operation {
            Operator::Nop => {}
            Operator::LocalGet { .. }
            | Operator::LocalSet { .. }
            | Operator::LocalTee { .. }
            | Operator::GlobalGet { .. }
            | Operator::GlobalSet { .. }
            | Operator::I32Const { .. }
            | Operator::I64Const { .. }
            | Operator::F32Const { .. }
            | Operator::F64Const { .. }
            | Operator::V128Const { .. }
            | Operator::Drop => {}
            Operator::Call { function_index } => {
                return program.original_scan().functions[function_index as usize]
                    .name
                    .as_deref()
                    .is_some_and(|name| {
                        name.contains("terminate") || name == "abort" || name.starts_with("abort(")
                    });
            }
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_run_store_keeps_the_runs_it_has() {
        let run = || NormalRun {
            generation: 0,
            points: BTreeSet::from([1]),
            states: BTreeMap::new(),
        };
        let mut runs = NormalRuns::new(2 * run().bytes());
        for function in 0..3 {
            runs.put(function, run());
        }
        assert!(runs.take(2).is_none());
        assert!(runs.take(0).is_some());
        runs.put(2, run());
        assert!(runs.take(1).is_some());
        assert!(runs.take(2).is_some());
        assert_eq!(runs.bytes, 0);
    }
}
