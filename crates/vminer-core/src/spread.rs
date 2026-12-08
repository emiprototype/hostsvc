//! Spread + heartbeat engine.
//!
//! Every node is an independent replication center:
//! - listens on `listen_port` for incoming `Hello`/`Heartbeat` lines;
//! - dials the collector (if configured) and heartbeats to it;
//! - on `Hello`, replies with its own `Hello` (listing known peers) so the
//!   newcomer learns the network, and dials any unknown peers itself —
//!   this is what makes spread exponential.

use crate::miner::MiningStats;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vminer_proto::{encode_line, decode_line, Message, NodeId, NodeReport, PROTOCOL_VERSION};

/// One observed peer.
#[derive(Debug)]
struct Peer {
    last_seen: Instant,
}

/// Shared peer table: node id -> last time we heard from it.
#[derive(Default)]
pub struct PeerTable {
    inner: Mutex<HashMap<NodeId, Peer>>,
}

impl PeerTable {
    fn touch(&self, id: NodeId) {
        let mut map = self.inner.lock().unwrap();
        map.insert(id, Peer { last_seen: Instant::now() });
    }

    pub fn known(&self) -> Vec<NodeId> {
        self.inner.lock().unwrap().keys().copied().collect()
    }

    pub fn knows(&self, id: &NodeId) -> bool {
        self.inner.lock().unwrap().contains_key(id)
    }
}

/// Everything a running node needs for network behaviour.
pub struct NodeNet {
    pub node_id: NodeId,
    pub parent: Arc<Mutex<Option<NodeId>>>,
    pub peers: Arc<PeerTable>,
    stats: Arc<MiningStats>,
    started_at: Instant,
}

impl NodeNet {
    pub fn new(node_id: NodeId, stats: Arc<MiningStats>) -> Arc<Self> {
        Arc::new(Self {
            node_id,
            parent: Arc::new(Mutex::new(None)),
            peers: Arc::new(PeerTable::default()),
            stats,
            started_at: Instant::now(),
        })
    }

    fn report(&self) -> NodeReport {
        let parent = self.parent.lock().unwrap();
        NodeReport {
            node_id: self.node_id,
            parent: parent.clone(),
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

/// Spawn the TCP listener thread. Returns the shared peer table so the state
/// writer can list known peers.
pub fn run_listener(net: Arc<NodeNet>, port: u16) -> Arc<PeerTable> {
    let peers = Arc::clone(&net.peers);
    thread::Builder::new()
        .name("vminer-listener".into())
        .spawn(move || {
            let addr = format!("0.0.0.0:{port}");
            let listener = match TcpListener::bind(&addr) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("[vminer] listen {addr} failed: {e}");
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
    let mut writer = stream.try_clone().expect("clone stream");
    let reader = BufReader::new(stream);

    for line in reader.lines().map_while(|r| r.ok()) {
        let Some(msg) = decode_line(line.trim()) else {
            continue;
        };
        match msg {
            Message::Hello { node_id, version, known } => {
                if node_id == net.node_id {
                    continue; // our own echo
                }
                net.peers.touch(node_id);
                // Tell the newcomer about peers we know.
                let hello = Message::Hello {
                    node_id: net.node_id,
                    version: version.max(PROTOCOL_VERSION),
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
                net.peers.touch(node_id);
                let _ = report; // M1: peers are recorded, reports feed the console via state files
            }
        }
    }
}

/// Dial one peer, greet it, send a heartbeat. Runs on its own thread.
fn spawn_dial(peer: NodeId, net: Arc<NodeNet>) {
    thread::spawn(move || {
        for attempt in 0..3 {
            let addr = match dial_addr(&peer) {
                Some(a) => a,
                None => return,
            };
            match TcpStream::connect(&addr) {
                Ok(stream) => {
                    let mut writer = stream;
                    let hello = Message::Hello {
                        node_id: net.node_id,
                        version: PROTOCOL_VERSION,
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

/// M1 convention: peers are discovered by their `known` lists; we dial them
/// on the same port we listen on. The peer id alone doesn't encode an
/// address, so dials target the collector-derived address space later
/// (USB/BLE/mDNS transports will fill this in). For now, `dial_addr` is a
/// hook: peers we've never seen get dialed via the listener's own port only
/// when a transport resolves them.
fn dial_addr(_peer: &NodeId) -> Option<String> {
    None
}

/// Heartbeat loop toward the collector: connect, greet, then send a heartbeat
/// every `heartbeat_secs`. Reconnects with backoff on failure.
pub fn run_collector_heartbeat(net: Arc<NodeNet>, collector: String, heartbeat_secs: u64) {
    thread::Builder::new()
        .name("vminer-heartbeat".into())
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

/// A tiny counter used by the daemon to expose "seen peers" count.
#[allow(dead_code)]
pub struct PeerCounter {
    counter: AtomicU64,
}

#[allow(dead_code)]
impl PeerCounter {
    pub fn new() -> Self {
        Self { counter: AtomicU64::new(0) }
    }
    pub fn set(&self, n: usize) {
        self.counter.store(n as u64, Ordering::Relaxed);
    }
    pub fn get(&self) -> u64 {
        self.counter.load(Ordering::Relaxed)
    }
}
