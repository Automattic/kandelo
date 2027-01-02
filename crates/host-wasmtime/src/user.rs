//! The user of this host, who acts whenever the guest waits.

use std::collections::VecDeque;
use std::io::Write;

use anyhow::{Context, Result, bail, ensure};
use kandelo_shared::computer_request_wire::LAST;
use kandelo_shared::{Errno, WasmStat, channel::MIN_CHANNEL_SIZE, device_notice_wire, host_input_wire, computer_request_wire};
use kandelo_shared::computer_request_wire::run_program;
use wasmtime::{Instance, SharedMemory, Store};

use crate::computer::call;
use crate::{KernelHost, check, read, u32_at, write};

/// What the user does while the guest runs.
#[derive(Clone)]
pub enum Action {
    Paste(String),
    /// Press and release a key, named by its position as `host_input_wire` has it.
    Key(String),
    /// Press and release the left button at a point of a 640 x 400 screen.
    Click(f32, f32),
    /// Print a file of the computer.
    Print(String),
    /// Write a text to a file of the computer.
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
    /// What the kernel has said so far against the first program, until that
    /// runs.
    program: Option<Vec<u8>>,
}

/// The only request of this kind at a time.
const REQUEST: u32 = 1;
/// The one for the first program, which only a host may ask for.
const PROGRAM: u32 = computer_request_wire::FIRST_HOST_REQUEST;

/// The kernel, with memory for one request to it.
pub struct Kernel<'a> {
    pub store: &'a mut Store<KernelHost>,
    pub instance: &'a Instance,
    pub memory: &'a SharedMemory,
    pub scratch: u32,
}

impl Kernel<'_> {
    /// Ask for something, about the file `path` if it is about one. Returns
    /// what `kernel_computer_request` answered last.
    fn ask(&mut self, id: u32, kind: u32, path: &str, values: [u64; 4], body: &[u8]) -> Result<i32> {
        let words = [kind, path.len() as u32].into_iter().flat_map(u32::to_le_bytes);
        let mut record: Vec<u8> = words.chain(values.into_iter().flat_map(u64::to_le_bytes)).collect();
        record.extend_from_slice(path.as_bytes());
        record.extend_from_slice(body);
        let mut result = 0;
        for piece in record.chunks(MIN_CHANNEL_SIZE) {
            check("ask the computer", result)?;
            write(self.memory, self.scratch.into(), piece)?;
            let request = (id, piece.len() as u32, self.scratch, MIN_CHANNEL_SIZE as u32);
            result = call(self.store, self.instance, "kernel_computer_request", request)?;
        }
        Ok(result)
    }

    /// More of the answer to request `id`.
    fn answer(&mut self, id: u32) -> Result<i32> {
        call(self.store, self.instance, "kernel_computer_answer", (id, self.scratch, MIN_CHANNEL_SIZE as u32))
    }
}

impl User {
    /// Have the program behind `handle` run, with pipes for its streams. The
    /// kernel makes its process, which this returns, and then launches it.
    pub fn run(&mut self, mut kernel: Kernel, handle: u64, argv: &[Vec<u8>], env: &[Vec<u8>]) -> Result<u32> {
        // No memory group, no supplementary groups and no directory: it starts
        // where every process does.
        let texts = [&[][..], &[], &[]].into_iter().chain(argv.iter().chain(env).map(Vec::as_slice));
        let mut body = vec![0; run_program::TEXTS_OFFSET];
        for (offset, count) in [(run_program::ARGUMENTS_OFFSET, argv.len()), (run_program::VARIABLES_OFFSET, env.len())] {
            body[offset..][..4].copy_from_slice(&(count as u32).to_le_bytes());
        }
        for text in texts {
            body.extend((text.len() as u32).to_le_bytes());
            body.extend(text);
        }
        let values = [handle, body.len() as u64, 0, 0];
        let given = kernel.ask(PROGRAM, computer_request_wire::KIND_RUN_PROGRAM, "", values, &body)?;
        ensure!(given == 4, "the kernel made no process ({given})");
        let pid = u32_at(&read(kernel.memory, kernel.scratch.into(), 4)?, 0);
        self.program = Some(Vec::new());
        if !self.actions.iter().any(|action| matches!(action, Action::Input(..))) {
            // It reads nothing.
            let values = [pid.into(), 0, 1, 0];
            self.request(kernel, computer_request_wire::KIND_GIVE_INPUT, "", values, b"", Answer::Print(0))?;
        }
        Ok(pid)
    }

    /// Whether the first program runs.
    pub fn has_program(&self) -> bool {
        self.program.is_none()
    }

    /// Hear whether the first program runs, or why not.
    fn take_program(&mut self, mut kernel: Kernel) -> Result<()> {
        while let Some(reason) = &mut self.program {
            let count = kernel.answer(PROGRAM)?;
            if count == -(Errno::EAGAIN as i32) {
                break;
            }
            if count < 0 {
                // The kernel gives a reason where the errno does not say it.
                let why = match String::from_utf8_lossy(reason) {
                    reason if !reason.is_empty() => format!("the program does not start: {reason}"),
                    _ if count == -(Errno::ENOMEM as i32) => "no memory for the program".into(),
                    _ => "the program does not start".into(),
                };
                bail!("{why} (errno {})", -count);
            }
            reason.extend(read(kernel.memory, kernel.scratch.into(), (count & !LAST) as usize)?);
            if count & LAST != 0 {
                self.program = None;
            }
        }
        Ok(())
    }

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
                self.request(kernel, computer_request_wire::KIND_OFFER_TEXT, "", values, text.as_bytes(), Answer::Pasted)?;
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
                self.request(kernel, computer_request_wire::KIND_READ_FILE, path, values, b"", Answer::Print(size_of::<WasmStat>()))?;
            }
            Some(Action::Write(path, text)) => {
                let values = [0o644, text.len() as u64, 0, 0];
                self.request(kernel, computer_request_wire::KIND_WRITE_FILE, path, values, text.as_bytes(), Answer::Print(0))?;
            }
            Some(Action::Signal(pid, signum)) => {
                let values = [(*pid).into(), (*signum).into(), 0, 0];
                self.request(kernel, computer_request_wire::KIND_SIGNAL, "", values, b"", Answer::Print(0))?;
            }
            Some(Action::Input(pid, text)) => {
                let values = [(*pid).into(), text.len() as u64, 1, 0];
                self.request(kernel, computer_request_wire::KIND_GIVE_INPUT, "", values, text.as_bytes(), Answer::Print(0))?;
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
        self.request(kernel, computer_request_wire::KIND_REPORT_INPUT, "", values, &records[..length], Answer::Print(0))
    }

    /// [`Kernel::ask`], for something the user does.
    fn request(
        &mut self, mut kernel: Kernel, kind: u32, path: &str, values: [u64; 4], body: &[u8], answer: Answer,
    ) -> Result<()> {
        let result = kernel.ask(REQUEST, kind, path, values, body)?;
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
    fn take_answer(&mut self, mut kernel: Kernel, mut count: i32) -> Result<()> {
        while let Some(answer) = self.asked && count != -(Errno::EAGAIN as i32) {
            let given = check("ask the computer", count)?;
            let bytes = read(kernel.memory, kernel.scratch.into(), (given & !LAST) as usize)?;
            match answer {
                Answer::Print(skip) => std::io::stdout().write_all(&bytes[skip..])?,
                Answer::Pasted => ensure!(u32_at(&bytes, 4) == 0, "the guest did not take the pasted text"),
            }
            // Only the first piece describes the file.
            self.asked = (given & LAST == 0).then_some(Answer::Print(0));
            if self.asked.is_some() {
                count = kernel.answer(REQUEST)?;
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
            // It has no speaker, no display and no clipboard, and looks at the
            // session when it needs to.
            if [
                device_notice_wire::KIND_AUDIO_STATE,
                device_notice_wire::KIND_SESSION,
                device_notice_wire::KIND_DISPLAY_STATUS,
                device_notice_wire::KIND_CLIPBOARD,
            ]
            .contains(&field(device_notice_wire::KIND_OFFSET))
            {
                continue;
            }
            ensure!(
                field(device_notice_wire::KIND_OFFSET) == device_notice_wire::KIND_COMPUTER_REQUEST,
                "a notice nobody asked for"
            );
            let mut kernel = Kernel { store: &mut *store, instance, memory, scratch };
            if field(device_notice_wire::ID_OFFSET) == PROGRAM {
                self.take_program(kernel)?;
                continue;
            }
            let count = kernel.answer(REQUEST)?;
            self.take_answer(kernel, count)?;
        }
        Ok(())
    }
}
