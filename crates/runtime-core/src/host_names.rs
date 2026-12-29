//! Names of computers, as `getaddrinfo` asks for them: which are an address, and
//! which nobody can have. The rest goes to whoever can look them up.

use wasm_posix_shared::Errno;

const LONGEST_LABEL: usize = 63;
/// With the length before each label and the empty one at the end.
const LONGEST_NAME: usize = 255;

/// The address that `name` is, in one of the decimal forms that `inet_aton`
/// reads: `a`, `a.b`, `a.b.c` and `a.b.c.d`. The last part has all bits that are
/// left. A name of digits and dots that is none of these is `ENOENT`, not a
/// name to look up.
pub fn numeric(name: &[u8]) -> Result<Option<[u8; 4]>, Errno> {
    if name.is_empty() || !name.iter().all(|byte| byte.is_ascii_digit() || *byte == b'.') {
        return Ok(None);
    }
    let count = name.split(|byte| *byte == b'.').count();
    if count > 4 {
        return Err(Errno::ENOENT);
    }
    let mut address = 0u64;
    for (index, part) in name.split(|byte| *byte == b'.').enumerate() {
        let bits = if index + 1 == count { 8 * (5 - count) } else { 8 };
        let value = part.iter().try_fold(0u64, |value, digit| {
            Some(10 * value + u64::from(digit - b'0')).filter(|value| *value < 1 << bits)
        });
        let value = value.filter(|_| !part.is_empty()).ok_or(Errno::ENOENT)?;
        address = address << bits | value;
    }
    Ok(Some((address as u32).to_be_bytes()))
}

/// `ENOENT` for a name that DNS cannot have. A dot at the end is that of the
/// root.
pub fn check(name: &[u8]) -> Result<(), Errno> {
    let labels = name.strip_suffix(b".").unwrap_or(name);
    let fits = |label: &[u8]| {
        let end = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_alphanumeric);
        label.len() <= LONGEST_LABEL
            && end(label.first())
            && end(label.last())
            && label.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
    };
    if labels.len() + 2 > LONGEST_NAME || !labels.split(|byte| *byte == b'.').all(fits) {
        return Err(Errno::ENOENT);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn digits_and_dots_are_an_address_or_nothing() {
        for (name, address) in [
            ("2130706433", [127, 0, 0, 1]),
            ("127.1", [127, 0, 0, 1]),
            ("127.1.1", [127, 1, 0, 1]),
            ("127.0.0.1", [127, 0, 0, 1]),
            ("010.010.010.010", [10; 4]),
            ("4294967295", [255; 4]),
            ("255.16777215", [255; 4]),
            ("255.255.65535", [255; 4]),
        ] {
            assert_eq!(numeric(name.as_bytes()), Ok(Some(address)), "{name}");
        }
        for name in ["4294967296", "256.1", "1.16777216", "1.256.1", "1.2.65536", "1.2.3.256",
            "99999999999999999999999999", ".", ".1", "1.", "1..2", "1.2.3.4.5"] {
            assert_eq!(numeric(name.as_bytes()), Err(Errno::ENOENT), "{name}");
        }
        assert_eq!(numeric(b"example.com"), Ok(None));
        assert_eq!(numeric(b""), Ok(None));
    }

    fn of_labels(lengths: &[usize]) -> Vec<u8> {
        lengths.iter().map(|length| "a".repeat(*length)).collect::<Vec<_>>().join(".").into_bytes()
    }

    #[test]
    fn a_name_has_the_form_and_the_length_that_dns_allows() {
        let longest = of_labels(&[63, 63, 63, 61]);
        for name in [&b"example.com"[..], b"example.com.", b"a-1", &longest, &[&longest[..], b"."].concat()] {
            assert_eq!(check(name), Ok(()));
        }
        for name in [&of_labels(&[3, 64, 3])[..], &of_labels(&[63, 63, 63, 62]), b"", b".", b".example.com",
            b"example..com", b"-example.com", b"example-.com", "m\u{fc}nich.example".as_bytes(), b"a_b"] {
            assert_eq!(check(name), Err(Errno::ENOENT));
        }
    }
}
