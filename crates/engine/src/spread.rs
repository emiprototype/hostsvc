//! Spread + heartbeat engine.
//!
//! Every node is an independent replication center:
//! - listens on `listen_port` for incoming `Hello`/`Heartbeat` lines;
//! - announces itself via UDP broadcast on `discovery_port` (zero-config LAN
//!   discovery — every node learns every other node without a collector);
//! - dials the collector (if configured) and heartbeats to it;
//! - on `Hello`, replies with its own `Hello` (listing known peers) so the
//!   newcomer learns the network, and dials any unknown peers itself —
//!   this is what makes spread exponential.
//!
//! The peer table doubles as the *endpoint registry*: whenever a node writes
//! to us (TCP connect or UDP announce) we remember its address, so later
//! dials resolve without DNS or a collector.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::miner::MiningStats;
use wire::{encode_line, decode_line, Message, NodeId, NodeReport, PROTOCOL_VERSION};

/// How often a node re-announces itself on the discovery port.
pub const DISCOVERY_ANNOUNCE_SECS: u64 = 15;
/// Peers silent for longer than this are pruned from the table.
pub const STALE_PEER_SECS: u64 = 900;
/// How often a node re-greets its live peers (gossip refresh).
pub const GOSSIP_REFRESH_SECS: u64 = 90;

// ---------------------------------------------------------------- PeerTable

/// One observed peer: when we last heard from it and how to reach it.
#[derive(Debug)]
struct Peer {
    last_seen: Instant,
    addr: Option<SocketAddr>,
}

/// Shared peer table / endpoint registry: node id -> (last heard, address).
#[derive(Default)]
pub struct PeerTable {
    inner: Mutex<HashMap<NodeId, Peer>>,
}

impl PeerTable {
    pub(crate) fn touch(&self, id: NodeId) {
        self.touch_addr(id, None);
    }

    /// Drop a peer from the table (e.g. when a cable worker exits).
    #[allow(dead_code)] // only reachable while the `usb` feature is enabled
    pub(crate) fn remove(&self, id: &NodeId) {
        self.inner.lock().unwrap().remove(id);
    }

    /// Record a peer; `addr` updates the stored endpoint when known.
    fn touch_addr(&self, id: NodeId, addr: Option<SocketAddr>) {
        let mut map = self.inner.lock().unwrap();
        match map.get_mut(&id) {
            Some(p) => {
                p.last_seen = Instant::now();
                if addr.is_some() {
                    p.addr = addr;
                }
            }
            None => {
                map.insert(id, Peer { last_seen: Instant::now(), addr });
            }
        }
    }

    pub fn known(&self) -> Vec<NodeId> {
        self.inner.lock().unwrap().keys().copied().collect()
    }

    pub fn knows(&self, id: &NodeId) -> bool {
        self.inner.lock().unwrap().contains_key(id)
    }

    /// Endpoint registry lookup — the address `dial` will use.
    pub fn addr(&self, id: &NodeId) -> Option<SocketAddr> {
        self.inner.lock().unwrap().get(id).and_then(|p| p.addr)
    }

    /// Everything the HTTP dashboard shows: id -> address.
    pub fn snapshot(&self) -> Vec<(NodeId, Option<SocketAddr>)> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .map(|(id, p)| (*id, p.addr))
            .collect()
    }

    /// Drop peers we haven't heard from for `max_age` (restarts, sleep, etc.).
    pub fn prune_stale(&self, max_age: Duration) {
        let mut map = self.inner.lock().unwrap();
        map.retain(|_, p| p.last_seen.elapsed() < max_age);
    }
}

// ---------------------------------------------------------------- NodeNet

/// Everything a running node needs for network behaviour.
pub struct NodeNet {
    pub node_id: NodeId,
    /// TCP listen port — sent in every `Hello` so peers learn the dial-back addr.
    pub listen_port: u16,
    pub parent: Arc<Mutex<Option<NodeId>>>,
    pub peers: Arc<PeerTable>,
    stats: Arc<MiningStats>,
    started_at: Instant,
}

impl NodeNet {
    pub fn new(node_id: NodeId, listen_port: u16, stats: Arc<MiningStats>) -> Arc<Self> {
        Arc::new(Self {
            node_id,
            listen_port,
            parent: Arc::new(Mutex::new(None)),
            peers: Arc::new(PeerTable::default()),
            stats,
            started_at: Instant::now(),
        })
    }

    pub(crate) fn report(&self) -> NodeReport {
        let parent = self.parent.lock().unwrap();
        NodeReport {
            node_id: self.node_id,
            parent: *parent,
            uptime_secs: self.uptime_secs(),
            total_hashes: self.stats.total_hashes(),
            hashes_per_sec: self.stats.hashes_per_sec(),
        }
    }

    pub fn uptime_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }
}

/// Current UNIX time in seconds (used by the daemon for state files).
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Human-readable duration (`1d 2h 3m` / `2h 3m` / `3m 5s`).
pub fn human_duration(secs: u64) -> String {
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

// ---------------------------------------------------------------- TCP spread

/// Spawn the TCP listener thread. Returns the shared peer table so the state
/// writer can list known peers.
pub fn run_listener(net: Arc<NodeNet>, port: u16) -> Arc<PeerTable> {
    let peers = Arc::clone(&net.peers);
    thread::Builder::new()
        .name("hostsvc-listener".into())
        .spawn(move || {
            let addr = format!("0.0.0.0:{port}");
            let listener = match TcpListener::bind(&addr) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("[hostsvc] listen {addr} failed: {e}");
                    return;
                }
            };
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        let net = Arc::clone(&net);
                        thread::spawn(move || handle_conn(stream, &net));
                    }
                    Err(_) => continue,
                }
            }
        })
        .expect("spawn listener");
    peers
}

fn handle_conn(stream: TcpStream, net: &Arc<NodeNet>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    // Endpoint registry: an incoming connection tells us where to dial back.
    let peer_addr = stream.peer_addr().ok();
    let mut writer = stream.try_clone().expect("clone stream");
    let reader = BufReader::new(stream);

    for line in reader.lines().map_while(|r| r.ok()) {
        let Some(msg) = decode_line(line.trim()) else {
            continue;
        };
        match msg {
            Message::Hello { node_id, version, listen_port, known } => {
                if node_id == net.node_id {
                    continue; // our own echo
                }
                // The ephemeral source port is useless for dial-back; trust the
                // listen port carried in the Hello instead.
                let dial = peer_addr.map(|a| SocketAddr::new(a.ip(), listen_port));
                net.peers.touch_addr(node_id, dial);
                // Tell the newcomer about peers we know.
                let hello = Message::Hello {
                    node_id: net.node_id,
                    version: version.max(PROTOCOL_VERSION),
                    listen_port: net.listen_port,
                    known: net.peers.known(),
                };
                let _ = writer.write_all(encode_line(&hello).as_bytes());
                // Follow up with our own status.
                let hb = Message::Heartbeat { node_id: net.node_id, report: net.report() };
                let _ = writer.write_all(encode_line(&hb).as_bytes());
                // Exponential spread: dial peers we don't know yet.
                for peer in known {
                    if peer != net.node_id && !net.peers.knows(&peer) {
                        spawn_dial(peer, Arc::clone(net));
                    }
                }
            }
            Message::Heartbeat { node_id, report } => {
                if node_id == net.node_id {
                    continue; // collector-is-self: do not create a self peer entry
                }
                net.peers.touch(node_id);
                let _ = report; // peers feed the console via state files
            }
        }
    }
}

/// Dial one peer, greet it, send a heartbeat. Runs on its own thread.
pub(crate) fn spawn_dial(peer: NodeId, net: Arc<NodeNet>) {
    // Endpoint registry resolution: only dial peers whose address we know
    // (learned from incoming connections or UDP discovery).
    let addr = match net.peers.addr(&peer) {
        Some(a) => a.to_string(),
        None => return,
    };
    thread::spawn(move || {
        for attempt in 0..3 {
            match TcpStream::connect(&addr) {
                Ok(stream) => {
                    let mut writer = stream;
                    let hello = Message::Hello {
                        node_id: net.node_id,
                        version: PROTOCOL_VERSION,
                        listen_port: net.listen_port,
                        known: vec![peer],
                    };
                    if writer
                        .write_all(encode_line(&hello).as_bytes())
                        .and_then(|_| writer.flush())
                        .is_ok()
                    {
                        net.peers.touch(peer);
                        let hb = Message::Heartbeat { node_id: net.node_id, report: net.report() };
                        let _ = writer.write_all(encode_line(&hb).as_bytes());
                        return;
                    }
                }
                Err(_) if attempt < 2 => thread::sleep(Duration::from_millis(500)),
                Err(_) => return,
            }
        }
    });
}

/// Dial a raw seed address (`host:port`) directly — no node id needed up front.
/// The peer's Hello reply teaches us its identity; the connection then stays
/// open so heartbeat-style reports can flow over it.
pub fn spawn_dial_addr(addr: SocketAddr, net: Arc<NodeNet>) {
    thread::spawn(move || {
        for attempt in 0..3 {
            let Ok(stream) = TcpStream::connect(addr) else {
                if attempt < 2 {
                    thread::sleep(Duration::from_millis(500));
                    continue;
                }
                return;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let mut writer = stream.try_clone().expect("clone stream");
            let hello = Message::Hello {
                node_id: net.node_id,
                version: PROTOCOL_VERSION,
                listen_port: net.listen_port,
                known: vec![],
            };
            if writer
                .write_all(encode_line(&hello).as_bytes())
                .and_then(|_| writer.flush())
                .is_ok()
            {
                if let Some(Ok(line)) = BufReader::new(stream).lines().next() {
                    if let Some(Message::Hello { node_id, .. }) = decode_line(line.trim()) {
                        net.peers.touch_addr(node_id, Some(addr));
                        let hb = Message::Heartbeat { node_id: net.node_id, report: net.report() };
                        let _ = writer.write_all(encode_line(&hb).as_bytes());
                    }
                }
                return;
            }
        }
    });
}

/// Dial every configured seed peer once at startup (bootstrap for nodes that
/// cannot rely on UDP discovery, e.g. several nodes on one host).
pub fn run_seeds(net: Arc<NodeNet>, seeds: Vec<String>) {
    for seed in &seeds {
        match seed.to_socket_addrs() {
            Ok(addrs) => {
                for addr in addrs {
                    spawn_dial_addr(addr, Arc::clone(&net));
                }
            }
            Err(e) => eprintln!("[hostsvc] seed {seed}: {e}"),
        }
    }
}

// ---------------------------------------------------------------- Gossip

/// Gossip refresh loop. Every `interval_secs` the node re-greets every live
/// peer with its full peer list and absorbs the peer's list in return.
/// This keeps the topology fresh after restarts/moves/joins elsewhere,
/// re-warms connections that went idle, and re-dials anyone the peer
/// introduced that we don't know yet — cheap self-healing on top of the
/// one-shot dials done on first contact.
pub fn run_gossip(net: Arc<NodeNet>, interval_secs: u64) {
    thread::Builder::new()
        .name("hostsvc-gossip".into())
        .spawn(move || {
            loop {
                thread::sleep(Duration::from_secs(interval_secs.max(15)));
                let known = net.peers.known();
                for (peer_id, maybe_addr) in net.peers.snapshot() {
                    if peer_id == net.node_id {
                        continue;
                    }
                    let Some(addr) = maybe_addr else { continue };
                    let hello = Message::Hello {
                        node_id: net.node_id,
                        version: PROTOCOL_VERSION,
                        listen_port: net.listen_port,
                        known: known.clone(),
                    };
                    let Ok(stream) = TcpStream::connect(addr) else { continue };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let mut writer = stream.try_clone().expect("clone stream");
                    if writer
                        .write_all(encode_line(&hello).as_bytes())
                        .and_then(|_| writer.flush())
                        .is_ok()
                    {
                        // The peer answers with its own Hello: refresh last-seen,
                        // adopt any peer it knows that we don't.
                        if let Some(Ok(line)) = BufReader::new(stream).lines().next() {
                            if let Some(Message::Hello { node_id, known: theirs, .. }) =
                                decode_line(line.trim())
                            {
                                net.peers.touch_addr(node_id, Some(addr));
                                for extra in theirs {
                                    if extra != net.node_id && !net.peers.knows(&extra) {
                                        spawn_dial(extra, Arc::clone(&net));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        })
        .expect("spawn gossip");
}

// ---------------------------------------------------------------- UDP discovery

/// Parse one announcement line: `HSVC|<node-id-hex>|<tcp-port>`.
fn parse_announce(text: &str) -> Option<(NodeId, u16)> {
    let mut parts = text.split('|');
    if parts.next()? != "HSVC" {
        return None;
    }
    let id = NodeId::from_str(parts.next()?).ok()?;
    let port = parts.next()?.parse::<u16>().ok()?;
    Some((id, port))
}

/// Spawn the UDP broadcast discovery threads. Zero-config LAN discovery:
/// every node announces `HSVC|<id>|<port>` every [`DISCOVERY_ANNOUNCE_SECS`],
/// so nodes find each other without a collector or DNS. `discovery_port == 0`
/// disables it.
pub fn run_discovery(net: Arc<NodeNet>, discovery_port: u16, listen_port: u16) {
    if discovery_port == 0 {
        return;
    }
    // Announcement loop.
    let tx_net = Arc::clone(&net);
    thread::Builder::new()
        .name("hostsvc-disc-tx".into())
        .spawn(move || {
            let socket = match UdpSocket::bind("0.0.0.0:0") {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("[hostsvc] discovery bind failed: {e}");
                    return;
                }
            };
            let _ = socket.set_broadcast(true);
            let payload = format!("HSVC|{}|{}", tx_net.node_id.to_hex(), listen_port);
            loop {
                let _ = socket.send_to(payload.as_bytes(), ("255.255.255.255", discovery_port));
                thread::sleep(Duration::from_secs(DISCOVERY_ANNOUNCE_SECS));
            }
        })
        .expect("spawn discovery-tx");

    // Listener loop: learn peers from their announcements, then dial them.
    thread::Builder::new()
        .name("hostsvc-disc-rx".into())
        .spawn(move || {
            let socket = match UdpSocket::bind(("0.0.0.0", discovery_port)) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("[hostsvc] discovery listen {discovery_port} failed: {e}");
                    return;
                }
            };
            let _ = socket.set_broadcast(true);
            let mut buf = [0u8; 256];
            loop {
                let (n, from) = match socket.recv_from(&mut buf) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let text = String::from_utf8_lossy(&buf[..n]);
                let Some((id, port)) = parse_announce(text.trim()) else {
                    continue;
                };
                if id == net.node_id {
                    continue; // our own broadcast echo
                }
                let dial = SocketAddr::new(from.ip(), port);
                let known = net.peers.addr(&id) == Some(dial);
                net.peers.touch_addr(id, Some(dial));
                if !known {
                    // New or changed endpoint: dial it so the join is immediate.
                    spawn_dial(id, Arc::clone(&net));
                }
            }
        })
        .expect("spawn discovery-rx");
}

// ---------------------------------------------------------------- Collector

/// Heartbeat loop toward the collector: connect, greet, then send a heartbeat
/// every `heartbeat_secs`. Reconnects with backoff on failure.
pub fn run_collector_heartbeat(net: Arc<NodeNet>, collector: String, heartbeat_secs: u64) {
    thread::Builder::new()
        .name("hostsvc-heartbeat".into())
        .spawn(move || {
            let mut backoff = Duration::from_secs(heartbeat_secs.max(5));
            loop {
                let Ok(addrs) = collector.to_socket_addrs() else {
                    thread::sleep(backoff);
                    continue;
                };
                let mut connected = false;
                for addr in addrs {
                    match TcpStream::connect(addr) {
                        Ok(mut stream) => {
                            let hello = Message::Hello {
                                node_id: net.node_id,
                                version: PROTOCOL_VERSION,
                                listen_port: net.listen_port,
                                known: vec![],
                            };
                            let hb = Message::Heartbeat { node_id: net.node_id, report: net.report() };
                            if stream
                                .write_all(encode_line(&hello).as_bytes())
                                .and_then(|_| stream.write_all(encode_line(&hb).as_bytes()))
                                .and_then(|_| stream.flush())
                                .is_ok()
                            {
                                connected = true;
                                break;
                            }
                        }
                        Err(_) => continue,
                    }
                }
                if connected {
                    backoff = Duration::from_secs(heartbeat_secs.max(5));
                    // Keep the connection briefly alive, then re-greet next cycle.
                    thread::sleep(Duration::from_secs(heartbeat_secs.max(5)));
                } else {
                    thread::sleep(backoff);
                    backoff = (backoff * 2).min(Duration::from_secs(300));
                }
            }
        })
        .expect("spawn heartbeat");
}

