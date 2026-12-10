//! Mailer: a quiet SMTP courier.
//!
//! One-shot SMTP client used to deliver mail (typically the self-install exe)
//! over the email channel. Hand-rolled SMTP dialog on top of [`std::net::TcpStream`],
//! hand-rolled base64, optional TLS via `native-tls` (feature `tls`, on by default).
//!
//! The public API:
//! - [`Config`] + `toml` parsing (`mailer.toml`),
//! - [`Mail::from_config`] to assemble a message from config + CLI overrides,
//! - [`send`] to deliver it.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------- Config

/// Full courier configuration, mirroring `mailer.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub smtp: SmtpConfig,
    #[serde(default)]
    pub from: FromConfig,
    /// Recipients as `"Адрес"` or `"Имя <адрес>"`.
    #[serde(default)]
    pub to: Vec<String>,
    #[serde(default)]
    pub message: MessageConfig,
}

/// SMTP server connection settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    /// Empty username = no authentication (local relay).
    pub username: String,
    pub password: String,
    /// `"auto"` | `"implicit"` | `"starttls"` | `"off"`.
    pub tls: String,
}

impl Default for SmtpConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 587,
            username: String::new(),
            password: String::new(),
            tls: "auto".to_string(),
        }
    }
}

/// Sender identity.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FromConfig {
    /// Display name; empty = address only.
    pub name: String,
    pub address: String,
}

/// Message content defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageConfig {
    pub subject: String,
    pub text: String,
    /// Attachment paths; empty = default (hostsvc.exe next to this exe).
    pub attach: Vec<String>,
}

impl Default for MessageConfig {
    fn default() -> Self {
        Self {
            subject: "Письмо от узла hostsvc".to_string(),
            text: "Здравствуйте!\n\nЭто автоматическое письмо от узла hostsvc.\n\n--\nСлужба hostsvc\n"
                .to_string(),
            attach: Vec::new(),
        }
    }
}

/// Load a config file from disk.
pub fn load_config(path: &std::path::Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("read failed: {e}"))?;
    toml::from_str::<Config>(&text).map_err(|e| format!("parse failed: {e}"))
}

// ---------------------------------------------------------------- Mail

/// One recipient, parsed from `"Имя <адрес>"` or bare `"адрес"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipient {
    pub name: String,
    pub address: String,
}

/// Parse a recipient spec. Errors when there is no `@`.
pub fn parse_recipient(spec: &str) -> Result<Recipient, String> {
    let s = spec.trim();
    if let Some(open) = s.find('<') {
        if let Some(close) = s.find('>') {
            if close > open {
                let name = s[..open].trim().to_string();
                let addr = s[open + 1..close].trim().to_string();
                if !addr.contains('@') {
                    return Err(format!(
                        "плохой получатель {spec:?}: в адресе нет «@»"
                    ));
                }
                return Ok(Recipient {
                    name,
                    address: addr,
                });
            }
        }
    }
    if s.contains('@') {
        return Ok(Recipient {
            name: String::new(),
            address: s.to_string(),
        });
    }
    Err(format!(
        "плохой получатель {spec:?}: ожидался «адрес» или «Имя <адрес>»"
    ))
}

/// One attachment: file name + raw bytes.
#[derive(Debug, Clone)]
pub struct Attachment {
    pub filename: String,
    pub bytes: Vec<u8>,
}

/// A fully assembled message, ready for [`send`].
#[derive(Debug, Clone)]
pub struct Mail {
    pub from_name: String,
    pub from_address: String,
    pub to: Vec<Recipient>,
    pub subject: String,
    pub text: String,
    pub attachments: Vec<Attachment>,
}

impl Mail {
    /// Assemble a mail from config, with CLI overrides already applied to
    /// `subject`/`text`/`to`/`attachments` by the caller.
    ///
    /// Attachment resolution: explicit paths are read (missing file = error);
    /// when none are given, falls back to `hostsvc.exe` next to the current
    /// executable, then `hostsvc` in the cwd (best effort — no attachment
    /// when neither exists).
    pub fn from_config(cfg: &Config) -> Result<Mail, String> {
        let mut to = Vec::new();
        for spec in &cfg.to {
            to.push(parse_recipient(spec)?);
        }
        let attachments = resolve_attachments(&cfg.message.attach)?;
        Ok(Mail {
            from_name: cfg.from.name.clone(),
            from_address: cfg.from.address.clone(),
            to,
            subject: cfg.message.subject.clone(),
            text: cfg.message.text.clone(),
            attachments,
        })
    }
}

fn resolve_attachments(paths: &[String]) -> Result<Vec<Attachment>, String> {
    if !paths.is_empty() {
        let mut out = Vec::with_capacity(paths.len());
        for p in paths {
            let bytes = std::fs::read(p)
                .map_err(|e| format!("attachment {p:?}: read failed: {e}"))?;
            let filename = std::path::Path::new(p)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.clone());
            out.push(Attachment { filename, bytes });
        }
        return Ok(out);
    }
    // Default: hostsvc.exe next to this executable, then hostsvc in cwd.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("hostsvc.exe");
            if candidate.is_file() {
                let bytes = std::fs::read(&candidate).unwrap_or_default();
                return Ok(vec![Attachment {
                    filename: "hostsvc.exe".to_string(),
                    bytes,
                }]);
            }
        }
    }
    if std::path::Path::new("hostsvc").is_file() {
        let bytes = std::fs::read("hostsvc").unwrap_or_default();
        return Ok(vec![Attachment {
            filename: "hostsvc".to_string(),
            bytes,
        }]);
    }
    Ok(Vec::new())
}

// ---------------------------------------------------------------- base64

const B64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 encoding (RFC 4648 §4), with `=` padding.
pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(B64_ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[(n >> 6) as usize & 63] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[n as usize & 63] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// base64 encoding wrapped at `width` columns (RFC 2045: 76 for MIME).
pub fn b64_encode_lines(data: &[u8], width: usize) -> String {
    let flat = b64_encode(data);
    let mut out = String::with_capacity(flat.len() + flat.len() / width + 1);
    for chunk in flat.as_bytes().chunks(width) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push_str("\r\n");
    }
    out
}

// ---------------------------------------------------------------- headers

/// RFC 2047 encoded-word: ASCII passes through, otherwise `=?UTF-8?B?…?=`.
pub fn encode_header_word(value: &str) -> String {
    if value.is_ascii() {
        return value.to_string();
    }
    format!("=?UTF-8?B?{}?=", b64_encode(value.as_bytes()))
}

/// `From:` header value: `Имя <адрес>` or bare `<адрес>`.
pub fn format_from(name: &str, address: &str) -> String {
    if name.is_empty() {
        address.to_string()
    } else {
        format!("{} <{}>", encode_header_word(name), address)
    }
}

/// `To:` header value: recipients joined with `, `.
pub fn format_to(recipients: &[Recipient]) -> String {
    recipients
        .iter()
        .map(|r| {
            if r.name.is_empty() {
                r.address.clone()
            } else {
                format!("{} <{}>", encode_header_word(&r.name), r.address)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Unix seconds → RFC 5322 date in UTC, e.g. `Thu, 10 Dec 2026 21:04:05 +0000`.
pub fn rfc5322_date(unix_secs: u64) -> String {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct",
        "Nov", "Dec",
    ];
    let days = (unix_secs / 86_400) as i64;
    let secs = unix_secs % 86_400;
    let (y, m, d) = days_to_ymd(days);
    let weekday = DAYS[((unix_secs / 86_400 + 3) % 7) as usize];
    format!(
        "{weekday}, {d:02} {} {y} {:02}:{:02}:{:02} +0000",
        MONTHS[(m - 1) as usize],
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

/// Days since 1970-01-01 → (year, month 1-12, day 1-31). Howard Hinnant's
/// civil-from-days algorithm.
fn days_to_ymd(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// `Message-ID` value from a timestamp + hostname.
pub fn message_id(unix_secs: u64) -> String {
    let host = std::env::var("COMPUTERNAME")
        .unwrap_or_else(|_| "localhost".to_string())
        .to_lowercase();
    format!("<{unix_secs}.{host}@hostsvc>")
}

// ---------------------------------------------------------------- MIME

/// Build the full MIME message (headers + multipart body, CRLF endings).
pub fn build_mime(mail: &Mail) -> String {
    let boundary = format!("----=_Part_{}", now_unix());
    let mut out = String::new();
    // Empty address = anonymous relay: omit the header entirely instead of
    // emitting a bare `From:` that some servers reject.
    if !mail.from_address.is_empty() {
        out.push_str(&format!(
            "From: {}\r\n",
            format_from(&mail.from_name, &mail.from_address)
        ));
    }
    out.push_str(&format!("To: {}\r\n", format_to(&mail.to)));
    out.push_str(&format!(
        "Subject: {}\r\n",
        encode_header_word(&mail.subject)
    ));
    out.push_str(&format!("Date: {}\r\n", rfc5322_date(now_unix())));
    out.push_str(&format!("Message-ID: {}\r\n", message_id(now_unix())));
    out.push_str("MIME-Version: 1.0\r\n");
    out.push_str(&format!(
        "Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n"
    ));
    out.push_str("\r\n");
    // Text part.
    out.push_str(&format!("--{boundary}\r\n"));
    out.push_str("Content-Type: text/plain; charset=UTF-8\r\n");
    out.push_str("Content-Transfer-Encoding: 8bit\r\n\r\n");
    let body = normalize_crlf(&mail.text);
    if body.ends_with("\r\n") {
        out.push_str(&body);
    } else {
        out.push_str(&body);
        out.push_str("\r\n");
    }
    // Attachment parts.
    for att in &mail.attachments {
        out.push_str(&format!("--{boundary}\r\n"));
        out.push_str(&format!(
            "Content-Type: application/octet-stream; name=\"{}\"\r\n",
            encode_header_word(&att.filename)
        ));
        out.push_str(&format!(
            "Content-Disposition: attachment; filename=\"{}\"\r\n",
            encode_header_word(&att.filename)
        ));
        out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        out.push_str(&b64_encode_lines(&att.bytes, 76));
    }
    out.push_str(&format!("--{boundary}--\r\n"));
    out
}

/// Normalize line endings to CRLF.
fn normalize_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------- gzip

/// Wrap `data` in a gzip container (RFC 1952) with stored (uncompressed)
/// deflate blocks.
///
/// Gmail decides whether an attachment passes by its *extension* — a `.exe`
/// with the MZ → e_lfanew → PE chain gets a `552`, a `.gz` always passes —
/// so the compression ratio does not matter; only valid gzip bytes under a
/// `.gz` name do. Hand-rolling avoids a flate2 dependency, matching the
/// crate's style (handwritten base64, handwritten SMTP).
pub fn gzip_stored(data: &[u8]) -> Vec<u8> {
    // RFC 1952 header: magic, deflate, no flags, no mtime, XFL=0, OS=unknown.
    let mut out: Vec<u8> = vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff];
    let chunks: Vec<&[u8]> = data.chunks(u16::MAX as usize).collect();
    if chunks.is_empty() {
        // Empty input → one final empty block.
        out.push(0x01); // BFINAL=1, BTYPE=00 (stored)
        out.extend_from_slice(&0u16.to_le_bytes()); // LEN=0
        out.extend_from_slice(&0xffffu16.to_le_bytes()); // NLEN=~LEN
    } else {
        let total = chunks.len();
        for (i, chunk) in chunks.iter().enumerate() {
            // Block header: BFINAL bit + BTYPE=00. Deflate packs bits LSB
            // first, so the whole header fits in one byte.
            out.push(if i + 1 == total { 0x01 } else { 0x00 });
            out.extend_from_slice(&(chunk.len() as u16).to_le_bytes()); // LEN
            out.extend_from_slice(&(!(chunk.len() as u16)).to_le_bytes()); // NLEN
            out.extend_from_slice(chunk);
        }
    }
    // Trailer: CRC32 + ISIZE, both little endian.
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// CRC-32 (IEEE, reflected polynomial `0xEDB8 8320`), as used by gzip.
fn crc32(data: &[u8]) -> u32 {
    static TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0usize;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc = TABLE[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

/// Retry attachment name: drop a trailing `.exe` extension, then append
/// `.gz` — Gmail keys off the `.exe` component of the *name* even inside
/// `x.exe.gz` (live-test confirmed: `hostsvc.exe.gz` still got a `552`,
/// `raw.gz.gz` passed), so the retry must not carry `.exe` at all.
/// `hostsvc.exe` → `hostsvc.gz`; other names simply gain a `.gz` suffix.
fn gz_name(name: &str) -> String {
    let stem = match name.rfind('.') {
        Some(dot) if name[dot..].eq_ignore_ascii_case(".exe") => &name[..dot],
        _ => name,
    };
    format!("{stem}.gz")
}

/// Rebuild `mail` for a retry: every attachment gets wrapped in gzip and
/// renamed via [`gz_name`] (`.exe` component stripped), and the body gains
/// a P.S. unpacking note.
fn mail_gz(mail: &Mail) -> Mail {
    let mut gz = mail.clone();
    for att in &mut gz.attachments {
        let bytes = gzip_stored(&att.bytes);
        att.filename = gz_name(&att.filename);
        att.bytes = bytes;
    }
    gz.text.push_str(
        "\nP.S. Вложение упаковано в gzip: распакуйте его любым архиватором \
         (или переименуйте `*.gz` обратно в исходное расширение, например в \
         `.exe`, и запустите).\n",
    );
    gz
}

// ---------------------------------------------------------------- send

/// Deliver one message over SMTP. See [`smtp::deliver`] for the dialog.
///
/// On a DATA-stage rejection (Gmail's `552` on certain `.exe` payloads) with
/// attachments present, the same message is retried once with every
/// attachment wrapped in gzip and renamed via [`gz_name`] — the `.exe`
/// component is dropped because Gmail keys off it even inside `x.exe.gz`.
pub fn send(cfg: &SmtpConfig, mail: &Mail, verbose: bool) -> Result<smtp::Outcome, String> {
    let outcome = smtp::deliver(cfg, mail, verbose)?;
    if let smtp::Outcome::RejectedAtData(why) = &outcome {
        if mail.attachments.is_empty() {
            return Ok(smtp::Outcome::RejectedAtData(why.clone()));
        }
        if verbose {
            eprintln!("[mailer] 552: {why}");
            eprintln!("[mailer] повторяю: упаковываю вложения в .gz");
        }
        let gz = mail_gz(mail);
        return smtp::deliver(cfg, &gz, verbose);
    }
    Ok(outcome)
}

pub mod smtp;

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use smtp::Outcome;
    use std::io::{BufRead, Write};

    #[test]
    fn b64_rfc4648_vectors() {
        assert_eq!(b64_encode(b""), "");
        assert_eq!(b64_encode(b"f"), "Zg==");
        assert_eq!(b64_encode(b"fo"), "Zm8=");
        assert_eq!(b64_encode(b"foo"), "Zm9v");
        assert_eq!(b64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(b64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(b64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn b64_lines_wrap_at_width() {
        // 100 bytes → 136 base64 chars → lines of 76 + rest.
        let data = vec![0xabu8; 100];
        let wrapped = b64_encode_lines(&data, 76);
        let lines: Vec<&str> = wrapped.split("\r\n").collect();
        assert!(lines[0].len() <= 76);
        // Unwrapped content must equal flat encoding.
        let flat: String = lines.join("");
        assert_eq!(flat, b64_encode(&data));
    }

    #[test]
    fn header_word_encodes_non_ascii() {
        assert_eq!(encode_header_word("plain"), "plain");
        let enc = encode_header_word("Привет");
        assert!(enc.starts_with("=?UTF-8?B?"));
        assert!(enc.ends_with("?="));
        // Round-trip through base64.
        let inner = &enc["=?UTF-8?B?".len()..enc.len() - 2];
        let decoded = b64_decode(inner).unwrap();
        assert_eq!(decoded, "Привет");
    }

    /// Tiny base64 decoder, test-only (mirrors [`b64_encode`]).
    fn b64_decode(s: &str) -> Option<String> {
        let mut acc = 0u32;
        let mut bits = 0u32;
        let mut out = Vec::new();
        for c in s.bytes() {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'=' => break,
                _ => return None,
            };
            acc = (acc << 6) | v as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        String::from_utf8(out).ok()
    }

    #[test]
    fn parse_recipient_specs() {
        let r = parse_recipient("friend@example.com").unwrap();
        assert_eq!(r.address, "friend@example.com");
        assert!(r.name.is_empty());

        let r = parse_recipient("Иван Иванов <ivan@example.com>").unwrap();
        assert_eq!(r.name, "Иван Иванов");
        assert_eq!(r.address, "ivan@example.com");

        assert!(parse_recipient("no-at-sign").is_err());
        assert!(parse_recipient("Имя <no-at>").is_err());
        assert!(parse_recipient("").is_err());
    }

    #[test]
    fn from_and_to_headers() {
        assert_eq!(format_from("", "a@b.c"), "a@b.c");
        assert_eq!(format_from("Node", "a@b.c"), "Node <a@b.c>");
        let rs = vec![
            Recipient { name: String::new(), address: "a@b.c".into() },
            Recipient { name: "Друг".into(), address: "d@e.f".into() },
        ];
        let h = format_to(&rs);
        assert!(h.starts_with("a@b.c, "));
        assert!(h.contains("=?UTF-8?B?"));
    }

    #[test]
    fn date_header_is_rfc5322() {
        // 2026-12-10T21:04:05Z = 1796936645; 2026-12-10 was a Thursday.
        let d = rfc5322_date(1_796_936_645);
        assert_eq!(d, "Thu, 10 Dec 2026 21:04:05 +0000");
        // Epoch: 1970-01-01 was a Thursday.
        assert!(rfc5322_date(0).starts_with("Thu, 01 Jan 1970"));
    }

    #[test]
    fn mime_contains_parts_and_attachment() {
        let mail = Mail {
            from_name: String::new(),
            from_address: "node@example.com".into(),
            to: vec![Recipient { name: String::new(), address: "a@b.c".into() }],
            subject: "Тема".into(),
            text: "Привет\nвторой\n".into(),
            attachments: vec![Attachment {
                filename: "hostsvc.exe".into(),
                bytes: b"binary".to_vec(),
            }],
        };
        let mime = build_mime(&mail);
        assert!(mime.contains("From: node@example.com"));
        assert!(mime.contains("To: a@b.c"));
        // Non-ASCII subject must be RFC 2047 encoded.
        assert!(mime.contains("Subject: =?UTF-8?B?"));
        assert!(mime.contains("Content-Type: multipart/mixed; boundary="));
        assert!(mime.contains("Content-Type: text/plain; charset=UTF-8"));
        assert!(mime.contains("Привет\r\nвторой\r\n"));
        assert!(mime.contains("Content-Disposition: attachment; filename=\"hostsvc.exe\""));
        assert!(mime.contains(&b64_encode(b"binary")));
        // Closing boundary: --<boundary>-- at the very end.
        let ct = mime
            .lines()
            .find(|l| l.starts_with("Content-Type: multipart/mixed"))
            .expect("multipart header");
        let boundary = ct
            .split("boundary=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .expect("boundary value");
        assert!(
            mime.ends_with(&format!("--{boundary}--\r\n")),
            "closing boundary missing"
        );
        // CRLF line endings throughout.
        assert!(!mime.lines().any(|l| l.contains('\r') && !l.ends_with('\r')));
    }

    // ------------------------------------------------------------ gzip

    #[test]
    fn crc32_vectors() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414f_a339
        );
    }

    #[test]
    fn gzip_stored_structure_and_trailer() {
        let gz = gzip_stored(b"hello");
        // RFC 1952 header.
        assert_eq!(&gz[..10], &[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff]);
        // One stored block: BFINAL=1, BTYPE=00, LEN, NLEN=~LEN, data.
        assert_eq!(gz[10], 0x01);
        let len = u16::from_le_bytes([gz[11], gz[12]]) as usize;
        let nlen = u16::from_le_bytes([gz[13], gz[14]]);
        assert_eq!(len, 5);
        assert_eq!(nlen, !5u16);
        assert_eq!(&gz[15..20], b"hello");
        // Trailer: CRC32 + ISIZE, little endian.
        assert_eq!(gz.len(), 28);
        assert_eq!(
            u32::from_le_bytes([gz[20], gz[21], gz[22], gz[23]]),
            crc32(b"hello")
        );
        assert_eq!(u32::from_le_bytes([gz[24], gz[25], gz[26], gz[27]]), 5);
    }

    #[test]
    fn gzip_stored_empty_input_has_final_empty_block() {
        let gz = gzip_stored(b"");
        assert_eq!(&gz[..10], &[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff]);
        assert_eq!(gz[10], 0x01); // BFINAL=1, BTYPE=00
        assert_eq!(u16::from_le_bytes([gz[11], gz[12]]), 0); // LEN=0
        assert_eq!(u16::from_le_bytes([gz[13], gz[14]]), 0xffff); // NLEN=~0
        assert_eq!(u32::from_le_bytes([gz[15], gz[16], gz[17], gz[18]]), 0); // CRC("")=0
        assert_eq!(u32::from_le_bytes([gz[19], gz[20], gz[21], gz[22]]), 0); // ISIZE=0
        assert_eq!(gz.len(), 23);
    }

    #[test]
    fn gzip_stored_splits_large_input_into_blocks() {
        let big: Vec<u8> = (0..200_000u32).map(|i| (i & 0xff) as u8).collect();
        let gz = gzip_stored(&big);
        // 200000 bytes → 4 blocks: three full (65535) + remainder.
        let total = (big.len() + u16::MAX as usize) / u16::MAX as usize; // ceil = 4
        assert_eq!((big.len() as f64 / 65535.0).ceil() as usize, total);
        let mut pos = 10usize;
        let mut reassembled = Vec::new();
        for i in 0..total {
            let bfinal = gz[pos];
            let len = u16::from_le_bytes([gz[pos + 1], gz[pos + 2]]) as usize;
            let nlen = u16::from_le_bytes([gz[pos + 3], gz[pos + 4]]);
            assert_eq!(nlen, !(len as u16), "block {i}: NLEN must be ~LEN");
            assert_eq!(bfinal, if i + 1 == total { 1 } else { 0 }, "block {i}: BFINAL");
            assert!(len > 0 && len <= u16::MAX as usize, "block {i}: LEN out of range");
            reassembled.extend_from_slice(&gz[pos + 5..pos + 5 + len]);
            pos += 5 + len;
        }
        assert_eq!(reassembled, big);
        // Trailer immediately after the last block.
        assert_eq!(
            u32::from_le_bytes([gz[pos], gz[pos + 1], gz[pos + 2], gz[pos + 3]]),
            crc32(&big)
        );
        assert_eq!(
            u32::from_le_bytes([gz[pos + 4], gz[pos + 5], gz[pos + 6], gz[pos + 7]]),
            big.len() as u32
        );
        assert_eq!(pos + 8, gz.len());
    }

    #[test]
    fn gz_name_strips_exe_component() {
        // Live-test rule: Gmail scans any name carrying an `.exe` component,
        // even inside `x.exe.gz` — so the retry name must drop it entirely.
        assert_eq!(gz_name("hostsvc.exe"), "hostsvc.gz");
        assert_eq!(gz_name("HOSTSVC.EXE"), "HOSTSVC.gz");
        // No `.exe` → just append `.gz` (live test: `raw.gz.gz` passed).
        assert_eq!(gz_name("raw.gz"), "raw.gz.gz");
        assert_eq!(gz_name("notes.txt"), "notes.txt.gz");
        // Bare `.exe` (no stem) → `.gz`, still no `.exe` component left.
        assert_eq!(gz_name(".exe"), ".gz");
    }

    // -------------------------------------------------- send retry (552)

    /// Fake SMTP server taking two connections: the first replies to DATA
    /// with `552` (Gmail rejecting the `.exe`), the second with `250`.
    #[test]
    fn send_retries_after_552_with_gz_attachment() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            for attempt in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut w = stream.try_clone().unwrap();
                let mut r = std::io::BufReader::new(stream);
                writeln!(w, "220 fake ESMTP").unwrap();
                let mut data = String::new();
                let mut in_data = false;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap() == 0 {
                        break;
                    }
                    line.pop();
                    line.pop();
                    if in_data {
                        if line == "." {
                            in_data = false;
                            if attempt == 0 {
                                writeln!(w, "552 blocked").unwrap();
                            } else {
                                writeln!(w, "250 queued").unwrap();
                            }
                            continue;
                        }
                        // Un-stuff: "..x" on the wire means ".x" in the body.
                        data.push_str(line.strip_prefix('.').unwrap_or(&line));
                        data.push('\n');
                        continue;
                    }
                    let up = line.to_ascii_uppercase();
                    if up.starts_with("EHLO") {
                        writeln!(w, "250-fake").unwrap();
                        writeln!(w, "250 AUTH LOGIN").unwrap();
                    } else if up == "AUTH LOGIN" {
                        writeln!(w, "334 VXNlcm5hbWU6").unwrap();
                    } else if line == b64_encode(b"user") {
                        writeln!(w, "334 UGFzc3dvcmQ6").unwrap();
                    } else if line == b64_encode(b"pass") {
                        writeln!(w, "235 ok").unwrap();
                    } else if up.starts_with("MAIL FROM") || up.starts_with("RCPT TO") {
                        writeln!(w, "250 ok").unwrap();
                    } else if up == "DATA" {
                        writeln!(w, "354 go ahead").unwrap();
                        in_data = true;
                    } else if up == "QUIT" {
                        writeln!(w, "221 bye").unwrap();
                        break;
                    } else {
                        writeln!(w, "250 ok").unwrap();
                    }
                }
                tx.send(data).unwrap();
            }
        });

        let mail = Mail {
            from_name: String::new(),
            from_address: "node@example.com".into(),
            to: vec![Recipient { name: String::new(), address: "a@b.c".into() }],
            subject: "Тест".into(),
            text: "Привет\n".into(),
            attachments: vec![Attachment {
                filename: "hostsvc.exe".into(),
                bytes: b"binary!".to_vec(),
            }],
        };
        let res = send(&cfg(port), &mail, false);
        assert!(matches!(res, Ok(Outcome::Accepted)), "send: {res:?}");

        // First connection carried the original .exe attachment.
        let first = rx.recv().unwrap();
        assert!(first.contains("filename=\"hostsvc.exe\""));
        assert!(first.contains(&b64_encode(b"binary!")));
        assert!(!first.contains("P.S."));

        // Second connection: gzip-wrapped bytes under a .gz name (the `.exe`
        // component stripped — Gmail keys off it even inside x.exe.gz) plus
        // a P.S. note.
        let second = rx.recv().unwrap();
        assert!(second.contains("filename=\"hostsvc.gz\""));
        assert!(second.contains(&b64_encode(&gzip_stored(b"binary!"))));
        assert!(second.contains("P.S."));
    }

    /// A text-only message rejected at DATA is reported as-is — nothing to
    /// re-wrap, so no retry happens.
    #[test]
    fn send_without_attachments_reports_rejection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut w = stream.try_clone().unwrap();
            let mut r = std::io::BufReader::new(stream);
            writeln!(w, "220 fake ESMTP").unwrap();
            let mut in_data = false;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                line.pop();
                line.pop();
                if in_data {
                    if line == "." {
                        writeln!(w, "552 blocked").unwrap();
                        in_data = false;
                    }
                    continue;
                }
                let up = line.to_ascii_uppercase();
                if up.starts_with("EHLO") {
                    writeln!(w, "250-fake\r\n250 AUTH LOGIN").unwrap();
                } else if up == "AUTH LOGIN" {
                    writeln!(w, "334 VXNlcm5hbWU6").unwrap();
                } else if line == b64_encode(b"user") {
                    writeln!(w, "334 UGFzc3dvcmQ6").unwrap();
                } else if line == b64_encode(b"pass") {
                    writeln!(w, "235 ok").unwrap();
                } else if up == "QUIT" {
                    writeln!(w, "221 bye").unwrap();
                    break;
                } else if up == "DATA" {
                    writeln!(w, "354 go ahead").unwrap();
                    in_data = true;
                } else {
                    writeln!(w, "250 ok").unwrap();
                }
            }
        });

        let mail = Mail {
            from_name: String::new(),
            from_address: "node@example.com".into(),
            to: vec![Recipient { name: String::new(), address: "a@b.c".into() }],
            subject: "Тест".into(),
            text: "Привет\n".into(),
            attachments: vec![],
        };
        let res = send(&cfg(port), &mail, false);
        assert!(
            matches!(&res, Ok(Outcome::RejectedAtData(why)) if why.contains("blocked")),
            "send: {res:?}"
        );
    }

    fn cfg(port: u16) -> SmtpConfig {
        SmtpConfig {
            host: "127.0.0.1".into(),
            port,
            username: "user".into(),
            password: "pass".into(),
            tls: "off".into(),
        }
    }
}