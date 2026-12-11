//! Tiny HTTP status server for a node — hand-rolled, no framework.
//!
//! Routes:
//! - `GET /`             HTML dashboard (auto-refreshes every 5 s)
//! - `GET /state.json`   this node's [`NodeState`] as JSON
//! - `GET /peers.json`   the endpoint registry (peer id -> address) as JSON
//! - `GET /topology`     HTML topology: stable local subtree + live peers
//! - `GET /topology.json` the same as JSON
//! - `GET /hostsvc.exe`  our own binary (USB-pull: install.vbs downloads it)
//! - `GET /config.toml`  our own config, re-serialized as TOML

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use crate::miner::MiningStats;
use crate::spread::NodeNet;
use wire::{Config, NodeId, NodeState};

/// Everything the dashboard needs to render a node report.
#[derive(Clone)]
pub struct HttpInfo {
    pub name: String,
    pub wallet: String,
    pub net: Arc<NodeNet>,
    pub stats: Arc<MiningStats>,
    pub assumed_network_hashrate: u64,
    pub block_reward_xmr: f64,
    pub started_unix: u64,
    /// Where our own exe lives — served at `/hostsvc.exe` for USB installs.
    pub exe_path: PathBuf,
    /// Our config, re-serialized at `/config.toml` for USB installs.
    pub config: Config,
    /// Where this machine's state files live — `/topology` reads the local
    /// subtree (children push-installed on this same PC) from there.
    pub state_dir: PathBuf,
    #[cfg(feature = "ble")]
    pub ble: crate::ble::BleHandle,
    #[cfg(feature = "usb")]
    pub usb: Option<crate::usb::SerialHandle>,
}

impl HttpInfo {
    /// Build the current state snapshot (same shape the daemon writes to disk).
    pub fn state(&self) -> NodeState {
        NodeState {
            node_id: self.net.node_id,
            name: self.name.clone(),
            parent: *self.net.parent.lock().unwrap(),
            protocol_version: wire::PROTOCOL_VERSION,
            started_unix: self.started_unix,
            updated_unix: crate::spread::now_unix(),
            uptime_secs: self.net.uptime_secs(),
            total_hashes: self.stats.total_hashes(),
            hashes_per_sec: self.stats.hashes_per_sec(),
            estimated_xmr: crate::miner::estimate_xmr(
                self.stats.total_hashes(),
                self.assumed_network_hashrate,
                self.block_reward_xmr,
            ),
            known_peers: self.net.peers.known(),
        }
    }
}

/// Spawn the HTTP listener thread. `port == 0` disables it.
pub fn run_http(info: HttpInfo, port: u16) {
    if port == 0 {
        return;
    }
    let info = Arc::new(info);
    thread::Builder::new()
        .name("hostsvc-http".into())
        .spawn(move || {
            let addr = format!("0.0.0.0:{port}");
            let listener = match TcpListener::bind(&addr) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("[hostsvc] http {addr} failed: {e}");
                    return;
                }
            };
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        let info = Arc::clone(&info);
                        thread::spawn(move || handle_conn(stream, &info));
                    }
                    Err(_) => continue,
                }
            }
        })
        .expect("spawn http");
}

fn handle_conn(stream: TcpStream, info: &HttpInfo) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(10)));
    let mut writer = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    let mut reader = BufReader::new(stream);

    // Read the request line; ignore headers (keep-alive not worth it here).
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");

    let (status, content_type, body) = match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => (
            "200 OK",
            "text/html; charset=utf-8",
            render_dashboard(info).into_bytes(),
        ),
        ("GET", "/state.json") => (
            "200 OK",
            "application/json",
            serde_json::to_string_pretty(&info.state())
                .unwrap_or_default()
                .into_bytes(),
        ),
        ("GET", "/peers.json") => {
            let tcp: Vec<serde_json::Value> = info
                .net
                .peers
                .snapshot()
                .into_iter()
                .map(|(id, addr)| {
                    serde_json::json!({
                        "node_id": id.to_string(),
                        "addr": addr.map(|a| a.to_string()),
                    })
                })
                .collect();
            #[cfg(feature = "ble")]
            let ble: Vec<serde_json::Value> = info
                .ble
                .peers()
                .into_iter()
                .map(|p| {
                    serde_json::json!({
                        "id": p.id,
                        "name": p.name,
                        "state": p.state_json.as_deref().and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()),
                        "seen_unix": p.seen_unix,
                    })
                })
                .collect();
            #[cfg(not(feature = "ble"))]
            let ble: Vec<serde_json::Value> = Vec::new();
            #[cfg(feature = "usb")]
            let usb: Vec<serde_json::Value> = info
                .usb
                .as_ref()
                .map(|h| h.peers())
                .unwrap_or_default()
                .into_iter()
                .map(|p| {
                    serde_json::json!({
                        "node_id": p.node_id.to_string(),
                        "port": p.port,
                        "report": p.report.as_ref().and_then(|r| serde_json::to_value(r).ok()),
                        "seen_unix": p.seen_unix,
                    })
                })
                .collect();
            #[cfg(not(feature = "usb"))]
            let usb: Vec<serde_json::Value> = Vec::new();
            (
                "200 OK",
                "application/json",
                serde_json::to_string_pretty(&serde_json::json!({
                    "tcp": tcp,
                    "ble": ble,
                    "usb": usb,
                }))
                .unwrap_or_default()
                .into_bytes(),
            )
        }
        ("GET", "/topology") => (
            "200 OK",
            "text/html; charset=utf-8",
            render_topology(info).into_bytes(),
        ),
        ("GET", "/topology.json") => (
            "200 OK",
            "application/json",
            topology_json(info).into_bytes(),
        ),
        // USB-pull: a fresh child downloads our own exe and config so it can
        // become a node with a single double-click (see install.vbs).
        ("GET", "/hostsvc.exe") => match std::fs::read(&info.exe_path) {
            Ok(bytes) => ("200 OK", "application/octet-stream", bytes),
            Err(_) => (
                "500 Internal Server Error",
                "text/plain; charset=utf-8",
                b"exe unreadable\n".to_vec(),
            ),
        },
        ("GET", "/config.toml") => match toml::to_string_pretty(&info.config) {
            Ok(t) => ("200 OK", "text/plain; charset=utf-8", t.into_bytes()),
            Err(_) => (
                "500 Internal Server Error",
                "text/plain; charset=utf-8",
                b"config unreadable\n".to_vec(),
            ),
        },
        _ => (
            "404 Not Found",
            "text/plain; charset=utf-8",
            b"not found\n".to_vec(),
        ),
    };

    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = writer.write_all(head.as_bytes());
    let _ = writer.write_all(&body);
    let _ = writer.flush();
}

fn render_dashboard(info: &HttpInfo) -> String {
    let s = info.state();
    let peers: Vec<String> = info
        .net
        .peers
        .snapshot()
        .into_iter()
        .map(|(id, addr)| {
            format!(
                "<li><code>{}</code> {}",
                esc(&id.to_string()),
                esc(&addr.map(|a| a.to_string()).unwrap_or_else(|| "—".into()))
            )
        })
        .collect();
    #[cfg(feature = "ble")]
    let ble_items: Vec<String> = info
        .ble
        .peers()
        .into_iter()
        .map(|p| {
            format!(
                "<li><code>{}</code>{} — last seen {}</li>",
                esc(&p.id),
                p.name
                    .as_deref()
                    .map(|n| format!(" {}", esc(n)))
                    .unwrap_or_default(),
                crate::spread::human_duration(crate::spread::now_unix().saturating_sub(p.seen_unix))
            )
        })
        .collect();
    #[cfg(not(feature = "ble"))]
    let ble_items: Vec<String> = Vec::new();
    #[cfg(feature = "usb")]
    let usb_items: Vec<String> = info
        .usb
        .as_ref()
        .map(|h| h.peers())
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            let hps = p
                .report
                .as_ref()
                .map(|r| r.hashes_per_sec)
                .unwrap_or(0);
            format!(
                "<li>port <code>{}</code> — node <code>{}</code> @ {hps} H/s — last seen {}</li>",
                esc(&p.port),
                esc(&p.node_id.to_string()),
                crate::spread::human_duration(crate::spread::now_unix().saturating_sub(p.seen_unix))
            )
        })
        .collect();
    #[cfg(not(feature = "usb"))]
    let usb_items: Vec<String> = Vec::new();
    let ble_section = if ble_items.is_empty() {
        String::new()
    } else {
        format!("<h2>BLE peers</h2><ul>{}</ul>", ble_items.join(""))
    };
    let usb_section = if usb_items.is_empty() {
        String::new()
    } else {
        format!("<h2>USB / serial peers</h2><ul>{}</ul>", usb_items.join(""))
    };
    format!(
        "<!DOCTYPE html><html lang=\"ru\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"refresh\" content=\"5\">\
         <title>hostsvc — {name}</title>\
         <style>body{{font-family:monospace;background:#111;color:#ddd;margin:2rem}}\
         h1{{color:#7fdc7f}}td,th{{padding:2px 12px 2px 0;text-align:left}}\
         code{{color:#9ad}}</style></head><body>\
         <h1>hostsvc node</h1>\
         <table>\
         <tr><th>name</th><td>{name}</td></tr>\
         <tr><th>node id</th><td><code>{id}</code></td></tr>\
         <tr><th>uptime</th><td>{uptime}</td></tr>\
         <tr><th>hashes</th><td>{hashes}</td></tr>\
         <tr><th>hash/s</th><td>{hps}</td></tr>\
         <tr><th>est. XMR</th><td>{xmr:.6}</td></tr>\
         <tr><th>wallet</th><td><code>{wallet}</code></td></tr>\
         <tr><th>peers</th><td>{peers_n}</td></tr>\
         </table>\
         <h2>peers</h2><ul>{peers_list}</ul>\
         {ble_section}{usb_section}\
         </body></html>",
        name = esc(&info.name),
        id = esc(&s.node_id.to_string()),
        uptime = crate::spread::human_duration(s.uptime_secs),
        hashes = s.total_hashes,
        hps = s.hashes_per_sec,
        xmr = s.estimated_xmr,
        wallet = esc(&info.wallet),
        peers_n = s.known_peers.len(),
        peers_list = peers.join(""),
        ble_section = ble_section,
        usb_section = usb_section,
    )
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A state file whose `updated_unix` is within this window counts as live
/// (same staleness window the console uses).
const TOPOLOGY_LIVE_SECS: u64 = 60;

/// Topology page: the stable local subtree (parent edges come from state
/// files, so they survive restarts) plus the live TCP peer registry.
/// Children push-installed on this same PC write state into our own
/// `state_dir`, so they appear here as descendants.
fn render_topology(info: &HttpInfo) -> String {
    let now = crate::spread::now_unix();
    let states = crate::state::read_all(&info.state_dir);
    let by_id: HashMap<NodeId, &NodeState> = states.iter().map(|s| (s.node_id, s)).collect();

    // children map: parent -> child ids, sorted by name for stable display
    let mut children: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
    for s in &states {
        if let Some(p) = s.parent {
            if by_id.contains_key(&p) {
                children.entry(p).or_default().push(s.node_id);
            }
        }
    }
    for list in children.values_mut() {
        list.sort_by_key(|id| by_id.get(id).map(|s| s.name.clone()).unwrap_or_default());
    }

    // Roots: no parent recorded, or the parent has no state file of ours
    // (edge to a node on another machine / a dead drop — shown as root).
    let mut roots: Vec<NodeId> = states
        .iter()
        .filter(|s| match s.parent {
            None => true,
            Some(p) => !by_id.contains_key(&p),
        })
        .map(|s| s.node_id)
        .collect();
    roots.sort();

    let live_ids: HashSet<NodeId> = states
        .iter()
        .filter(|s| now.saturating_sub(s.updated_unix) <= TOPOLOGY_LIVE_SECS)
        .map(|s| s.node_id)
        .collect();

    let mut rendered: HashSet<NodeId> = HashSet::new();
    let mut items = String::new();
    for root in &roots {
        render_topology_subtree(
            *root, 0, &by_id, &children, &live_ids, &mut rendered, &mut items,
        );
    }
    // Parent cycles never reach a root — render the leftovers too.
    for s in &states {
        if !rendered.contains(&s.node_id) {
            render_topology_subtree(
                s.node_id, 0, &by_id, &children, &live_ids, &mut rendered, &mut items,
            );
        }
    }

    // Live TCP peers, listed next to the subtree.
    let peers: Vec<String> = info
        .net
        .peers
        .snapshot()
        .into_iter()
        .map(|(id, addr)| {
            format!(
                "<li><code>{}</code> {}</li>",
                esc(&id.short()),
                esc(&addr.map(|a| a.to_string()).unwrap_or_else(|| "—".into()))
            )
        })
        .collect();
    let peers_section = if peers.is_empty() {
        String::new()
    } else {
        format!("<h2>живые TCP-пиры</h2><ul>{}</ul>", peers.join(""))
    };

    format!(
        "<!DOCTYPE html><html lang=\"ru\"><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"refresh\" content=\"5\">\
         <title>hostsvc — топология — {name}</title>\
         <style>body{{font-family:monospace;background:#111;color:#ddd;margin:2rem}}\
         h1{{color:#7fdc7f}}a{{color:#9ad}}ul{{list-style:none;padding-left:0}}\
         li{{padding:1px 0}}.stale{{color:#666}}.live{{color:#7fdc7f}}\
         code{{color:#9ad}}</style></head><body>\
         <h1>топология — {name}</h1>\
         <p><a href=\"/topology.json\">topology.json</a></p>\
         <ul>{items}</ul>\
         {peers_section}\
         </body></html>",
        name = esc(&info.name),
        items = items,
        peers_section = peers_section,
    )
}

/// Render one node and its children recursively. `rendered` doubles as the
/// cycle guard: a node met twice on one chain stops the recursion.
#[allow(clippy::too_many_arguments)]
fn render_topology_subtree(
    id: NodeId,
    depth: usize,
    by_id: &HashMap<NodeId, &NodeState>,
    children: &HashMap<NodeId, Vec<NodeId>>,
    live_ids: &HashSet<NodeId>,
    rendered: &mut HashSet<NodeId>,
    out: &mut String,
) {
    if !rendered.insert(id) {
        // Cycle: already rendered further up the chain — mark and stop.
        out.push_str(&format!(
            "<li style=\"padding-left:{}em\"><span class=\"stale\">↺ {} (цикл)</span></li>",
            depth as f64 * 1.4,
            esc(&id.short()),
        ));
        return;
    }
    let Some(s) = by_id.get(&id) else { return };
    let live = live_ids.contains(&id);
    let (cls, mark) = if live { ("live", "●") } else { ("stale", "○") };
    let stale_note = if live {
        String::new()
    } else {
        " <i>(стух)</i>".to_string()
    };
    out.push_str(&format!(
        "<li style=\"padding-left:{}em\"><span class=\"{}\">{} {}</span> \
         <code>{}</code> — {} H/s, аптайм {}{}</li>",
        depth as f64 * 1.4,
        cls,
        mark,
        esc(&s.name),
        esc(&id.short()),
        s.hashes_per_sec,
        crate::spread::human_duration(s.uptime_secs),
        stale_note,
    ));
    if let Some(list) = children.get(&id) {
        for child in list {
            render_topology_subtree(
                *child, depth + 1, by_id, children, live_ids, rendered, out,
            );
        }
    }
}

/// Machine-readable topology: flat node list (parent edges included) plus
/// the live TCP peer registry.
fn topology_json(info: &HttpInfo) -> String {
    let now = crate::spread::now_unix();
    let states = crate::state::read_all(&info.state_dir);
    let nodes: Vec<serde_json::Value> = states
        .iter()
        .map(|s| {
            serde_json::json!({
                "node_id": s.node_id.to_string(),
                "name": s.name,
                "parent": s.parent.map(|p| p.to_string()),
                "hashes_per_sec": s.hashes_per_sec,
                "uptime_secs": s.uptime_secs,
                "fresh": now.saturating_sub(s.updated_unix) <= TOPOLOGY_LIVE_SECS,
            })
        })
        .collect();
    let live_peers: Vec<serde_json::Value> = info
        .net
        .peers
        .snapshot()
        .into_iter()
        .map(|(id, addr)| {
            serde_json::json!({
                "node_id": id.to_string(),
                "addr": addr.map(|a| a.to_string()),
            })
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "nodes": nodes,
        "live_peers": live_peers,
    }))
    .unwrap_or_default()
}