//! HTTP/1.x messages (RFC 9110 and RFC 9112).
use alloc::{string::String, vec::Vec};

/// Why a message cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed(pub &'static str);

/// One header field, as it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub name: String,
    pub value: Vec<u8>,
}

impl Header {
    pub fn new(name: &str, value: &[u8]) -> Self {
        Self { name: name.into(), value: value.into() }
    }

    pub fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
}

/// The value of the last field with this name.
pub fn last<'a>(headers: &'a [Header], name: &str) -> Option<&'a [u8]> {
    headers.iter().rev().find(|header| header.is(name)).map(|header| header.value.as_slice())
}

/// Whether a comma-separated list, spread over all fields with this name,
/// holds `item`.
pub fn lists(headers: &[Header], name: &str, item: &str) -> bool {
    headers.iter().filter(|header| header.is(name)).any(|header| has_item(&header.value, item))
}

fn has_item(value: &[u8], item: &str) -> bool {
    value
        .split(|&byte| byte == b',')
        .any(|part| part.trim_ascii().eq_ignore_ascii_case(item.as_bytes()))
}

/// A field name or method: RFC 9110's `token`.
pub fn is_token(text: &[u8]) -> bool {
    !text.is_empty()
        && text
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte))
}

/// How a request's body ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyLength {
    Known(usize),
    Chunked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHead {
    pub method: String,
    pub target: String,
    /// The client speaks HTTP/1.0: no chunked answers, and the connection
    /// ends after the answer unless it asks otherwise.
    pub http_1_0: bool,
    pub headers: Vec<Header>,
    pub body: BodyLength,
}

impl RequestHead {
    /// Whether the client wants to send another request on this connection.
    pub fn keeps_alive(&self) -> bool {
        let connection = last(&self.headers, "connection").unwrap_or_default();
        !has_item(connection, "close") && (!self.http_1_0 || has_item(connection, "keep-alive"))
    }
}

/// Reads a request's head. Returns it with its length, or `None` until all of
/// it has arrived.
///
/// RFC 9112 §2.2 allows a bare LF as a line ending. A head may use either
/// ending, but not both, and no other CR.
pub fn request_head(input: &[u8]) -> Result<Option<(RequestHead, usize)>, Malformed> {
    let Some(first) = find(input, b'\n', 0) else { return Ok(None) };
    let crlf = first > 0 && input[first - 1] == b'\r';
    let mut lines: Vec<&[u8]> = Vec::new();
    let mut start = 0;
    while let Some(end) = find(input, b'\n', start) {
        let line = &input[start..end];
        let line = match (crlf, line.strip_suffix(b"\r")) {
            (true, Some(line)) => line,
            (false, None) => line,
            _ => return Err(Malformed("mixed line endings")),
        };
        if line.contains(&b'\r') {
            return Err(Malformed("a bare CR"));
        }
        start = end + 1;
        if line.is_empty() {
            return request_lines(&lines).map(|head| Some((head, start)));
        }
        lines.push(line);
    }
    Ok(None)
}

fn request_lines(lines: &[&[u8]]) -> Result<RequestHead, Malformed> {
    let (request_line, fields) = lines.split_first().ok_or(Malformed("no request line"))?;
    let mut words = request_line.split(|&byte| byte == b' ').map(String::from_utf8_lossy);
    let mut word = || {
        words.next().filter(|word| !word.is_empty()).ok_or(Malformed("an incomplete request line"))
    };
    let (method, target, version) = (word()?, word()?, word()?);
    let headers: Vec<Header> = fields
        .iter()
        .filter_map(|line| {
            let colon = line.iter().position(|&byte| byte == b':').filter(|&colon| colon > 0)?;
            Some(Header {
                name: String::from_utf8_lossy(line[..colon].trim_ascii()).into_owned(),
                value: line[colon + 1..].trim_ascii().into(),
            })
        })
        .collect();
    let mut length = None;
    for value in headers.iter().filter(|header| header.is("content-length")) {
        for value in value.value.split(|&byte| byte == b',') {
            let value = decimal(value.trim_ascii()).ok_or(Malformed("a bad Content-Length"))?;
            if length.is_some_and(|length| length != value) {
                return Err(Malformed("two different Content-Lengths"));
            }
            length = Some(value);
        }
    }
    let body = match (lists(&headers, "transfer-encoding", "chunked"), length) {
        (true, Some(_)) => return Err(Malformed("a Content-Length beside chunks")),
        (true, None) => BodyLength::Chunked,
        (false, length) => BodyLength::Known(length.unwrap_or(0)),
    };
    Ok(RequestHead {
        method: method.into_owned(),
        target: target.into_owned(),
        http_1_0: version == "HTTP/1.0",
        headers,
        body,
    })
}

fn decimal(text: &[u8]) -> Option<usize> {
    if text.is_empty() || !text.iter().all(u8::is_ascii_digit) {
        return None;
    }
    core::str::from_utf8(text).ok()?.parse().ok()
}

fn find(input: &[u8], byte: u8, from: usize) -> Option<usize> {
    input[from..].iter().position(|&other| other == byte).map(|at| from + at)
}

/// Reads a chunked body piece by piece (RFC 9112 §7.1).
#[derive(Debug, Default)]
pub struct Chunks {
    state: ChunkState,
    pub body: Vec<u8>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ChunkState {
    #[default]
    Size,
    Data(usize),
    DataEnd,
    Trailer,
    Done,
}

impl Chunks {
    /// Reads what it can of `input` and returns how much that was. The rest
    /// has to come again with more behind it, or follows the body.
    pub fn read(&mut self, input: &[u8]) -> Result<usize, Malformed> {
        let mut at = 0;
        loop {
            let rest = &input[at..];
            match self.state {
                ChunkState::Size => {
                    let Some(line) = crlf_line(rest) else { return Ok(at) };
                    let size = chunk_size(line)?;
                    self.state =
                        if size == 0 { ChunkState::Trailer } else { ChunkState::Data(size) };
                    at += line.len() + 2;
                }
                ChunkState::Data(left) => {
                    let taken = left.min(rest.len());
                    self.body
                        .try_reserve(taken)
                        .map_err(|_| Malformed("a body that does not fit in memory"))?;
                    self.body.extend_from_slice(&rest[..taken]);
                    at += taken;
                    if taken < left {
                        self.state = ChunkState::Data(left - taken);
                        return Ok(at);
                    }
                    self.state = ChunkState::DataEnd;
                }
                ChunkState::DataEnd => {
                    let Some(end) = rest.first_chunk::<2>() else { return Ok(at) };
                    if end != b"\r\n" {
                        return Err(Malformed("a chunk longer than it says"));
                    }
                    self.state = ChunkState::Size;
                    at += 2;
                }
                ChunkState::Trailer => {
                    let Some(line) = crlf_line(rest) else { return Ok(at) };
                    at += line.len() + 2;
                    if line.is_empty() {
                        self.state = ChunkState::Done;
                    }
                }
                ChunkState::Done => return Ok(at),
            }
        }
    }

    pub fn done(&self) -> bool {
        self.state == ChunkState::Done
    }
}

/// The text before the first CRLF.
fn crlf_line(input: &[u8]) -> Option<&[u8]> {
    input.windows(2).position(|pair| pair == b"\r\n").map(|end| &input[..end])
}

fn chunk_size(line: &[u8]) -> Result<usize, Malformed> {
    let bad = Malformed("a bad chunk size");
    let digits = line.split(|&byte| byte == b';').next().unwrap_or_default().trim_ascii_end();
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_hexdigit) {
        return Err(bad);
    }
    let digits = core::str::from_utf8(digits).map_err(|_| bad)?;
    usize::from_str_radix(digits, 16).map_err(|_| bad)
}

/// What a response body's length is announced as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    Length(usize),
    Chunked,
    /// The status or the method rules a body out.
    NoBody,
}

/// Writes a response's head. `headers` describe the response the host
/// received, whose connection and whose encoding it has already undone, so
/// the fields about those are left out.
pub fn write_response_head(
    out: &mut Vec<u8>,
    http_1_0: bool,
    status: u16,
    reason: &[u8],
    headers: &[Header],
    framing: Framing,
) {
    out.extend_from_slice(if http_1_0 { b"HTTP/1.0 " } else { b"HTTP/1.1 " });
    out.extend_from_slice(alloc::format!("{status} ").as_bytes());
    out.extend_from_slice(reason);
    out.extend_from_slice(b"\r\n");
    const UNDONE: [&str; 5] =
        ["transfer-encoding", "content-encoding", "content-length", "connection", "keep-alive"];
    for header in headers {
        if !UNDONE.iter().any(|name| header.is(name)) {
            out.extend_from_slice(header.name.as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(&header.value);
            out.extend_from_slice(b"\r\n");
        }
    }
    match framing {
        Framing::Length(length) => {
            out.extend_from_slice(alloc::format!("Content-Length: {length}\r\n").as_bytes())
        }
        Framing::Chunked => out.extend_from_slice(b"Transfer-Encoding: chunked\r\n"),
        Framing::NoBody => {}
    }
    out.extend_from_slice(b"\r\n");
}

/// Writes one chunk of a body. An empty chunk would end the body, so `data`
/// must not be empty.
pub fn write_chunk(out: &mut Vec<u8>, data: &[u8]) {
    debug_assert!(!data.is_empty());
    out.extend_from_slice(alloc::format!("{:x}\r\n", data.len()).as_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(b"\r\n");
}

pub const LAST_CHUNK: &[u8] = b"0\r\n\r\n";

/// Reads an HTTP date in the form servers must send (RFC 9110 §5.6.7,
/// IMF-fixdate), as seconds since 1970.
pub fn date(text: &[u8]) -> Option<i64> {
    // Sun, 06 Nov 1994 08:49:37 GMT
    let text = core::str::from_utf8(text).ok().filter(|text| text.len() == 29)?;
    let number = |from: usize, to: usize| {
        let digits = text.get(from..to)?;
        digits.bytes().all(|byte| byte.is_ascii_digit()).then(|| digits.parse::<i64>().ok())?
    };
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let month = MONTHS.as_bytes().chunks(3).position(|name| name == &text.as_bytes()[8..11])?;
    let punctuation = [(3, ", "), (7, " "), (11, " "), (16, " "), (19, ":"), (22, ":")];
    if punctuation.iter().any(|&(at, mark)| !text.as_bytes()[at..].starts_with(mark.as_bytes()))
        || !text.ends_with(" GMT")
    {
        return None;
    }
    let (day, year) = (number(5, 7)?, number(12, 16)?);
    let (hour, minute, second) = (number(17, 19)?, number(20, 22)?, number(23, 25)?);
    // Days from the civil date, counting years from March.
    let month = month as i64 + 1;
    let year = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = 365 * year + year / 4 - year / 100 + year / 400 + day_of_year - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(text: &str) -> Result<Option<(RequestHead, usize)>, Malformed> {
        request_head(text.as_bytes())
    }

    #[test]
    fn a_head_is_read_once_its_blank_line_arrives() {
        let text = "GET /a?b HTTP/1.1\r\nHost: x\r\nX-One:  1 \r\n\r\nrest";
        for end in 0..text.len() - 4 {
            assert_eq!(head(&text[..end]), Ok(None), "{end}");
        }
        let (request, length) = head(text).unwrap().unwrap();
        assert_eq!(&text[length..], "rest");
        assert_eq!((request.method.as_str(), request.target.as_str()), ("GET", "/a?b"));
        assert_eq!(request.headers, [Header::new("Host", b"x"), Header::new("X-One", b"1")]);
        assert_eq!(request.body, BodyLength::Known(0));
        assert!(request.keeps_alive());
    }

    #[test]
    fn a_head_uses_one_kind_of_line_ending() {
        let (request, _) = head("POST / HTTP/1.0\nContent-Length: 4\n\n").unwrap().unwrap();
        assert_eq!(request.body, BodyLength::Known(4));
        assert!(!request.keeps_alive());
        for text in [
            "GET / HTTP/1.0\nHost: x\r\n\n",
            "GET / HTTP/1.1\r\nHost: x\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\rb\r\n\r\n",
        ] {
            assert!(head(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_body_has_one_length() {
        let with = |fields: &str| {
            head(&alloc::format!("POST / HTTP/1.1\r\n{fields}\r\n\r\n"))
                .map(|head| head.unwrap().0.body)
        };
        assert_eq!(with("Content-Length: 3, 3"), Ok(BodyLength::Known(3)));
        assert_eq!(with("Transfer-Encoding: gzip, Chunked"), Ok(BodyLength::Chunked));
        for fields in [
            "Content-Length: 3\r\nContent-Length: 4",
            "Content-Length: -1",
            "Content-Length: ",
            "Content-Length: 99999999999999999999999",
            "Content-Length: 3\r\nTransfer-Encoding: chunked",
        ] {
            assert!(with(fields).is_err(), "{fields:?}");
        }
        assert!(head("GET /\r\n\r\n").is_err());
        assert!(head("\r\n\r\n").is_err());
    }

    #[test]
    fn connections_stay_open_by_version() {
        for (version, connection, stays) in [
            ("1.1", "", true),
            ("1.1", "Connection: Upgrade, Close\r\n", false),
            ("1.0", "", false),
            ("1.0", "Connection: Keep-Alive\r\n", true),
        ] {
            let text = alloc::format!("GET / HTTP/{version}\r\n{connection}\r\n");
            assert_eq!(head(&text).unwrap().unwrap().0.keeps_alive(), stays, "{text:?}");
        }
    }

    #[test]
    fn chunks_can_arrive_in_any_pieces() {
        let text = b"4;name=x\r\nabcd\r\n0A\r\n0123456789\r\n0\r\nTrailer: 1\r\n\r\nnext";
        for piece in 1..text.len() {
            let mut chunks = Chunks::default();
            let mut held: Vec<u8> = Vec::new();
            for part in text.chunks(piece) {
                held.extend_from_slice(part);
                let taken = chunks.read(&held).unwrap();
                held.drain(..taken);
            }
            assert!(chunks.done());
            assert_eq!(chunks.body, b"abcd0123456789");
            assert_eq!(held, b"next");
        }
        for text in ["x\r\n", "\r\n", "-1\r\n", "1\r\nabc", "fffffffffffffffff\r\n"] {
            assert!(Chunks::default().read(text.as_bytes()).is_err(), "{text:?}");
        }
    }

    #[test]
    fn dates_are_read_as_servers_must_write_them() {
        assert_eq!(date(b"Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(date(b"Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(date(b"Tue, 29 Feb 2028 23:59:59 GMT"), Some(1_835_481_599));
        for text in ["", "Sunday, 06-Nov-94 08:49:37 GMT", "Sun, 06 Nov 1994 08:49:37 UTC"] {
            assert_eq!(date(text.as_bytes()), None, "{text:?}");
        }
    }
}
