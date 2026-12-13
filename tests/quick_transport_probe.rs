//! Matched linked-size fixture: same request, EventStream and decoded text.
//! Only the candidate arm uses an in-memory RFC6455 upgrade/exchange.
#![cfg(feature = "quick-codec")]
use ovvu::quick_codec::{Event, Mode, encode_text};
const FRAMES: &[u8] = b"\x00\x00\x00\x68\x00\x00\x00\x16\x38\xb4\x56\xb4\x0d\x3a\x6d\x65\x73\x73\x61\x67\x65\x2d\x74\x79\x70\x65\x07\x00\x05\x65\x76\x65\x6e\x74\x7b\x22\x70\x61\x79\x6c\x6f\x61\x64\x22\x3a\x22\x65\x79\x4a\x30\x65\x58\x42\x6c\x49\x6a\x6f\x69\x62\x57\x56\x7a\x63\x32\x46\x6e\x5a\x56\x39\x7a\x64\x47\x46\x79\x64\x43\x49\x73\x49\x6e\x42\x68\x65\x57\x78\x76\x59\x57\x51\x69\x4f\x6e\x74\x39\x66\x51\x3d\x3d\x22\x7d\xb8\x04\x19\x86\x00\x00\x00\x78\x00\x00\x00\x16\x58\x54\xc1\x36\x0d\x3a\x6d\x65\x73\x73\x61\x67\x65\x2d\x74\x79\x70\x65\x07\x00\x05\x65\x76\x65\x6e\x74\x7b\x22\x70\x61\x79\x6c\x6f\x61\x64\x22\x3a\x22\x65\x79\x4a\x30\x65\x58\x42\x6c\x49\x6a\x6f\x69\x64\x47\x56\x34\x64\x46\x39\x6b\x5a\x57\x78\x30\x59\x53\x49\x73\x49\x6e\x42\x68\x65\x57\x78\x76\x59\x57\x51\x69\x4f\x6e\x73\x69\x5a\x47\x56\x73\x64\x47\x45\x69\x4f\x69\x4a\x6f\x5a\x57\x78\x73\x62\x79\x4a\x39\x66\x51\x3d\x3d\x22\x7d\x2d\xbd\x4c\x15\x00\x00\x00\xa8\x00\x00\x00\x16\xd1\xa1\xbe\x6f\x0d\x3a\x6d\x65\x73\x73\x61\x67\x65\x2d\x74\x79\x70\x65\x07\x00\x05\x65\x76\x65\x6e\x74\x7b\x22\x70\x61\x79\x6c\x6f\x61\x64\x22\x3a\x22\x65\x79\x4a\x30\x65\x58\x42\x6c\x49\x6a\x6f\x69\x62\x57\x56\x7a\x63\x32\x46\x6e\x5a\x56\x39\x6a\x62\x32\x31\x77\x62\x47\x56\x30\x5a\x53\x49\x73\x49\x6e\x42\x68\x65\x57\x78\x76\x59\x57\x51\x69\x4f\x6e\x73\x69\x59\x32\x39\x75\x64\x47\x6c\x75\x64\x57\x46\x30\x61\x57\x39\x75\x58\x32\x56\x34\x63\x47\x56\x6a\x64\x47\x56\x6b\x49\x6a\x70\x6d\x59\x57\x78\x7a\x5a\x53\x77\x69\x64\x47\x39\x76\x62\x46\x39\x6a\x59\x57\x78\x73\x63\x79\x49\x36\x57\x31\x31\x39\x66\x51\x3d\x3d\x22\x7d\xfc\x5e\x91\x96";

#[test]
fn matched_text_transport_probe() {
    let mut wire = Vec::new();
    encode_text(
        &mut wire,
        "11223344-5566-7788-99aa-bbccddeeff00",
        "00112233-4455-6677-8899-aabbccddeeff",
        std::hint::black_box("hello"),
        Mode::Fast,
        "UTC",
        "en-US",
    )
    .unwrap();
    let mut scratch = Vec::new();
    let mut text = String::new();
    let mut emit = |e: Event<'_>| {
        if let Event::Text(s) = e {
            text.push_str(s);
        }
        Ok(())
    };
    #[cfg(not(feature = "quick-ws"))]
    {
        let mut turn = ovvu::quick_codec::Turn::default();
        std::hint::black_box(&wire);
        turn.consume(std::hint::black_box(FRAMES), &mut scratch, &mut emit)
            .unwrap();
        turn.finish().unwrap();
    }
    #[cfg(feature = "quick-ws")]
    {
        use std::{
            io::{self, Cursor, Read, Write},
            time::{Duration, Instant},
        };
        use tungstenite::client::IntoClientRequest;
        struct Tape(Cursor<Vec<u8>>);
        impl Read for Tape {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                self.0.read(b)
            }
        }
        impl Write for Tape {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                Ok(std::hint::black_box(b.len()))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut bytes = b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n".to_vec();
        let data = std::hint::black_box(FRAMES);
        bytes.extend_from_slice(&[0x82, 126]);
        bytes.extend_from_slice(&(data.len() as u16).to_be_bytes());
        bytes.extend_from_slice(data);
        let mut req = "wss://fixture.invalid/text".into_client_request().unwrap();
        req.headers_mut().insert(
            "sec-websocket-key",
            "dGhlIHNhbXBsZSBub25jZQ==".parse().unwrap(),
        );
        ovvu::quick_ws::TextSocket::open(
            Tape(Cursor::new(bytes)),
            req,
            Instant::now() + Duration::from_secs(2),
        )
        .unwrap()
        .exchange(wire, &mut scratch, &mut emit)
        .unwrap();
    }
    assert_eq!(text, "hello");
    assert!(scratch.is_empty());
}
