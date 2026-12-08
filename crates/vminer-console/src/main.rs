//! vminer console — shows the infection report: node count, mining rates and
//! estimated mined XMR, read from the daemon's state files.

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use vminer_core::state;
use vminer_proto::NodeState;

fn main() {
    let (state_dir, watch, interval) = parse_args();

    let states = state::read_all(&state_dir);
    if !watch {
        print_report(&states);
        return;
    }
    loop {
        // Clear screen (ANSI works in Windows Terminal, cmd and modern conhosts).
        print!("\x1b[2J\x1b[H");
        let states = state::read_all(&state_dir);
        print_report(&states);
        thread::sleep(Duration::from_secs(interval));
    }
}

fn parse_args() -> (PathBuf, bool, u64) {
    let mut state_dir: Option<PathBuf> = None;
    let mut watch = false;
    let mut interval = 2u64;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--state-dir" {
            if let Some(p) = args.next() {
                state_dir = Some(PathBuf::from(p));
            }
        } else if let Some(p) = arg.strip_prefix("--state-dir=") {
            state_dir = Some(PathBuf::from(p));
        } else if arg == "--watch" || arg == "-w" {
            watch = true;
        } else if let Some(p) = arg.strip_prefix("--interval=") {
            if let Ok(n) = p.parse::<u64>() {
                interval = n.max(1);
            }
        }
    }
    let state_dir = state_dir.unwrap_or_else(|| {
        // Next to the executable first, then cwd.
        if let Ok(exe) = std::env::current_exe() {
            if let Some(c) = exe.parent().map(|p| p.join("state")) {
                if c.is_dir() {
                    return c;
                }
            }
        }
        PathBuf::from("state")
    });
    (state_dir, watch, interval)
}

fn print_report(states: &[NodeState]) {
    println!("vminer — отчёт о заражении");
    println!(
        "Обновлено: {}   Узлов: {}",
        human_time(now_unix()),
        states.len()
    );
    println!();

    if states.is_empty() {
        println!("  (нет state-файлов — запустите vminer с --config config.toml)");
        return;
    }

    println!(
        "{:<12} {:<10} {:<14} {:>12} {:>12} {:>12} {:>7}",
        "УЗЕЛ", "ID", "АПТАЙМ", "ХЭШЕЙ", "ХЭШ/С", "XMR*", "ПИРЫ"
    );
    println!("{}", "-".repeat(85));

    let mut total_hashes: u64 = 0;
    let mut total_hps: u64 = 0;
    let mut total_xmr: f64 = 0.0;

    for s in states {
        total_hashes += s.total_hashes;
        total_hps += s.hashes_per_sec;
        total_xmr += s.estimated_xmr;
        println!(
            "{:<12} {:<10} {:<14} {:>12} {:>12} {:>12.6} {:>7}",
            truncate(&s.name, 12),
            s.node_id.short(),
            human_duration(s.uptime_secs),
            human_count(s.total_hashes),
            human_rate(s.hashes_per_sec),
            s.estimated_xmr,
            s.known_peers.len(),
        );
    }

    println!();
    println!(
        "ИТОГО:  узлов {}   хэш/с {}   хэшей {}   XMR* {:.6}",
        states.len(),
        human_rate(total_hps),
        human_count(total_hashes),
        total_xmr,
    );
    if states.iter().any(|s| s.estimated_xmr > 0.0) {
        println!("* оценка по допущениям из config.toml (сеть ≈ assumed_network_hashrate)");
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn human_time(secs: u64) -> String {
    // Days-from-epoch → civil date (Howard Hinnant's algorithm), UTC.
    let z = secs / 86_400 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let sod = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        sod / 3_600,
        (sod % 3_600) / 60,
        sod % 60
    )
}

fn human_duration(secs: u64) -> String {
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3_600;
    let m = (secs % 3_600) / 60;
    if d > 0 {
        format!("{d}d {h}h {m}m")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m {}s", secs % 60)
    }
}

fn human_count(n: u64) -> String {
    const UNITS: [&str; 5] = ["", "K", "M", "G", "T"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{n}")
    } else {
        format!("{v:.2}{}", UNITS[u])
    }
}

fn human_rate(n: u64) -> String {
    human_count(n)
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}