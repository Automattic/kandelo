//! The links of the machine's network session, over a socket of this computer.
//!
//! The kernel has the session (`runtime_core::session`). This carries its
//! frames to another `host-native`, as the JavaScript hosts carry them over
//! message ports. A frame goes as its kind, its length and its bytes.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;

use anyhow::{Context, Result, ensure};
use runtime_core::session::wire::{MAX_TCP_DATA, MAX_UDP_PAYLOAD};
use wasmtime::{Caller, Linker};

use crate::tasks::Event;
use crate::{KernelHost, read};

/// The largest datagram and connection data that a link takes.
pub const LIMITS: (u32, u32) = (MAX_UDP_PAYLOAD as u32, MAX_TCP_DATA as u32);
const MAX_FRAME: usize = 64 * 1024;

/// Where the machine has its session, if it has one.
#[derive(Clone)]
pub enum Session {
    Host(PathBuf),
    Join(PathBuf),
}

/// What happened outside the machine.
pub enum News {
    /// Another machine wants to join.
    Arrived(UnixStream),
    Frame { link: u32, kind: u32, frame: Vec<u8> },
    Closed(u32),
}

#[derive(Default)]
pub struct Links {
    streams: BTreeMap<u32, UnixStream>,
    last: u32,
}

impl Links {
    /// Wait for others on a socket at `path`.
    pub fn listen(path: &PathBuf, events: Sender<Event>) -> Result<()> {
        let listener = UnixListener::bind(path).context("the socket of the session")?;
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                if events.send(Event::Link(News::Arrived(stream))).is_err() {
                    return;
                }
            }
        });
        Ok(())
    }

    /// Carry frames over `stream`. Returns the number of the link.
    pub fn add(&mut self, stream: UnixStream, events: Sender<Event>) -> Result<u32> {
        self.last += 1;
        let link = self.last;
        let mut reader = stream.try_clone()?;
        self.streams.insert(link, stream);
        thread::spawn(move || {
            while let Ok((kind, frame)) = read_frame(&mut reader) {
                if events.send(Event::Link(News::Frame { link, kind, frame })).is_err() {
                    return;
                }
            }
            let _ = events.send(Event::Link(News::Closed(link)));
        });
        Ok(link)
    }
}

fn read_frame(stream: &mut UnixStream) -> Result<(u32, Vec<u8>)> {
    let mut words = [[0; 4]; 2];
    for word in &mut words {
        stream.read_exact(word)?;
    }
    let [kind, length] = words.map(u32::from_le_bytes);
    ensure!(length as usize <= MAX_FRAME, "a frame that is too long");
    let mut frame = vec![0; length as usize];
    stream.read_exact(&mut frame)?;
    Ok((kind, frame))
}

pub fn link(linker: &mut Linker<KernelHost>) -> Result<()> {
    // The reader of each link never waits, so a write only waits for the
    // other machine to be scheduled, and no link is ever full.
    linker.func_wrap(
        "env",
        "host_link_send",
        |caller: Caller<'_, KernelHost>, link: u32, kind: u32, frame: u32, length: u32| -> i32 {
            let host = caller.data();
            let Ok(frame) = read(&host.memory, frame.into(), length as usize) else { return 0 };
            let Some(mut stream) = host.links.streams.get(&link) else { return 0 };
            let whole = [&kind.to_le_bytes(), &length.to_le_bytes(), frame.as_slice()].concat();
            // Its reader reports a link that broke.
            i32::from(stream.write_all(&whole).is_ok())
        },
    )?;
    // A server is there for its own machine and the session. This host opens no
    // port on the computer for it.
    linker.func_wrap(
        "env",
        "host_net_listen",
        |_fd: i32, _port: u32, _a: u32, _b: u32, _c: u32, _d: u32, _publish: u32| -> i32 { 0 },
    )?;
    linker.func_wrap(
        "env",
        "host_link_close",
        |mut caller: Caller<'_, KernelHost>, link: u32, _reason: u32, _length: u32| {
            if let Some(stream) = caller.data_mut().links.streams.remove(&link) {
                let _ = stream.shutdown(Shutdown::Both);
            }
        },
    )?;
    Ok(())
}
