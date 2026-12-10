//! mailer — the courier: assembles one MIME message and delivers it over
//! SMTP (plain, STARTTLS or implicit TLS).
//!
//! Without flags it reads `mailer.toml` next to the executable, then the
//! current directory, and sends the configured mail. CLI flags override the
//! config values on the fly (`--to`, `--subject`, `--text`, `--attach`),
//! `--dry-run` prints the assembled MIME instead of sending.

use std::path::PathBuf;

/// Parsed command line.
struct Cli {
    config: Option<PathBuf>,
    to: Vec<String>,
    subject: Option<String>,
    text: Option<String>,
    attach: Vec<String>,
    dry_run: bool,
    verbose: bool,
}

fn main() {
    let cli = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[mailer] {e}");
            std::process::exit(1);
        }
    };

    let config_path = match resolve_config_path(cli.config) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[mailer] {e}");
            std::process::exit(1);
        }
    };
    let mut cfg = match mailer::load_config(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[mailer] конфиг {}: {e}", config_path.display());
            std::process::exit(1);
        }
    };

    // CLI overrides win over the config file.
    if !cli.to.is_empty() {
        cfg.to = cli.to;
    }
    if let Some(s) = cli.subject {
        cfg.message.subject = s;
    }
    if let Some(t) = cli.text {
        cfg.message.text = t;
    }
    if !cli.attach.is_empty() {
        cfg.message.attach = cli.attach;
    }

    let mail = match mailer::Mail::from_config(&cfg) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("[mailer] {e}");
            std::process::exit(1);
        }
    };

    if cli.dry_run {
        let mime = mailer::build_mime(&mail);
        print!("{mime}");
        eprintln!(
            "[mailer] dry-run: MIME собран ({} байт, получателей {}), не отправлен",
            mime.len(),
            mail.to.len()
        );
        return;
    }

    match mailer::send(&cfg.smtp, &mail, cli.verbose) {
        Ok(mailer::smtp::Outcome::Accepted) => eprintln!(
            "[mailer] письмо отправлено: {} (вложений: {})",
            mailer::format_to(&mail.to),
            mail.attachments.len()
        ),
        Ok(mailer::smtp::Outcome::RejectedAtData(why)) => eprintln!(
            "[mailer] сервер отбил письмо на DATA: {why}"
        ),
        Err(e) => {
            eprintln!("[mailer] отправка не удалась: {e}");
            std::process::exit(1);
        }
    }
}

// ------------------------------------------------------------------ args

/// Handwritten arg parsing, matching the style of the other crates:
/// every flag also accepts the `--flag=value` form.
fn parse_args() -> Result<Cli, String> {
    let mut config: Option<PathBuf> = None;
    let mut to: Vec<String> = Vec::new();
    let mut subject: Option<String> = None;
    let mut text: Option<String> = None;
    let mut attach: Vec<String> = Vec::new();
    let mut dry_run = false;
    let mut verbose = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            print_usage();
            std::process::exit(0);
        } else if arg == "--dry-run" {
            dry_run = true;
        } else if arg == "--verbose" || arg == "-v" {
            verbose = true;
        } else if arg == "--config" {
            config = Some(PathBuf::from(take_value(&mut args, &arg)?));
        } else if let Some(p) = arg.strip_prefix("--config=") {
            config = Some(PathBuf::from(p));
        } else if arg == "--to" {
            to.push(take_value(&mut args, &arg)?);
        } else if let Some(v) = arg.strip_prefix("--to=") {
            to.push(v.to_string());
        } else if arg == "--subject" {
            subject = Some(take_value(&mut args, &arg)?);
        } else if let Some(v) = arg.strip_prefix("--subject=") {
            subject = Some(v.to_string());
        } else if arg == "--text" {
            text = Some(take_value(&mut args, &arg)?);
        } else if let Some(v) = arg.strip_prefix("--text=") {
            text = Some(v.to_string());
        } else if arg == "--attach" {
            attach.push(take_value(&mut args, &arg)?);
        } else if let Some(v) = arg.strip_prefix("--attach=") {
            attach.push(v.to_string());
        } else {
            return Err(format!("неизвестный аргумент {arg:?} (см. --help)"));
        }
    }

    Ok(Cli {
        config,
        to,
        subject,
        text,
        attach,
        dry_run,
        verbose,
    })
}

/// Take the value that follows a value-flag.
fn take_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("у флага {flag} не хватает значения"))
}

/// Explicit `--config` wins; otherwise `mailer.toml` next to the executable,
/// then the current directory.
fn resolve_config_path(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(c) = exe.parent().map(|p| p.join("mailer.toml")) {
            if c.is_file() {
                return Ok(c);
            }
        }
    }
    let cwd = PathBuf::from("mailer.toml");
    if cwd.is_file() {
        return Ok(cwd);
    }
    Err("mailer.toml не найден: укажи --config <путь>".to_string())
}

fn print_usage() {
    println!(
        "mailer — курьер: собирает письмо и отправляет его по SMTP.\n\
         \n\
         Использование: mailer [опции]\n\
         \n\
         Опции:\n\
         \x20 --config <путь>    файл настроек (по умолчанию mailer.toml рядом с exe,\n\
         \x20                     затем в текущей папке)\n\
         \x20 --to <адрес>       получатель: «адрес» или «Имя <адрес>»; можно повторять\n\
         \x20 --subject <текст>  тема письма\n\
         \x20 --text <текст>     текст письма\n\
         \x20 --attach <файл>    вложение; можно повторять (по умолчанию hostsvc.exe)\n\
         \x20 --dry-run          собрать MIME и напечатать его, не отправляя\n\
         \x20 --verbose, -v      печатать SMTP-диалог в stderr\n\
         \x20 --help, -h         эта справка\n\
         \n\
         Пример: mailer --to \"Друг <friend@example.com>\" --subject \"Привет\" --text \"Как дела?\""
    );
}