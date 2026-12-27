//! NNG's request and reply frames, in which KiCad's API sends its messages.

use std::io::{self, Read, Write};

/// Largest reply accepted.
const MAX_REPLY: u64 = 64 * 1024 * 1024;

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
}
