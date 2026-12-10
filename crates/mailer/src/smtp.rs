//! SMTP dialog: connect, greet, (TLS), EHLO, AUTH LOGIN, MAIL/RCPT/DATA, QUIT.
//!
//! Hand-rolled on top of [`std::net::TcpStream`]; TLS via `native-tls` behind
//! the `tls` feature (on by default). No SMTP crate on purpose: the whole
//! dialog is ~150 lines and keeps the courier dependency-light.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use crate::{b64_encode, build_mime, Mail, SmtpConfig};

/// Connection state: plain TCP or TLS-wrapped. The TLS variant is boxed so
/// the enum stays small (clippy `large_enum_variant`).
enum Conn {
    Plain(BufReader<TcpStream>),
    #[cfg(feature = "tls")]
    Tls(Box<BufReader<native_tls::TlsStream<TcpStream>>>),
}

/// One server reply: status code plus every response line.
#[derive(Debug)]
struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    /// Last line without the code prefix — best for error messages.
    fn text(&self) -> String {
        self.lines
            .last()
            .map(|l| l.get(4..).unwrap_or(l).trim().to_string())
            .unwrap_or_default()
    }

    fn has(&self, keyword: &str) -> bool {
        self.lines.iter().any(|l| {
            l.get(4..)
                .map(|rest| rest.eq_ignore_ascii_case(keyword))
                .unwrap_or(false)
        })
    }
}

impl Conn {
    fn write_line(&mut self, s: &str) -> std::io::Result<()> {
        // BufReader has no Write impl — write through the inner stream.
        let w: &mut dyn Write = match self {
            Conn::Plain(br) => br.get_mut(),
            #[cfg(feature = "tls")]
            Conn::Tls(t) => t.get_mut(),
        };
        w.write_all(s.as_bytes())?;
        w.write_all(b"\r\n")
    }
}

/// Read one (possibly multi-line) SMTP reply. A line whose 4th byte is `-`
/// means "more follows"; the reply ends at the first `<code><space>` line.
fn read_reply<R: BufRead + ?Sized>(r: &mut R) -> std::io::Result<Reply> {
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "соединение закрыто узлом",
            ));
        }
        while line.ends_with('\n') || line.ends_with('\r') {
            line.pop();
        }
        let more = line.len() >= 4 && line.as_bytes()[3] == b'-';
        lines.push(line);
        if !more {
            break;
        }
    }
    let code = lines
        .last()
        .and_then(|l| l.get(..3).map(str::to_string))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    Ok(Reply { code, lines })
}

/// Result of one delivery attempt.
#[derive(Debug)]
pub enum Outcome {
    /// Server accepted the whole message (`250`).
    Accepted,
    /// Server rejected the message during DATA (e.g. Gmail's `552`).
    /// The payload never made it in, so a retry with a different
    /// representation is worthwhile.
    RejectedAtData(String),
}

/// Deliver one message over SMTP.
pub fn deliver(cfg: &SmtpConfig, mail: &Mail, verbose: bool) -> Result<Outcome, String> {
    if cfg.host.is_empty() {
        return Err("smtp.host пуст — укажи сервер в mailer.toml".to_string());
    }
    if mail.from_address.is_empty() {
        return Err("from.address пуст — от кого письмо? Заполни [from] в mailer.toml".to_string());
    }
    if mail.to.is_empty() {
        return Err("нет получателей — добавь to = [...] в конфиг или --to".to_string());
    }

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let tcp = TcpStream::connect(&addr).map_err(|e| format!("connect {addr}: {e}"))?;
    tcp.set_read_timeout(Some(Duration::from_secs(60))).ok();
    tcp.set_write_timeout(Some(Duration::from_secs(60))).ok();
    let mut conn = Conn::Plain(BufReader::new(tcp));

    // Implicit TLS (port 465 style): wrap before anything is read — the
    // server waits for a ClientHello before it sends its greeting.
    if cfg.tls == "implicit" {
        conn = upgrade(conn, &cfg.host)?;
    }

    // Greeting.
    let greeting = expect(&mut conn, 220, verbose)?;
    log_reply(verbose, &greeting);

    let domain = std::env::var("COMPUTERNAME")
        .unwrap_or_else(|_| "localhost".to_string())
        .to_lowercase();
    let ehlo = command(&mut conn, &format!("EHLO {domain}"), 250, verbose)?;
    log_reply(verbose, &ehlo);

    // STARTTLS when requested (or auto + offered).
    let wants_tls = cfg.tls == "starttls" || (cfg.tls == "auto" && ehlo.has("STARTTLS"));
    if wants_tls && ehlo.has("STARTTLS") {
        let r = command(&mut conn, "STARTTLS", 220, verbose)?;
        log_reply(verbose, &r);
        conn = upgrade(conn, &cfg.host)?;
        // No fresh greeting after the handshake — unlike implicit TLS, the
        // client speaks first here, so go straight to a second EHLO inside
        // the encrypted tunnel. Waiting for a 220 would deadlock forever.
        let ehlo2 = command(&mut conn, &format!("EHLO {domain}"), 250, verbose)?;
        log_reply(verbose, &ehlo2);
        auth_if_needed(&mut conn, cfg, verbose)?;
    } else {
        auth_if_needed(&mut conn, cfg, verbose)?;
    }

    command(
        &mut conn,
        &format!("MAIL FROM:<{}>", mail.from_address),
        250,
        verbose,
    )?;
    for r in &mail.to {
        command(&mut conn, &format!("RCPT TO:<{}>", r.address), 250, verbose)?;
    }
    command(&mut conn, "DATA", 354, verbose)?;

    let mime = build_mime(mail);
    let stuffed = dot_stuff(&mime);
    conn.write_line(&stuffed).map_err(|e| format!("отправка тела письма: {e}"))?;
    conn.write_line(".").map_err(|e| format!("отправка terminator DATA: {e}"))?;
    // 250 = accepted, 552 = storage rejection (Gmail blocks some payloads).
    // Anything else stays a hard error.
    let done = expect_any(&mut conn, &[250, 552], verbose)?;
    log_reply(verbose, &done);
    let outcome = if done.code == 552 {
        Outcome::RejectedAtData(done.text())
    } else {
        Outcome::Accepted
    };

    // QUIT is best effort: send it, then swallow the farewell reply (or the
    // error when the server just hangs up). Reading it also avoids a write
    // after FIN race on Windows.
    if conn.write_line("QUIT").is_ok() {
        if verbose {
            eprintln!("[mailer] >> QUIT");
        }
        let _ = expect(&mut conn, 221, verbose);
    }

    Ok(outcome)
}

fn auth_if_needed(conn: &mut Conn, cfg: &SmtpConfig, verbose: bool) -> Result<(), String> {
    if cfg.username.is_empty() {
        return Ok(());
    }
    command(conn, "AUTH LOGIN", 334, verbose)?;
    let user = command(conn, &b64_encode(cfg.username.as_bytes()), 334, verbose)?;
    log_reply(verbose, &user);
    let pass = command(conn, &b64_encode(cfg.password.as_bytes()), 235, verbose)?;
    log_reply(verbose, &pass);
    Ok(())
}

/// Send one command line and check the expected code.
fn command(
    conn: &mut Conn,
    line: &str,
    code: u16,
    verbose: bool,
) -> Result<Reply, String> {
    if verbose {
        eprintln!("[mailer] >> {line}");
    }
    conn.write_line(line)
        .map_err(|e| format!("отправка «{line}»: {e}"))?;
    expect(conn, code, verbose)
}

/// Read a reply and check its code.
fn expect(conn: &mut Conn, code: u16, verbose: bool) -> Result<Reply, String> {
    expect_any(conn, &[code], verbose)
}

/// Read a reply and accept any of the given codes.
fn expect_any(conn: &mut Conn, codes: &[u16], verbose: bool) -> Result<Reply, String> {
    let r: &mut dyn BufRead = match conn {
        Conn::Plain(br) => br,
        #[cfg(feature = "tls")]
        Conn::Tls(t) => t,
    };
    let reply = read_reply(r).map_err(|e| format!("чтение ответа SMTP: {e}"))?;
    if !codes.contains(&reply.code) {
        let want = codes
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(" или ");
        return Err(format!(
            "сервер ждал код {want}, получил {}: {}",
            reply.code,
            reply.text()
        ));
    }
    let _ = verbose; // replies are logged by the caller via log_reply
    Ok(reply)
}

fn log_reply(verbose: bool, reply: &Reply) {
    if verbose {
        for l in &reply.lines {
            eprintln!("[mailer] << {l}");
        }
    }
}

/// Wrap the plain connection in TLS (no-op when the `tls` feature is off or
/// the connection is already TLS).
fn upgrade(conn: Conn, host: &str) -> Result<Conn, String> {
    #[cfg(feature = "tls")]
    {
        let tcp = match conn {
            Conn::Plain(br) => br.into_inner(),
            already => return Ok(already),
        };
        let connector = native_tls::TlsConnector::new()
            .map_err(|e| format!("TLS init: {e}"))?;
        let tls = connector
            .connect(host, tcp)
            .map_err(|e| format!("TLS handshake с {host}: {e}"))?;
        Ok(Conn::Tls(Box::new(BufReader::new(tls))))
    }
    #[cfg(not(feature = "tls"))]
    {
        let _ = host;
        Ok(conn)
    }
}

/// Dot-stuffing: a body line starting with `.` gets an extra `.` prepended.
fn dot_stuff(mime: &str) -> String {
    // Drop one trailing CRLF first so the final empty segment from split()
    // does not add a spurious extra line ending.
    let body = mime.strip_suffix("\r\n").unwrap_or(mime);
    let mut out = String::with_capacity(mime.len() + 16);
    for line in body.split("\r\n") {
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attachment, Recipient};
    use std::io::Cursor;

    fn mail() -> Mail {
        Mail {
            from_name: String::new(),
            from_address: "node@example.com".into(),
            to: vec![Recipient {
                name: String::new(),
                address: "a@b.c".into(),
            }],
            subject: "Тест".into(),
            text: ".secret\r\nобычная строка\r\n".into(),
            attachments: vec![Attachment {
                filename: "hostsvc.exe".into(),
                bytes: b"binary!".to_vec(),
            }],
        }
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

    #[test]
    fn read_reply_parses_multiline() {
        let data = b"250-host\r\n250-STARTTLS\r\n250 AUTH LOGIN\r\n";
        let mut r = Cursor::new(data);
        let reply = read_reply(&mut r).unwrap();
        assert_eq!(reply.code, 250);
        assert_eq!(reply.lines.len(), 3);
        assert!(reply.has("STARTTLS"));
        assert!(reply.has("AUTH LOGIN"));
    }

    #[test]
    fn read_reply_single_line() {
        let mut r = Cursor::new(b"220 fake ESMTP\r\n");
        let reply = read_reply(&mut r).unwrap();
        assert_eq!(reply.code, 220);
        assert_eq!(reply.lines.len(), 1);
        assert_eq!(reply.text(), "fake ESMTP");
    }

    #[test]
    fn read_reply_stops_at_eof() {
        let mut r = Cursor::new(b"");
        assert!(read_reply(&mut r).is_err());
    }

    #[test]
    fn dot_stuffing_adds_leading_dot() {
        assert_eq!(dot_stuff("a\r\n.b\r\nc\r\n"), "a\r\n..b\r\nc\r\n");
    }

    #[test]
    fn deliver_rejects_missing_fields() {
        let m = mail();
        let mut c = cfg(2525);
        c.host = String::new();
        assert!(deliver(&c, &m, false).unwrap_err().contains("smtp.host"));
        c.host = "127.0.0.1".into();
        let mut m2 = m.clone();
        m2.from_address = String::new();
        assert!(deliver(&c, &m2, false).unwrap_err().contains("from.address"));
        let mut m3 = m.clone();
        m3.to.clear();
        assert!(deliver(&c, &m3, false).unwrap_err().contains("получателей"));
    }

    /// Fake SMTP server in a thread; verifies the full dialog.
    #[test]
    fn deliver_full_dialog_against_fake_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            // No BufWriter here: writes must reach the client immediately,
            // otherwise the greeting stays buffered and the dialog deadlocks.
            let mut w = stream.try_clone().unwrap();
            let mut r = std::io::BufReader::new(stream);

            writeln!(w, "220 fake ESMTP").unwrap();
            let mut commands = Vec::new();
            let mut data = String::new();
            let mut in_data = false;

            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                line.pop(); // \n
                line.pop(); // \r (if present)
                if in_data {
                    if line == "." {
                        in_data = false;
                        writeln!(w, "250 queued").unwrap();
                        continue;
                    }
                    // Un-stuff: "..x" on the wire means ".x" in the body.
                    let l = line.strip_prefix('.').unwrap_or(&line);
                    data.push_str(l);
                    data.push('\n');
                    continue;
                }
                commands.push(line.clone());
                if line.eq_ignore_ascii_case("QUIT") {
                    writeln!(w, "221 bye").unwrap();
                    break;
                }
                let up = line.to_ascii_uppercase();
                if up.starts_with("EHLO") {
                    writeln!(w, "250-fake").unwrap();
                    writeln!(w, "250 AUTH LOGIN").unwrap();
                } else if up == "AUTH LOGIN" {
                    writeln!(w, "334 VXNlcm5hbWU6").unwrap();
                } else if line == b64_encode(b"user") {
                    // Exact match: base64 is case-sensitive, `up` would break it.
                    writeln!(w, "334 UGFzc3dvcmQ6").unwrap();
                } else if line == b64_encode(b"pass") {
                    writeln!(w, "235 ok").unwrap();
                } else if up.starts_with("MAIL FROM") || up.starts_with("RCPT TO") {
                    writeln!(w, "250 ok").unwrap();
                } else if up == "DATA" {
                    writeln!(w, "354 go ahead").unwrap();
                    in_data = true;
                } else {
                    writeln!(w, "250 ok").unwrap();
                }
            }
            tx.send((commands, data)).unwrap();
        });

        let res = deliver(&cfg(port), &mail(), false);
        assert!(matches!(res, Ok(Outcome::Accepted)), "deliver: {res:?}");

        let (commands, data) = rx.recv().unwrap();
        assert!(commands.iter().any(|c| c.starts_with("EHLO ")));
        assert!(commands.iter().any(|c| c == "AUTH LOGIN"));
        assert!(commands.iter().any(|c| c == &b64_encode(b"user")));
        assert!(commands.iter().any(|c| c == &b64_encode(b"pass")));
        assert!(commands.iter().any(|c| c == "MAIL FROM:<node@example.com>"));
        assert!(commands.iter().any(|c| c == "RCPT TO:<a@b.c>"));
        assert!(commands.iter().any(|c| c == "DATA"));
        assert!(commands.iter().any(|c| c == "QUIT"));

        // Body made it through dot-stuffing un-stuffed intact.
        assert!(data.contains("Content-Type: multipart/mixed; boundary="));
        assert!(data.contains(".secret"));
        assert!(data.contains(&b64_encode(b"binary!")));
    }
}