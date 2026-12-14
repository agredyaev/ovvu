//! V1 append-only journal. Explicit little-endian wire format; no Rust ABI casts.
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

// Stable V1 wire signature, independent of the product name.
const MAGIC: &[u8; 8] = b"LOGVYR\x01\0";
const HEADER_FIELDS: usize = 24;
const HEADER: usize = HEADER_FIELDS + 4;
pub const MAX_PAYLOAD: usize = 1024 * 1024;
pub const MAX_DELTA_BATCH: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum Kind {
    User = 1,
    Assistant = 2,
    Note = 3,
    TurnStarted = 4,
    TextDelta = 5,
    CancelRequested = 6,
    TurnCompleted = 7,
    TurnCancelled = 8,
    TurnFailed = 9,
    TurnAbandoned = 10,
    ToolRequested = 11,
    ToolApproved = 12,
    ToolDenied = 13,
    ToolResult = 14,
}

impl Kind {
    pub fn parse(s: &str) -> io::Result<Self> {
        match s {
            "user" => Ok(Self::User),
            "assistant" => Ok(Self::Assistant),
            "note" => Ok(Self::Note),
            _ => Err(invalid("unknown event kind")),
        }
    }
    fn decode(n: u16) -> io::Result<Self> {
        match n {
            1 => Ok(Self::User),
            2 => Ok(Self::Assistant),
            3 => Ok(Self::Note),
            4 => Ok(Self::TurnStarted),
            5 => Ok(Self::TextDelta),
            6 => Ok(Self::CancelRequested),
            7 => Ok(Self::TurnCompleted),
            8 => Ok(Self::TurnCancelled),
            9 => Ok(Self::TurnFailed),
            10 => Ok(Self::TurnAbandoned),
            11 => Ok(Self::ToolRequested),
            12 => Ok(Self::ToolApproved),
            13 => Ok(Self::ToolDenied),
            14 => Ok(Self::ToolResult),
            _ => Err(invalid("unknown event kind")),
        }
    }
}

/// Optional normalized metadata on a completed turn. V1 frame layout stays
/// unchanged; old empty completion payloads remain valid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TurnStats {
    pub elapsed_ms: u64,
    pub tokens: Option<(u64, u64)>,
}

impl TurnStats {
    pub fn decode(text: &str) -> io::Result<Option<Self>> {
        if text.is_empty() {
            return Ok(None);
        }
        let mut fields = text.split(' ');
        fn number(s: Option<&str>) -> io::Result<u64> {
            s.filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| invalid("invalid turn statistics"))
        }
        if fields.next() != Some("stats/1") {
            return Err(invalid("invalid turn statistics"));
        }
        let elapsed_ms = number(fields.next())?;
        let input = fields.next();
        let output = fields.next();
        let tokens = if input == Some("-") && output == Some("-") {
            None
        } else {
            Some((number(input)?, number(output)?))
        };
        if fields.next().is_some() {
            return Err(invalid("invalid turn statistics"));
        }
        Ok(Some(Self { elapsed_ms, tokens }))
    }

    pub fn write(self, out: &mut impl Write) -> io::Result<()> {
        write!(out, "stats/1 {} ", self.elapsed_ms)?;
        if let Some((input, output)) = self.tokens {
            write!(out, "{input} {output}")
        } else {
            out.write_all(b"- -")
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "isolated canonical stats serialization and two unchanged validation/render decodes"]
fn stats_codec_ab() {
    use std::{hint::black_box, time::Instant};
    fn encode(stats: TurnStats, buf: &mut [u8; 80]) -> &str {
        let mut writer = io::Cursor::new(&mut buf[..]);
        stats.write(&mut writer).unwrap();
        let len = writer.position() as usize;
        std::str::from_utf8(&buf[..len]).unwrap()
    }
    fn arm<const REUSE: bool>(n: u64) -> (u128, u64) {
        let start = Instant::now();
        let mut sum = 0u64;
        for i in 0..n {
            let stats = black_box(TurnStats {
                elapsed_ms: i.wrapping_mul(123456789),
                tokens: if i % 4 == 0 {
                    None
                } else {
                    Some((i, u64::MAX - i))
                },
            });
            let mut first = [0; 80];
            let wire = black_box(encode(stats, &mut first));
            let a = black_box(TurnStats::decode(wire).unwrap().unwrap());
            let mut second = [0; 80];
            let display = if REUSE {
                wire
            } else {
                black_box(encode(stats, &mut second))
            };
            let b = black_box(TurnStats::decode(black_box(display)).unwrap().unwrap());
            sum = sum.wrapping_add(a.elapsed_ms ^ b.tokens.map_or(0, |(x, y)| x ^ y));
        }
        (start.elapsed().as_nanos(), black_box(sum))
    }
    for round in 0..13 {
        let mut expected = None;
        for v in [round % 2, 1 - round % 2] {
            let (wall, sum) = if v == 0 {
                arm::<false>(200000)
            } else {
                arm::<true>(200000)
            };
            if let Some(a) = expected.take() {
                assert_eq!(a, sum);
            } else {
                expected = Some(sum);
            }
            println!(
                "stats-codec round={round} arm={v} count=200000 wall_ns={wall} checksum={sum}"
            );
        }
    }
}

#[cfg(test)]
#[test]
fn turn_stats_are_backward_readable_and_strict() {
    assert_eq!(TurnStats::decode("").unwrap(), None);
    for stats in [
        TurnStats {
            elapsed_ms: 0,
            tokens: None,
        },
        TurnStats {
            elapsed_ms: u64::MAX,
            tokens: Some((u64::MAX, u64::MAX)),
        },
    ] {
        let mut bytes = Vec::new();
        stats.write(&mut bytes).unwrap();
        assert_eq!(
            TurnStats::decode(std::str::from_utf8(&bytes).unwrap()).unwrap(),
            Some(stats)
        );
    }
    for bad in [
        "oops",
        "stats/2 0 1 2",
        "stats/1 -1 1 2",
        "stats/1 0 - 2",
        "stats/1 0 1 2 extra",
        "stats/1 0 +1 2",
    ] {
        assert!(TurnStats::decode(bad).is_err());
    }
}

pub struct Event<'a> {
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub kind: Kind,
    pub text: &'a str,
}

fn invalid(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn lock_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "crc"))))]
const fn crc_table() -> [u32; 256] {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut x = i as u32;
        let mut bit = 0;
        while bit < 8 {
            x = if x & 1 != 0 {
                (x >> 1) ^ 0xedb88320
            } else {
                x >> 1
            };
            bit += 1;
        }
        t[i] = x;
        i += 1;
    }
    t
}
#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "crc"))))]
const CRC_TABLE: [u32; 256] = crc_table();
#[cfg(any(test, not(all(target_arch = "aarch64", target_feature = "crc"))))]
fn crc32_software(a: &[u8], b: &[u8]) -> u32 {
    let mut x = !0u32;
    for &byte in a.iter().chain(b) {
        x = CRC_TABLE[((x ^ u32::from(byte)) & 255) as usize] ^ (x >> 8);
    }
    !x
}

#[cfg(not(all(target_arch = "aarch64", target_feature = "crc")))]
pub(crate) fn crc32(a: &[u8], b: &[u8]) -> u32 {
    crc32_software(a, b)
}

// IEEE CRC-32 (not CRC-32C), same V1 bytes and initial/final XOR.
// Only compile these instructions when the target guarantees CRC support.
// Safe slice chunking handles unaligned input and the complete byte tail.
#[cfg(all(target_arch = "aarch64", target_feature = "crc"))]
pub(crate) fn crc32(a: &[u8], b: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32b, __crc32d};
    let mut x = !0u32;
    for bytes in [a, b] {
        let (words, tail) = bytes.as_chunks::<8>();
        for word in words {
            // SAFETY: the target has the required CRC feature.
            x = unsafe { __crc32d(x, u64::from_le_bytes(*word)) };
        }
        for &byte in tail {
            x = unsafe { __crc32b(x, byte) };
        }
    }
    !x
}

#[cfg(test)]
#[test]
fn crc_matches_v1_polynomial_and_every_chunk_boundary() {
    assert_eq!(crc32(b"123456789", b""), 0xcbf43926);
    assert_eq!(crc32(b"", b""), 0);
    let mut bytes = [0u8; 521];
    let mut seed = 0x12345678u32;
    for b in &mut bytes {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        *b = seed as u8;
    }
    for start in 0..8 {
        for len in 0..=512 {
            let input = &bytes[start..start + len];
            for split in [0, len / 2, len] {
                let (a, b) = input.split_at(split);
                assert_eq!(crc32(a, b), crc32_software(a, b), "{start}/{len}/{split}");
            }
        }
    }
}

struct Scan {
    count: u64,
    end: u64,
    incomplete: bool,
}

// Compact only when the requested contiguous prefix crosses a block edge.
// A short read is not EOF; callers already checked logical file bounds.
fn ensure_block(
    file: &mut File,
    bytes: &mut [u8],
    start: &mut usize,
    end: &mut usize,
    need: usize,
) -> io::Result<()> {
    if *end - *start >= need {
        return Ok(());
    }
    bytes.copy_within(*start..*end, 0);
    *end -= *start;
    *start = 0;
    while *end < need {
        match file.read(&mut bytes[*end..]) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(n) => *end += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn scan(file: &mut File, mut visit: impl FnMut(Event<'_>) -> io::Result<()>) -> io::Result<Scan> {
    file.seek(SeekFrom::Start(0))?;
    let file_end = file.metadata()?.len();
    let mut bytes = [0u8; 8192];
    let (mut start, mut stop) = (0, 0);
    ensure_block(file, &mut bytes, &mut start, &mut stop, MAGIC.len())?;
    if &bytes[..MAGIC.len()] != MAGIC {
        return Err(invalid("unsupported journal header"));
    }
    start += MAGIC.len();
    let mut end = MAGIC.len() as u64;
    let mut count = 0u64;
    let mut large = Vec::new();
    while end < file_end {
        if file_end - end < HEADER as u64 {
            return Ok(Scan {
                count,
                end,
                incomplete: true,
            });
        }
        ensure_block(file, &mut bytes, &mut start, &mut stop, HEADER)?;
        let h = &bytes[start..start + HEADER];
        if crc32(&h[..HEADER_FIELDS], &[])
            != u32::from_le_bytes(h[HEADER_FIELDS..].try_into().unwrap())
        {
            return Err(invalid("header CRC mismatch"));
        }
        let len = u32::from_le_bytes(h[..4].try_into().unwrap()) as usize;
        let kind = Kind::decode(u16::from_le_bytes(h[4..6].try_into().unwrap()))?;
        if h[6..8] != [0, 0] || len > MAX_PAYLOAD {
            return Err(invalid("invalid frame header"));
        }
        let seq = u64::from_le_bytes(h[8..16].try_into().unwrap());
        if seq != count {
            return Err(invalid("non-contiguous sequence"));
        }
        let timestamp_ms = u64::from_le_bytes(h[16..24].try_into().unwrap());
        let size = HEADER + len + 4;
        if file_end - end < size as u64 {
            return Ok(Scan {
                count,
                end,
                incomplete: true,
            });
        }
        let frame = if size <= bytes.len() {
            ensure_block(file, &mut bytes, &mut start, &mut stop, size)?;
            let frame = &bytes[start..start + size];
            start += size;
            frame
        } else {
            large.resize(size, 0);
            let available = stop - start;
            large[..available].copy_from_slice(&bytes[start..stop]);
            file.read_exact(&mut large[available..])?;
            start = 0;
            stop = 0;
            &large[..]
        };
        let payload = &frame[HEADER..HEADER + len];
        if crc32(&frame[..HEADER], payload)
            != u32::from_le_bytes(frame[HEADER + len..].try_into().unwrap())
        {
            return Err(invalid("CRC mismatch"));
        }
        let text = std::str::from_utf8(payload).map_err(|_| invalid("invalid UTF-8"))?;
        visit(Event {
            sequence: seq,
            timestamp_ms,
            kind,
            text,
        })?;
        end += size as u64;
        count = count
            .checked_add(1)
            .ok_or_else(|| invalid("sequence exhausted"))?;
    }
    Ok(Scan {
        count,
        end,
        incomplete: false,
    })
}

// The logical owner must release its lock even if a concurrent fork
// temporarily retains a duplicate of the open file description.
// Private wrapper: no supported caller can use an inherited descriptor.
struct LockedFile(File);

impl std::ops::Deref for LockedFile {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}
impl std::ops::DerefMut for LockedFile {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.0
    }
}
impl Drop for LockedFile {
    fn drop(&mut self) {
        // Best effort on unwind/error; File still closes afterwards.
        let _ = self.0.unlock();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WriterState {
    DraftHeader,
    Ready,
    Poisoned,
}

pub struct Journal {
    file: LockedFile,
    next: u64,
    state: WriterState,
}

impl Journal {
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut journal = Self::create_draft(path)?;
        journal.seal_empty()?;
        Ok(journal)
    }

    /// Reserve an empty interactive journal. No work has been committed.
    /// The first append or successful empty close must sync its header.
    pub(crate) fn create_draft(path: &Path) -> io::Result<Self> {
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(path)?;
        file.try_lock().map_err(lock_error)?;
        let mut file = LockedFile(file);
        file.write_all(MAGIC)?;
        Ok(Self {
            file,
            next: 0,
            state: WriterState::DraftHeader,
        })
    }

    /// Rejects torn tails unless recovery is explicitly requested. Never repairs a bad CRC.
    pub fn open(path: &Path, recover_tail: bool) -> io::Result<Self> {
        Self::open_with(path, recover_tail, |_| Ok(()))
    }

    /// Build a projection during the same validation pass used to open the writer.
    pub(crate) fn open_with(
        path: &Path,
        recover_tail: bool,
        visit: impl FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        file.try_lock().map_err(lock_error)?;
        let mut file = LockedFile(file);
        let s = scan(&mut file, visit)?;
        if s.incomplete {
            if !recover_tail {
                return Err(invalid("incomplete tail; explicit recover required"));
            }
            file.set_len(s.end)?;
            file.sync_all()?;
        }
        file.seek(SeekFrom::Start(s.end))?;
        Ok(Self {
            file,
            next: s.count,
            // An empty journal may originate from an interrupted draft.
            // Conservatively fully sync its first commit, just like a draft.
            state: if s.count == 0 {
                WriterState::DraftHeader
            } else {
                WriterState::Ready
            },
        })
    }

    pub(crate) fn byte_len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    /// Sequence of the next append. Only a healthy, exclusively owned
    /// writer may use this cursor to derive identities from committed state.
    pub(crate) fn next_sequence(&self) -> u64 {
        debug_assert!(self.is_healthy());
        self.next
    }

    pub(crate) fn is_healthy(&self) -> bool {
        self.state != WriterState::Poisoned
    }

    /// Preserve the successful empty-journal close contract; poisoned
    /// writers are never repaired here. A failed sync leaves the owner poisoned.
    pub(crate) fn seal_empty(&mut self) -> io::Result<()> {
        if self.state == WriterState::DraftHeader {
            debug_assert_eq!(self.next, 0);
            self.state = WriterState::Poisoned;
            self.file.sync_all()?;
            self.state = WriterState::Ready;
        }
        Ok(())
    }

    fn sync_written(&mut self, before: WriterState, next: u64) -> io::Result<()> {
        if before == WriterState::DraftHeader {
            self.file.sync_all()?;
        } else {
            self.file.sync_data()?;
        }
        self.next = next;
        self.state = WriterState::Ready;
        Ok(())
    }

    /// Read committed events while this owner holds the exclusive lock.
    /// No second file handle, history copy or lock acquisition.
    pub fn visit(&mut self, f: impl FnMut(Event<'_>) -> io::Result<()>) -> io::Result<u64> {
        if !self.is_healthy() {
            return Err(invalid("writer poisoned; reopen and inspect"));
        }
        // A panic or I/O error cannot leave a healthy writer at a read offset.
        let before = self.state;
        self.state = WriterState::Poisoned;
        let position = self.file.stream_position()?;
        let result = scan(&mut self.file, f);
        self.file.seek(SeekFrom::Start(position))?;
        let scanned = result?;
        if scanned.incomplete || scanned.end != position || scanned.count != self.next {
            return Err(invalid("journal changed during ownership"));
        }
        self.state = before;
        Ok(scanned.count)
    }

    pub fn append(&mut self, kind: Kind, timestamp_ms: u64, text: &str) -> io::Result<u64> {
        if !self.is_healthy() {
            return Err(invalid("writer poisoned; reopen and inspect"));
        }
        let payload = text.as_bytes();
        if payload.len() > MAX_PAYLOAD {
            return Err(invalid("payload exceeds limit"));
        }
        let seq = self.next;
        let next = seq
            .checked_add(1)
            .ok_or_else(|| invalid("sequence exhausted"))?;
        let before = self.state;
        self.state = WriterState::Poisoned;
        self.write_frame(kind, seq, timestamp_ms, payload)?;
        self.sync_written(before, next)?;
        Ok(seq)
    }

    /// Group only adjacent text deltas. Every record remains an independent
    /// V1 frame; an interrupted write can leave a valid prefix, never a
    /// confirmed terminal outcome. Preflight all bounds before writing.
    pub(crate) fn append_deltas(&mut self, deltas: &[(u64, &str)]) -> io::Result<()> {
        if !self.is_healthy() {
            return Err(invalid("writer poisoned; reopen and inspect"));
        }
        if deltas.is_empty()
            || deltas.len() > MAX_DELTA_BATCH
            || deltas.iter().any(|(_, text)| text.len() > MAX_PAYLOAD)
        {
            return Err(invalid("invalid delta batch budget"));
        }
        let next = self
            .next
            .checked_add(deltas.len() as u64)
            .ok_or_else(|| invalid("sequence exhausted"))?;
        let before = self.state;
        self.state = WriterState::Poisoned;
        self.write_delta_frames(deltas)?;
        self.sync_written(before, next)
    }

    fn write_delta_frames(&mut self, deltas: &[(u64, &str)]) -> io::Result<()> {
        // Linux and Darwin accept at least 48 iovecs. Keep the existing
        // per-frame path on other platforms and for a single record.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if deltas.len() > 1 {
            return write_delta_group_to(&mut *self.file, self.next, deltas);
        }
        for (i, &(timestamp, text)) in deltas.iter().enumerate() {
            self.write_frame(
                Kind::TextDelta,
                self.next + i as u64,
                timestamp,
                text.as_bytes(),
            )?;
        }
        Ok(())
    }

    fn write_frame(
        &mut self,
        kind: Kind,
        seq: u64,
        timestamp_ms: u64,
        payload: &[u8],
    ) -> io::Result<()> {
        write_frame_to::<true>(&mut *self.file, kind, seq, timestamp_ms, payload)
    }
}

fn frame_parts(kind: Kind, seq: u64, timestamp_ms: u64, payload: &[u8]) -> ([u8; HEADER], [u8; 4]) {
    let mut h = [0; HEADER];
    h[..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    h[4..6].copy_from_slice(&(kind as u16).to_le_bytes());
    h[8..16].copy_from_slice(&seq.to_le_bytes());
    h[16..24].copy_from_slice(&timestamp_ms.to_le_bytes());
    let header_crc = crc32(&h[..HEADER_FIELDS], &[]).to_le_bytes();
    h[HEADER_FIELDS..].copy_from_slice(&header_crc);
    let checksum = crc32(&h, payload).to_le_bytes();
    (h, checksum)
}

fn write_slices(out: &mut impl Write, mut remaining: &mut [io::IoSlice<'_>]) -> io::Result<()> {
    while !remaining.is_empty() {
        match out.write_vectored(remaining) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => io::IoSlice::advance_slices(&mut remaining, n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(any(test, target_os = "linux", target_os = "macos"))]
fn write_delta_group_to(out: &mut impl Write, seq: u64, deltas: &[(u64, &str)]) -> io::Result<()> {
    debug_assert!(!deltas.is_empty() && deltas.len() <= MAX_DELTA_BATCH);
    // Only the fixed-size frame metadata is staged; payloads are borrowed.
    let mut parts = [([0; HEADER], [0; 4]); MAX_DELTA_BATCH];
    for (i, (&(timestamp, text), part)) in deltas.iter().zip(&mut parts).enumerate() {
        *part = frame_parts(Kind::TextDelta, seq + i as u64, timestamp, text.as_bytes());
    }
    let mut slices = [io::IoSlice::new(&[]); MAX_DELTA_BATCH * 3];
    for ((part, &(_, text)), chunk) in parts.iter().zip(deltas).zip(slices.as_chunks_mut::<3>().0) {
        chunk[0] = io::IoSlice::new(&part.0);
        chunk[1] = io::IoSlice::new(text.as_bytes());
        chunk[2] = io::IoSlice::new(&part.1);
    }
    write_slices(out, &mut slices[..deltas.len() * 3])
}

fn write_frame_to<const VECTORED: bool>(
    out: &mut impl Write,
    kind: Kind,
    seq: u64,
    timestamp_ms: u64,
    payload: &[u8],
) -> io::Result<()> {
    let (h, checksum) = frame_parts(kind, seq, timestamp_ms, payload);
    if VECTORED {
        write_slices(
            out,
            &mut [
                io::IoSlice::new(&h),
                io::IoSlice::new(payload),
                io::IoSlice::new(&checksum),
            ],
        )
    } else {
        out.write_all(&h)?;
        out.write_all(payload)?;
        out.write_all(&checksum)
    }
}

/// Read-only scan with shared OS lock; visitor borrows one reusable payload buffer.
pub fn visit(path: &Path, f: impl FnMut(Event<'_>) -> io::Result<()>) -> io::Result<u64> {
    let file = File::open(path)?;
    file.try_lock_shared().map_err(lock_error)?;
    let mut file = LockedFile(file);
    let s = scan(&mut file, f)?;
    if s.incomplete {
        return Err(invalid("incomplete tail"));
    }
    Ok(s.count)
}

/// Read an already opened descriptor under a shared lock, with a hard scan
/// budget. The caller owns path admission. No recovery or writes.
#[cfg(unix)]
pub(crate) fn visit_bounded(
    file: File,
    max_bytes: u64,
    visitor: impl FnMut(Event<'_>) -> io::Result<()>,
) -> io::Result<u64> {
    file.try_lock_shared().map_err(lock_error)?;
    let mut file = LockedFile(file);
    if file.metadata()?.len() > max_bytes {
        return Err(invalid("journal scan exceeds budget"));
    }
    let s = scan(&mut file, visitor)?;
    if s.incomplete {
        return Err(invalid("incomplete tail"));
    }
    Ok(s.count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!("ovvu-{}-{n}.bin", std::process::id())))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn draft_header_preserves_exclusion_replay_and_first_commit() {
        let p = Temp::new();
        let eager = Temp::new();
        let mut j = Journal::create_draft(&p.0).unwrap();
        assert_eq!(j.state, WriterState::DraftHeader);
        assert!(Journal::create(&p.0).is_err());
        assert!(Journal::open(&p.0, false).is_err());
        assert_eq!(j.visit(|_| panic!("empty draft")).unwrap(), 0);
        assert_eq!(j.state, WriterState::DraftHeader);
        assert!(
            j.append(Kind::User, 1, &"x".repeat(MAX_PAYLOAD + 1))
                .is_err()
        );
        assert_eq!(j.state, WriterState::DraftHeader);
        j.append(Kind::TurnStarted, 1, "prompt").unwrap();
        assert_eq!(j.state, WriterState::Ready);
        let mut a = Journal::create(&eager.0).unwrap();
        a.append(Kind::TurnStarted, 1, "prompt").unwrap();
        assert_eq!(
            std::fs::read(&p.0).unwrap(),
            std::fs::read(&eager.0).unwrap()
        );
        assert_eq!(
            std::mem::size_of::<WriterState>(),
            std::mem::size_of::<bool>()
        );
        assert!(std::mem::size_of::<Journal>() <= std::mem::size_of::<(LockedFile, u64, bool)>());
    }

    #[test]
    fn draft_empty_close_and_interrupted_reopen() {
        let p = Temp::new();
        let mut j = Journal::create_draft(&p.0).unwrap();
        j.seal_empty().unwrap();
        assert_eq!(j.state, WriterState::Ready);
        drop(j);
        let mut j = Journal::open(&p.0, false).unwrap();
        assert_eq!(j.state, WriterState::DraftHeader);
        assert_eq!(j.visit(|_| panic!("empty")).unwrap(), 0);
        j.append(Kind::User, 1, "first").unwrap();
        assert_eq!(j.state, WriterState::Ready);
        let q = Temp::new();
        let mut j = Journal::create_draft(&q.0).unwrap();
        j.file = LockedFile(File::open(&q.0).unwrap());
        assert!(j.append(Kind::TurnStarted, 1, "prompt").is_err());
        assert_eq!(j.state, WriterState::Poisoned);
        j.seal_empty().unwrap();
        assert!(!j.is_healthy());
        assert_eq!(std::fs::read(&q.0).unwrap(), MAGIC);
    }

    // Simulate short writes, EINTR and a failed suffix without touching a real session.
    struct ShortWriter {
        bytes: Vec<u8>,
        limit: usize,
        stop: usize,
        interrupt: bool,
        zero: bool,
        calls: usize,
    }
    impl Write for ShortWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.write_vectored(&[io::IoSlice::new(data)])
        }
        fn write_vectored(&mut self, slices: &[io::IoSlice<'_>]) -> io::Result<usize> {
            self.calls += 1;
            if self.interrupt {
                self.interrupt = false;
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.bytes.len() == self.stop {
                return if self.zero {
                    Ok(0)
                } else {
                    Err(io::ErrorKind::BrokenPipe.into())
                };
            }
            let mut room = self.limit.min(self.stop - self.bytes.len());
            let mut n = 0;
            for slice in slices {
                let take = slice.len().min(room);
                self.bytes.extend_from_slice(&slice[..take]);
                n += take;
                room -= take;
                if room == 0 {
                    break;
                }
            }
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn vectored_frame_matches_scalar_at_every_partial_boundary() {
        for payload in [b"".as_slice(), b"hello world", "Привет".as_bytes()] {
            let mut expected = Vec::new();
            write_frame_to::<false>(&mut expected, Kind::Note, 1, 42, payload).unwrap();
            for limit in 1..=expected.len() {
                let mut out = ShortWriter {
                    bytes: Vec::new(),
                    limit,
                    stop: usize::MAX,
                    interrupt: true,
                    zero: false,
                    calls: 0,
                };
                write_frame_to::<true>(&mut out, Kind::Note, 1, 42, payload).unwrap();
                assert_eq!(out.bytes, expected);
                assert_eq!(out.calls, expected.len().div_ceil(limit) + 1);
            }
            for stop in 0..expected.len() {
                for zero in [false, true] {
                    let mut out = ShortWriter {
                        bytes: Vec::new(),
                        limit: 7,
                        stop,
                        interrupt: true,
                        zero,
                        calls: 0,
                    };
                    let e =
                        write_frame_to::<true>(&mut out, Kind::Note, 1, 42, payload).unwrap_err();
                    assert_eq!(
                        e.kind(),
                        if zero {
                            io::ErrorKind::WriteZero
                        } else {
                            io::ErrorKind::BrokenPipe
                        }
                    );
                    assert_eq!(out.bytes, expected[..stop]);
                }
            }
            let mut out = ShortWriter {
                bytes: Vec::new(),
                limit: usize::MAX,
                stop: usize::MAX,
                interrupt: false,
                zero: false,
                calls: 0,
            };
            write_frame_to::<true>(&mut out, Kind::Note, 1, 42, payload).unwrap();
            assert_eq!(out.calls, 1);
        }
    }

    #[test]
    fn grouped_writev_matches_every_partial_boundary() {
        let records = std::array::from_fn::<_, MAX_DELTA_BATCH, _>(|i| {
            (42 + i as u64, ["", "one", "Привет", "longer text\n"][i % 4])
        });
        for count in 1..=MAX_DELTA_BATCH {
            let records = &records[..count];
            let mut expected = Vec::new();
            for (i, &(ts, text)) in records.iter().enumerate() {
                write_frame_to::<false>(
                    &mut expected,
                    Kind::TextDelta,
                    10 + i as u64,
                    ts,
                    text.as_bytes(),
                )
                .unwrap();
            }
            for limit in 1..=expected.len() {
                let mut out = ShortWriter {
                    bytes: Vec::new(),
                    limit,
                    stop: usize::MAX,
                    interrupt: true,
                    zero: false,
                    calls: 0,
                };
                write_delta_group_to(&mut out, 10, records).unwrap();
                assert_eq!(out.bytes, expected);
                assert_eq!(out.calls, expected.len().div_ceil(limit) + 1);
            }
            for stop in 0..expected.len() {
                for zero in [false, true] {
                    let mut out = ShortWriter {
                        bytes: Vec::new(),
                        limit: 7,
                        stop,
                        interrupt: true,
                        zero,
                        calls: 0,
                    };
                    let err = write_delta_group_to(&mut out, 10, records).unwrap_err();
                    assert_eq!(
                        err.kind(),
                        if zero {
                            io::ErrorKind::WriteZero
                        } else {
                            io::ErrorKind::BrokenPipe
                        }
                    );
                    assert_eq!(out.bytes, expected[..stop]);
                }
            }
            let mut out = ShortWriter {
                bytes: Vec::new(),
                limit: usize::MAX,
                stop: usize::MAX,
                interrupt: false,
                zero: false,
                calls: 0,
            };
            write_delta_group_to(&mut out, 10, records).unwrap();
            assert_eq!(out.bytes, expected);
            assert_eq!(out.calls, 1);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[ignore = "matched grouped writev versus per-frame writev, identical durable policy"]
    fn grouped_writev_ab() {
        use std::time::Instant;
        fn cpu_ns() -> u64 {
            let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
            assert_eq!(
                unsafe { libc::getrusage(libc::RUSAGE_SELF, r.as_mut_ptr()) },
                0
            );
            let r = unsafe { r.assume_init() };
            let ns = |t: libc::timeval| t.tv_sec as u64 * 1_000_000_000 + t.tv_usec as u64 * 1000;
            ns(r.ru_utime) + ns(r.ru_stime)
        }
        fn arm<const GROUPED: bool>(
            deltas: &[(u64, &str)],
            count: usize,
            durable: bool,
        ) -> (u128, u128, u128, u64, Vec<u8>) {
            let p = Temp::new();
            let mut j = Journal::create(&p.0).unwrap();
            let mut writes = 0;
            let mut syncs = 0;
            let cpu = cpu_ns();
            let wall = Instant::now();
            for _ in 0..count {
                let before = j.state;
                j.state = WriterState::Poisoned;
                let start = Instant::now();
                if GROUPED {
                    j.write_delta_frames(deltas).unwrap();
                } else {
                    for (i, &(ts, text)) in deltas.iter().enumerate() {
                        j.write_frame(Kind::TextDelta, j.next + i as u64, ts, text.as_bytes())
                            .unwrap();
                    }
                }
                writes += start.elapsed().as_nanos();
                let next = j.next + deltas.len() as u64;
                if durable {
                    let start = Instant::now();
                    j.sync_written(before, next).unwrap();
                    syncs += start.elapsed().as_nanos();
                } else {
                    // Diagnostic only. No publish/sync bypass in product.
                    j.next = next;
                }
            }
            let wall = wall.elapsed().as_nanos();
            let cpu = cpu_ns() - cpu;
            drop(j);
            let bytes = std::fs::read(&p.0).unwrap();
            assert_eq!(
                visit(&p.0, |_| Ok(())).unwrap(),
                (deltas.len() * count) as u64
            );
            (wall, writes, syncs, cpu, bytes)
        }
        for (len, batch) in [
            (5, 1),
            (5, 2),
            (5, 4),
            (5, 16),
            (64, 16),
            (1024, 16),
            (8192, 16),
            (0, 16),
        ] {
            let text = "x".repeat(len);
            let records: Vec<_> = (0..batch).map(|i| (42 + i as u64, text.as_str())).collect();
            for durable in [false, true] {
                let count = if durable { 16 } else { 128 };
                for round in 0..13 {
                    let mut expected = None;
                    for v in [round % 2, 1 - round % 2] {
                        let (wall, write, sync, cpu, bytes) = if v == 0 {
                            arm::<false>(&records, count, durable)
                        } else {
                            arm::<true>(&records, count, durable)
                        };
                        if let Some(expected) = expected.take() {
                            assert_eq!(bytes, expected);
                        } else {
                            expected = Some(bytes);
                        }
                        println!(
                            "group-writev len={len} batch={batch} durable={durable} groups={count} round={round} arm={v} wall_ns={wall} write_ns={write} sync_ns={sync} cpu_ns={cpu}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "matched physical frame writes, identical CRC and sync policy"]
    fn vectored_frame_ab() {
        use std::time::Instant;
        fn arm<const V: bool>(
            payload: &[u8],
            batch: usize,
            count: usize,
            durable: bool,
        ) -> (u128, u128, Vec<u8>) {
            let p = Temp::new();
            let mut j = Journal::create(&p.0).unwrap();
            let mut write_ns = 0;
            let mut sync_ns = 0;
            for group in 0..count / batch {
                let before = j.state;
                j.state = WriterState::Poisoned;
                let start = Instant::now();
                for i in 0..batch {
                    write_frame_to::<V>(
                        &mut *j.file,
                        Kind::TextDelta,
                        (group * batch + i) as u64,
                        42,
                        payload,
                    )
                    .unwrap();
                }
                write_ns += start.elapsed().as_nanos();
                if durable {
                    let start = Instant::now();
                    j.sync_written(before, ((group + 1) * batch) as u64)
                        .unwrap();
                    sync_ns += start.elapsed().as_nanos();
                }
            }
            drop(j);
            let wire = std::fs::read(&p.0).unwrap();
            assert_eq!(
                visit(&p.0, |e| {
                    assert_eq!(e.text.as_bytes(), payload);
                    Ok(())
                })
                .unwrap(),
                count as u64
            );
            (write_ns, sync_ns, wire)
        }
        for len in [0, 5, 64, 1024, 8192] {
            let payload = vec![b'x'; len];
            for (batch, durable, count) in [(16, false, 1024), (1, true, 64), (16, true, 256)] {
                for round in 0..10 {
                    let mut first = None;
                    for v in [round % 2, 1 - round % 2] {
                        let (write, sync, wire) = if v == 0 {
                            arm::<false>(&payload, batch, count, durable)
                        } else {
                            arm::<true>(&payload, batch, count, durable)
                        };
                        println!(
                            "writev len={len} batch={batch} durable={durable} count={count} round={round} arm={v} write_ns={write} sync_ns={sync}"
                        );
                        if let Some(expected) = first.take() {
                            assert_eq!(wire, expected)
                        } else {
                            first = Some(wire);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn crc_known_vector() {
        assert_eq!(crc32(b"1234", b"56789"), 0xcbf43926);
    }

    #[test]
    fn roundtrip_and_resume() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        assert_eq!(j.append(Kind::User, 42, "hello").unwrap(), 0);
        drop(j);
        let mut j = Journal::open(&p.0, false).unwrap();
        assert_eq!(j.append(Kind::Assistant, 43, "Привет").unwrap(), 1);
        drop(j);
        let mut seen = Vec::new();
        assert_eq!(
            visit(&p.0, |e| {
                seen.push((e.sequence, e.timestamp_ms, e.kind, e.text.to_owned()));
                Ok(())
            })
            .unwrap(),
            2
        );
        assert_eq!(
            seen,
            vec![
                (0, 42, Kind::User, "hello".into()),
                (1, 43, Kind::Assistant, "Привет".into())
            ]
        );
    }

    #[test]
    fn every_truncation_of_last_frame_recovers_only_prefix() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        j.append(Kind::User, 0, "first").unwrap();
        j.append(Kind::Note, 1, "second").unwrap();
        drop(j);
        let full = std::fs::read(&p.0).unwrap();
        let prefix = 8 + HEADER + 5 + 4;
        for len in prefix + 1..full.len() {
            std::fs::write(&p.0, &full[..len]).unwrap();
            assert!(Journal::open(&p.0, false).is_err());
            let mut j = Journal::open(&p.0, true).unwrap();
            assert_eq!(j.append(Kind::Note, 2, "replacement").unwrap(), 1);
            drop(j);
            assert_eq!(visit(&p.0, |_| Ok(())).unwrap(), 2);
        }
    }

    #[test]
    fn corruption_is_not_repaired() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        j.append(Kind::Note, 0, "hello").unwrap();
        drop(j);
        let mut bytes = std::fs::read(&p.0).unwrap();
        bytes[8 + HEADER] ^= 1;
        std::fs::write(&p.0, &bytes).unwrap();
        assert!(Journal::open(&p.0, true).is_err());
        assert_eq!(std::fs::read(&p.0).unwrap(), bytes);
    }

    #[test]
    fn corrupted_length_is_not_a_torn_tail() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        j.append(Kind::Note, 0, "hello").unwrap();
        drop(j);
        let mut bytes = std::fs::read(&p.0).unwrap();
        bytes[8] ^= 0x80;
        std::fs::write(&p.0, &bytes).unwrap();
        assert!(Journal::open(&p.0, true).is_err());
        assert_eq!(std::fs::read(&p.0).unwrap(), bytes);
    }

    #[test]
    fn grouped_delta_frames_match_single_append_and_recover_valid_prefix() {
        let a = Temp::new();
        let b = Temp::new();
        let records = [(2, "Привет"), (3, ""), (4, " — "), (5, "world")];
        let mut single = Journal::create(&a.0).unwrap();
        let mut grouped = Journal::create(&b.0).unwrap();
        single.append(Kind::TurnStarted, 1, "prompt").unwrap();
        grouped.append(Kind::TurnStarted, 1, "prompt").unwrap();
        for &(ts, text) in &records {
            single.append(Kind::TextDelta, ts, text).unwrap();
        }
        grouped.append_deltas(&records).unwrap();
        assert_eq!(single.next_sequence(), grouped.next_sequence());
        drop(single);
        drop(grouped);
        let bytes = std::fs::read(&a.0).unwrap();
        assert_eq!(bytes, std::fs::read(&b.0).unwrap());
        // Every possible cut within the group: a fully framed prefix may
        // survive. No success record is created by recovering a torn tail.
        let first = MAGIC.len() + HEADER + "prompt".len() + 4;
        for len in first..=bytes.len() {
            std::fs::write(&b.0, &bytes[..len]).unwrap();
            let recovered = Journal::open(&b.0, true).unwrap();
            let mut count = 1;
            let mut end = first;
            for &(_, text) in &records {
                let next = end + HEADER + text.len() + 4;
                if next > len {
                    break;
                }
                end = next;
                count += 1;
            }
            assert_eq!(recovered.next_sequence(), count);
            drop(recovered);
            assert_eq!(std::fs::read(&b.0).unwrap(), bytes[..end]);
        }
    }

    #[test]
    fn grouped_preflight_is_nonmutating_and_write_failure_poisons() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        j.append(Kind::TurnStarted, 1, "prompt").unwrap();
        let before = std::fs::read(&p.0).unwrap();
        let large = "x".repeat(MAX_PAYLOAD + 1);
        assert!(j.append_deltas(&[(2, "valid"), (3, &large)]).is_err());
        assert!(j.append_deltas(&[]).is_err());
        assert!(j.append_deltas(&[(2, "x"); MAX_DELTA_BATCH + 1]).is_err());
        j.next = u64::MAX - 1;
        assert!(j.append_deltas(&[(2, "a"), (3, "b")]).is_err());
        assert!(j.is_healthy());
        assert_eq!(std::fs::read(&p.0).unwrap(), before);
        j.next = 1;
        // A read-only file deterministically rejects the write. Exercise
        // the production poison path without altering a real session.
        j.file = LockedFile(File::open(&p.0).unwrap());
        assert!(j.append_deltas(&[(2, "a"), (3, "b")]).is_err());
        assert!(!j.is_healthy());
        assert!(j.append(Kind::TurnCompleted, 4, "").is_err());
        assert_eq!(std::fs::read(&p.0).unwrap(), before);
    }

    #[test]
    fn oversized_payload_rejected_without_poisoning() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        assert!(
            j.append(Kind::Note, 0, &"x".repeat(MAX_PAYLOAD + 1))
                .is_err()
        );
        assert_eq!(j.append(Kind::Note, 0, "").unwrap(), 0);
    }

    #[test]
    fn live_scan_then_append_preserves_cursor() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        j.append(Kind::User, 0, "first").unwrap();
        assert_eq!(
            j.visit(|e| {
                assert_eq!(e.text, "first");
                Ok(())
            })
            .unwrap(),
            1
        );
        assert_eq!(j.append(Kind::Assistant, 1, "second").unwrap(), 1);
        drop(j);
        let mut seen = Vec::new();
        visit(&p.0, |e| {
            seen.push(e.text.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, ["first", "second"]);
    }

    #[test]
    fn failed_live_scan_does_not_allow_append() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        j.append(Kind::User, 0, "first").unwrap();
        assert!(
            j.visit(|_| Err(io::Error::other("visitor failed")))
                .is_err()
        );
        assert!(j.append(Kind::Note, 1, "must not append").is_err());
        drop(j);
        assert_eq!(visit(&p.0, |_| Ok(())).unwrap(), 1);
    }

    #[test]
    fn exclusive_writer() {
        let p = Temp::new();
        let j = Journal::create(&p.0).unwrap();
        assert!(Journal::open(&p.0, false).is_err());
        assert!(visit(&p.0, |_| Ok(())).is_err());
        drop(j);
        assert!(Journal::open(&p.0, false).is_ok());
    }

    #[test]
    fn writer_sequence_is_independent_of_poison_and_exhaustion() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        assert_eq!(j.next_sequence(), 0);
        j.append(Kind::Note, 1, "first").unwrap();
        assert_eq!(j.next_sequence(), 1);
        j.visit(|_| Ok(())).unwrap();
        assert_eq!(j.next_sequence(), 1);
        // Exhaustion is not a failed/ambiguous write. Preserve the full u64
        // domain rather than stealing a valid sequence value for poison.
        j.next = u64::MAX;
        assert!(j.append(Kind::Note, 2, "overflow").is_err());
        assert!(j.is_healthy());
        assert_eq!(j.next_sequence(), u64::MAX);
        println!(
            "Journal size={} without_health_shape={}",
            std::mem::size_of::<Journal>(),
            std::mem::size_of::<(File, u64)>()
        );
    }
    #[cfg(unix)]
    #[test]
    fn writer_owner_release_is_not_delayed_by_inherited_descriptor() {
        let p = Temp::new();
        let writer = Journal::create(&p.0).unwrap();
        // A duplicated open file description models a descriptor inherited
        // during a concurrent fork before exec closes CLOEXEC descriptors.
        let inherited = writer.file.try_clone().unwrap();
        assert!(Journal::open(&p.0, false).is_err());
        drop(writer);
        let reopened = Journal::open(&p.0, false);
        drop(inherited);
        assert!(reopened.is_ok(), "{:?}", reopened.err());
    }

    #[cfg(unix)]
    #[test]
    fn reader_owner_release_is_not_delayed_by_duplicate() {
        let p = Temp::new();
        drop(Journal::create(&p.0).unwrap());
        let file = File::open(&p.0).unwrap();
        file.try_lock_shared().unwrap();
        let owner = LockedFile(file);
        let duplicate = owner.try_clone().unwrap();
        assert!(Journal::open(&p.0, false).is_err());
        assert!(visit(&p.0, |_| Ok(())).is_ok());
        drop(owner);
        assert!(Journal::open(&p.0, false).is_ok());
        drop(duplicate);
    }
    #[test]
    fn buffered_scan_checks_records_across_buffer_edges() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        let text = "a".repeat(8192 - 8 - 28 - 1);
        j.append(Kind::Note, 1, &text).unwrap();
        j.append(Kind::Note, 2, &"b".repeat(8193)).unwrap();
        j.append(Kind::Note, 3, "tail").unwrap();
        let mut seen = 0;
        j.visit(|event| {
            match event.sequence {
                0 => assert_eq!(event.text, text),
                1 => assert_eq!(event.text.len(), 8193),
                2 => assert_eq!(event.text, "tail"),
                _ => panic!("unexpected sequence"),
            }
            seen += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, 3);
        assert_eq!(j.append(Kind::Note, 4, "after scan").unwrap(), 3);
        drop(j);
        assert_eq!(visit(&p.0, |_| Ok(())).unwrap(), 4);
    }
    #[test]
    fn block_scan_mixed_lengths_and_torn_large_tail() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        let lengths = [0, 1, 8159, 8160, 8161, 8192, 100000, 1, MAX_PAYLOAD, 0];
        for (i, len) in lengths.into_iter().enumerate() {
            j.append(Kind::Note, i as u64, &"x".repeat(len)).unwrap();
        }
        let mut seen = 0;
        j.visit(|event| {
            assert_eq!(event.sequence, seen as u64);
            assert_eq!(event.text.len(), lengths[seen]);
            assert!(event.text.bytes().all(|b| b == b'x'));
            seen += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, lengths.len());
        let prefix = std::fs::metadata(&p.0).unwrap().len();
        j.append(Kind::Note, 20, &"y".repeat(100000)).unwrap();
        drop(j);
        let full = std::fs::read(&p.0).unwrap();
        for tail in [1, 27, 28, 8191, 8192, 8193, 100031] {
            std::fs::write(&p.0, &full[..prefix as usize + tail]).unwrap();
            assert!(Journal::open(&p.0, false).is_err());
            let mut j = Journal::open(&p.0, true).unwrap();
            assert_eq!(std::fs::metadata(&p.0).unwrap().len(), prefix);
            assert_eq!(
                j.append(Kind::Note, 21, "recovered").unwrap(),
                lengths.len() as u64
            );
        }
    }
}
