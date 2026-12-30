//! Heuristic detection of sensitive content in clipboard text.
//!
//! All patterns are compiled once (via `std::sync::LazyLock`) and reused across
//! calls.  The public entry point is [`contains_sensitive_data`], which returns
//! `true` if the input text matches any of the known sensitive-data patterns.

use std::sync::LazyLock;

use base64::Engine;
use regex::Regex;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Returns `true` if `text` appears to contain sensitive information such as
/// passwords, credit card numbers, social security numbers, API keys, private
/// keys, JWT tokens, or standalone generated password-like tokens.
pub fn contains_sensitive_data(text: &str) -> bool {
    // Short-circuit: very short strings or obviously empty content cannot
    // contain structured secrets.
    if text.len() < 8 {
        return false;
    }

    check_credit_card(text)
        || check_ssn(text)
        || check_password_assignment(text)
        || check_api_keys(text)
        || check_credentials_in_url(text)
        || check_basic_auth(text)
        || check_bearer_token(text)
        || check_private_key(text)
        || check_jwt(text)
        || check_aws_key(text)
        || check_generic_secret_assignment(text)
        || check_recovery_phrase(text)
        || check_standalone_generated_secret(text)
}

/// Check a file-clip path for well-known key formats only. Ordinary path
/// names and tokens in a path are not sensitive merely because the clipboard
/// holds a file.
pub fn contains_sensitive_file_path(path: &str) -> bool {
    check_api_keys(path) || check_aws_key(path) || check_jwt(path) || check_private_key(path)
}

// ---------------------------------------------------------------------------
// Credit-card numbers  (13-19 digits, optional separators, Luhn validated)
// ---------------------------------------------------------------------------

static RE_CC: LazyLock<Regex> = LazyLock::new(|| {
    // Match groups of digits optionally separated by spaces or dashes, where
    // the total digit count is between 13 and 19 (covers Visa, MasterCard,
    // Amex, Discover, etc.).
    Regex::new(r"\b(\d[\d \-]{11,22}\d)\b").unwrap()
});

fn check_credit_card(text: &str) -> bool {
    for cap in RE_CC.captures_iter(text) {
        let raw = &cap[1];
        let digits: Vec<u8> = raw
            .chars()
            .filter(|c| c.is_ascii_digit())
            .map(|c| c as u8 - b'0')
            .collect();

        if digits.len() >= 13 && digits.len() <= 19 && luhn_check(&digits) {
            return true;
        }
    }
    false
}

/// Standard Luhn / mod-10 checksum.
fn luhn_check(digits: &[u8]) -> bool {
    let mut sum: u32 = 0;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut n = d as u32;
        if double {
            n *= 2;
            if n > 9 {
                n -= 9;
            }
        }
        sum += n;
        double = !double;
    }
    sum.is_multiple_of(10)
}

// ---------------------------------------------------------------------------
// US Social Security Numbers  (NNN-NN-NNNN)
// ---------------------------------------------------------------------------

static RE_SSN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d{3})-(\d{2})-(\d{4})\b").unwrap());

fn check_ssn(text: &str) -> bool {
    for cap in RE_SSN.captures_iter(text) {
        let area: u32 = cap[1].parse().unwrap_or(0);
        let group: u32 = cap[2].parse().unwrap_or(0);
        let serial: u32 = cap[3].parse().unwrap_or(0);

        // Exclude obviously-invalid SSNs:
        // - area 000, 666, or 900-999 are never issued
        // - group 00 or serial 0000 are never issued
        if area == 0 || area == 666 || area >= 900 {
            continue;
        }
        if group == 0 || serial == 0 {
            continue;
        }
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Password / secret assignments in config-file-style text
// ---------------------------------------------------------------------------

// Core technical words also match camelCase names such as `userPassword` or
// `refreshToken`; other-language labels are matched only as whole words.
static RE_PASSWORD_CORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:^|[^\p{L}\p{N}]|[a-z])(?:password|passwd|pwd|passphrase|secret|token|api[-_]?key|apikey|api[-_]?secret|auth[-_]?token|access[-_]?token|private[-_]?key|client[-_]?secret|database[-_]?url|db[-_]?password|aws[-_]?secret[-_]?access[-_]?key|credential)\s*["']?\s*(?:=>|[:=：])\s*(?:"([^"\n]{0,200})"|'([^'\n]{0,200})'|`([^`\n]{0,200})`|([^\s]{1,200}))"#,
    )
    .unwrap()
});

static RE_PASSWORD_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:^|[^\p{L}\p{N}])(?:passwort|kennwort|mot\s+de\s+passe|motdepasse|contraseña|clave\s+de\s+acceso|clave\s+secreta|senha|palavra[-_ ]?passe|parola\s+d['’]ordine|wachtwoord|пароль|токен|密码|口令|密钥|令牌|パスワード|暗証番号|秘密鍵|トークン|비밀번호|암호|비밀\s*키|토큰)\s*["']?\s*(?:=>|[:=：])\s*(?:"([^"\n]{0,200})"|'([^'\n]{0,200})'|`([^`\n]{0,200})`|([^\s]{1,200}))"#,
    )
    .unwrap()
});

fn check_password_assignment(text: &str) -> bool {
    [&*RE_PASSWORD_CORE, &*RE_PASSWORD_WORDS]
        .into_iter()
        .any(|pattern| {
            pattern.captures_iter(text).any(|captures| {
                (1..=4).any(|group| {
                    captures.get(group).is_some_and(|value| {
                        looks_like_assignment_secret(value.as_str(), group <= 3)
                    })
                })
            })
        })
}

/// Reject obvious code expressions, masks and documentation placeholders while
/// keeping real passwords, including generated passwords with symbol runs.
fn looks_like_assignment_secret(value: &str, quoted: bool) -> bool {
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    if value
        .chars()
        .all(|c| matches!(c, '*' | '•' | '·' | '.' | '-' | '_'))
    {
        return false;
    }
    let lower = value.to_lowercase();
    const PLACEHOLDERS: &[&str] = &[
        "required",
        "optional",
        "omitted",
        "hidden",
        "redacted",
        "null",
        "none",
        "nil",
        "true",
        "false",
        "empty",
        "unset",
        "unknown",
        "string",
        "str",
        "int",
        "i32",
        "u32",
        "i64",
        "u64",
        "usize",
        "isize",
        "bool",
        "boolean",
        "number",
        "float",
        "f64",
        "f32",
        "char",
        "option",
        "vec",
        "hashmap",
        "password",
        "secret",
        "token",
        "placeholder",
        "example",
        "change-me",
        "changeme",
        "erforderlich",
        "obligatoire",
        "requerido",
        "obrigatório",
        "обязательно",
        "必须",
        "必需",
        "必須",
    ];
    if PLACEHOLDERS.contains(&lower.as_str()) {
        return false;
    }
    if (value.starts_with("{{") && value.ends_with("}}"))
        || (value.starts_with("${") && value.ends_with('}'))
        || (value.starts_with('<') && value.ends_with('>'))
    {
        return false;
    }
    if quoted {
        return true;
    }
    if value.chars().count() < 4 {
        return false;
    }

    // Code-shaped expressions, not passwords with punctuation.
    if value.starts_with("${") || value.starts_with("$(") {
        return false;
    }
    if is_upper_env_var(value) {
        return false;
    }
    if looks_like_code_expression(value) {
        return false;
    }
    true
}

/// `$NAME` and `%NAME%` in capitals are shell/environment references.
fn is_upper_env_var(value: &str) -> bool {
    let name = if let Some(rest) = value.strip_prefix('$') {
        rest
    } else if let Some(rest) = value.strip_prefix('%') {
        let Some(rest) = rest.strip_suffix('%') else {
            return false;
        };
        rest
    } else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_uppercase() || first == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn looks_like_code_expression(value: &str) -> bool {
    // Trailing commas, semicolons and question marks appear around struct
    // fields, calls and TypeScript annotations; they do not make a value a
    // password.
    let trimmed = value.trim_end_matches([',', ';', '?']);
    let lower = trimmed.to_lowercase();

    // `Option<String>`, `Vec<u8>`, etc.
    if let Some(open) = trimmed.find('<') {
        if trimmed.ends_with('>') && !trimmed.contains(char::is_whitespace) {
            let prefix = &trimmed[..open];
            let mut chars = prefix.chars();
            if chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
                && prefix
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '.'))
            {
                return true;
            }
        }
    }

    // `parse(input)`, `env::var("API_KEY")`, `getpass.getpass()`, `foo()?`.
    if trimmed.ends_with(')') {
        if let Some(open) = trimmed.find('(') {
            let prefix = &trimmed[..open];
            if prefix
                .chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_')
                && prefix
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':'))
            {
                return true;
            }
        }
    }

    // `string):` from a TypeScript parameter annotation.
    const TYPE_NAMES: &[&str] = &[
        "string", "str", "int", "i32", "u32", "i64", "u64", "usize", "isize", "bool", "boolean",
        "number", "float", "f64", "f32", "char", "option", "vec", "hashmap",
    ];
    TYPE_NAMES.iter().any(|name| {
        lower.strip_prefix(name).is_some_and(|rest| {
            !rest.is_empty() && rest.chars().all(|c| !c.is_alphanumeric() && c != '_')
        })
    })
}

// ---------------------------------------------------------------------------
// Credentials embedded in URLs or Authorization headers
// ---------------------------------------------------------------------------

static RE_URL_CREDENTIALS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b[a-z][a-z0-9+.-]*://[^/\s:@]+:[^/\s@]+@[^/\s]+").unwrap());

fn check_credentials_in_url(text: &str) -> bool {
    RE_URL_CREDENTIALS.is_match(text)
}

static RE_BEARER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{20,}").unwrap());

fn check_bearer_token(text: &str) -> bool {
    RE_BEARER.is_match(text)
}

static RE_BASIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bBasic\s+([A-Za-z0-9+/]{8,}={0,2})").unwrap());

fn check_basic_auth(text: &str) -> bool {
    RE_BASIC.captures_iter(text).any(|captures| {
        base64::engine::general_purpose::STANDARD
            .decode(captures[1].as_bytes())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|decoded| {
                let (user, password) = decoded.split_once(':')?;
                Some(!user.is_empty() && !password.is_empty())
            })
            .unwrap_or(false)
    })
}

// ---------------------------------------------------------------------------
// Vendor-specific API key prefixes
// ---------------------------------------------------------------------------

static RE_API_KEYS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:\b)(sk-(?:proj|svcacct|admin)-[A-Za-z0-9_-]{20,}|sk-or-v1-[A-Za-z0-9]{20,}|sk-ant-api[A-Za-z0-9_-]{20,}|sk-[A-Za-z0-9]{20,}|pk_live_[A-Za-z0-9]{20,}|pk_test_[A-Za-z0-9]{20,}|sk_live_[A-Za-z0-9]{20,}|sk_test_[A-Za-z0-9]{20,}|rk_live_[A-Za-z0-9]{20,}|rk_test_[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{36,}|gho_[A-Za-z0-9]{36,}|ghu_[A-Za-z0-9]{36,}|ghs_[A-Za-z0-9]{36,}|ghr_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{50,}|xox[baposcd]-[0-9A-Za-z\-]{20,}|xapp-[0-9A-Za-z\-]{20,}|glpat-[A-Za-z0-9\-_]{20,}|sq0atp-[A-Za-z0-9\-_]{20,}|sq0csp-[A-Za-z0-9\-_]{20,}|SG\.[A-Za-z0-9\-_]{22,}\.[A-Za-z0-9\-_]{22,}|AIza[0-9A-Za-z_-]{30,}|hf_[A-Za-z0-9]{20,}|key-[A-Za-z0-9]{20,}|https?://hooks\.slack\.com/services/[A-Za-z0-9/_-]{20,})",
    )
    .unwrap()
});

fn check_api_keys(text: &str) -> bool {
    RE_API_KEYS.is_match(text)
}

// ---------------------------------------------------------------------------
// PEM-encoded private keys
// ---------------------------------------------------------------------------

static RE_PEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP |ENCRYPTED )?PRIVATE KEY-----").unwrap()
});

fn check_private_key(text: &str) -> bool {
    RE_PEM.is_match(text)
}

// ---------------------------------------------------------------------------
// JWT tokens  (three base64url segments separated by dots)
// ---------------------------------------------------------------------------

static RE_JWT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b").unwrap()
});

fn check_jwt(text: &str) -> bool {
    RE_JWT.is_match(text)
}

// ---------------------------------------------------------------------------
// AWS Access Key IDs  (AKIA + 16 uppercase alphanumeric characters)
// ---------------------------------------------------------------------------

static RE_AWS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap());

fn check_aws_key(text: &str) -> bool {
    RE_AWS.is_match(text)
}

// ---------------------------------------------------------------------------
// Generic secret assignments  (hex/base64 values assigned to secret-like names)
// ---------------------------------------------------------------------------

static RE_GENERIC_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?im)(?:secret|token|credential|auth)\s*[:=]\s*['\x22]?[A-Za-z0-9+/=\-_]{20,}['\x22]?"#,
    )
    .unwrap()
});

fn check_generic_secret_assignment(text: &str) -> bool {
    RE_GENERIC_SECRET.is_match(text)
}

// ---------------------------------------------------------------------------
// Wallet recovery / seed phrases
// ---------------------------------------------------------------------------

static RE_RECOVERY_LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:seed\s+phrase|recovery\s+phrase|secret\s+recovery\s+phrase|seed\s+words|recovery\s+words|mnemonic|wallet\s+backup|wiederherstellungsphrase|seed[-\s]?phrase|mnemonik|phrase\s+de\s+récupération|phrase\s+mnémonique|graine|frase\s+de\s+recuperación|frase\s+semilla|mnemónico|frase\s+de\s+recuperação|frase\s+semente|mnemônico|сид-?фраза|фраза\s+восстановления|мнемоническая\s+фраза|助记词|恢复短语|种子短语|シードフレーズ|回復フレーズ|ニーモニック|복구\s*구문|시드\s*구문|니모닉|frase\s+di\s+recupero|frase\s+mnemonica|herstelzin|wachtwoordzin)\s*[:=：]\s*\s*(?:"([^"\n]{10,240})"|'([^'\n]{10,240})'|`([^`\n]{10,240})`|([^\n]{10,240}))"#,
    )
    .unwrap()
});

const MNEMONIC_WORD_COUNTS: [usize; 5] = [12, 15, 18, 21, 24];

static BIP39_ENGLISH: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| include_str!("bip39_english.txt").lines().collect());

fn check_recovery_phrase(text: &str) -> bool {
    for captures in RE_RECOVERY_LABEL.captures_iter(text) {
        let phrase = (1..=4)
            .find_map(|group| captures.get(group).map(|value| value.as_str()))
            .unwrap_or("");
        if is_mnemonic_phrase(phrase, false) {
            return true;
        }
    }
    is_mnemonic_phrase(text, true)
}

fn is_mnemonic_phrase(phrase: &str, bare: bool) -> bool {
    let Some(words) = parse_mnemonic_words(phrase) else {
        return false;
    };
    if bare {
        // Only English BIP-39 phrases are detected without a label; other
        // languages need one of the labels above. Phone keyboards may
        // capitalise the first word.
        return words.iter().all(|word| {
            let lower = word.to_ascii_lowercase();
            BIP39_ENGLISH.binary_search(&lower.as_str()).is_ok()
        });
    }
    words.iter().all(|word| {
        let len = word.chars().count();
        (2..=16).contains(&len) && word.chars().all(|c| c.is_alphabetic())
    })
}

/// Parse at most 48 tokens (a 24-word numbered list) so megabyte clips stay
/// cheap. Supports plain word lists and wallet-style `1. word 2. word` lists.
fn parse_mnemonic_words(phrase: &str) -> Option<Vec<&str>> {
    let trimmed = phrase
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`'))
        .trim_end_matches(['.', ',', ';']);
    let tokens: Vec<&str> = trimmed.split_whitespace().take(48).collect();
    if tokens.is_empty() {
        return None;
    }

    let mut words = Vec::with_capacity(tokens.len());
    if list_number(tokens[0]).is_some() {
        let mut index = 0;
        while index < tokens.len() {
            let number = list_number(tokens[index])?;
            if number != words.len() + 1 {
                return None;
            }
            index += 1;
            words.push(*tokens.get(index)?);
            index += 1;
        }
    } else {
        if tokens.iter().any(|token| list_number(token).is_some()) {
            return None;
        }
        words.extend(tokens);
    }

    if !MNEMONIC_WORD_COUNTS.contains(&words.len()) {
        return None;
    }
    Some(words)
}

fn list_number(token: &str) -> Option<usize> {
    let digits = token.trim_end_matches(['.', ')', ':', '．']);
    if digits.len() == token.len()
        || digits.is_empty()
        || digits.len() > 2
        || !digits.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    digits.parse().ok()
}

// ---------------------------------------------------------------------------
// Standalone generated passwords
// ---------------------------------------------------------------------------

static RE_UUID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$")
        .unwrap()
});

fn check_standalone_generated_secret(text: &str) -> bool {
    let candidate = unquote(text.trim());
    let len = candidate.len();

    if !(12..=128).contains(&len) {
        return false;
    }
    if candidate.bytes().any(|b| !b.is_ascii_graphic()) {
        return false;
    }
    if let Some(path) = path_body(candidate) {
        return contains_sensitive_path(path);
    }
    if looks_like_url(candidate)
        || looks_like_email(candidate)
        || RE_UUID.is_match(candidate)
        || looks_like_base64_plain_text(candidate)
    {
        return false;
    }

    let stats = TokenStats::new(candidate);

    if stats.classes() < 2 || stats.upper + stats.lower == len || stats.digit == len {
        return false;
    }
    if stats.unique * 2 < len || stats.entropy_bits < 45.0 {
        return false;
    }

    if stats.symbol > 0 {
        return stats.classes() >= 3
            && !stats.only_lower_digit_separator_symbols()
            && stats.entropy_bits >= 45.0;
    }

    if stats.lower == 0 && stats.upper > 0 && stats.digit > 0 {
        return len >= 16
            && stats.unique >= 10
            && stats.entropy_bits >= 58.0
            && !has_single_edge_digit_run_with_long_alpha(candidate);
    }

    stats.upper > 0
        && stats.lower > 0
        && stats.digit > 0
        && len >= 16
        && stats.unique >= 12
        && stats.entropy_bits >= 60.0
        && !has_lowercase_run(candidate, 4)
        && !has_single_edge_digit_run_with_long_alpha(candidate)
}

/// A long base64-looking string that decodes to readable prose with spaces is
/// encoded text, not a generated secret. A base64 password without spaces or an
/// API key with a known prefix still passes through the secret checks.
fn looks_like_base64_plain_text(candidate: &str) -> bool {
    if !candidate
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return false;
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let decoded = engine.decode(candidate).or_else(|_| {
        base64::engine::general_purpose::STANDARD_NO_PAD.decode(candidate.trim_end_matches('='))
    });
    let Ok(bytes) = decoded else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };
    text.contains(' ')
        && text
            .chars()
            .all(|c| c.is_ascii_graphic() || c == ' ' || c == '\n' || c == '\t')
        && text.split_whitespace().count() >= 2
}

fn unquote(text: &str) -> &str {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if matches!(first, b'\'' | b'"' | b'`') && first == last {
            return &text[1..text.len() - 1];
        }
    }
    text
}

fn strip_file_scheme(text: &str) -> Option<&str> {
    text.get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("file://"))
        .map(|_| &text[7..])
}

/// Return the path when the whole clip is a file path or `file://` URL.
/// Base64 tokens with interior slashes do not start with one of these markers
/// and still go through the standalone-token checks.
fn path_body(raw: &str) -> Option<&str> {
    let trimmed = unquote(raw.trim());
    let separator_count = |text: &str| {
        text.bytes()
            .filter(|byte| matches!(byte, b'/' | b'\\'))
            .count()
    };

    if let Some(rest) = strip_file_scheme(trimmed) {
        return (separator_count(rest) >= 2).then_some(trimmed);
    }

    let bytes = trimmed.as_bytes();
    let is_unc = trimmed.starts_with("\\\\");
    let is_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let is_known_posix_root = trimmed
        .strip_prefix('/')
        .and_then(|rest| rest.split('/').next())
        .is_some_and(is_known_root_folder);
    let is_posix = trimmed.starts_with("~/") || is_known_posix_root;

    if (is_unc || is_drive || is_posix) && separator_count(trimmed) >= 2 {
        Some(trimmed)
    } else {
        None
    }
}

/// First folders that make a root-relative path a normal filesystem path
/// instead of a random slash-containing token. Unknown roots keep the
/// standalone-token behaviour and may stay masked.
fn is_known_root_folder(folder: &str) -> bool {
    matches!(
        folder,
        "Applications"
            | "Library"
            | "System"
            | "Users"
            | "Volumes"
            | "bin"
            | "boot"
            | "data"
            | "dev"
            | "etc"
            | "home"
            | "lib"
            | "lib64"
            | "media"
            | "mnt"
            | "nix"
            | "opt"
            | "private"
            | "proc"
            | "root"
            | "run"
            | "sbin"
            | "sdcard"
            | "snap"
            | "srv"
            | "storage"
            | "sys"
            | "system"
            | "tmp"
            | "usr"
            | "var"
    )
}

/// Judge a path component by component. Folder names are checked as-is and a
/// file name without its last extension, so ordinary paths are not mistaken
/// for secrets while a generated token in one part still counts.
fn contains_sensitive_path(path: &str) -> bool {
    let (body, is_file_url) = match strip_file_scheme(path) {
        Some(rest) => (rest, true),
        None => (path, false),
    };
    let body = if is_file_url {
        body.split(['?', '#']).next().unwrap_or(body)
    } else {
        body
    };
    let parts: Vec<&str> = body
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    let Some((last, folders)) = parts.split_last() else {
        return false;
    };

    folders
        .iter()
        .any(|part| !is_windows_drive(part) && path_component_is_sensitive(part))
        || (!is_windows_drive(last)
            && (contains_sensitive_file_path(last) || {
                let stem = strip_extension(last);
                !stem.is_empty() && path_component_is_sensitive(stem)
            }))
}

fn is_windows_drive(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn strip_extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(index) if index > 0 => &name[..index],
        _ => name,
    }
}

/// A single path component is ordinary when it is a UUID, a reverse-domain
/// name, a plain hex build-folder name, or breaks at `_`, `-`, `.` or space
/// into words, numbers, short mixed pieces and hex pieces. A longer random
/// mix is not ordinary and is then checked with the standalone rule.
fn path_component_is_sensitive(component: &str) -> bool {
    if is_uuid_component(component) || is_reverse_domain_name(component) {
        return false;
    }

    for piece in component.split(['_', '-', '.', ' ']) {
        if piece.is_empty() || is_ordinary_path_piece(piece) {
            continue;
        }
        if is_long_random_mix(piece) || check_standalone_generated_secret(piece) {
            return true;
        }
    }
    false
}

fn is_uuid_component(component: &str) -> bool {
    let groups: Vec<&str> = component.split('-').collect();
    const GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
    groups.len() == GROUPS.len()
        && groups.iter().zip(GROUPS).all(|(group, len)| {
            group.len() == len && group.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

fn is_reverse_domain_name(component: &str) -> bool {
    let labels: Vec<&str> = component.split('.').collect();
    labels.len() >= 3
        && labels[0].chars().all(|ch| ch.is_ascii_alphabetic())
        && labels.iter().all(|label| {
            label
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphabetic())
                && label
                    .chars()
                    .last()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric())
                && label
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        })
}

fn is_ordinary_path_piece(piece: &str) -> bool {
    let mut has_letter = false;
    let mut has_digit = false;
    let mut transitions = 0usize;
    let mut previous_was_digit: Option<bool> = None;

    for ch in piece.chars() {
        let is_digit = ch.is_numeric();
        let is_letter = ch.is_alphabetic();
        if !is_digit && !is_letter {
            return false;
        }
        if is_digit {
            has_digit = true;
        } else {
            has_letter = true;
        }
        if previous_was_digit.is_some_and(|previous| previous != is_digit) {
            transitions += 1;
        }
        previous_was_digit = Some(is_digit);
    }

    if !has_letter || !has_digit {
        return true;
    }
    if is_plain_hex_name(piece) {
        return true;
    }
    if piece.chars().count() <= 7 {
        return true;
    }
    transitions <= 2
}

fn is_plain_hex_name(piece: &str) -> bool {
    piece.len() >= 4 && piece.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_long_random_mix(piece: &str) -> bool {
    piece.chars().count() > 7
        && piece.chars().all(|ch| ch.is_alphanumeric())
        && !is_plain_hex_name(piece)
}

fn looks_like_url(candidate: &str) -> bool {
    let lower = candidate.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("www.")
        || lower.contains("://")
}

fn looks_like_email(candidate: &str) -> bool {
    let Some(at) = candidate.find('@') else {
        return false;
    };
    at > 0 && candidate[at + 1..].contains('.') && !candidate.contains('/')
}

struct TokenStats {
    upper: usize,
    lower: usize,
    digit: usize,
    symbol: usize,
    unique: usize,
    entropy_bits: f64,
    separator_symbols: usize,
}

impl TokenStats {
    fn new(candidate: &str) -> Self {
        let mut counts = [0usize; 128];
        let mut upper = 0;
        let mut lower = 0;
        let mut digit = 0;
        let mut symbol = 0;
        let mut unique = 0;
        let mut separator_symbols = 0;

        for b in candidate.bytes() {
            let idx = b as usize;
            if counts[idx] == 0 {
                unique += 1;
            }
            counts[idx] += 1;

            if b.is_ascii_uppercase() {
                upper += 1;
            } else if b.is_ascii_lowercase() {
                lower += 1;
            } else if b.is_ascii_digit() {
                digit += 1;
            } else {
                symbol += 1;
                if matches!(b, b'-' | b'_' | b'.') {
                    separator_symbols += 1;
                }
            }
        }

        let len = candidate.len() as f64;
        let entropy_bits = counts
            .iter()
            .filter(|count| **count > 0)
            .map(|count| {
                let probability = *count as f64 / len;
                -probability * probability.log2()
            })
            .sum::<f64>()
            * len;

        Self {
            upper,
            lower,
            digit,
            symbol,
            unique,
            entropy_bits,
            separator_symbols,
        }
    }

    fn classes(&self) -> usize {
        [self.upper, self.lower, self.digit, self.symbol]
            .iter()
            .filter(|count| **count > 0)
            .count()
    }

    fn only_lower_digit_separator_symbols(&self) -> bool {
        self.lower > 0
            && self.upper == 0
            && self.digit > 0
            && self.symbol > 0
            && self.symbol == self.separator_symbols
    }
}

fn has_single_edge_digit_run_with_long_alpha(candidate: &str) -> bool {
    let bytes = candidate.as_bytes();
    let mut digit_runs = 0;
    let mut run_start = 0;
    let mut run_end = 0;
    let mut in_digit_run = false;

    for (idx, b) in bytes.iter().enumerate() {
        if b.is_ascii_digit() {
            if !in_digit_run {
                digit_runs += 1;
                run_start = idx;
                in_digit_run = true;
            }
            run_end = idx + 1;
        } else {
            in_digit_run = false;
        }
    }

    if digit_runs != 1 || run_end - run_start < 4 {
        return false;
    }

    let prefix_alpha = bytes[..run_start].iter().all(u8::is_ascii_alphabetic);
    let suffix_alpha = bytes[run_end..].iter().all(u8::is_ascii_alphabetic);

    (run_start == 0 && suffix_alpha && bytes.len() - run_end >= 5)
        || (run_end == bytes.len() && prefix_alpha && run_start >= 5)
}

fn has_lowercase_run(candidate: &str, min_len: usize) -> bool {
    let mut run = 0;
    for b in candidate.bytes() {
        if b.is_ascii_lowercase() {
            run += 1;
            if run >= min_len {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_credit_card_visa() {
        assert!(contains_sensitive_data("My card is 4111 1111 1111 1111"));
    }

    #[test]
    fn detects_credit_card_with_dashes() {
        assert!(contains_sensitive_data("CC: 4111-1111-1111-1111"));
    }

    #[test]
    fn detects_credit_card_plain() {
        assert!(contains_sensitive_data("4111111111111111"));
    }

    #[test]
    fn rejects_invalid_luhn() {
        assert!(!contains_sensitive_data("4111111111111112"));
    }

    #[test]
    fn detects_ssn() {
        assert!(contains_sensitive_data("SSN: 123-45-6789"));
    }

    #[test]
    fn rejects_invalid_ssn_area_000() {
        assert!(!contains_sensitive_data("000-12-3456"));
    }

    #[test]
    fn rejects_invalid_ssn_area_666() {
        assert!(!contains_sensitive_data("666-12-3456"));
    }

    #[test]
    fn rejects_invalid_ssn_area_900() {
        assert!(!contains_sensitive_data("900-12-3456"));
    }

    #[test]
    fn detects_password_assignment() {
        assert!(contains_sensitive_data("password=hunter2"));
        assert!(contains_sensitive_data("PASSWORD: mysecretpass123"));
        assert!(contains_sensitive_data("DB_PASSWORD=s3cret!"));
    }

    #[test]
    fn detects_api_key_stripe() {
        assert!(contains_sensitive_data("sk_live_abcdefghijklmnopqrstuvwx"));
    }

    #[test]
    fn detects_api_key_github_pat() {
        assert!(contains_sensitive_data(
            "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijkl"
        ));
    }

    #[test]
    fn detects_openai_key() {
        assert!(contains_sensitive_data(
            "sk-abcdefghijklmnopqrstuvwxyz1234567890abcd"
        ));
    }

    #[test]
    fn detects_private_key() {
        assert!(contains_sensitive_data("-----BEGIN RSA PRIVATE KEY-----"));
        assert!(contains_sensitive_data("-----BEGIN PRIVATE KEY-----"));
        assert!(contains_sensitive_data(
            "-----BEGIN OPENSSH PRIVATE KEY-----"
        ));
    }

    #[test]
    fn detects_jwt() {
        // A minimal JWT-like structure
        assert!(contains_sensitive_data(
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
        ));
    }

    #[test]
    fn detects_aws_key() {
        assert!(contains_sensitive_data("AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn detects_generic_secret_assignment() {
        assert!(contains_sensitive_data("secret=abcdefghijklmnopqrstuvwxyz"));
    }

    #[test]
    fn detects_standalone_generated_password() {
        assert!(contains_sensitive_data("AGAD8XLUXJCYMT7EKY"));
        assert!(contains_sensitive_data("\"AGAD8XLUXJCYMT7EKY\""));
    }

    #[test]
    fn detects_standalone_symbol_password() {
        assert!(contains_sensitive_data("N9v$kL2p!Q8zR"));
    }

    #[test]
    fn ignores_normal_text() {
        assert!(!contains_sensitive_data("Hello, world!"));
        assert!(!contains_sensitive_data(
            "The quick brown fox jumps over the lazy dog."
        ));
        assert!(!contains_sensitive_data("Meeting at 3pm tomorrow."));
    }

    #[test]
    fn ignores_short_text() {
        assert!(!contains_sensitive_data("hi"));
        assert!(!contains_sensitive_data(""));
    }

    #[test]
    fn ignores_normal_numbers() {
        assert!(!contains_sensitive_data("Order #12345"));
        assert!(!contains_sensitive_data("Phone: 555-0123"));
    }

    #[test]
    fn ignores_common_standalone_non_secrets() {
        assert!(!contains_sensitive_data("TheQuickBrownFox"));
        assert!(!contains_sensitive_data("COPYWRAITH20260528"));
        assert!(!contains_sensitive_data("some-random-string123"));
        assert!(!contains_sensitive_data(
            "550e8400-e29b-41d4-a716-446655440000"
        ));
        assert!(!contains_sensitive_data("alice123@example.com"));
        // Base64 of an ordinary sentence with spaces is not a secret.
        assert!(!contains_sensitive_data("dGhlIHF1aWNrIGJyb3duIGZveA=="));
    }

    #[test]
    fn ignores_ordinary_paths_and_checks_path_parts() {
        for path in [
            "/Users/example/Documents/list.txt",
            "/Users/example/Downloads/IMG_4711.HEIC",
            "/Users/example/Documents/My Report 2026.txt",
            "C:\\Users\\Example\\Documents\\Report-2026.docx",
            "/Volumes/Backup2TB/Fotos/2026/12/DSC_0042.JPG",
            "\\\\nas\\share\\Filme\\Film2026.mkv",
            "/tmp/a.txt",
            "report.pdf",
            "~/Documents/Steuer2026.pdf",
            "/home/example/Dokumente/Übersicht.pdf",
            "C:\\Users\\Example\\Dokumente\\Übersicht.docx",
            "file:///Users/example/Documents/list.txt",
            "https://example.com/Documents/Report-2026.pdf",
            "/etc/myapp/app.conf",
            "/usr/local/share/Report-2026.pdf",
            "/var/log/syslog",
            "/Users/example/Library/Caches/com.example.App/3F2504E0-4F89-11D3-9A0C-0305E82C3301/data.bin",
            "/Users/example/Library/Caches/com.example.App/3f2504e0-4f89-11d3-9a0c-0305e82c3301/data.bin",
            "/Users/example/Library/Caches/com.example.Application2026/data.bin",
            "/tmp/libserde-1a2b3c4d5e6f7a8b/out.txt",
            "/Users/example/Downloads/Rechnung_2026-12-30_Nr4711.pdf",
            "/Users/example/Documents/Bewerbung_Mueller_v2Final.docx",
            "D:\\Fotos\\2026-12-30\\IMG_20261230_034112.jpg",
        ] {
            assert!(!contains_sensitive_data(path), "{path}");
        }

        for path in [
            "/tmp/x7Kp2mQz9Lw4Tn8R",
            "/tmp/x7Kp2mQz9Lw4Tn8R/Document.txt",
            "C:\\tmp\\x7Kp2mQz9Lw4Tn8R",
            "/tmp/sk_live_abcdefghijklmnopqrstuvwx.txt",
            "/tmp/eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcdefghijklmnop",
            "AbC7dEf9GhI2jKl5/MnO8pQr1StU6vWx",
            "/etc/myapp/app.conf\npassword=hunter2",
            "/etc/myapp/app.conf\npassword: q7(Kd;x2]Lw!9",
            "/K7MDENG/bPxRfiCYEXAMPLEKEYwJalrXUtnFEMI",
            "/usr/bin/mysql -u root --password=geheim.2026",
            "~/projects/site/.env\nAPI_KEY=9f8e7d6c5b4a39281706f5e4d3c2b1a0",
            "// config/db/settings.js\nconst password = 'q7(Kd;x2]Lw!9';",
            "/Users/example/Documents/list.txt\nCard: 4111 1111 1111 1111",
            "/tmp/x7Kp-2mQz_9Lw4Tn8R",
            "/Users/example/keys/AbC7dEf9GhI2jKl5.txt",
        ] {
            assert!(contains_sensitive_data(path), "{path}");
        }
    }

    #[test]
    fn detects_assignments_in_several_languages_and_quoted_spaces() {
        for text in [
            "Passwort: Sommer2026!",
            "mot de passe = \"two words inside\"",
            "contraseña: invierno-lago-42",
            "senha = palavra-secreta-9",
            "пароль: Зима2026!",
            "密码：invented-value-42",
            "パスワード=fixture-value-42",
            "비밀번호: fixture-value-42",
            "password = \"two words inside\"",
            "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        ] {
            assert!(contains_sensitive_data(text), "{text}");
        }
    }

    #[test]
    fn ignores_code_assignments_masks_and_placeholders() {
        for text in [
            "let token = parse(input);",
            "const token = getToken(request);",
            "password = hash_password(password)",
            "api_key = env::var(\"API_KEY\")",
            "token: Option<String>",
            "token: Option<String>,",
            "password: required",
            "token: 5",
            "password: no",
            "The secret: be kind",
            "password: $PASSWORD",
            "api_key: ${API_KEY}",
            "Password: ********",
            "password: omitted",
            "token = null",
            "secret: false",
            "password = \"\"",
            "The seed phrase was printed on paper for safekeeping.",
        ] {
            assert!(!contains_sensitive_data(text), "{text}");
        }
    }

    #[test]
    fn detects_modern_token_prefixes_and_credential_headers() {
        for text in [
            "sk-proj-BdenT0MXnKnTkAgiD4B8GbrFYw3L4qxj2aMbP1_9OVN00Qw_",
            "sk-or-v1-2224c4f1589cc3baac347a94d6d89cd6b2c491a21e24280c",
            "AIzam2zMl2kg4m1ghQT9KQkc19jNOKNufuIEbDI",
            "hf_nrAVOYQXU7Uf32b6p51eW2HrstAHhqzoLL",
            "Authorization: Bearer 9f8e7d6c5b4a39281706f5e4d3c2b1a0",
            "Basic dXNlcjpwYXNzd29yZA==",
            "postgres://admin:fixturepass@db.example.org:5432/app",
        ] {
            assert!(contains_sensitive_data(text), "{text}");
        }
    }

    #[test]
    fn detects_symbol_passwords_camel_case_json_and_arrows() {
        let samples = [
            "password: q7(Kd;x2]Lw!9",
            "password: \"q7(Kd;x2]Lw!9\"",
            "password: tr<ub>4dor&3",
            "password: $ecret123",
            "password: %7Kd%x2!",
            "password => hunter2",
            "userPassword: hunter2",
            "refreshToken: abc123def",
            "{\"password\": \"hunter2\"}",
            "\"apiKey\": \"abc123def\"",
            "'password' => 'hunter2'",
            "password: A9!x#Lm2@Qz7",
            "password: k8$Pw3^Rt5&Yb",
            "password: m4*Nv7(Vc2)Xk",
            "password: z1?Ts6>Ju9<He",
            "password: b3[Lw8]Qp4{Rn",
            "password: c5=Gd2+Hs7/Kf",
            "password: d6;Jk9:La3\"Mv",
            "password: e2,Wx5.Nb8~Pq",
            "password: f7`Ty3\\Uo6!Zc",
            "password: g1@Iy4#Tp7$Md",
            "password: h9%Op2^We5&Xr",
            "password: i4&As8*Df1(Jg",
            "password: j0)Gh3?Zx6<Kc",
            "password: l2]Vb9[Mn4}Tw",
            "password: n8{Ui1|Yt5:Sd",
            "password: o3/Pm6=Qw9,Rf",
            "password: r7\\Ny4!Hm8;Kb",
        ];
        for text in samples {
            assert!(contains_sensitive_data(text), "{text}");
        }
    }

    #[test]
    fn ignores_common_words_and_lower_case_sentences() {
        for text in [
            "please send the report before the meeting tomorrow morning thanks and regards",
            "thanks for the great dinner last night the kids loved the cake",
            "kannst dir bitte noch schnell die neue adresse vom arzt merken danke",
            "milk eggs bread butter cheese apples bananas onions garlic pasta rice beans",
            "auth: oauth2",
            "auth: basic",
            "La clave: trabajar con calma",
            "geheim: nur ein beispielsatz",
            "segredo: apenas uma frase comum",
            "jeton: un exemple ordinaire",
        ] {
            assert!(!contains_sensitive_data(text), "{text}");
        }

        let english = [
            "please", "send", "the", "report", "before", "the", "meeting", "tomorrow", "morning",
            "thanks", "and", "regards", "bring", "coffee", "for", "everyone", "in", "office",
            "today", "later", "we", "will", "discuss", "plans",
        ];
        let german = [
            "bitte",
            "sende",
            "den",
            "bericht",
            "vor",
            "dem",
            "termin",
            "morgen",
            "früh",
            "danke",
            "und",
            "grüße",
            "bringe",
            "kaffee",
            "für",
            "alle",
            "ins",
            "büro",
            "heute",
            "später",
            "wir",
            "besprechen",
            "die",
            "pläne",
        ];
        for count in [12, 15, 18, 21, 24] {
            for variant in 0..4 {
                for (language, pool) in [("en", english), ("de", german)] {
                    let words: Vec<&str> = (0..count)
                        .map(|index| pool[(index + variant * 5) % pool.len()])
                        .collect();
                    let sentence = words.join(" ");
                    assert_eq!(words.len(), count);
                    assert!(
                        !contains_sensitive_data(&sentence),
                        "{language}: {sentence}"
                    );
                }
            }
        }
    }

    #[test]
    fn detects_labelled_and_bare_wallet_recovery_phrases() {
        let phrase =
            "abandon ability able about above absent absorb abstract absurd abuse access accident";
        for text in [
            phrase.to_string(),
            format!("seed phrase: {phrase}"),
            format!("Wiederherstellungsphrase = \"{phrase}\""),
            format!("phrase de récupération : {phrase}"),
            format!("frase de recuperación: {phrase}"),
            format!("сид-фраза: {phrase}"),
            format!("助记词：{phrase}"),
            format!("シードフレーズ: {phrase}"),
            format!("복구 구문: {phrase}"),
        ] {
            assert!(contains_sensitive_data(&text), "{text}");
        }
        assert!(contains_sensitive_data(
            "1. abandon 2. ability 3. able 4. about 5. above 6. absent 7. absorb 8. abstract 9. absurd 10. abuse 11. access 12. accident"
        ));
        assert!(contains_sensitive_data(
            "Abandon ability able about above absent absorb abstract absurd abuse access accident"
        ));
        assert!(contains_sensitive_data(
            "1. abandon\n2. ability\n3. able\n4. about\n5. above\n6. absent\n7. absorb\n8. abstract\n9. absurd\n10. abuse\n11. access\n12. accident"
        ));
        assert!(!contains_sensitive_data(
            "abandon ability able about above absent absorb abstract absurd abuse access accident adjust"
        ));
        assert!(!contains_sensitive_data(
            "please send me the report before the meeting tomorrow morning thanks a lot"
        ));
    }
}
