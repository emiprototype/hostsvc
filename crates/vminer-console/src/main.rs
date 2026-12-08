//! vminer console — shows the infection report: node count, mining rates and
//! estimated mined XMR, read from the daemon's state files.
//!
//! Without flags: one-shot plain report. With `--watch`/`-w`: interactive
//! ratatui TUI that refreshes every `--interval` seconds (default 2) and quits
//! on `q`/`Esc`.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossterm::event::{self, Event, KeyCode, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState};
use ratatui::{Frame, Terminal};
use vminer_core::state;
use vminer_proto::NodeState;

fn main() {
    let (state_dir, watch, interval) = parse_args();

    let states = state::read_all(&state_dir);
    if !watch {
        print_report(&states);
        return;
    }
    run_tui(state_dir, interval);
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

// ------------------------------------------------------------------ TUI

fn run_tui(state_dir: PathBuf, interval: u64) {
    enable_raw_mode().expect("raw mode");
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen).expect("alt screen");
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).expect("terminal");
    let mut selected = TableState::default();

    let result: Result<(), String> = loop {
        terminal.draw(|f| ui(f, &state_dir, &mut selected)).expect("draw");

        // Poll events until the refresh interval elapsed or the user quits.
        let tick = Duration::from_secs(interval);
        let start = std::time::Instant::now();
        let mut quit = false;
        while start.elapsed() < tick {
            let timeout = tick.saturating_sub(start.elapsed());
            if event::poll(timeout).unwrap_or(false) {
                if let Ok(Event::Key(key)) = event::read() {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => {
                            quit = true;
                            break;
                        }
                        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            quit = true;
                            break;
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            move_selection(&mut selected, -1);
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            move_selection(&mut selected, 1);
                        }
                        _ => {}
                    }
                    // After a key, refresh immediately on the next loop.
                    break;
                }
            }
        }
        if quit {
            break Ok(());
        }
    };

    disable_raw_mode().expect("disable raw");
    execute!(terminal.backend_mut(), LeaveAlternateScreen).expect("leave alt screen");
    if let Err(err) = result {
        eprintln!("console error: {err}");
        std::process::exit(1);
    }
}

/// Moves the table selection by `delta` rows, clamped to [0, len-1].
/// Selection count is not available here (the row count lives in `ui`), so we
/// clamp against a generous bound and let ratatui ignore out-of-range rows.
fn move_selection(state: &mut TableState, delta: i64) {
    let cur = state.selected().unwrap_or(0) as i64;
    let next = (cur + delta).max(0);
    state.select(Some(next as usize));
}

fn ui(f: &mut Frame, state_dir: &PathBuf, selected: &mut TableState) {
    let states = state::read_all(state_dir);
    let area = f.area();

    let outer = Layout::vertical([
        Constraint::Length(3), // header
        Constraint::Min(5),    // table
        Constraint::Length(3), // footer
    ])
    .split(area);

    // Header.
    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            " vminer ",
            Style::default().fg(Color::Black).bg(Color::Green).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" — отчёт о заражении   "),
        Span::styled(
            format!("обновлено: {}", human_time(now_unix())),
            Style::default().fg(Color::DarkGray),
        ),
    ]))
    .alignment(Alignment::Left)
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray))
            .title(Span::styled(
                format!(" узлов: {} ", states.len()),
                Style::default().fg(Color::Cyan),
            )),
    );
    f.render_widget(header, outer[0]);

    // Node table.
    let table_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(" узлы ");
    if states.is_empty() {
        let empty = Paragraph::new("  (нет state-файлов — запустите vminer с --config config.toml)")
            .block(table_block);
        f.render_widget(empty, outer[1]);
        return;
    }

    let header_row = Row::new(
        ["УЗЕЛ", "ID", "АПТАЙМ", "ХЭШЕЙ", "ХЭШ/С", "XMR*", "ПИРЫ"]
            .iter()
            .map(|h| {
                Cell::from(*h).style(
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )
            }),
    )
    .style(Style::default());

    let rows: Vec<Row> = states
        .iter()
        .map(|s| {
            Row::new(vec![
                Cell::from(truncate(&s.name, 16)),
                Cell::from(s.node_id.short()),
                Cell::from(human_duration(s.uptime_secs)),
                Cell::from(human_count(s.total_hashes)),
                Cell::from(human_rate(s.hashes_per_sec)),
                Cell::from(format!("{:.6}", s.estimated_xmr)),
                Cell::from(s.known_peers.len().to_string()),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(16),
            Constraint::Length(9),
            Constraint::Length(12),
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Length(12),
            Constraint::Length(6),
        ],
    )
    .header(header_row)
    .row_highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    )
    .block(table_block)
    .highlight_symbol("▶ ");
    if selected.selected().is_none() && !states.is_empty() {
        selected.select(Some(0));
    }
    f.render_stateful_widget(table, outer[1], selected);

    // Footer with totals and keybinds.
    let mut total_hashes: u64 = 0;
    let mut total_hps: u64 = 0;
    let mut total_xmr: f64 = 0.0;
    for s in &states {
        total_hashes += s.total_hashes;
        total_hps += s.hashes_per_sec;
        total_xmr += s.estimated_xmr;
    }
    let footer = Paragraph::new(Line::from(vec![
        Span::styled(
            " ИТОГО: ",
            Style::default().fg(Color::Black).bg(Color::Cyan),
        ),
        Span::raw(format!(
            "узлов {}   хэш/с {}   хэшей {}   XMR* {:.6}",
            states.len(),
            human_rate(total_hps),
            human_count(total_hashes),
            total_xmr,
        )),
        Span::styled(
            "    q/Esc — выход, ↑↓ — выбор",
            Style::default().fg(Color::DarkGray),
        ),
    ]))
    .block(Block::default().borders(Borders::ALL).border_style(
        Style::default().fg(Color::DarkGray),
    ));
    f.render_widget(footer, outer[2]);
}

// ------------------------------------------------- plain report (no TUI)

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

// ------------------------------------------------------------- helpers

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
        format!("{}m {}s", secs % 3_600 / 60, secs % 60)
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