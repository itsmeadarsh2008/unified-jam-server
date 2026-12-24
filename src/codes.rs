//! Six-digit party codes, and reading a mistyped one charitably.

use std::io;

/// Numeric alphabet: the same six-digit shape Mochy's local rooms use, easy
/// to read aloud and type on every client.
pub const ALPHABET: &[u8; 10] = b"0123456789";
pub const CODE_LENGTH: usize = 6;
/// Every six-digit string from `000000` through `999999`.
pub const SPACE: usize = 1_000_000;

/// Generate a party code with cryptographically secure random choice.
///
/// Every six-digit string (including leading zeros) is equally likely: each
/// digit is drawn uniformly from 0-9 with rejection sampling, with no modulo
/// bias.
pub fn new_code() -> io::Result<String> {
    let mut out = String::with_capacity(CODE_LENGTH);
    let mut buf = [0u8; 16];
    // Rejection sampling keeps the distribution uniform over the alphabet.
    // 10 * 25 = 250, the largest multiple of the alphabet size that fits in a
    // byte, so bytes from 250..=255 are discarded.
    const UNBIASED_LIMIT: u8 = 250;
    while out.len() < CODE_LENGTH {
        getrandom::fill(&mut buf).map_err(io::Error::other)?;
        for &b in &buf {
            if b < UNBIASED_LIMIT {
                out.push(ALPHABET[(b % ALPHABET.len() as u8) as usize] as char);
                if out.len() == CODE_LENGTH {
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// Clean a user-entered code: trim, uppercase, drop separators, and map the
/// commonly confused characters.
pub fn normalise(code: &str) -> String {
    let upper = code.trim().to_uppercase();
    let mut out = String::with_capacity(upper.len());
    for c in upper.chars() {
        if !c.is_alphanumeric() {
            continue;
        }
        match c {
            'I' | 'L' => out.push('1'),
            'O' => out.push('0'),
            _ => out.push(c),
        }
    }
    out
}

/// Exactly six characters, all from [`ALPHABET`].
pub fn is_valid(code: &str) -> bool {
    code.len() == CODE_LENGTH && code.bytes().all(|b| ALPHABET.contains(&b))
}

/// `n` random bytes as lowercase hex. Used for member ids and tokens.
pub fn random_hex(n: usize) -> io::Result<String> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).map_err(io::Error::other)?;
    Ok(hex::encode(buf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn normalise_reads_mistyped_codes() {
        let cases = [
            ("abc123", "ABC123"),
            ("abc-def", "ABCDEF"),
            (" 123 456 ", "123456"),
            ("o 1 l i", "0111"),
            ("OIL", "011"),
            ("a/b.c", "ABC"),
            ("", ""),
        ];
        for (input, want) in cases {
            assert_eq!(normalise(input), want, "normalise({input:?})");
        }
    }

    #[test]
    fn validation_is_strict() {
        assert!(is_valid("012345"));
        for bad in [
            "", "01234", "0123456", "01234A", "abcdef", "ABCDEF", "012 45",
        ] {
            assert!(!is_valid(bad), "is_valid({bad:?})");
        }
    }

    #[test]
    fn generated_codes_cover_every_digit_position_evenly() {
        assert_eq!(SPACE, 10usize.pow(CODE_LENGTH as u32));
        let mut counts = [[0u16; 10]; CODE_LENGTH];
        for _ in 0..5_000 {
            let code = new_code().unwrap();
            assert_eq!(code.len(), CODE_LENGTH);
            for (pos, byte) in code.bytes().enumerate() {
                assert!(byte.is_ascii_digit(), "non-digit in {code:?}");
                counts[pos][usize::from(byte - b'0')] += 1;
            }
        }
        // Each position sees 5,000 draws; expected 500 per digit, sd ~21.
        // A wide 6-sigma band catches non-uniform or missing digits without
        // ever flaking on real OS randomness.
        for (pos, row) in counts.iter().enumerate() {
            for (digit, &count) in row.iter().enumerate() {
                assert!(
                    (370..=630).contains(&count),
                    "position {pos} digit {digit} appeared {count} times"
                );
            }
        }
    }

    #[test]
    fn generated_codes_are_valid_and_varied() {
        let mut seen = HashSet::new();
        for _ in 0..100 {
            let code = new_code().unwrap();
            assert!(is_valid(&code), "new_code() = {code:?}");
            seen.insert(code);
        }
        assert!(seen.len() >= 90, "only {} unique codes", seen.len());
        for b in b"ABCDEFILOilo " {
            assert!(!ALPHABET.contains(b));
        }
    }
}
