//! Frames between the shim and the guest daemon. Keep in step with
//! `host/src/owner/node/guest-exec-protocol.ts`.

use std::io::{self, Read, Write};

/// Sent in `START`; the daemon refuses any other version.
pub const PROTOCOL_VERSION: u32 = 1;

/// The largest frame either side accepts (kind byte and payload).
pub const MAX_FRAME: usize = 16 << 20;

/// The largest `STDIN` payload the shim sends.
pub const STDIN_CHUNK: usize = 64 << 10;

pub mod kind {
    // Shim to daemon.
    pub const START: u8 = 1;
    pub const STDIN: u8 = 2;
    pub const STDIN_EOF: u8 = 3;
    pub const SIGNAL: u8 = 4;
    pub const RESIZE: u8 = 5;
    // Daemon to shim.
    pub const STARTED: u8 = 16;
    pub const STDOUT: u8 = 17;
    pub const STDERR: u8 = 18;
    pub const EXIT: u8 = 19;
    pub const ERROR: u8 = 20;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: u8,
    pub payload: Vec<u8>,
}

/// What to run. Strings are bytes: Linux paths, arguments and environment
/// entries need not be UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    /// The guest program's path, as the native caller named it.
    pub path: Vec<u8>,
    pub argv: Vec<Vec<u8>>,
    /// `NAME=value` entries.
    pub env: Vec<Vec<u8>>,
    pub cwd: Vec<u8>,
    /// The terminal size `(rows, cols)` when standard input is a terminal.
    pub tty: Option<(u16, u16)>,
}

/// How the guest program ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exit {
    /// The exit status as the kernel reports it: the exit code, or
    /// 128 + signal number for a signal death.
    pub status: i32,
    /// The signal (Kandelo numbering) when the daemon knows the program died
    /// of one, else 0.
    pub signal: u32,
}

pub fn write_frame(out: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let length = u32::try_from(payload.len() + 1)
        .ok()
        .filter(|&n| n as usize <= MAX_FRAME)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    let mut buffer = Vec::with_capacity(5 + payload.len());
    buffer.extend_from_slice(&length.to_le_bytes());
    buffer.push(kind);
    buffer.extend_from_slice(payload);
    out.write_all(&buffer)
}

/// The next frame, or `None` at a clean end of stream between frames.
pub fn read_frame(input: &mut impl Read) -> io::Result<Option<Frame>> {
    let mut header = [0u8; 4];
    let mut filled = 0;
    while filled < header.len() {
        match input.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let length = u32::from_le_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bad frame length {length}"),
        ));
    }
    let mut body = vec![0u8; length];
    input.read_exact(&mut body)?;
    let kind = body[0];
    body.remove(0);
    Ok(Some(Frame {
        kind,
        payload: body,
    }))
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u32(out, bytes.len() as u32);
    out.extend_from_slice(bytes);
}

fn put_list(out: &mut Vec<u8>, list: &[Vec<u8>]) {
    put_u32(out, list.len() as u32);
    for item in list {
        put_bytes(out, item);
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.bytes.len() < n {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated payload",
            ));
        }
        let (head, rest) = self.bytes.split_at(n);
        self.bytes = rest;
        Ok(head)
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> io::Result<Vec<u8>> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn list(&mut self) -> io::Result<Vec<Vec<u8>>> {
        let n = self.u32()? as usize;
        (0..n).map(|_| self.bytes()).collect()
    }
}

impl Start {
    /// `u32 version, path, argv, env, cwd, u8 tty, u16 rows, u16 cols`,
    /// where a string is a `u32` length and bytes and a list is a `u32`
    /// count and strings.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_u32(&mut out, PROTOCOL_VERSION);
        put_bytes(&mut out, &self.path);
        put_list(&mut out, &self.argv);
        put_list(&mut out, &self.env);
        put_bytes(&mut out, &self.cwd);
        let (rows, cols) = self.tty.unwrap_or((0, 0));
        out.push(u8::from(self.tty.is_some()));
        out.extend_from_slice(&rows.to_le_bytes());
        out.extend_from_slice(&cols.to_le_bytes());
        out
    }

    pub fn decode(payload: &[u8]) -> io::Result<Start> {
        let mut cursor = Cursor { bytes: payload };
        let version = cursor.u32()?;
        if version != PROTOCOL_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("protocol version {version}"),
            ));
        }
        let path = cursor.bytes()?;
        let argv = cursor.list()?;
        let env = cursor.list()?;
        let cwd = cursor.bytes()?;
        let tty = cursor.take(1)?[0] != 0;
        let rows = cursor.u16()?;
        let cols = cursor.u16()?;
        Ok(Start {
            path,
            argv,
            env,
            cwd,
            tty: tty.then_some((rows, cols)),
        })
    }
}

pub fn encode_signal(signal: u32) -> Vec<u8> {
    signal.to_le_bytes().to_vec()
}

pub fn decode_signal(payload: &[u8]) -> io::Result<u32> {
    Cursor { bytes: payload }.u32()
}

pub fn encode_resize(rows: u16, cols: u16) -> Vec<u8> {
    let mut out = rows.to_le_bytes().to_vec();
    out.extend_from_slice(&cols.to_le_bytes());
    out
}

pub fn decode_resize(payload: &[u8]) -> io::Result<(u16, u16)> {
    let mut cursor = Cursor { bytes: payload };
    Ok((cursor.u16()?, cursor.u16()?))
}

impl Exit {
    /// `i32 status, u32 signal`.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.status.to_le_bytes().to_vec();
        out.extend_from_slice(&self.signal.to_le_bytes());
        out
    }

    pub fn decode(payload: &[u8]) -> io::Result<Exit> {
        let mut cursor = Cursor { bytes: payload };
        let status = cursor.u32()? as i32;
        let signal = cursor.u32()?;
        Ok(Exit { status, signal })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_round_trips_bytes_that_are_not_utf8() {
        let start = Start {
            path: b"/usr/bin/env".to_vec(),
            argv: vec![b"env".to_vec(), vec![0xff, 0xfe]],
            env: vec![b"A=b".to_vec(), b"EMPTY=".to_vec()],
            cwd: b"/__w/x".to_vec(),
            tty: Some((24, 80)),
        };
        assert_eq!(Start::decode(&start.encode()).unwrap(), start);
        let no_tty = Start { tty: None, ..start };
        assert_eq!(Start::decode(&no_tty.encode()).unwrap(), no_tty);
    }

    #[test]
    fn frames_round_trip_and_end_cleanly() {
        let mut wire = Vec::new();
        write_frame(&mut wire, kind::STDOUT, b"hello").unwrap();
        write_frame(&mut wire, kind::STDIN_EOF, b"").unwrap();
        let mut input = wire.as_slice();
        assert_eq!(
            read_frame(&mut input).unwrap(),
            Some(Frame {
                kind: kind::STDOUT,
                payload: b"hello".to_vec()
            })
        );
        assert_eq!(
            read_frame(&mut input).unwrap(),
            Some(Frame {
                kind: kind::STDIN_EOF,
                payload: vec![]
            })
        );
        assert_eq!(read_frame(&mut input).unwrap(), None);
    }

    #[test]
    fn a_frame_cut_short_is_an_error() {
        let mut wire = Vec::new();
        write_frame(&mut wire, kind::STDOUT, b"hello").unwrap();
        wire.truncate(7);
        assert!(read_frame(&mut wire.as_slice()).is_err());
        assert!(read_frame(&mut [1u8, 0].as_slice()).is_err());
    }

    #[test]
    fn exit_round_trips() {
        let exit = Exit {
            status: 143,
            signal: 15,
        };
        assert_eq!(Exit::decode(&exit.encode()).unwrap(), exit);
    }
}
