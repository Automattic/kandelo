//! The user of this host, who acts whenever the guest waits.

use std::collections::VecDeque;

use anyhow::{Context, Result, ensure};
use wasm_posix_shared::{Errno, channel::MIN_CHANNEL_SIZE, device_notice_wire, host_input_wire};
use wasmtime::{Instance, SharedMemory, Store};

use crate::machine::call;
use crate::{KernelHost, check, read, u32_at, write};

/// What the user does while the guest runs.
#[derive(Clone)]
pub enum Action {
    Paste(Vec<u8>),
    /// Press and release a key, named by its position as `host_input_wire` has it.
    Key(String),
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
}

/// The kernel, with memory for one request to it.
pub struct Kernel<'a> {
    pub store: &'a mut Store<KernelHost>,
    pub instance: &'a Instance,
    pub memory: &'a SharedMemory,
    pub scratch: u32,
}

impl User {
    pub fn is_done(&self) -> bool {
        self.actions.is_empty() && self.offer.is_none()
    }

    pub fn act(&mut self, kernel: Kernel) -> Result<()> {
        let Kernel { store, instance, memory, scratch } = kernel;
        if self.offer.is_some() {
            return Ok(());
        }
        match self.actions.front() {
            None => {}
            Some(Action::Paste(text)) => {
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
                let mut records = [0; 256];
                let mut length = 0;
                for flags in [host_input_wire::KEY_DOWN, 0] {
                    let kind = host_input_wire::KIND_KEY;
                    let key = host_input_wire::Record { kind, flags, text: code, more_text: "" };
                    length += key.encode(&mut records[length..]).context("--key code is too long")?;
                }
                write(memory, scratch.into(), &records[..length])?;
                let report = (scratch, length as u32);
                check("report input", call(store, instance, "kernel_input_report", report)?)?;
                self.actions.pop_front();
            }
        }
        Ok(())
    }

    /// Hear what became of what the user did.
    pub fn take_notices(&mut self, kernel: Kernel) -> Result<()> {
        let Kernel { store, instance, memory, scratch } = kernel;
        let Some(offer) = self.offer else {
            return Ok(());
        };
        let room = (scratch, device_notice_wire::RECORD_BYTES as u32);
        while check("take device notices", call(store, instance, "kernel_take_device_notices", room)?)? > 0 {
            let notice = read(memory, scratch.into(), device_notice_wire::RECORD_BYTES)?;
            let field = |offset| u32_at(&notice, offset);
            ensure!(
                field(device_notice_wire::KIND_OFFSET) == device_notice_wire::KIND_CLIPBOARD_OFFER
                    && field(device_notice_wire::ID_OFFSET) == offer as u32,
                "a notice nobody asked for"
            );
            check("paste", field(device_notice_wire::STATUS_OFFSET) as i32)?;
            self.offer = None;
        }
        Ok(())
    }
}
