use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use sha2::{Digest, Sha256};

/// Compute SHA-256 hash of bytes and return as hex string
pub fn hash_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    hex_encode(&result)
}

/// Compute SHA-256 hash of a string and return as hex string
pub fn hash_text(text: &str) -> String {
    hash_bytes(text.as_bytes())
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(s, "{:02x}", b);
    }
    s
}

/// Returns `true` if `hash` is a valid SHA-256 hex string (exactly 64 hex chars).
/// Use this before joining a hash to a filesystem path to prevent path traversal.
pub fn is_valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Encode bytes to base64 string
pub fn bytes_to_base64(data: &[u8]) -> String {
    BASE64.encode(data)
}

/// Decode base64 string to bytes
pub fn base64_to_bytes(encoded: &str) -> Result<Vec<u8>, base64::DecodeError> {
    BASE64.decode(encoded)
}

/// Strip HTML tags and decode common entities to produce plain text.
pub fn strip_html(html: &str) -> String {
    let mut result = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut in_style = false;
    let mut in_script = false;
    let chars: Vec<char> = html.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        if chars[i] == '<' {
            // Check for <style/<script opening and closing tags.
            // Tag names are ASCII per spec, so a case-insensitive prefix
            // compare on the original chars is sufficient (and avoids the
            // index drift a separate lowercased copy can introduce for
            // non-ASCII text).
            let rest = &chars[i..];
            if starts_with_ignore_ascii_case(rest, "<style") {
                in_style = true;
            } else if starts_with_ignore_ascii_case(rest, "<script") {
                in_script = true;
            } else if starts_with_ignore_ascii_case(rest, "</style") {
                in_style = false;
            } else if starts_with_ignore_ascii_case(rest, "</script") {
                in_script = false;
            }
            in_tag = true;
            i += 1;
            continue;
        }

        if chars[i] == '>' {
            in_tag = false;
            i += 1;
            continue;
        }

        if !in_tag && !in_style && !in_script {
            // Decode HTML entities
            if chars[i] == '&' {
                if let Some((decoded, consumed)) = decode_html_entity(&chars[i..]) {
                    result.push(decoded);
                    i += consumed;
                    continue;
                }
            }
            result.push(chars[i]);
        }

        i += 1;
    }

    // Collapse whitespace
    let collapsed: String = result.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
}

fn starts_with_ignore_ascii_case(chars: &[char], prefix: &str) -> bool {
    let mut iter = chars.iter();
    prefix
        .chars()
        .all(|p| iter.next().is_some_and(|c| c.eq_ignore_ascii_case(&p)))
}

fn decode_html_entity(chars: &[char]) -> Option<(char, usize)> {
    const MAX_ENTITY_LEN: usize = 16;

    if chars.first().copied()? != '&' {
        return None;
    }

    let semicolon_index = chars
        .iter()
        .take(MAX_ENTITY_LEN)
        .position(|ch| *ch == ';')?;
    if semicolon_index < 2 {
        return None;
    }

    let entity: String = chars[1..semicolon_index].iter().collect();
    let decoded = match entity.as_str() {
        "nbsp" => Some(' '),
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" | "#39" => Some('\''),
        _ => decode_numeric_html_entity(&entity),
    }?;

    Some((decoded, semicolon_index + 1))
}

fn decode_numeric_html_entity(entity: &str) -> Option<char> {
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
    } else if let Some(decimal) = entity.strip_prefix('#') {
        decimal.parse::<u32>().ok().and_then(char::from_u32)
    } else {
        None
    }
}

/// Map a single Windows-1252 (CP1252) byte to its Unicode character.
///
/// For `0x00-0x7F` and `0xA0-0xFF` CP1252 matches Latin-1 (and thus a direct
/// cast), but `0x80-0x9F` carry printable characters (smart quotes, dashes, the
/// euro sign, …) that a naive `byte as char` would turn into C1 control codes.
fn cp1252_byte_to_char(byte: u8) -> char {
    match byte {
        0x80 => '\u{20AC}', // €
        0x82 => '\u{201A}', // ‚
        0x83 => '\u{0192}', // ƒ
        0x84 => '\u{201E}', // „
        0x85 => '\u{2026}', // …
        0x86 => '\u{2020}', // †
        0x87 => '\u{2021}', // ‡
        0x88 => '\u{02C6}', // ˆ
        0x89 => '\u{2030}', // ‰
        0x8A => '\u{0160}', // Š
        0x8B => '\u{2039}', // ‹
        0x8C => '\u{0152}', // Œ
        0x8E => '\u{017D}', // Ž
        0x91 => '\u{2018}', // ‘
        0x92 => '\u{2019}', // ’
        0x93 => '\u{201C}', // “
        0x94 => '\u{201D}', // ”
        0x95 => '\u{2022}', // •
        0x96 => '\u{2013}', // –
        0x97 => '\u{2014}', // —
        0x98 => '\u{02DC}', // ˜
        0x99 => '\u{2122}', // ™
        0x9A => '\u{0161}', // š
        0x9B => '\u{203A}', // ›
        0x9C => '\u{0153}', // œ
        0x9E => '\u{017E}', // ž
        0x9F => '\u{0178}', // Ÿ
        // Unassigned in CP1252.
        0x81 | 0x8D | 0x8F | 0x90 | 0x9D => '\u{FFFD}',
        // 0x00-0x7F and 0xA0-0xFF coincide with Latin-1 / Unicode.
        other => other as char,
    }
}

/// Strip RTF control words and groups to extract plain text.
pub fn strip_rtf(rtf: &str) -> String {
    // Quick check: if it doesn't start with {\rtf, return as-is
    if !rtf.trim_start().starts_with("{\\rtf") {
        return rtf.to_string();
    }

    let mut result = String::with_capacity(rtf.len() / 2);
    let chars: Vec<char> = rtf.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut depth: usize = 0;
    // Track whether we're in a group that should be skipped (like \fonttbl, \colortbl, etc.)
    let mut skip_depth: Option<usize> = None;
    // Number of fallback characters following each \uN escape (set by \ucN).
    // \ucN counts only inside its group: `{` keeps the value, `}` restores it.
    let mut uc_skip: usize = 1;
    let mut outer_uc_skips: Vec<usize> = Vec::new();
    // High half of a UTF-16 surrogate pair from a previous \uN escape.
    let mut pending_high_surrogate: Option<u32> = None;

    while i < len {
        match chars[i] {
            '{' => {
                depth += 1;
                outer_uc_skips.push(uc_skip);
                // Check if this starts a skippable group
                if skip_depth.is_none() && i + 1 < len && chars[i + 1] == '\\' {
                    let rest: String = chars[i + 1..].iter().take(20).collect();
                    if rest.starts_with("\\fonttbl")
                        || rest.starts_with("\\colortbl")
                        || rest.starts_with("\\stylesheet")
                        || rest.starts_with("\\info")
                        // The image itself, written out in hexadecimal.
                        || rest.starts_with("\\pict")
                        || rest.starts_with("\\*\\")
                        || rest.starts_with("\\expandedcolortbl")
                    {
                        skip_depth = Some(depth);
                    }
                }
                i += 1;
            }
            '}' => {
                if skip_depth == Some(depth) {
                    skip_depth = None;
                }
                // Guard against unbalanced braces in malformed RTF: an extra `}`
                // must not underflow `depth` (which would panic in debug builds
                // and wrap to a huge value in release builds).
                depth = depth.saturating_sub(1);
                uc_skip = outer_uc_skips.pop().unwrap_or(1);
                i += 1;
            }
            '\\' if skip_depth.is_none() => {
                i += 1;
                if i >= len {
                    break;
                }
                // Special characters
                match chars[i] {
                    '\\' => {
                        result.push('\\');
                        i += 1;
                    }
                    '{' => {
                        result.push('{');
                        i += 1;
                    }
                    '}' => {
                        result.push('}');
                        i += 1;
                    }
                    '\n' | '\r' => {
                        // Line break after backslash — skip
                        i += 1;
                    }
                    '\'' => {
                        // Hex-encoded character \'xx. RTF encodes these in the
                        // document codepage; default to Windows-1252, which is by
                        // far the most common. A raw `byte as char` cast would
                        // mangle the 0x80-0x9F range (smart quotes, em dash, …).
                        if i + 2 < len {
                            let hex: String = chars[i + 1..i + 3].iter().collect();
                            if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                                result.push(cp1252_byte_to_char(byte));
                            }
                            i += 3;
                        } else {
                            i += 1;
                        }
                    }
                    _ => {
                        // Read control word
                        let start = i;
                        while i < len && chars[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                        let word: String = chars[start..i].iter().collect();

                        // Read optional numeric parameter
                        let mut param = String::new();
                        if i < len && (chars[i] == '-' || chars[i].is_ascii_digit()) {
                            while i < len && (chars[i] == '-' || chars[i].is_ascii_digit()) {
                                param.push(chars[i]);
                                i += 1;
                            }
                        }

                        // Consume trailing space delimiter
                        if i < len && chars[i] == ' ' {
                            i += 1;
                        }

                        // Convert known control words to text
                        match word.as_str() {
                            "par" | "line" => result.push('\n'),
                            "tab" => result.push('\t'),
                            "emdash" => result.push('\u{2014}'),
                            "endash" => result.push('\u{2013}'),
                            "lquote" => result.push('\u{2018}'),
                            "rquote" => result.push('\u{2019}'),
                            "ldblquote" => result.push('\u{201C}'),
                            "rdblquote" => result.push('\u{201D}'),
                            "bullet" => result.push('\u{2022}'),
                            "uc" => {
                                uc_skip = param.parse::<usize>().unwrap_or(1).min(8);
                            }
                            "u" => {
                                // \uN unicode escape: N is a signed 16-bit
                                // decimal code unit; negative values wrap.
                                if let Ok(signed) = param.parse::<i32>() {
                                    let unit =
                                        (if signed < 0 { signed + 65536 } else { signed }) as u32;
                                    push_rtf_unicode_unit(
                                        &mut result,
                                        unit,
                                        &mut pending_high_surrogate,
                                    );
                                }
                                // Skip the fallback character(s) that follow
                                // the escape for non-unicode readers.
                                i = skip_rtf_fallback_chars(&chars, i, uc_skip);
                            }
                            _ => {} // Skip unknown control words
                        }
                    }
                }
            }
            _ if skip_depth.is_some() => {
                i += 1;
            }
            _ if depth >= 1 => {
                // Normal text inside the document
                result.push(chars[i]);
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    let trimmed = result.trim().to_string();
    if trimmed.is_empty() {
        // Fallback: if stripping produced nothing, return original truncated
        rtf.trim().to_string()
    } else {
        trimmed
    }
}

/// Append one UTF-16 code unit from an RTF `\uN` escape, combining
/// surrogate pairs across consecutive escapes.
fn push_rtf_unicode_unit(result: &mut String, unit: u32, pending_high: &mut Option<u32>) {
    match unit {
        0xD800..=0xDBFF => {
            // High surrogate: wait for the low half in the next \uN escape.
            *pending_high = Some(unit);
        }
        0xDC00..=0xDFFF => {
            if let Some(high) = pending_high.take() {
                let combined = 0x10000 + ((high - 0xD800) << 10) + (unit - 0xDC00);
                if let Some(ch) = char::from_u32(combined) {
                    result.push(ch);
                }
            }
            // A lone low surrogate is malformed; drop it.
        }
        _ => {
            *pending_high = None;
            if let Some(ch) = char::from_u32(unit) {
                result.push(ch);
            }
        }
    }
}

/// Skip the `count` fallback characters that follow a `\uN` escape.
/// A fallback unit is either a plain character or a `\'xx` hex escape.
/// Stops early at group delimiters or other control words.
fn skip_rtf_fallback_chars(chars: &[char], mut i: usize, count: usize) -> usize {
    let len = chars.len();
    for _ in 0..count {
        if i >= len {
            break;
        }
        match chars[i] {
            '{' | '}' => break,
            '\\' => {
                if i + 1 < len && chars[i + 1] == '\'' {
                    // \'xx counts as a single fallback character
                    i = (i + 4).min(len);
                } else {
                    // Another control word: fallback run is over.
                    break;
                }
            }
            _ => i += 1,
        }
    }
    i
}

/// Characters revealed at each end of a masked sensitive value.
const SENSITIVE_REVEAL_CHARS: usize = 4;
/// Hidden characters required before the endpoints are revealed. Below this,
/// showing 4 + 4 characters would expose most of the value.
const SENSITIVE_MIN_HIDDEN_CHARS: usize = 8;

/// Mask a sensitive value for display.
///
/// A value long enough to keep at least [`SENSITIVE_MIN_HIDDEN_CHARS`]
/// characters hidden shows its first and last [`SENSITIVE_REVEAL_CHARS`]
/// characters with one `*` per hidden character between them, so the mask
/// still shows the value's shape and length. A shorter value is replaced by
/// `*` alone, because revealing its endpoints would expose most of the value.
///
/// The result is at most `max_len` characters. A hidden run longer than that
/// budget is truncated, so the length indication is exact only up to the bound.
pub fn mask_sensitive(text: &str, max_len: usize) -> String {
    let trimmed = text.trim();
    let len = trimmed.chars().count();

    if len == 0 {
        return "[Sensitive]".to_string();
    }

    let reveal = SENSITIVE_REVEAL_CHARS * 2;
    let hidden = len.saturating_sub(reveal);
    let star_budget = max_len.saturating_sub(reveal);

    if hidden < SENSITIVE_MIN_HIDDEN_CHARS || star_budget == 0 {
        return "*".repeat(len.min(max_len));
    }

    // Only the endpoints and the length are needed, so the value is never
    // collected into a full `Vec`: a large secret would otherwise allocate one
    // `char` per input character to build a mask bounded by `max_len`.
    let prefix: String = trimmed.chars().take(SENSITIVE_REVEAL_CHARS).collect();
    let mut suffix: Vec<char> = trimmed.chars().rev().take(SENSITIVE_REVEAL_CHARS).collect();
    suffix.reverse();
    let suffix: String = suffix.into_iter().collect();
    let stars = "*".repeat(hidden.min(star_budget));
    format!("{prefix}{stars}{suffix}")
}

/// Detect image format from first bytes
pub fn detect_image_format(data: &[u8]) -> Option<&'static str> {
    if data.len() < 4 {
        return None;
    }
    if data.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        Some("png")
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpeg")
    } else if data.starts_with(b"GIF8") {
        Some("gif")
    } else if data.starts_with(b"RIFF") && data.len() > 11 && &data[8..12] == b"WEBP" {
        Some("webp")
    } else if data.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        Some("ico")
    } else if data.starts_with(b"BM") {
        Some("bmp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hash_text() {
        let hash = hash_text("hello world");
        assert_eq!(
            hash,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
    }

    #[test]
    fn test_hash_consistency() {
        let hash1 = hash_text("test");
        let hash2 = hash_text("test");
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn test_base64_roundtrip() {
        let original = b"hello world";
        let encoded = bytes_to_base64(original);
        let decoded = base64_to_bytes(&encoded).unwrap();
        assert_eq!(original.to_vec(), decoded);
    }

    #[test]
    fn test_detect_png() {
        let data = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(detect_image_format(&data), Some("png"));
    }

    #[test]
    fn test_detect_jpeg() {
        let data = [0xFF, 0xD8, 0xFF, 0xE0];
        assert_eq!(detect_image_format(&data), Some("jpeg"));
    }

    #[test]
    fn test_strip_html_basic() {
        let html = "<html><body><p>Hello <b>world</b></p></body></html>";
        assert_eq!(strip_html(html), "Hello world");
    }

    #[test]
    fn test_strip_html_entities() {
        assert_eq!(strip_html("a &amp; b &lt; c &gt; d"), "a & b < c > d");
    }

    #[test]
    fn test_strip_html_numeric_entities() {
        assert_eq!(strip_html("Popup&#32;position"), "Popup position");
        assert_eq!(strip_html("A&#x20;B"), "A B");
    }

    #[test]
    fn test_strip_html_plain_passthrough() {
        assert_eq!(strip_html("no tags here"), "no tags here");
    }

    #[test]
    fn test_strip_html_style_uppercase() {
        let html = "<STYLE>body { color: red }</STYLE><p>visible</p>";
        assert_eq!(strip_html(html), "visible");
    }

    #[test]
    fn test_strip_html_style_after_non_ascii_text() {
        // Unicode lowercasing can change char counts (e.g. İ -> i̇); style
        // detection must stay aligned with the original text.
        let html = "<p>İİİİİİ</p><style>p { color: red }</style><p> son</p>";
        assert_eq!(strip_html(html), "İİİİİİ son");
    }

    #[test]
    fn test_strip_rtf_basic() {
        let rtf = r"{\rtf1\ansi Hello world}";
        assert_eq!(strip_rtf(rtf), "Hello world");
    }

    #[test]
    fn test_strip_rtf_non_rtf_passthrough() {
        let plain = "just some text";
        assert_eq!(strip_rtf(plain), plain);
    }

    #[test]
    fn test_strip_rtf_unbalanced_braces_does_not_panic() {
        // Extra closing braces must not underflow the depth counter.
        let rtf = r"{\rtf1\ansi Hello}}}} world}";
        let out = strip_rtf(rtf);
        assert!(out.contains("Hello"));
    }

    #[test]
    fn test_strip_rtf_cp1252_hex_escapes() {
        // \'92 is a right single quote and \'85 an ellipsis in CP1252; a naive
        // `byte as char` cast would produce C1 control characters instead.
        let rtf = r"{\rtf1\ansi It\'92s here\'85}";
        let out = strip_rtf(rtf);
        assert_eq!(out, "It\u{2019}s here\u{2026}");
    }

    #[test]
    fn test_strip_rtf_latin1_hex_escape() {
        // High-range bytes (0xA0-0xFF) coincide with Latin-1 / Unicode.
        let rtf = r"{\rtf1\ansi caf\'e9}";
        assert_eq!(strip_rtf(rtf), "caf\u{00e9}");
    }

    #[test]
    fn test_strip_rtf_unbalanced_braces_no_panic() {
        // Extra closing braces must not underflow the depth counter.
        let rtf = r"{\rtf1}}} stray";
        let _ = strip_rtf(rtf);
    }

    #[test]
    fn test_strip_rtf_unicode_escape() {
        // 舗 is a right single quotation mark; '?' is the fallback char.
        let rtf = r"{\rtf1\ansi It\u8217?s here}";
        assert_eq!(strip_rtf(rtf), "It\u{2019}s here");
    }

    #[test]
    fn test_strip_rtf_unicode_negative_escape() {
        // Negative values wrap mod 65536: -10179 -> 55357 (a high surrogate),
        // -8704 -> 56832 (low surrogate) — together U+1F600 GRINNING FACE.
        let rtf = r"{\rtf1\ansi \u-10179?\u-8704?!}";
        assert_eq!(strip_rtf(rtf), "\u{1F600}!");
    }

    #[test]
    fn test_strip_rtf_uc0_no_fallback_skip() {
        let rtf = r"{\rtf1\ansi\uc0 caf\u233 done}";
        assert_eq!(strip_rtf(rtf), "caf\u{e9}done");
    }

    #[test]
    fn test_strip_rtf_uc_is_scoped_to_its_group() {
        // Word sets \uc0 inside fields. Outside, \'e9 is a fallback again and
        // must not be printed next to the character it stands for.
        let rtf = r"{\rtf1\ansi{\uc0 a\u233 b} caf\u233\'e9 au lait}";
        assert_eq!(strip_rtf(rtf), "a\u{e9}b caf\u{e9} au lait");
        // The count reaches into the groups below the one that sets it.
        let nested = r"{\rtf1\ansi\uc2 {\b caf\u233 e?} au lait}";
        assert_eq!(strip_rtf(nested), "caf\u{e9} au lait");
    }

    #[test]
    fn test_strip_rtf_leaves_out_embedded_pictures() {
        let rtf = r"{\rtf1\ansi Before{\pict\pngblip\picw16 89504e470d0a1a0a} after}";
        assert_eq!(strip_rtf(rtf), "Before after");
        // Word adds a second copy for older readers.
        let word =
            r"{\rtf1\ansi A{\*\shppict{\pict\pngblip 8950}}{\nonshppict{\pict\wmetafile8 0100}}B}";
        assert_eq!(strip_rtf(word), "AB");
    }

    #[test]
    fn test_strip_rtf_unicode_hex_fallback() {
        // \uc1 (default): the \'e9 hex escape is the fallback and is skipped.
        let rtf = r"{\rtf1\ansi caf\u233\'e9 au lait}";
        assert_eq!(strip_rtf(rtf), "caf\u{e9} au lait");
    }

    #[test]
    fn test_mask_sensitive_reveals_endpoints_and_hidden_length() {
        // 16 characters: 4 + 8 hidden + 4.
        assert_eq!(mask_sensitive("abcd12345678wxyz", 20), "abcd********wxyz");
        // 19 characters: the star count is the hidden length.
        assert_eq!(
            mask_sensitive("sk-1234567890abcdef", 20),
            "sk-1***********cdef"
        );
    }

    #[test]
    fn test_mask_sensitive_short_values_show_only_stars() {
        // Revealing 4 + 4 of a 13-character value would expose most of it.
        assert_eq!(mask_sensitive("sk-1234567890", 20), "*************");
        // 15 characters is still below the hidden minimum.
        assert_eq!(mask_sensitive("abcd1234567wxyz", 20), "***************");
        assert_eq!(mask_sensitive("ab", 20), "**");
    }

    #[test]
    fn test_mask_sensitive_trims_before_masking() {
        assert_eq!(
            mask_sensitive("  abcd12345678wxyz  ", 20),
            "abcd********wxyz"
        );
    }

    #[test]
    fn test_mask_sensitive_counts_characters_not_bytes() {
        let masked = mask_sensitive(&"é".repeat(16), 20);
        assert_eq!(masked, "éééé********éééé");
        assert_eq!(masked.chars().count(), 16);
    }

    #[test]
    fn test_mask_sensitive_respects_max_len() {
        let masked = mask_sensitive(&"a".repeat(1_000), 20);
        assert_eq!(masked, "aaaa************aaaa");
        assert_eq!(masked.chars().count(), 20);
    }

    #[test]
    fn test_mask_sensitive_tiny_max_len_falls_back_to_stars() {
        assert_eq!(mask_sensitive("abcd12345678wxyz", 4), "****");
    }

    #[test]
    fn test_mask_sensitive_empty() {
        assert_eq!(mask_sensitive("", 20), "[Sensitive]");
    }
}
