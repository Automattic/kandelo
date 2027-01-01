//! What the computers of a session send each other.
//!
//! The formats are version 1, which every member speaks, whatever its age:
//! change no byte of them. Numbers are big-endian.

use alloc::string::String;
use alloc::vec::Vec;

use serde::{Deserialize, Serialize};

/// Members of one session, the hosting computer included. A star forwards
/// every packet between joiners through the host, so its bandwidth, not the
/// address space, is the practical limit.
pub const MAX_MEMBERS: usize = 32;
/// Announced ports per member, UDP and TCP together. The largest directory
/// then fits one control message.
pub const MAX_BINDINGS: usize = 16;
pub const MAX_CONTROL_BYTES: usize = 64 * 1024;
/// What an IPv4 packet can carry.
pub const MAX_UDP_PAYLOAD: usize = 65507;
pub const MAX_TCP_DATA: usize = 16 * 1024;
/// How far a sender may run ahead of its reader.
pub const TCP_WINDOW: u32 = 64 * 1024;

/// The hosting computer. Joiners get the numbers from 2 on.
pub const HOST: u8 = 1;

pub const fn address(member: u8) -> [u8; 4] {
    [10, 89, 0, member]
}

/// The member behind an address of the session's 10.89.0.0/24.
pub fn member(address: [u8; 4]) -> Option<u8> {
    let [10, 89, 0, member] = address else { return None };
    Some(member)
}

/// A frame that breaks the protocol. Its link is closed for this reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Broken(pub &'static str);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Endpoint {
    pub address: [u8; 4],
    pub port: u16,
}

pub const UDP_HEADER: usize = 16;

/// One datagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Datagram<'a> {
    pub from: Endpoint,
    pub to: Endpoint,
    pub data: &'a [u8],
}

impl<'a> Datagram<'a> {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(UDP_HEADER + self.data.len());
        out.extend_from_slice(&[1, 0, 0, 0]);
        out.extend_from_slice(&self.from.address);
        out.extend_from_slice(&self.to.address);
        out.extend_from_slice(&self.from.port.to_be_bytes());
        out.extend_from_slice(&self.to.port.to_be_bytes());
        out.extend_from_slice(self.data);
        out
    }

    pub fn decode(frame: &'a [u8], max_payload: usize) -> Result<Self, Broken> {
        let Some((header, data)) = frame.split_first_chunk::<UDP_HEADER>() else {
            return Err(Broken("a UDP frame without a whole header"));
        };
        if header[..4] != [1, 0, 0, 0] || data.len() > max_payload.min(MAX_UDP_PAYLOAD) {
            return Err(Broken("a malformed UDP frame"));
        }
        Ok(Self {
            from: Endpoint { address: quad(header, 4), port: pair(header, 12) },
            to: Endpoint { address: quad(header, 8), port: pair(header, 14) },
            data,
        })
    }
}

fn quad(bytes: &[u8], at: usize) -> [u8; 4] {
    [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]
}

fn pair(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

pub const TCP_HEADER: usize = 24;
const TCP_MARKER: [u8; 2] = [0x54, 1];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TcpKind {
    /// Asks for a connection. The value is the window.
    Open = 1,
    Accept = 2,
    Data = 3,
    /// The reader has taken this many more bytes.
    Credit = 4,
    /// The sender sends no more data.
    Fin = 5,
    /// The sender reads no more data.
    ReadStop = 6,
    Reset = 7,
    /// Answers `Open`. The value is an errno.
    Refuse = 8,
    /// The program has closed the connection in order. Follows `Fin`.
    Close = 9,
}

/// The computer that opened a connection, and its number there. Numbers only
/// grow, so that a late frame never meets another connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct StreamId {
    pub origin: u8,
    pub serial: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpFrame<'a> {
    pub kind: TcpKind,
    pub id: StreamId,
    pub from: Endpoint,
    pub to: Endpoint,
    pub value: u32,
    pub data: &'a [u8],
}

impl<'a> TcpFrame<'a> {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(TCP_HEADER + self.data.len());
        out.extend_from_slice(&TCP_MARKER);
        out.extend_from_slice(&[self.kind as u8, self.id.origin]);
        out.extend_from_slice(&self.id.serial.to_be_bytes());
        out.extend_from_slice(&self.from.address);
        out.extend_from_slice(&self.to.address);
        out.extend_from_slice(&self.from.port.to_be_bytes());
        out.extend_from_slice(&self.to.port.to_be_bytes());
        out.extend_from_slice(&self.value.to_be_bytes());
        out.extend_from_slice(self.data);
        out
    }

    pub fn decode(frame: &'a [u8]) -> Result<Self, Broken> {
        let Some((header, data)) = frame.split_first_chunk::<TCP_HEADER>() else {
            return Err(Broken("a TCP frame without a whole header"));
        };
        if header[..2] != TCP_MARKER {
            return Err(Broken("a TCP frame of another version"));
        }
        let kind = match header[2] {
            1 => TcpKind::Open,
            2 => TcpKind::Accept,
            3 => TcpKind::Data,
            4 => TcpKind::Credit,
            5 => TcpKind::Fin,
            6 => TcpKind::ReadStop,
            7 => TcpKind::Reset,
            8 => TcpKind::Refuse,
            9 => TcpKind::Close,
            _ => return Err(Broken("an unknown TCP frame")),
        };
        let value = u32::from_be_bytes(quad(header, 20));
        let frame = Self {
            kind,
            id: StreamId { origin: header[3], serial: u32::from_be_bytes(quad(header, 4)) },
            from: Endpoint { address: quad(header, 8), port: pair(header, 16) },
            to: Endpoint { address: quad(header, 12), port: pair(header, 18) },
            value,
            data,
        };
        let sound = match kind {
            TcpKind::Data => value == 0 && (1..=MAX_TCP_DATA).contains(&data.len()),
            TcpKind::Open | TcpKind::Accept | TcpKind::Credit => (1..=TCP_WINDOW).contains(&value),
            TcpKind::Reset | TcpKind::Refuse => (1..=4095).contains(&value),
            TcpKind::Fin | TcpKind::ReadStop | TcpKind::Close => value == 0,
        };
        if !sound
            || (kind != TcpKind::Data && !data.is_empty())
            || !(1..=254).contains(&frame.id.origin)
            || frame.id.serial == 0
            || frame.from.port == 0
            || frame.to.port == 0
        {
            return Err(Broken("a malformed TCP frame"));
        }
        Ok(frame)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub id: u8,
    pub max_payload: u32,
    #[serde(default)]
    pub max_tcp_data: u32,
}

/// A port that a member announces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub owner: u8,
    pub id: String,
    pub addr: [u8; 4],
    pub port: u16,
}

/// A control message, as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Control {
    /// A joiner's first message, and a request for the directory.
    Hello,
    /// The whole state of the session, from its host.
    #[serde(rename_all = "camelCase")]
    Directory {
        #[serde(rename = "self")]
        receiver: u8,
        members: Vec<Member>,
        bindings: Vec<Binding>,
        #[serde(default)]
        tcp_bindings: Vec<Binding>,
    },
    Bind { id: String, addr: [u8; 4], port: u16 },
    Unbind { id: String },
    Listen { id: String, addr: [u8; 4], port: u16 },
    Unlisten { id: String },
}

#[derive(Serialize)]
struct Versioned<'a> {
    version: u32,
    #[serde(flatten)]
    control: &'a Control,
}

#[derive(Deserialize)]
struct Version {
    version: u32,
}

impl Control {
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(&Versioned { version: 1, control: self }).expect("plain data")
    }

    pub fn decode(message: &[u8]) -> Result<Self, Broken> {
        if message.len() > MAX_CONTROL_BYTES {
            return Err(Broken("a control message that is too long"));
        }
        let malformed = |_| Broken("a malformed control message");
        let Version { version } = serde_json::from_slice(message).map_err(malformed)?;
        if version != 1 {
            return Err(Broken("a control message of another version"));
        }
        let control: Self = serde_json::from_slice(message).map_err(malformed)?;
        let sound = match &control {
            Self::Hello => true,
            Self::Bind { id, port, .. } | Self::Listen { id, port, .. } => is_name(id) && *port != 0,
            Self::Unbind { id } | Self::Unlisten { id } => is_name(id),
            Self::Directory { receiver, members, bindings, tcp_bindings } => {
                is_directory(*receiver, members, bindings, tcp_bindings)
            }
        };
        if sound { Ok(control) } else { Err(Broken("a control message that makes no sense")) }
    }
}

fn is_directory(receiver: u8, members: &[Member], udp: &[Binding], tcp: &[Binding]) -> bool {
    let known = |id| members.iter().any(|member| member.id == id);
    let distinct = |all: &[Binding]| {
        all.iter().enumerate().all(|(at, binding)| {
            !all[..at].iter().any(|other| other.owner == binding.owner && other.id == binding.id)
        })
    };
    (2..=MAX_MEMBERS).contains(&members.len())
        && receiver != HOST
        && known(HOST)
        && known(receiver)
        && members.iter().enumerate().all(|(at, member)| {
            (1..=254).contains(&member.id)
                && member.max_payload as usize <= MAX_UDP_PAYLOAD
                && member.max_tcp_data as usize <= MAX_TCP_DATA
                && !members[..at].iter().any(|other| other.id == member.id)
                && udp.iter().chain(tcp).filter(|binding| binding.owner == member.id).count()
                    <= MAX_BINDINGS
        })
        && udp.iter().chain(tcp).all(|binding| {
            known(binding.owner)
                && is_name(&binding.id)
                && binding.port != 0
                && owns(binding.owner, binding.addr)
        })
        && distinct(udp)
        && distinct(tcp)
}

/// Whether a member may bind this address.
pub fn owns(member: u8, bound: [u8; 4]) -> bool {
    bound == [0; 4] || bound == address(member)
}

/// The name that a member gives one of its ports.
fn is_name(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b":._-".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::string::ToString;
    use std::vec;

    const A: Endpoint = Endpoint { address: [10, 89, 0, 2], port: 49152 };
    const B: Endpoint = Endpoint { address: [10, 89, 0, 1], port: 8080 };

    #[test]
    fn a_datagram_keeps_its_bytes() {
        let frame = [1, 0, 0, 0, 10, 89, 0, 2, 10, 89, 0, 1, 0xc0, 0, 0x1f, 0x90, b'h', b'i'];
        let datagram = Datagram { from: A, to: B, data: b"hi" };
        assert_eq!(datagram.encode(), frame);
        assert_eq!(Datagram::decode(&frame, 2), Ok(datagram));
        assert!(Datagram::decode(&frame, 1).is_err());
        assert!(Datagram::decode(&frame[..15], 9).is_err());
        for at in 0..4 {
            let mut other = frame;
            other[at] ^= 2;
            assert!(Datagram::decode(&other, 2).is_err());
        }
    }

    #[test]
    fn a_tcp_frame_keeps_its_bytes() {
        let bytes = [
            0x54, 1, 3, 2, 1, 2, 3, 4, 10, 89, 0, 2, 10, 89, 0, 1, 0xc0, 0, 0x1f, 0x90, 0, 0, 0, 0, 7,
        ];
        let id = StreamId { origin: 2, serial: 0x0102_0304 };
        let data = TcpFrame { kind: TcpKind::Data, id, from: A, to: B, value: 0, data: &[7] };
        assert_eq!(data.encode(), bytes);
        assert_eq!(TcpFrame::decode(&bytes), Ok(data));
        let value = |kind, value| {
            TcpFrame::decode(&TcpFrame { kind, id, from: A, to: B, value, data: &[] }.encode())
                .is_ok()
        };
        for (kind, least, most) in [
            (TcpKind::Open, 1, TCP_WINDOW),
            (TcpKind::Accept, 1, TCP_WINDOW),
            (TcpKind::Credit, 1, TCP_WINDOW),
            (TcpKind::Reset, 1, 4095),
            (TcpKind::Refuse, 1, 4095),
            (TcpKind::Fin, 0, 0),
            (TcpKind::ReadStop, 0, 0),
            (TcpKind::Close, 0, 0),
        ] {
            assert!(value(kind, least) && value(kind, most), "{kind:?}");
            assert!(!value(kind, most + 1) && (least == 0 || !value(kind, 0)), "{kind:?}");
        }
        assert!(!value(TcpKind::Data, 0));
        for (at, byte) in [(0, 0), (1, 2), (2, 0), (2, 10), (3, 0), (3, 255), (23, 1)] {
            let mut other = bytes;
            other[at] = byte;
            assert!(TcpFrame::decode(&other).is_err(), "{at} {byte}");
        }
        let long = TcpFrame { data: &vec![0; MAX_TCP_DATA + 1], ..data }.encode();
        assert!(TcpFrame::decode(&long).is_err());
        assert!(TcpFrame::decode(&long[..long.len() - 1]).is_ok());
    }

    fn directory() -> Control {
        let binding = |owner, id: &str, port| Binding {
            owner,
            id: id.to_string(),
            addr: [0; 4],
            port,
        };
        Control::Directory {
            receiver: 2,
            members: vec![
                Member { id: 1, max_payload: 65507, max_tcp_data: 16384 },
                Member { id: 2, max_payload: 1200, max_tcp_data: 0 },
            ],
            bindings: vec![binding(1, "3:4", 53)],
            tcp_bindings: vec![binding(2, "3:4", 80)],
        }
    }

    /// The text is what `JSON.stringify` makes of the same message, apart from
    /// the order of its fields.
    #[test]
    fn control_messages_are_the_json_that_older_members_send() {
        let text = r#"{"version":1,"type":"directory","self":2,"members":[{"id":1,"maxPayload":65507,"maxTcpData":16384},{"id":2,"maxPayload":1200,"maxTcpData":0}],"bindings":[{"owner":1,"id":"3:4","addr":[0,0,0,0],"port":53}],"tcpBindings":[{"owner":2,"id":"3:4","addr":[0,0,0,0],"port":80}]}"#;
        assert_eq!(String::from_utf8(directory().encode()).unwrap(), text);
        assert_eq!(Control::decode(text.as_bytes()), Ok(directory()));
        // Members from before TCP leave its fields out.
        let old = r#"{"version":1,"type":"directory","self":2,"members":[{"id":1,"maxPayload":9},{"maxPayload":9,"id":2}],"bindings":[]}"#;
        let Ok(Control::Directory { members, tcp_bindings, .. }) = Control::decode(old.as_bytes()) else {
            panic!()
        };
        assert_eq!((members[1].max_tcp_data, tcp_bindings.len()), (0, 0));
        for (control, text) in [
            (Control::Hello, r#"{"version":1,"type":"hello"}"#),
            (
                Control::Bind { id: "a".into(), addr: [10, 89, 0, 2], port: 5 },
                r#"{"version":1,"type":"bind","id":"a","addr":[10,89,0,2],"port":5}"#,
            ),
            (Control::Unbind { id: "a".into() }, r#"{"version":1,"type":"unbind","id":"a"}"#),
            (
                Control::Listen { id: "a".into(), addr: [0; 4], port: 5 },
                r#"{"version":1,"type":"listen","id":"a","addr":[0,0,0,0],"port":5}"#,
            ),
            (Control::Unlisten { id: "a".into() }, r#"{"version":1,"type":"unlisten","id":"a"}"#),
        ] {
            assert_eq!(String::from_utf8(control.encode()).unwrap(), text);
            assert_eq!(Control::decode(text.as_bytes()), Ok(control));
        }
    }

    #[test]
    fn a_control_message_that_makes_no_sense_is_refused() {
        let text = String::from_utf8(directory().encode()).unwrap();
        for (from, to) in [
            (r#""version":1"#, r#""version":2"#),
            (r#""self":2"#, r#""self":1"#),
            (r#""self":2"#, r#""self":3"#),
            (r#"{"id":2"#, r#"{"id":1"#),
            (r#"{"id":2"#, r#"{"id":255"#),
            ("65507", "65508"),
            ("16384", "16385"),
            (r#""owner":1"#, r#""owner":3"#),
            (r#""port":53"#, r#""port":0"#),
            (r#""port":53"#, r#""port":65536"#),
            (r#""port":53"#, r#""port":5.5"#),
            ("[0,0,0,0],\"port\":53", "[10,89,0,2],\"port\":53"),
            ("[0,0,0,0]", "[0,0,0]"),
            (r#""id":"3:4""#, r#""id":"""#),
            (r#""id":"3:4""#, r#""id":"a b""#),
            ("directory", "other"),
        ] {
            let other = text.replacen(from, to, 1);
            assert_ne!(other, text, "{from}");
            assert!(Control::decode(other.as_bytes()).is_err(), "{to}");
        }
        let Control::Directory { receiver, members, bindings, .. } = directory() else { panic!() };
        let many = |count: usize, repeated: bool| Control::Directory {
            receiver,
            members: members.clone(),
            bindings: (0..count)
                .map(|at| Binding { id: std::format!("{}", if repeated { 0 } else { at }), ..bindings[0].clone() })
                .collect(),
            tcp_bindings: vec![],
        };
        assert!(Control::decode(&many(MAX_BINDINGS, false).encode()).is_ok());
        assert!(Control::decode(&many(MAX_BINDINGS + 1, false).encode()).is_err());
        assert!(Control::decode(&many(2, true).encode()).is_err());
        assert!(Control::decode(b"[]").is_err());
    }
}
