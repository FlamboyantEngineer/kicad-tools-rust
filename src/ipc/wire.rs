//! The two encodings KiCad's API uses: Protocol Buffers messages, of which only strings,
//! numbers and nested messages are needed, inside NNG's request/reply frames.

use std::io::{self, Read, Write};

/// Largest reply accepted.
const MAX_REPLY: u64 = 64 * 1024 * 1024;

/// A message being written.
#[derive(Debug, Clone, Default)]
pub(super) struct Message(pub Vec<u8>);

impl Message {
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }

    /// Adds a number, enumeration or flag.
    pub fn number(mut self, field: u32, v: u64) -> Self {
        self.varint(u64::from(field) << 3);
        self.varint(v);
        self
    }

    /// Adds bytes: a string or a nested message.
    pub fn bytes(mut self, field: u32, v: impl AsRef<[u8]>) -> Self {
        let v = v.as_ref();
        self.varint(u64::from(field) << 3 | 2);
        self.varint(v.len() as u64);
        self.0.extend_from_slice(v);
        self
    }
}

/// One field of a received message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Value<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

/// A received message.
#[derive(Debug, Clone, Copy)]
pub(super) struct Fields<'a>(pub &'a [u8]);

impl<'a> Fields<'a> {
    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let (&b, rest) = self.0.split_first()?;
            self.0 = rest;
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    /// The bytes of every occurrence of `field`.
    pub fn all(self, field: u32) -> impl Iterator<Item = &'a [u8]> {
        self.iter().filter_map(move |(f, v)| match v {
            Value::Bytes(b) if f == field => Some(b),
            _ => None,
        })
    }

    /// The nested message in `field`; empty when absent.
    pub fn message(self, field: u32) -> Fields<'a> {
        Fields(self.all(field).last().unwrap_or_default())
    }

    /// The text in `field`; empty when absent.
    pub fn text(self, field: u32) -> String {
        String::from_utf8_lossy(self.message(field).0).into_owned()
    }

    /// The number in `field`; zero when absent, as Protocol Buffers has it.
    pub fn number(self, field: u32) -> u64 {
        self.iter()
            .filter_map(|(f, v)| match v {
                Value::Number(n) if f == field => Some(n),
                _ => None,
            })
            .last()
            .unwrap_or_default()
    }

    /// Every field with its number, up to the first malformed one.
    fn iter(mut self) -> impl Iterator<Item = (u32, Value<'a>)> {
        std::iter::from_fn(move || self.read())
    }

    fn read(&mut self) -> Option<(u32, Value<'a>)> {
        let key = self.varint()?;
        let value = match key & 7 {
            0 => Value::Number(self.varint()?),
            1 => Value::Bytes(self.take(8)?),
            2 => {
                let n = self.varint()?;
                Value::Bytes(self.take(usize::try_from(n).ok()?)?)
            }
            5 => Value::Bytes(self.take(4)?),
            _ => return None,
        };
        Some((u32::try_from(key >> 3).ok()?, value))
    }
}

const REQUESTER: u16 = 0x30;
const REPLIER: u16 = 0x31;

/// Exchanges NNG's greeting as the requesting side.
pub(super) fn greet(stream: &mut (impl Read + Write)) -> io::Result<()> {
    let hello = |protocol: u16| {
        let [a, b] = protocol.to_be_bytes();
        [0, b'S', b'P', 0, a, b, 0, 0]
    };
    stream.write_all(&hello(REQUESTER))?;
    stream.flush()?;
    let mut reply = [0; 8];
    stream.read_exact(&mut reply)?;
    if reply == hello(REPLIER) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the socket is not a KiCad API server",
        ))
    }
}

/// Why a request did not reach KiCad.
#[derive(Debug)]
struct Unsent(io::Error);

impl std::fmt::Display for Unsent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "KiCad was closed ({})", self.0)
    }
}

impl std::error::Error for Unsent {}

/// Whether KiCad cannot have carried out the request of an [`exchange`] that failed with `e`: it needs the whole
/// request, and not all of it could be written.
#[cfg(feature = "live")]
pub(super) fn is_unsent(e: &io::Error) -> bool {
    e.get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Unsent>)
}

/// Sends one request and waits for its reply.
pub(super) fn exchange(
    stream: &mut (impl Read + Write),
    id: u32,
    request: &[u8],
) -> io::Result<Vec<u8>> {
    // The top bit marks the last entry of the request's route.
    let id = (id | 0x8000_0000).to_be_bytes();
    let mut out = Vec::with_capacity(13 + request.len());
    out.push(1);
    out.extend_from_slice(&(request.len() as u64 + 4).to_be_bytes());
    out.extend_from_slice(&id);
    out.extend_from_slice(request);
    let sent = stream.write_all(&out).and_then(|()| stream.flush());
    sent.map_err(|e| io::Error::new(e.kind(), Unsent(e)))?;
    loop {
        let mut head = [0; 9];
        stream.read_exact(&mut head)?;
        let len = u64::from_be_bytes(head[1..].try_into().unwrap_or_default());
        if head[0] == 1 && len > MAX_REPLY {
            let mib = 1024 * 1024;
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!(
                    "the answer has {} MiB, and the limit is {} MiB",
                    len.div_ceil(mib),
                    MAX_REPLY / mib
                ),
            ));
        }
        if head[0] != 1 || len < 4 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the KiCad API sent a malformed reply",
            ));
        }
        let mut body = vec![0; len as usize];
        stream.read_exact(&mut body)?;
        // A late reply to an earlier request is skipped.
        if body[..4] == id {
            return Ok(body.split_off(4));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-LIVE-2.3
    #[cfg(feature = "live")]
    #[test]
    fn only_a_request_that_was_not_written_is_unsent() {
        /// Takes what is written when `open`, and never answers.
        struct Closed {
            open: bool,
        }
        impl Read for Closed {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        impl Write for Closed {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.open {
                    return Ok(bytes.len());
                }
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let lost = |open| exchange(&mut Closed { open }, 1, b"x").unwrap_err();
        assert!(is_unsent(&lost(false)));
        assert!(!is_unsent(&lost(true)));
        assert_eq!(lost(false).kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn messages_round_trip() {
        let m = Message::default()
            .number(1, 300)
            .bytes(2, "name")
            .bytes(2, "other")
            .bytes(3, Message::default().number(1, 7).0);
        let f = Fields(&m.0);
        assert_eq!(f.number(1), 300);
        assert_eq!(f.all(2).collect::<Vec<_>>(), [&b"name"[..], b"other"]);
        assert_eq!(f.message(3).number(1), 7);
        assert_eq!(f.number(9), 0);
        assert_eq!(f.text(9), "");
        // Cut short, it ends instead of failing.
        assert_eq!(Fields(&m.0[..m.0.len() - 1]).message(3).number(1), 0);
    }
}
