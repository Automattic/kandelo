//! The files of `/proc` about the whole computer: `stat`, `meminfo`, `loadavg`,
//! `uptime` and `cpuinfo`.
//!
//! WHY: `ps`, `free`, `top`, `uptime` and `vmstat` from procps read them. POSIX
//! has no interface for these figures, and every system has its own: macOS and
//! the BSDs answer `sysctl`, Linux has these files. libuv, and so Node's
//! `os.cpus()`, counts processors in `stat` and wants their models from
//! `cpuinfo`.
//!
//! They say what `sysinfo` and `times` say. A host that knows the memory and
//! load of the computer under Kandelo tells them (`HostIO::host_computer_usage`).
//! Otherwise the kernel has its own: the memory that programs may have
//! together, and a load worked out from their CPU time.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::IoBuffer;
use crate::cpu_time::{self, CpuTime};
use crate::process::{HostIO, Process, ProcessState};
use crate::syscalls::{ComputerUsage, online_cpus};
use wasm_posix_shared::Errno;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComputerFile {
    Stat,
    Meminfo,
    Loadavg,
    Uptime,
    Cpuinfo,
}

impl ComputerFile {
    pub const ALL: [(&'static [u8], ComputerFile); 5] = [
        (b"stat", ComputerFile::Stat),
        (b"meminfo", ComputerFile::Meminfo),
        (b"loadavg", ComputerFile::Loadavg),
        (b"uptime", ComputerFile::Uptime),
        (b"cpuinfo", ComputerFile::Cpuinfo),
    ];

    pub fn named(name: &[u8]) -> Option<ComputerFile> {
        Self::ALL.iter().find(|(known, _)| *known == name).map(|(_, file)| *file)
    }
}

const NS_PER_SEC: u64 = 1_000_000_000;
/// The files count CPU time in the ticks of `sysconf(_SC_CLK_TCK)`.
const NS_PER_TICK: u64 = NS_PER_SEC / 100;

pub(crate) fn ticks(ns: u64) -> u64 {
    ns / NS_PER_TICK
}

/// What the kernel knows of the computer at one moment.
pub(crate) struct Computer {
    pub usage: ComputerUsage,
    pub uptime_ns: u64,
    /// When it booted, in seconds of `CLOCK_REALTIME`.
    booted: u64,
    cpus: u32,
    cpu: CpuTime,
    idle_ns: u64,
    /// Processes and their other threads.
    pub tasks: usize,
    /// Tasks that are not waiting.
    running: usize,
    /// The newest process or thread ID, and how many there have been.
    last_task: u32,
    started: u32,
}

impl Computer {
    /// `reader` is the process whose record the caller has borrowed.
    pub fn read(reader: Option<&Process>, host: &mut dyn HostIO) -> Result<Computer, Errno> {
        let usage = host.host_computer_usage()?;
        let now = cpu_time::now_ns(host).ok_or(Errno::EIO)?;
        let uptime_ns = crate::kmsg::uptime_at(now);
        let (realtime, _) = host.host_clock_gettime(wasm_posix_shared::clock::CLOCK_REALTIME)?;
        let table = crate::process_table::global_table();
        let mut computer = Computer {
            usage: ComputerUsage::default(), uptime_ns, cpus: online_cpus(), cpu: table.gone_cpu(),
            booted: (realtime.max(0) as u64).saturating_sub(uptime_ns / NS_PER_SEC),
            idle_ns: 0, tasks: 0, running: 0, last_task: table.last_task_id(), started: table.tasks_started(),
        };
        for pid in table.procfs_pids()?.as_slice() {
            let process = match reader {
                Some(reader) if reader.pid == *pid => reader,
                _ => table.get(*pid).ok_or(Errno::EIO)?,
            };
            computer.cpu = computer.cpu.saturating_add(cpu_time::process_cpu_at(process, now));
            computer.tasks += 1 + process.threads.len();
            if !matches!(process.state, ProcessState::Exited | ProcessState::Limbo) {
                computer.running += process.cpu.running();
            }
        }
        let busy_ns = computer.cpu.total_ns();
        computer.idle_ns = IDLE.at(uptime_ns, busy_ns, computer.cpus);
        computer.usage = usage.unwrap_or_else(|| {
            let (total, used) = table.program_memory_pages().unwrap_or((0, 0));
            ComputerUsage {
                total_ram: total * PAGE_BYTES,
                free_ram: total.saturating_sub(used) * PAGE_BYTES,
                loads: LOAD.at(uptime_ns, busy_ns),
            }
        });
        Ok(computer)
    }
}

const PAGE_BYTES: u64 = 65536;

/// The content of `file`, which `proc` reads.
pub(crate) fn render(
    file: ComputerFile, proc: &Process, host: Option<&mut dyn HostIO>,
) -> Result<IoBuffer<u8>, Errno> {
    let computer = Computer::read(Some(proc), host.ok_or(Errno::EIO)?)?;
    match file {
        ComputerFile::Stat => stat(&computer),
        ComputerFile::Meminfo => meminfo(&computer.usage),
        ComputerFile::Loadavg => loadavg(&computer),
        ComputerFile::Uptime => uptime(&computer),
        ComputerFile::Cpuinfo => cpuinfo(computer.cpus),
    }
}

/// How long the processors had nothing to do, all together.
///
/// WHY it is kept from one reading to the next: a thread's CPU time is an upper
/// bound (`cpu_time`), so that of many busy threads grows faster than the
/// processors' time. Taken as the difference since the computer booted, idle
/// time would then stand still until the clock caught up, and a computer at rest
/// would look busy long after a build. Between two readings the difference is
/// never less than nothing.
struct Idle {
    uptime_ns: AtomicU64,
    busy_ns: AtomicU64,
    idle_ns: AtomicU64,
}

static IDLE: Idle = Idle::new();

impl Idle {
    const fn new() -> Self {
        Self { uptime_ns: AtomicU64::new(0), busy_ns: AtomicU64::new(0), idle_ns: AtomicU64::new(0) }
    }

    fn at(&self, uptime_ns: u64, busy_ns: u64, cpus: u32) -> u64 {
        let time = uptime_ns.saturating_sub(self.uptime_ns.swap(uptime_ns, Relaxed));
        let busy = busy_ns.saturating_sub(self.busy_ns.swap(busy_ns, Relaxed));
        let idle = time.saturating_mul(u64::from(cpus)).saturating_sub(busy);
        self.idle_ns.fetch_add(idle, Relaxed) + idle
    }
}

/// The load averages of a computer whose host does not know them: how many
/// threads ran at once, on average, where what is 1, 5 or 15 minutes old counts
/// `1/e`.
///
/// Every system counts running threads every few seconds for this. The kernel
/// has no reason to wake a computer at rest for it, and has the CPU time: a
/// thread that ran all the time since the last reading adds 1. So when nobody
/// asks for long, the work since then counts as spread evenly.
struct Load {
    uptime_ns: AtomicU64,
    busy_ns: AtomicU64,
    /// With 16 bits after the point.
    loads: [AtomicU64; 3],
}

static LOAD: Load = Load::new();

/// How much time one step is, and what is left of a load after it: `e` to the
/// power of -5/60, -5/300 and -5/900, with 32 bits after the point.
const LOAD_STEP_NS: u64 = 5 * NS_PER_SEC;
const LOAD_LEFT: [u64; 3] = [3_951_560_672, 4_223_977_731, 4_271_172_524];

impl Load {
    const fn new() -> Self {
        Self {
            uptime_ns: AtomicU64::new(0),
            busy_ns: AtomicU64::new(0),
            loads: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
        }
    }

    fn at(&self, uptime_ns: u64, busy_ns: u64) -> [u32; 3] {
        let (before, busy_before) = (self.uptime_ns.load(Relaxed), self.busy_ns.load(Relaxed));
        let time = uptime_ns.saturating_sub(before);
        let steps = time / LOAD_STEP_NS;
        if steps != 0 {
            let (time, stepped) = (u128::from(time), u128::from(steps * LOAD_STEP_NS));
            let busy = u128::from(busy_ns.saturating_sub(busy_before));
            let running = ((busy << 16) / time) as u64;
            for (load, left) in self.loads.iter().zip(LOAD_LEFT) {
                let left = power(left, steps);
                let old = u128::from(load.load(Relaxed)) * u128::from(left);
                let new = u128::from(running) * u128::from((1 << 32) - left);
                load.store(((old + new) >> 32) as u64, Relaxed);
            }
            // The rest of the time and of the work belong to the next step.
            self.uptime_ns.store(before + stepped as u64, Relaxed);
            self.busy_ns.store(busy_before + (busy * stepped / time) as u64, Relaxed);
        }
        [0, 1, 2].map(|index| self.loads[index].load(Relaxed).min(u64::from(u32::MAX)) as u32)
    }
}

/// `base` to the power of `exponent`, both `base` and the result with 32 bits
/// after the point. `base` is less than 1.
fn power(mut base: u64, mut exponent: u64) -> u64 {
    let mut result = 1 << 32;
    while exponent != 0 {
        if exponent & 1 == 1 {
            result = (result * base) >> 32;
        }
        base = (base * base) >> 32;
        exponent >>= 1;
    }
    result
}

/// Linux's fields: `cpu` has user, nice, system, idle, iowait, irq, softirq,
/// steal, guest and guest_nice time.
///
/// The host decides which processor runs a thread and does not say, so each
/// processor has an equal part of the time. The kernel does not count
/// interrupts and context switches, which are 0.
fn stat(computer: &Computer) -> Result<IoBuffer<u8>, Errno> {
    let mut out = IoBuffer::try_with_capacity(1024)?;
    let total = [computer.cpu.user_ns, computer.cpu.system_ns, computer.idle_ns].map(ticks);
    let mut line = |name: core::fmt::Arguments<'_>, [user, system, idle]: [u64; 3]| {
        out.try_write_fmt(format_args!("{name} {user} 0 {system} {idle} 0 0 0 0 0 0\n"))
    };
    line(format_args!("cpu "), total)?;
    let cpus = u64::from(computer.cpus);
    for index in 0..cpus {
        // The parts add up to the total.
        line(format_args!("cpu{index}"), total.map(|ticks| ticks / cpus + u64::from(index < ticks % cpus)))?;
    }
    out.try_write_fmt(format_args!(
        "intr 0\nctxt 0\nbtime {}\nprocesses {}\nprocs_running {}\nprocs_blocked 0\nsoftirq 0 0 0 0 0 0 0 0 0 0 0\n",
        computer.booted, computer.started, computer.running,
    ))?;
    Ok(out)
}

/// One block for each processor, in Linux's layout.
///
/// The host says how many processors there are and nothing about their kind: a
/// browser gives no model or speed. "unknown" is what Linux prints for a model
/// that it was not told. It has no such word for the speed, so there is no line.
fn cpuinfo(cpus: u32) -> Result<IoBuffer<u8>, Errno> {
    let mut out = IoBuffer::try_with_capacity(cpus as usize * 40)?;
    for index in 0..cpus {
        out.try_write_fmt(format_args!("processor\t: {index}\nmodel name\t: unknown\n\n"))?;
    }
    Ok(out)
}

/// The computer has no swap, and keeps no account of buffers and cached files
/// (`syscalls::sys_sysinfo`). All the memory that is free is available.
fn meminfo(usage: &ComputerUsage) -> Result<IoBuffer<u8>, Errno> {
    let mut out = IoBuffer::try_with_capacity(512)?;
    let (total, free) = (usage.total_ram / 1024, usage.free_ram / 1024);
    for (name, kib) in [
        ("MemTotal:", total), ("MemFree:", free), ("MemAvailable:", free), ("Buffers:", 0), ("Cached:", 0),
        ("SwapCached:", 0), ("SwapTotal:", 0), ("SwapFree:", 0), ("Shmem:", 0), ("Slab:", 0), ("SReclaimable:", 0),
    ] {
        out.try_write_fmt(format_args!("{name:<15} {kib:>8} kB\n"))?;
    }
    Ok(out)
}

fn loadavg(computer: &Computer) -> Result<IoBuffer<u8>, Errno> {
    // Fixed point with 16 bits after the point (`ComputerUsage::loads`).
    let [one, five, fifteen] = computer.usage.loads.map(|load| (u64::from(load) * 100 + (1 << 15)) >> 16);
    IoBuffer::formatted(format_args!(
        "{}.{:02} {}.{:02} {}.{:02} {}/{} {}\n",
        one / 100, one % 100, five / 100, five % 100, fifteen / 100, fifteen % 100,
        computer.running, computer.tasks, computer.last_task,
    ))
}

fn uptime(computer: &Computer) -> Result<IoBuffer<u8>, Errno> {
    let [up, idle] = [computer.uptime_ns, computer.idle_ns].map(ticks);
    IoBuffer::formatted(format_args!("{}.{:02} {}.{:02}\n", up / 100, up % 100, idle / 100, idle % 100))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn computer() -> Computer {
        Computer {
            usage: ComputerUsage { total_ram: 16 << 30, free_ram: 3 << 30, loads: [65536 * 3 / 2, 0, 65536 * 12 + 655] },
            uptime_ns: 90 * NS_PER_SEC + 250_000_000,
            booted: 1_798_000_000,
            cpus: 3,
            cpu: CpuTime::new(10 * NS_PER_SEC, NS_PER_SEC / 2),
            idle_ns: 260 * NS_PER_SEC,
            tasks: 7,
            running: 2,
            last_task: 41,
            started: 39,
        }
    }

    fn text(content: Result<IoBuffer<u8>, Errno>) -> alloc::string::String {
        alloc::string::String::from_utf8(content.unwrap().as_slice().to_vec()).unwrap()
    }

    #[test]
    fn the_processors_parts_add_up_to_the_computers_cpu_time() {
        let text = text(stat(&computer()));
        assert!(text.starts_with("cpu  1000 0 50 26000 0 0 0 0 0 0\ncpu0 334 0 17 8667 "), "{text}");
        let user = |line: &str| line.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap();
        assert_eq!(text.lines().filter(|l| l.starts_with("cpu") && !l.starts_with("cpu ")).map(user).sum::<u64>(), 1000);
        for line in ["btime 1798000000", "processes 39", "procs_running 2", "procs_blocked 0", "ctxt 0"] {
            assert!(text.lines().any(|l| l == line), "{line} is missing in {text}");
        }
    }

    #[test]
    fn memory_load_and_uptime_have_the_formats_that_procps_reads() {
        let computer = computer();
        assert!(text(meminfo(&computer.usage)).starts_with(
            "MemTotal:       16777216 kB\nMemFree:         3145728 kB\nMemAvailable:    3145728 kB\n"));
        assert_eq!(text(loadavg(&computer)), "1.50 0.00 12.01 2/7 41\n");
        assert_eq!(text(uptime(&computer)), "90.25 260.00\n");
    }

    #[test]
    fn each_processor_has_a_block_in_cpuinfo() {
        assert_eq!(text(cpuinfo(2)), "processor\t: 0\nmodel name\t: unknown\n\nprocessor\t: 1\nmodel name\t: unknown\n\n");
    }

    #[test]
    fn a_computer_at_rest_is_idle_again_after_more_work_than_it_has_processors() {
        let idle = Idle::new();
        assert_eq!(idle.at(10, 0, 2), 20);
        // Eight threads on two processors, each counted in full.
        assert_eq!(idle.at(20, 80, 2), 20);
        assert_eq!(idle.at(30, 80, 2), 40);
        assert_eq!(idle.at(40, 85, 2), 55);
    }

    #[test]
    fn a_load_average_follows_what_ran_however_often_it_is_read() {
        let minute = 60 * NS_PER_SEC;
        let (often, once) = (Load::new(), Load::new());
        for second in 1..60 {
            often.at(second * NS_PER_SEC, 2 * second * NS_PER_SEC);
        }
        // Two threads that ran for a minute: 2 * (1 - 1/e) is 1.264.
        let loads = often.at(minute, 2 * minute);
        for (load, once) in loads.into_iter().zip(once.at(minute, 2 * minute)) {
            assert!(load.abs_diff(once) < 16, "{load} {once}");
        }
        assert_eq!(loads.map(|load| load * 1000 >> 16), [1264, 362, 128]);
        // At rest the first goes first.
        let rest = often.at(6 * minute, 2 * minute);
        assert_eq!(rest.map(|load| load * 1000 >> 16), [8, 133, 92]);
        // More than a year later there is nothing left, and nothing overflows.
        assert_eq!(often.at(600_000 * minute, 2 * minute), [0; 3]);
    }

    #[test]
    fn without_a_host_that_knows_the_computer_the_kernel_reports_its_own_figures() {
        let mut host = crate::process::test_host::NoopHost;
        let proc = Process::new(1);
        for (name, file) in ComputerFile::ALL {
            let content = render(file, &proc, Some(&mut host)).unwrap();
            assert!(!content.as_slice().is_empty(), "{name:?}");
        }
        let info = crate::syscalls::sys_sysinfo(&mut host).unwrap();
        assert_eq!((info.mem_unit, info.totalswap), (1, 0));
    }
}
