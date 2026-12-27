//! A stand-in for KiCad on a socket, for the tests of this crate. No KiCad runs.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::proto::Message;
use super::{ApiError, Client, Options};

/// What the stand-in for KiCad does with a command.
pub(crate) enum Answer {
    Reply(&'static str, Message),
    Hang,
    /// Answers `AS_OK` and ends the connection, as a KiCad that is closed does. An empty message is logged then.
    Quit,
}

pub(crate) fn ok() -> Answer {
    Answer::Reply("AS_OK", Message::new("google.protobuf.Empty"))
}

pub(crate) fn version(major: i64) -> Answer {
    let version = Message::new("common.commands.GetVersionResponse");
    Answer::Reply("AS_OK", version.with("version.major", major))
}

/// Answers one connection as KiCad does.
fn serve(
    mut stream: UnixStream,
    token: &str,
    answer: &impl Fn(&Message) -> Answer,
    log: &mpsc::Sender<Message>,
) {
    let mut hello = [0; 8];
    stream.read_exact(&mut hello).unwrap();
    stream.write_all(b"\0SP\0\0\x31\0\0").unwrap();
    let mut head = [0; 9];
    while stream.read_exact(&mut head).is_ok() {
        let len = u64::from_be_bytes(head[1..].try_into().unwrap());
        let mut body = vec![0; len as usize];
        stream.read_exact(&mut body).unwrap();
        let request = Message::decode("common.ApiRequest", &body[4..]).unwrap();
        let command = request.message("message").and_then(Message::unpack);
        let command = command.unwrap();
        // A test that no longer listens is over.
        let _ = log.send(command.clone());
        let given = request.text("header.kicad_token");
        let answer = if given.is_empty() || given == token {
            answer(&command)
        } else {
            Answer::Reply("AS_TOKEN_MISMATCH", Message::new("google.protobuf.Empty"))
        };
        let quits = matches!(answer, Answer::Quit);
        let (status, message) = match answer {
            Answer::Reply(status, message) => (status, message),
            Answer::Quit => ("AS_OK", Message::new("google.protobuf.Empty")),
            Answer::Hang => continue,
        };
        let reply = Message::new("common.ApiResponse")
            .with("header.kicad_token", token)
            .with("status.status", status)
            .with("status.error_message", "why")
            .with("message", message.pack())
            .encode();
        let mut out = vec![1];
        out.extend_from_slice(&(reply.len() as u64 + 4).to_be_bytes());
        out.extend_from_slice(&body[..4]);
        out.extend_from_slice(&reply);
        stream.write_all(&out).unwrap();
        if quits {
            drop(stream);
            // As above.
            let _ = log.send(Message::new("google.protobuf.Empty"));
            return;
        }
    }
}

/// Removes the socket's file.
pub(crate) struct Socket(pub PathBuf);

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Connects to a stand-in for KiCad. The commands it gets arrive at the receiver.
pub(crate) fn kicad(
    answer: impl Fn(&Message) -> Answer + Send + Sync + 'static,
) -> (Result<Client, ApiError>, mpsc::Receiver<Message>, Socket) {
    kicad_with("token", answer)
}

/// [`kicad`] whose token is `token`.
pub(crate) fn kicad_with(
    token: &'static str,
    answer: impl Fn(&Message) -> Answer + Send + Sync + 'static,
) -> (Result<Client, ApiError>, mpsc::Receiver<Message>, Socket) {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let name = format!("kicad-tools-test-{}-{count}.sock", std::process::id());
    let path = std::env::temp_dir().join(name);
    let listener = UnixListener::bind(&path).unwrap();
    let (log, seen) = mpsc::channel();
    std::thread::spawn(move || {
        std::thread::scope(|scope| {
            for stream in listener.incoming() {
                scope.spawn(|| serve(stream.unwrap(), token, &answer, &log));
            }
        });
    });
    let options = Options {
        timeout: Duration::from_millis(300),
        busy_wait: Duration::from_secs(5),
        ..Options::default()
    };
    (Client::open(&path, options), seen, Socket(path))
}
