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

// ---------------------------------------------------------------- send

/// Deliver one message over SMTP. See [`smtp::deliver`] for the dialog.
pub fn send(cfg: &SmtpConfig, mail: &Mail, verbose: bool) -> Result<(), String> {
    smtp::deliver(cfg, mail, verbose)
}

pub mod smtp;

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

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
}