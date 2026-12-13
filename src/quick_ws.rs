//! Experimental one-turn WebSocket transport, independently of Quick auth.
//! No dialing, TLS configuration, endpoint discovery or credential access.
//! The caller must provide an authorized, authenticated stream with bounded
//! blocking I/O. Only controlled fixtures are currently qualified.
use crate::{
    journal::MAX_PAYLOAD,
    quick_codec::{Event, Turn},
};
use std::{
    io::{self, Read, Write},
    time::Instant,
};
use tungstenite::{
    Message, WebSocket, client::client_with_config, handshake::client::Request,
    protocol::WebSocketConfig,
};

const MAX_TURN_WIRE: usize = 8 * MAX_PAYLOAD;
const MAX_MESSAGES: usize = 8192;

fn invalid(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn deadline_error() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "Quick socket deadline")
}

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(8192)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_PAYLOAD + 1024)
        .max_message_size(Some(MAX_PAYLOAD))
        .max_frame_size(Some(MAX_PAYLOAD))
}

struct Bounded<S> {
    stream: S,
    deadline: Instant,
}
impl<S> Bounded<S> {
    fn check(&self) -> io::Result<()> {
        if Instant::now() >= self.deadline {
            Err(deadline_error())
        } else {
            Ok(())
        }
    }
}
impl<S: Read> Read for Bounded<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        let n = self.stream.read(buf)?;
        self.check()?;
        Ok(n)
    }
}
impl<S: Write> Write for Bounded<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.check()?;
        let n = self.stream.write(buf)?;
        self.check()?;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.check()?;
        self.stream.flush()?;
        self.check()
    }
}

fn socket_error(e: tungstenite::Error) -> io::Error {
    // The dependency can include headers, payloads, and URLs in errors.
    // Never forward those into UI or journal.
    match e {
        tungstenite::Error::Io(e) if e.kind() == io::ErrorKind::TimedOut => deadline_error(),
        tungstenite::Error::Io(e) if e.kind() == io::ErrorKind::WouldBlock => deadline_error(),
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => {
            io::Error::new(io::ErrorKind::UnexpectedEof, "Quick socket closed")
        }
        _ => invalid("Quick WebSocket exchange failed"),
    }
}

/// A candidate connection owns exactly one caller-supplied stream.
/// It cannot dial, authenticate or establish a remote Quick thread itself.
/// An error consumes the connection, preventing retries of uncertain sends.
pub struct TextSocket<S> {
    socket: WebSocket<Bounded<S>>,
}

impl<S: Read + Write> TextSocket<S> {
    /// Perform one RFC6455 upgrade on an already authenticated, approved
    /// stream. Caller MUST configure underlying read/write timeouts; the
    /// absolute deadline is checked around I/O, not an interrupt mechanism.
    /// No redirect, retries, TLS trust policy or implicit credentials.
    pub fn open(stream: S, request: Request, deadline: Instant) -> io::Result<Self> {
        let stream = Bounded { stream, deadline };
        stream.check()?;
        let (socket, response) = client_with_config(request, stream, Some(config()))
            .map_err(|_| invalid("Quick WebSocket upgrade failed"))?;
        socket.get_ref().check()?;
        if response.headers().contains_key("sec-websocket-extensions")
            || response.headers().contains_key("sec-websocket-protocol")
        {
            return Err(invalid("unexpected WebSocket negotiation"));
        }
        Ok(Self { socket })
    }

    /// One already-admitted text turn, on a dedicated, already established
    /// remote thread. Wire is the output of quick_codec::encode_text.
    /// Consumes the connection: no reconnect, resend, or implicit reuse.
    /// Success only means that the experimental decoder reached Complete.
    pub fn exchange(
        mut self,
        wire: Vec<u8>,
        scratch: &mut Vec<u8>,
        mut emit: impl FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        scratch.clear();
        if wire.is_empty() || wire.len() > MAX_PAYLOAD {
            return Err(invalid("invalid Quick outbound message"));
        }
        self.socket.get_ref().check()?;
        self.socket
            .send(Message::Binary(wire.into()))
            .map_err(socket_error)?;
        let mut turn = Turn::default();
        let mut budget = MAX_TURN_WIRE;
        for _ in 0..MAX_MESSAGES {
            self.socket.get_ref().check()?;
            let msg = self.socket.read().map_err(socket_error)?;
            self.socket.get_ref().check()?;
            match msg {
                Message::Binary(bytes) => {
                    budget = budget
                        .checked_sub(bytes.len())
                        .ok_or_else(|| invalid("Quick turn wire budget exceeded"))?;
                    turn.consume(&bytes, scratch, &mut emit)?;
                    self.socket.get_ref().check()?;
                    if turn == Turn::Complete {
                        return turn.finish();
                    }
                }
                Message::Ping(_) => self.socket.flush().map_err(socket_error)?,
                Message::Pong(_) => {}
                Message::Close(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Quick socket closed before terminal",
                    ));
                }
                _ => return Err(invalid("unexpected Quick WebSocket message")),
            }
        }
        Err(invalid("Quick turn message budget exceeded"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        journal::crc32,
        quick_codec::{Mode, encode_text},
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::json;
    use std::{os::unix::net::UnixStream, thread, time::Duration};
    use tungstenite::{
        accept_with_config,
        client::IntoClientRequest,
        protocol::frame::{
            Frame,
            coding::{Data, OpCode},
        },
    };

    const FIXTURE: &str = "wss://fixture.invalid/text";
    fn wire() -> Vec<u8> {
        let mut b = Vec::new();
        encode_text(
            &mut b,
            "11223344-5566-7788-99aa-bbccddeeff00",
            "00112233-4455-6677-8899-aabbccddeeff",
            "hello",
            Mode::Fast,
            "UTC",
            "en-US",
        )
        .unwrap();
        b
    }

    fn event(kind: &str, payload: serde_json::Value) -> Vec<u8> {
        let inner = json!({"type":kind,"payload":payload});
        let outer = json!({"payload":STANDARD.encode(inner.to_string())}).to_string();
        let header = b"\x0d:message-type\x07\x00\x05event";
        let mut b = Vec::new();
        b.extend_from_slice(&((16 + header.len() + outer.len()) as u32).to_be_bytes());
        b.extend_from_slice(&(header.len() as u32).to_be_bytes());
        b.extend_from_slice(&crc32(&b, b"").to_be_bytes());
        b.extend_from_slice(header);
        b.extend_from_slice(outer.as_bytes());
        b.extend_from_slice(&crc32(&b, b"").to_be_bytes());
        b
    }

    fn pair() -> (UnixStream, UnixStream) {
        let (a, b) = UnixStream::pair().unwrap();
        for s in [&a, &b] {
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            s.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        }
        (a, b)
    }
    fn open(a: UnixStream) -> TextSocket<UnixStream> {
        TextSocket::open(
            a,
            FIXTURE.into_client_request().unwrap(),
            Instant::now() + Duration::from_secs(4),
        )
        .unwrap()
    }
    fn server(b: UnixStream) -> WebSocket<UnixStream> {
        let mut s = accept_with_config(b, Some(config())).unwrap();
        assert_eq!(s.read().unwrap(), Message::Binary(wire().into()));
        s
    }

    #[test]
    fn actual_upgrade_ping_fragmented_binary_and_text_stream() {
        let (a, b) = pair();
        thread::scope(|scope| {
            let peer = scope.spawn(|| {
                let mut s = server(b);
                s.send(Message::Ping(b"probe".to_vec().into())).unwrap();
                assert_eq!(s.read().unwrap(), Message::Pong(b"probe".to_vec().into()));
                let mut frames = event("message_start", json!({}));
                frames.extend(event("text_delta", json!({"delta":"hello ñ"})));
                let split = frames.len() / 2;
                s.send(Message::Frame(Frame::message(
                    frames[..split].to_vec(),
                    OpCode::Data(Data::Binary),
                    false,
                )))
                .unwrap();
                s.send(Message::Frame(Frame::message(
                    frames[split..].to_vec(),
                    OpCode::Data(Data::Continue),
                    true,
                )))
                .unwrap();
                s.send(Message::Binary(
                    event(
                        "message_complete",
                        json!({"continuation_expected":false,"tool_calls":[]}),
                    )
                    .into(),
                ))
                .unwrap();
            });
            let mut answer = String::new();
            let mut scratch = Vec::new();
            open(a)
                .exchange(wire(), &mut scratch, |e| {
                    if let Event::Text(s) = e {
                        answer.push_str(s);
                    }
                    Ok(())
                })
                .unwrap();
            peer.join().unwrap();
            assert_eq!(answer, "hello ñ");
            assert!(scratch.is_empty());
        });
    }

    #[test]
    fn close_before_completion_and_unexpected_text_are_errors() {
        for close in [true, false] {
            let (a, b) = pair();
            thread::scope(|scope| {
                let peer = scope.spawn(|| {
                    let mut s = server(b);
                    s.send(Message::Binary(event("message_start", json!({})).into()))
                        .unwrap();
                    if close {
                        s.close(None).unwrap();
                    } else {
                        s.send(Message::Text("invalid".into())).unwrap();
                    }
                });
                assert!(
                    open(a)
                        .exchange(wire(), &mut Vec::new(), |_| Ok(()))
                        .is_err()
                );
                peer.join().unwrap();
            });
        }
    }

    #[test]
    fn oversized_fragment_and_callback_failure_never_complete() {
        for too_big in [true, false] {
            let (a, b) = pair();
            thread::scope(|scope| {
                let peer = scope.spawn(|| {
                    let mut s = server(b);
                    if too_big {
                        // Peer may close as soon as the oversize header is read.
                        let _ = s.send(Message::Binary(vec![0; MAX_PAYLOAD + 1].into()));
                    } else {
                        let mut frames = event("message_start", json!({}));
                        frames.extend(event("text_delta", json!({"delta":"x"})));
                        frames.extend(event("message_complete", json!({})));
                        s.send(Message::Binary(frames.into())).unwrap();
                    }
                });
                assert!(
                    open(a)
                        .exchange(wire(), &mut Vec::new(), |_| {
                            Err(io::Error::other("sink refused"))
                        })
                        .is_err()
                );
                peer.join().unwrap();
            });
        }
    }

    #[test]
    fn expired_deadline_refuses_before_upgrade() {
        let (a, _b) = pair();
        assert!(
            TextSocket::open(a, FIXTURE.into_client_request().unwrap(), Instant::now()).is_err()
        );
    }
}
