#![no_std]
extern crate alloc;

pub mod archive;
pub mod arnsaaz;
pub mod arnszip;

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn crc32_standard_check_vector() {
        assert_eq!(arnszip::crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(arnszip::crc32(b""), 0x0000_0000);
    }

    #[test]
    fn arnszip_roundtrip_and_corruption_detection() {
        let samples: &[&[u8]] = &[
            b"",
            b"A",
            b"ArnsOS pure Rust bare-metal operating system!",
            b"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            b"abcabcabcabcabcabc1234567890abcabcabcabc",
        ];
        for &s in samples {
            let compressed = arnszip::compress(s);
            let decompressed = arnszip::decompress(&compressed).expect("valid decompress");
            assert_eq!(decompressed.as_slice(), s);
        }

        // Flip a bit in compressed payload -> must fail CRC or bounds check
        let mut bad = arnszip::compress(b"Hello ArnsOS CRC32 integrity test!");
        let last = bad.len() - 1;
        bad[last] ^= 0xFF;
        assert!(arnszip::decompress(&bad).is_err());

        // Truncated header -> must fail cleanly
        assert!(arnszip::decompress(b"ARNZ").is_err());
    }

    #[test]
    fn arnszip_compresses_repetitive_data() {
        let data = vec![b'Z'; 4096];
        let compressed = arnszip::compress(&data);
        assert!(compressed.len() < 256);
        assert_eq!(arnszip::decompress(&compressed).unwrap(), data);
    }
}
