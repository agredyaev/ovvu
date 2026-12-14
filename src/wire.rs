//! Neutral bounded byte growth and IEEE CRC-32. No domain state or protocol policy.
use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Geometric growth, capped before allocating. Vec's reported capacity
/// is checked too; allocation failure is returned instead of aborting.
pub(crate) fn append_wire(wire: &mut Vec<u8>, bytes: &[u8], limit: usize) -> io::Result<()> {
    let needed = wire
        .len()
        .checked_add(bytes.len())
        .filter(|&n| n <= limit)
        .ok_or_else(|| invalid("wire budget exhausted"))?;
    if wire.capacity() > limit {
        return Err(invalid("wire capacity exceeds budget"));
    }
    if needed > wire.capacity() {
        let target = needed
            .max(wire.capacity().saturating_mul(2))
            .max(256)
            .min(limit);
        wire.try_reserve_exact(target - wire.len())
            .map_err(io::Error::other)?;
        if wire.capacity() > limit {
            *wire = Vec::new();
            return Err(invalid("allocator exceeded wire budget"));
        }
    }
    wire.extend_from_slice(bytes);
    Ok(())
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
