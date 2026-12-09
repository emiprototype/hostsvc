//! USB / serial-cable channel.
//!
//! A dedicated serial cable between two hosts is a first-class spread channel:
//! when two nodes are plugged together they exchange the same `Hello` /
//! `Heartbeat` lines as over TCP, so the exponential replication works on any
//! medium that carries a byte stream (cable, USB serial adapter, ...).
//!
//! Unlike TCP there is no address to dial — cable peers are discovered by
//! *opening every port we can see* and greeting the far end. The manager
//! thread rescans the port list for hot-plugged cables; each port gets a
//! dedicated worker thread that reads lines, records peers and heartbeats.
//!
//! Everything is best-effort: no cables at startup (or no serial support at
//! all) degrades gracefully to the other channels, exactly like BLE does.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serialport::{
    available_ports, DataBits, FlowControl, Parity, SerialPort, SerialPortType, StopBits,
};
use wire::{decode_line, encode_line, Message, NodeId, NodeReport, PROTOCOL_VERSION};

use crate::spread::NodeNet;

/// Serial line speed for the channel.
const BAUD: u32 = 115_200;
/// How often an open cable sends a heartbeat.
const HEARTBEAT_SECS: u64 = 15;
/// How often the port list is rescanned for hot-plugged cables.
const RESCAN_SECS: u64 = 15;
/// Peers silent for longer than this are pruned from the table.
const STALE_SECS: u64 = 900;
/// A blocked read returns after this, giving the heartbeat writer a turn.
const READ_POLL: Duration = Duration::from_secs(1);

/// A peer observed over the serial channel.
#[derive(Debug, Clone)]
pub struct SerialPeer {
    /// The peer's node id (learned from its `Hello`).
    pub node_id: NodeId,
    /// The port name the peer was heard on (e.g. `COM3`, `/dev/ttyACM0`).
    pub port: String,
    /// Unix seconds of the last observed byte.
    pub seen_unix: u64,
    /// Last parsed peer report, if any `Heartbeat` carried one.
    pub report: Option<NodeReport>,
}

/// Shared handle onto the serial peer table. Cloneable and thread-safe.
#[derive(Clone)]
pub struct SerialHandle {
    peers: Arc<Mutex<HashMap<NodeId, SerialPeer>>>,
}

impl SerialHandle {
    /// Snapshot of currently visible serial peers.
    pub fn peers(&self) -> Vec<SerialPeer> {
        self.peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }
}

/// Start the serial manager thread. Returns `None` only when the manager
/// thread itself could not be spawned; an empty cable list is fine — the
/// manager keeps rescanning for hot-plugged cables.
pub fn start(net: Arc<NodeNet>, node_name: String) -> Option<SerialHandle> {
    let peers: Arc<Mutex<HashMap<NodeId, SerialPeer>>> = Arc::new(Mutex::new(HashMap::new()));
    let handle = SerialHandle {
        peers: Arc::clone(&peers),
    };

    let spawned = thread::Builder::new()
        .name("hostsvc-usb".into())
        .spawn(move || {
            eprintln!("[hostsvc] usb: cable watcher started as {node_name}");
            manager_loop(net, peers);
        });

    match spawned {
        Ok(_) => Some(handle),
        Err(e) => {
            eprintln!("[hostsvc] usb: spawn: {e}");
            None
        }
    }
}

/// Manager loop: watch for hot-plugged cables, drop finished workers and
/// prune peers that went silent. Runs on the `hostsvc-usb` thread forever.
fn manager_loop(net: Arc<NodeNet>, peers: Arc<Mutex<HashMap<NodeId, SerialPeer>>>) {
    let mut workers: HashMap<String, JoinHandle<()>> = HashMap::new();

    loop {
        match available_ports() {
            Ok(ports) => {
                for info in ports {
                    if workers.contains_key(&info.port_name) {
                        continue;
                    }
                    // Log the physical identity when the port is a real USB
                    // device; plain serial ports (BT SPP, virtual) say n/a.
                    let ident = match &info.port_type {
                        SerialPortType::UsbPort(u) => format!(
                            "{:04x}:{:04x} serial {:?}",
                            u.vid,
                            u.pid,
                            u.serial_number.as_deref().unwrap_or("n/a"),
                        ),
                        SerialPortType::Unknown => "unknown type".to_string(),
                        _ => "builtin serial".to_string(),
                    };
                    eprintln!(
                        "[hostsvc] usb: opening {} ({ident})",
                        info.port_name
                    );
                    let worker_net = Arc::clone(&net);
                    let worker_peers = Arc::clone(&peers);
                    let port_name = info.port_name.clone();
                    let spawned = thread::Builder::new()
                        .name(format!("hostsvc-usb-{}", info.port_name))
                        .spawn(move || port_worker(worker_net, port_name, worker_peers));
                    match spawned {
                        Ok(h) => {
                            workers.insert(info.port_name, h);
                        }
                        Err(e) => eprintln!(
                            "[hostsvc] usb: spawn {} worker: {e}",
                            info.port_name
                        ),
                    }
                }
            }
            Err(e) => eprintln!("[hostsvc] usb: port enumeration: {e}"),
        }

        // A worker finished (cable unplugged): forget the handle so a later
        // re-plug opens the port again. The worker removed its peer entry
        // before exiting; prune stale entries as a safety net.
        workers.retain(|_, h| !h.is_finished());
        let cutoff = crate::spread::now_unix().saturating_sub(STALE_SECS);
        peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, p| p.seen_unix >= cutoff);

        thread::sleep(Duration::from_secs(RESCAN_SECS));
    }
}

/// One open cable: greet the far end, read its lines, heartbeat periodically.
/// Exits on EOF / read error (cable unplugged) and removes the peer entry on
/// the way out, so the manager can re-open the port after a re-plug.
fn port_worker(net: Arc<NodeNet>, port_name: String, peers: Arc<Mutex<HashMap<NodeId, SerialPeer>>>) {
    let mut port = match serialport::new(&port_name, BAUD)
        .data_bits(DataBits::Eight)
        .flow_control(FlowControl::None)
        .parity(Parity::None)
        .stop_bits(StopBits::One)
        .timeout(READ_POLL)
        .open()
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[hostsvc] usb: open {port_name}: {e}");
            return;
        }
    };

    // Greet the far end exactly like the TCP listener does, then follow up
    // with our own status so the peer table fills immediately.
    let hello = Message::Hello {
        node_id: net.node_id,
        version: PROTOCOL_VERSION,
        listen_port: net.listen_port,
        known: net.peers.known(),
    };
    write_msg(&mut *port, &hello);
    let hb = Message::Heartbeat {
        node_id: net.node_id,
        report: net.report(),
    };
    write_msg(&mut *port, &hb);
    eprintln!("[hostsvc] usb: {port_name} opened, hello sent");

    // Clone the port handle so reads and writes use separate OS handles.
    let mut reader = BufReader::new(match port.try_clone() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[hostsvc] usb: {port_name}: clone: {e}");
            return;
        }
    });

    let mut last_heartbeat = Instant::now();
    let mut buf = String::new();

    loop {
        match reader.read_line(&mut buf) {
            Ok(0) => {
                // EOF: cable unplugged.
                eprintln!("[hostsvc] usb: {port_name}: cable gone (EOF)");
                break;
            }
            Ok(_) => {
                let trimmed = buf.trim_end().to_string();
                buf.clear();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(msg) = decode_line(&trimmed) {
                    handle_msg(msg, &port_name, &net, &peers);
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut => {
                // Poll timeout: drop a partial line, maybe send a heartbeat.
                buf.clear();
                if last_heartbeat.elapsed() >= Duration::from_secs(HEARTBEAT_SECS) {
                    let hb = Message::Heartbeat {
                        node_id: net.node_id,
                        report: net.report(),
                    };
                    write_msg(&mut *port, &hb);
                    last_heartbeat = Instant::now();
                }
            }
            Err(e) => {
                eprintln!("[hostsvc] usb: {port_name}: read: {e}");
                break;
            }
        }
    }

    // Cable closed: drop our entry from both tables so the re-plug starts
    // fresh (and `peers()` stops showing the vanished cable).
    let gone = net.peers.known()
        .into_iter()
        .filter(|id| {
            peers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(id)
                .is_some_and(|p| p.port == port_name)
        })
        .collect::<Vec<_>>();
    for id in gone {
        peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        net.peers.remove(&id);
    }
    eprintln!("[hostsvc] usb: {port_name}: worker exited");
}

/// Handle one decoded wire line from a cable peer.
fn handle_msg(
    msg: Message,
    port_name: &str,
    net: &Arc<NodeNet>,
    peers: &Arc<Mutex<HashMap<NodeId, SerialPeer>>>,
) {
    match msg {
        Message::Hello {
            node_id,
            version,
            listen_port,
            known,
        } => {
            if node_id == net.node_id {
                return; // our own hello echoed back (cable loop)
            }
            eprintln!(
                "[hostsvc] usb: {port_name}: hello from {node_id} (proto {version}, port {listen_port}, knows {})",
                known.len()
            );
            net.peers.touch(node_id);
            let mut table = peers.lock().unwrap_or_else(|e| e.into_inner());
            table.insert(
                node_id,
                SerialPeer {
                    node_id,
                    port: port_name.to_string(),
                    seen_unix: crate::spread::now_unix(),
                    report: None,
                },
            );
            // Exponential spread on the cable too: greet unknown peers we
            // just learned about (they may be reachable over TCP).
            for peer in known {
                if peer != net.node_id && !net.peers.knows(&peer) {
                    crate::spread::spawn_dial(peer, Arc::clone(net));
                }
            }
        }
        Message::Heartbeat { node_id, report } => {
            if node_id == net.node_id {
                return;
            }
            net.peers.touch(node_id);
            let mut table = peers.lock().unwrap_or_else(|e| e.into_inner());
            match table.get_mut(&node_id) {
                Some(p) => {
                    p.seen_unix = crate::spread::now_unix();
                    p.report = Some(report);
                }
                None => {
                    table.insert(
                        node_id,
                        SerialPeer {
                            node_id,
                            port: port_name.to_string(),
                            seen_unix: crate::spread::now_unix(),
                            report: Some(report),
                        },
                    );
                }
            };
        }
    }
}

/// Write one message line to the port. `encode_line` already appends `\n`.
fn write_msg(port: &mut dyn SerialPort, msg: &Message) {
    let _ = port.write_all(encode_line(msg).as_bytes());
    let _ = port.flush();
}
