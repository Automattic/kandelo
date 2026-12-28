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
    Paste(String),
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
                ensure!(value.len() <= MIN_CHANNEL_SIZE / 2, "--paste text is too long");
                Ok(Self::Paste(value.to_owned()))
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

#[derive(Clone, Copy)]
enum Answer {
    /// Print it but for so many bytes.
    Print(usize),
    /// See that the guest took the clipboard's text.
    Pasted,
}

#[derive(Default)]
pub struct User {
    /// In order.
    pub actions: VecDeque<Action>,
    /// What becomes of the kernel's answer to a request, as long as it goes on.
    asked: Option<Answer>,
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
        self.actions.is_empty() && self.asked.is_none()
    }

    pub fn act(&mut self, kernel: Kernel) -> Result<()> {
        if self.asked.is_some() {
            return Ok(());
        }
        let action = self.actions.pop_front();
        match &action {
            None => {}
            Some(Action::Paste(text)) => {
                let values = [text.len() as u64, 0, 0, 0];
                self.request(kernel, machine_request_wire::KIND_OFFER_TEXT, "", values, text.as_bytes(), Answer::Pasted)?;
            }
            Some(Action::Key(code)) => {
                let events = [host_input_wire::KEY_DOWN, 0].map(|flags| host_input_wire::Record::key(flags, code, ""));
                self.report(kernel, &events)?;
            }
            Some(Action::Click(x, y)) => {
                use host_input_wire::*;
                let press = POINTER_DOWN | POINTER_ANY_BUTTON | BUTTON_LEFT;
                let events = [press, 0]
                    .map(|flags| Record::of_numbers(KIND_POINTER, flags, [*x, *y, 640.0, 400.0]));
                self.report(kernel, &events)?;
            }
            Some(Action::Print(path)) => {
                let values = [0, u32::MAX.into(), 0, 0];
                self.request(kernel, machine_request_wire::KIND_READ_FILE, path, values, b"", Answer::Print(size_of::<WasmStat>()))?;
            }
            Some(Action::Write(path, text)) => {
                let values = [0o644, text.len() as u64, 0, 0];
                self.request(kernel, machine_request_wire::KIND_WRITE_FILE, path, values, text.as_bytes(), Answer::Print(0))?;
            }
            Some(Action::Signal(pid, signum)) => {
                let values = [(*pid).into(), (*signum).into(), 0, 0];
                self.request(kernel, machine_request_wire::KIND_SIGNAL, "", values, b"", Answer::Print(0))?;
            }
            Some(Action::Input(pid, text)) => {
                let values = [(*pid).into(), text.len() as u64, 1, 0];
                self.request(kernel, machine_request_wire::KIND_GIVE_INPUT, "", values, text.as_bytes(), Answer::Print(0))?;
            }
        }
        Ok(())
    }

    /// Tell the kernel what the user did with the keyboard or the pointer.
    fn report(&mut self, kernel: Kernel, events: &[host_input_wire::Record]) -> Result<()> {
        let mut records = [0; 256];
        let mut length = 0;
        for event in events {
            length += event.encode(&mut records[length..]).context("event is too long")?;
        }
        let values = [length as u64, 0, 0, 0];
        self.request(kernel, machine_request_wire::KIND_REPORT_INPUT, "", values, &records[..length], Answer::Print(0))
    }

    /// Ask for something, about the file `path` if it is about one.
    fn request(
        &mut self, kernel: Kernel, kind: u32, path: &str, values: [u64; 4], body: &[u8], answer: Answer,
    ) -> Result<()> {
        let words = [kind, path.len() as u32].into_iter().flat_map(u32::to_le_bytes);
        let mut record: Vec<u8> = words.chain(values.into_iter().flat_map(u64::to_le_bytes)).collect();
        record.extend_from_slice(path.as_bytes());
        record.extend_from_slice(body);
        let mut result = 0;
        for piece in record.chunks(MIN_CHANNEL_SIZE) {
            check("ask the machine", result)?;
            write(kernel.memory, kernel.scratch.into(), piece)?;
            let request = (REQUEST, piece.len() as u32, kernel.scratch, MIN_CHANNEL_SIZE as u32);
            result = call(kernel.store, kernel.instance, "kernel_machine_request", request)?;
        }
        if let Answer::Pasted = answer && result == -(Errno::ENXIO as i32) {
            // No agent holds the clipboard yet.
            self.actions.push_front(Action::Paste(String::from_utf8(body.to_vec())?));
            return Ok(());
        }
        self.asked = Some(answer);
        self.take_answer(kernel, result)
    }

    /// Take what there is of the answer, of which `count` is what the kernel
    /// returned last. A notice says when there is more.
    fn take_answer(&mut self, kernel: Kernel, mut count: i32) -> Result<()> {
        let Kernel { store, instance, memory, scratch } = kernel;
        while let Some(answer) = self.asked && count != -(Errno::EAGAIN as i32) {
            let given = check("ask the machine", count)?;
            let bytes = read(memory, scratch.into(), (given & !LAST) as usize)?;
            match answer {
                Answer::Print(skip) => std::io::stdout().write_all(&bytes[skip..])?,
                Answer::Pasted => ensure!(u32_at(&bytes, 4) == 0, "the guest did not take the pasted text"),
            }
            // Only the first piece describes the file.
            self.asked = (given & LAST == 0).then_some(Answer::Print(0));
            if self.asked.is_some() {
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
            ensure!(
                field(device_notice_wire::KIND_OFFSET) == device_notice_wire::KIND_MACHINE_REQUEST,
                "a notice nobody asked for"
            );
            let count = call(store, instance, "kernel_machine_answer", (REQUEST, scratch, MIN_CHANNEL_SIZE as u32))?;
            self.take_answer(Kernel { store: &mut *store, instance, memory, scratch }, count)?;
        }
        Ok(())
    }
}
