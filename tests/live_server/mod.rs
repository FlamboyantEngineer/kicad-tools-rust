//! The Unix socket protocol shared by the stand-ins for KiCad in the live tests.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

use kicad_tools::live::proto::Message;

#[allow(
    dead_code,
    reason = "each integration suite simulates different replies"
)]
pub enum Answer {
    Give(Message),
    /// `AS_OK` without a message.
    Bare,
    Status(&'static str, Option<String>),
    Hang,
    /// Send only the header of a reply of this length.
    Head(u64),
    Close,
}

pub fn serve(mut stream: UnixStream, answer: impl Fn(&str, &Message) -> Answer) {
    let mut hello = [0; 8];
    if stream.read_exact(&mut hello).is_err() {
        return;
    }
    if stream.write_all(b"\0SP\0\0\x31\0\0").is_err() {
        return;
    }
    let mut head = [0; 9];
    while stream.read_exact(&mut head).is_ok() {
        let len = u64::from_be_bytes(head[1..].try_into().unwrap());
        let mut body = vec![0; usize::try_from(len).unwrap()];
        stream.read_exact(&mut body).unwrap();
        let (id, bytes) = body.split_at(4);
        let request = Message::decode("common.ApiRequest", bytes).unwrap();
        let command = request
            .message("message")
            .and_then(Message::unpack)
            .unwrap();
        let mut reply = Message::new("common.ApiResponse").with("header.kicad_token", "token");
        match answer(request.text("header.client_name"), &command) {
            Answer::Give(message) => {
                reply
                    .set("status.status", "AS_OK")
                    .set("message", message.pack());
            }
            Answer::Bare => {
                reply.set("status.status", "AS_OK");
            }
            Answer::Status(status, why) => {
                reply.set("status.status", status);
                if let Some(why) = why {
                    reply.set("status.error_message", why);
                }
            }
            Answer::Hang => continue,
            Answer::Close => return,
            Answer::Head(len) => {
                let mut out = vec![1];
                out.extend_from_slice(&len.to_be_bytes());
                let _ = stream.write_all(&out);
                continue;
            }
        }
        let bytes = reply.encode();
        let mut out = Vec::with_capacity(13 + bytes.len());
        out.push(1);
        out.extend_from_slice(&(bytes.len() as u64 + 4).to_be_bytes());
        out.extend_from_slice(id);
        out.extend_from_slice(&bytes);
        // A timeout test can close the socket before the late reply.
        if stream.write_all(&out).is_err() {
            return;
        }
    }
}

pub fn listen(listener: &UnixListener, answer: impl Fn(&str, &Message) -> Answer + Sync) {
    std::thread::scope(|scope| {
        for stream in listener.incoming() {
            scope.spawn(|| serve(stream.unwrap(), &answer));
        }
    });
}

/// Bind before the client can connect so startup doesn't depend on scheduling.
pub fn start(path: &Path, answer: impl Fn(&str, &Message) -> Answer + Send + Sync + 'static) {
    let listener = UnixListener::bind(path).unwrap();
    std::thread::spawn(move || listen(&listener, answer));
}
