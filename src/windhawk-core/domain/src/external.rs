//! The pure rules of external mods: a revision's identity, and whether two
//! sources are by the same author.

use sha2::{Digest, Sha256};

use crate::text::normalize_crlf;

/// The revision hash of a mod source: the SHA-256 of its UTF-8 bytes once
/// every line ending is CRLF ([`normalize_crlf`], the form the core stores),
/// as 64 lowercase hexadecimal digits. A byte order mark is part of the text
/// it hashes. The external catalog publishes this hash beside each
/// submission's source, so the hash of a stored source names its revision.
pub fn revision_sha256(text: &str) -> String {
    let digest = Sha256::digest(normalize_crlf(text).as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
        hex.push(char::from(DIGITS[usize::from(byte & 0xf)]));
    }
    hex
}

/// Whether `s` is written as [`revision_sha256`] writes a hash.
pub fn is_revision_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether two `@github` values name the same author: equal once each is
/// trimmed of surrounding whitespace and then of one trailing `/`, compared
/// ASCII case-insensitively. A missing or empty value names nobody, so it
/// never matches.
pub fn same_author(a: Option<&str>, b: Option<&str>) -> bool {
    fn normalized(value: Option<&str>) -> Option<&str> {
        let value = value?.trim();
        Some(value.strip_suffix('/').unwrap_or(value)).filter(|value| !value.is_empty())
    }
    match (normalized(a), normalized(b)) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_revision_hash_is_the_sha256_of_the_crlf_text() {
        assert_eq!(
            revision_sha256("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let crlf = "8e90ba716970b88f9519f86eeaf021932098457614185de29e4730e634ae98ac";
        for text in [
            "// @id x\r\n// @version 1.0\r\n",
            "// @id x\n// @version 1.0\n",
            "// @id x\r// @version 1.0\r",
            "// @id x\r\n// @version 1.0\n",
        ] {
            assert_eq!(revision_sha256(text), crlf, "{text:?}");
        }
    }

    #[test]
    fn a_byte_order_mark_is_part_of_the_revision() {
        assert_eq!(
            revision_sha256("\u{feff}x\n"),
            "9bf1cd14ae4ffb08e468bd01f44576c4655e57db745da5fc87b418db49da839f"
        );
        assert_ne!(revision_sha256("\u{feff}x\n"), revision_sha256("x\n"));
    }

    #[test]
    fn a_hash_is_64_lowercase_hex_digits() {
        assert!(is_revision_sha256(&revision_sha256("abc")));
        for s in [
            "",
            "abc",
            &"A".repeat(64),
            &"0".repeat(63),
            &"0".repeat(65),
            &format!("{}g", "0".repeat(63)),
        ] {
            assert!(!is_revision_sha256(s), "{s:?}");
        }
    }

    #[test]
    fn authors_match_by_case_a_trailing_slash_and_whitespace() {
        let p = Some("https://github.com/someone");
        for other in [
            "https://github.com/someone",
            "https://github.com/SomeOne",
            "https://github.com/someone/",
            "  https://github.com/someone/ \t",
        ] {
            assert!(same_author(p, Some(other)), "{other:?}");
            assert!(same_author(Some(other), p), "{other:?}");
        }
        for other in [
            "https://github.com/someone-else",
            "https://github.com/someone//",
            "github.com/someone",
        ] {
            assert!(!same_author(p, Some(other)), "{other:?}");
        }
    }

    #[test]
    fn a_missing_or_empty_author_never_matches() {
        for (a, b) in [
            (None, None),
            (Some(""), Some("")),
            (Some(" "), Some(" ")),
            (Some("/"), Some("/")),
            (None, Some("https://github.com/someone")),
            (Some(""), Some("https://github.com/someone")),
        ] {
            assert!(!same_author(a, b), "{a:?} {b:?}");
        }
    }
}
