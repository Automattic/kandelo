//! The user of this host, who acts whenever the guest waits.

use std::collections::VecDeque;
use std::io::Write;

use anyhow::{Context, Result, ensure};
use wasm_posix_shared::machine_request_wire::LAST;
use wasm_posix_shared::{Errno, WasmStat, channel::MIN_CHANNEL_SIZE, device_notice_wire, host_input_wire, machine_request_wire};
use wasmtime::{Instance, SharedMemory, Store};

use crate::machine::call;
use crate::{KernelHost, check, read, u32_at, write};

/// What the user does while the guest runs.
#[derive(Clone)]
pub enum Action {
    Paste(Vec<u8>),
    /// Press and release a key, named by its position as `host_input_wire` has it.
    Key(String),
    /// Press and release the left button at a point of a 640 x 400 screen.
    Click(f32, f32),
    /// Print a file of the machine.
    Print(String),
    /// Write a text to a file of the machine.
    Write(String, String),
    /// Send a process a signal.
    Signal(u32, u32),
    /// Give a process all of its standard input.
    Input(u32, String),
}

impl Action {
    /// The action that `option` with `value` asks for.
    pub fn parse(option: &str, value: &str) -> Result<Self> {
        match option {
            "--paste" => {
                ensure!(value.len() <= MIN_CHANNEL_SIZE, "--paste text is too long");
                Ok(Self::Paste(value.as_bytes().to_vec()))
            }
            "--key" => Ok(Self::Key(value.to_owned())),
            "--click" => {
                let (x, y) = value.split_once(',').context("expected --click X,Y")?;
                Ok(Self::Click(x.parse()?, y.parse()?))
            }
            "--print" => Ok(Self::Print(value.to_owned())),
            "--write" => {
                let (path, text) = value.split_once('=').context("expected --write FILE=TEXT")?;
                Ok(Self::Write(path.to_owned(), text.to_owned()))
            }
            "--signal" => {
                let (pid, signum) = value.split_once(',').context("expected --signal PID,NUMBER")?;
                Ok(Self::Signal(pid.parse()?, signum.parse()?))
            }
            "--input" => {
                let (pid, text) = value.split_once(',').context("expected --input PID,TEXT")?;
                Ok(Self::Input(pid.parse()?, text.to_owned()))
            }
            _ => anyhow::bail!("no action {option}"),
        }
    }
}

#[derive(Default)]
pub struct User {
    /// In order.
    pub actions: VecDeque<Action>,
    /// The offer of clipboard text the guest has not answered yet.
    offer: Option<i32>,
    /// The kernel is asked for something. This many bytes of its answer are not
    /// printed.
    printing: Option<usize>,
}

/// The only request of this kind at a time.
const REQUEST: u32 = 1;

/// The kernel, with memory for one request to it.
pub struct Kernel<'a> {
    pub store: &'a mut Store<KernelHost>,
    pub instance: &'a Instance,
    pub memory: &'a SharedMemory,
    pub scratch: u32,
}

impl User {
    pub fn is_done(&self) -> bool {
        self.actions.is_empty() && self.offer.is_none() && self.printing.is_none()
    }

    pub fn act(&mut self, kernel: Kernel) -> Result<()> {
        if self.offer.is_some() || self.printing.is_some() {
            return Ok(());
        }
        let action = self.actions.front().cloned();
        if !matches!(action, Some(Action::Paste(_))) {
            self.actions.pop_front();
        }
        match &action {
            None => {}
            Some(Action::Paste(text)) => {
                let Kernel { store, instance, memory, scratch } = kernel;
                write(memory, scratch.into(), text)?;
                let staged = (scratch, text.len() as u32, 0u32);
                check("stage clipboard text", call(store, instance, "kernel_clipboard_stage", staged)?)?;
                let offer: i32 = call(store, instance, "kernel_clipboard_offer", 0u32)?;
                // No agent holds the clipboard yet.
                if offer != -(Errno::ENXIO as i32) {
                    self.offer = Some(check("offer clipboard text", offer)?);
                    self.actions.pop_front();
                }
            }
            Some(Action::Key(code)) => {
                let events = [host_input_wire::KEY_DOWN, 0].map(|flags| host_input_wire::Record::key(flags, code, ""));
                report(kernel, &events)?;
            }
            Some(Action::Click(x, y)) => {
                use host_input_wire::*;
                let press = POINTER_DOWN | POINTER_ANY_BUTTON | BUTTON_LEFT;
                let events = [press, 0]
                    .map(|flags| Record::of_numbers(KIND_POINTER, flags, [*x, *y, 640.0, 400.0]));
                report(kernel, &events)?;
            }
            Some(Action::Print(path)) => {
                let values = [0, u32::MAX.into(), 0, 0];
                self.request(kernel, machine_request_wire::KIND_READ_FILE, path, values, "", size_of::<WasmStat>())?;
            }
            Some(Action::Write(path, text)) => {
                let values = [0o644, text.len() as u64, 0, 0];
                self.request(kernel, machine_request_wire::KIND_WRITE_FILE, path, values, text, 0)?;
            }
            Some(Action::Signal(pid, signum)) => {
                let values = [(*pid).into(), (*signum).into(), 0, 0];
                self.request(kernel, machine_request_wire::KIND_SIGNAL, "", values, "", 0)?;
            }
            Some(Action::Input(pid, text)) => {
                let values = [(*pid).into(), text.len() as u64, 1, 0];
                self.request(kernel, machine_request_wire::KIND_GIVE_INPUT, "", values, text, 0)?;
            }
        }
        Ok(())
    }

    /// Ask for something, about the file `path` if it is about one, and print
    /// the answer but its first `skip` bytes.
    fn request(
        &mut self, kernel: Kernel, kind: u32, path: &str, values: [u64; 4], body: &str, skip: usize,
    ) -> Result<()> {
        let words = [kind, path.len() as u32].into_iter().flat_map(u32::to_le_bytes);
        let mut record: Vec<u8> = words.chain(values.into_iter().flat_map(u64::to_le_bytes)).collect();
        record.extend_from_slice(path.as_bytes());
        record.extend_from_slice(body.as_bytes());
        let mut result = 0;
        for piece in record.chunks(MIN_CHANNEL_SIZE) {
            check("ask the machine", result)?;
            write(kernel.memory, kernel.scratch.into(), piece)?;
            let request = (REQUEST, piece.len() as u32, kernel.scratch, MIN_CHANNEL_SIZE as u32);
            result = call(kernel.store, kernel.instance, "kernel_machine_request", request)?;
        }
        self.printing = Some(skip);
        self.print(kernel, result)
    }

    /// Print what there is of the file, of which `count` is what the kernel
    /// returned last. A notice says when there is more.
    fn print(&mut self, kernel: Kernel, mut count: i32) -> Result<()> {
        let Kernel { store, instance, memory, scratch } = kernel;
        while let Some(skip) = self.printing && count != -(Errno::EAGAIN as i32) {
            let given = check("print a file", count)?;
            let bytes = read(memory, scratch.into(), (given & !LAST) as usize)?;
            std::io::stdout().write_all(&bytes[skip..])?;
            // Only the first piece describes the file.
            self.printing = (given & LAST == 0).then_some(0);
            if self.printing.is_some() {
                count = call(store, instance, "kernel_machine_answer", (REQUEST, scratch, MIN_CHANNEL_SIZE as u32))?;
            }
        }
        Ok(())
    }

    /// Hear what became of what the user did.
    pub fn take_notices(&mut self, kernel: Kernel) -> Result<()> {
        let Kernel { store, instance, memory, scratch } = kernel;
        let room = (scratch, device_notice_wire::RECORD_BYTES as u32);
        while check("take device notices", call(store, instance, "kernel_take_device_notices", room)?)? > 0 {
            let notice = read(memory, scratch.into(), device_notice_wire::RECORD_BYTES)?;
            let field = |offset| u32_at(&notice, offset);
            // It has no speaker, and looks at the session when it needs to.
            if [device_notice_wire::KIND_AUDIO_STATE, device_notice_wire::KIND_SESSION]
                .contains(&field(device_notice_wire::KIND_OFFSET))
            {
                continue;
            }
            if field(device_notice_wire::KIND_OFFSET) == device_notice_wire::KIND_MACHINE_REQUEST {
                let count = call(store, instance, "kernel_machine_answer", (REQUEST, scratch, MIN_CHANNEL_SIZE as u32))?;
                self.print(Kernel { store: &mut *store, instance, memory, scratch }, count)?;
                continue;
            }
            ensure!(
                field(device_notice_wire::KIND_OFFSET) == device_notice_wire::KIND_CLIPBOARD_OFFER
                    && self.offer == Some(field(device_notice_wire::ID_OFFSET) as i32),
                "a notice nobody asked for"
            );
            check("paste", field(device_notice_wire::STATUS_OFFSET) as i32)?;
            self.offer = None;
        }
        Ok(())
    }
}

/// Tell the kernel what the user did with the keyboard or the pointer.
fn report(kernel: Kernel, events: &[host_input_wire::Record]) -> Result<()> {
    let Kernel { store, instance, memory, scratch } = kernel;
    let mut records = [0; 256];
    let mut length = 0;
    for event in events {
        length += event.encode(&mut records[length..]).context("event is too long")?;
    }
    write(memory, scratch.into(), &records[..length])?;
    check("report input", call(store, instance, "kernel_input_report", (scratch, length as u32))?)?;
    Ok(())
}
