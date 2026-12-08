//! BLE transport layer (feature `ble`).
//!
//! Every btleplug backend is Central-only — the Windows WinRT stack has no
//! advertising API — so a node *scans* for peripherals whose local name ends
//! with `_hostsvc`, connects to them as a GATT client, reads the peer's state
//! JSON from vendor characteristic `0xFF01` and subscribes to value
//! notifications.
//!
//! The scan runs on a dedicated thread ("hostsvc-ble") with its own
//! current-thread tokio runtime: btleplug's async machinery stays off the
//! mining thread, keeping the mining thread count at 1. If no adapter is
//! present, or WinRT fails, the thread logs and exits — BLE is a
//! best-effort channel alongside TCP, UDP, HTTP and seeds.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use btleplug::api::{
    Central, CentralEvent, CharPropFlags, Manager as _, Peripheral as _, ScanFilter,
};
use btleplug::platform::{Adapter, Manager, PeripheralId};
use futures_util::stream::StreamExt;
use uuid::Uuid;

/// Vendor characteristic carrying the node state JSON: the 16-bit short UUID
/// `0xFF01` expanded with the Bluetooth base UUID into its 128-bit form.
const STATE_CHAR_UUID: Uuid = Uuid::from_u128(0x0000ff01_0000_1000_8000_00805f9b34fb);

/// Local-name suffix marking a peripheral as one of our nodes.
const NAME_SUFFIX: &str = "_hostsvc";

/// Timeouts for connecting to and discovering services of a peer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(10);

/// How often connected peers are re-read, in case a notification was missed.
const REFRESH_SECS: u64 = 5;

/// A peer observed over BLE.
#[derive(Debug, Clone)]
pub struct BlePeer {
    /// Peripheral identifier (BLE address on Windows/Linux).
    pub id: String,
    /// Advertised local name, if any.
    pub name: Option<String>,
    /// Latest state JSON read from the vendor characteristic.
    pub state_json: Option<String>,
    /// UNIX seconds of the last successful read or notification.
    pub seen_unix: u64,
}

/// Shared handle onto the BLE peer table. Cloneable and thread-safe.
#[derive(Clone)]
pub struct BleHandle {
    peers: Arc<Mutex<HashMap<String, BlePeer>>>,
}

impl BleHandle {
    /// Snapshot of all BLE peers seen so far.
    pub fn peers(&self) -> Vec<BlePeer> {
        self.peers
            .lock()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }
}

/// Start the BLE transport. Spawns one thread running a current-thread tokio
/// runtime and returns immediately. Startup failures (no adapter, WinRT
/// error, spawn error) are logged and degrade to the other channels.
pub fn start(node_name: String) -> BleHandle {
    let peers = Arc::new(Mutex::new(HashMap::new()));
    let handle = BleHandle {
        peers: Arc::clone(&peers),
    };
    // Peripheral ids already handled, so repeated DeviceDiscovered events
    // for the same device do not reconnect in a loop.
    let known = Arc::new(Mutex::new(HashSet::new()));

    let spawned = thread::Builder::new()
        .name("hostsvc-ble".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("[hostsvc] ble: runtime: {e}");
                    return;
                }
            };
            if let Err(e) = rt.block_on(scan_loop(node_name, peers, known)) {
                eprintln!("[hostsvc] ble: {e}");
            }
        });
    if let Err(e) = spawned {
        eprintln!("[hostsvc] ble: spawn: {e}");
    }
    handle
}

/// Main scan loop: list adapters, start scanning, then react to Central
/// events while periodically re-reading connected peers.
async fn scan_loop(
    node_name: String,
    peers: Arc<Mutex<HashMap<String, BlePeer>>>,
    known: Arc<Mutex<HashSet<String>>>,
) -> Result<(), String> {
    let manager = Manager::new()
        .await
        .map_err(|e| format!("manager: {e}"))?;
    let adapters = manager
        .adapters()
        .await
        .map_err(|e| format!("adapters: {e}"))?;
    let adapter = adapters
        .into_iter()
        .next()
        .ok_or_else(|| "no bluetooth adapter".to_string())?;

    eprintln!("[hostsvc] ble: scanning as {node_name}");
    adapter
        .start_scan(ScanFilter::default())
        .await
        .map_err(|e| format!("start_scan: {e}"))?;

    let mut events = adapter
        .events()
        .await
        .map_err(|e| format!("events: {e}"))?;
    let mut refresh = tokio::time::interval(Duration::from_secs(REFRESH_SECS));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            maybe_event = events.next() => {
                match maybe_event {
                    Some(CentralEvent::DeviceDiscovered(id)) => {
                        handle_discovered(&adapter, &id, &peers, &known).await;
                    }
                    Some(CentralEvent::DeviceConnected(id)) => {
                        eprintln!("[hostsvc] ble: connected to {id}");
                    }
                    Some(CentralEvent::DeviceDisconnected(id)) => {
                        eprintln!("[hostsvc] ble: disconnected {id}");
                    }
                    Some(CentralEvent::StateUpdate(state)) => {
                        eprintln!("[hostsvc] ble: adapter state {state:?}");
                    }
                    Some(_) => {}
                    // The events stream ended; nothing left to react to.
                    None => break,
                }
            }
            _ = refresh.tick() => {
                refresh_connected(&adapter, &peers).await;
            }
        }
    }
    Ok(())
}

/// Handle one DeviceDiscovered event: verify the name suffix, connect, read
/// the state characteristic, subscribe to notifications and record the peer.
async fn handle_discovered(
    adapter: &Adapter,
    id: &PeripheralId,
    peers: &Arc<Mutex<HashMap<String, BlePeer>>>,
    known: &Arc<Mutex<HashSet<String>>>,
) {
    let key = id.to_string();
    {
        let mut seen = known.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.insert(key.clone()) {
            return; // already handled this peripheral
        }
    }

    let peripheral = match adapter.peripheral(id).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[hostsvc] ble: {id}: lookup: {e}");
            return;
        }
    };

    // Only nodes advertise the `_hostsvc` name suffix; everything else
    // (headsets, phones, ...) is ignored.
    let name = match peripheral.properties().await {
        Ok(Some(props)) => props.local_name,
        Ok(None) => None,
        Err(e) => {
            eprintln!("[hostsvc] ble: {id}: properties: {e}");
            None
        }
    };
    if !name.as_deref().is_some_and(|n| n.ends_with(NAME_SUFFIX)) {
        return;
    }
    eprintln!("[hostsvc] ble: node peripheral {id} ({name:?}), connecting");

    if let Err(e) = peripheral.connect_with_timeout(CONNECT_TIMEOUT).await {
        eprintln!("[hostsvc] ble: {id}: connect: {e}");
        return;
    }
    if let Err(e) = peripheral
        .discover_services_with_timeout(DISCOVER_TIMEOUT)
        .await
    {
        eprintln!("[hostsvc] ble: {id}: discover_services: {e}");
        return;
    }

    // Find the vendor state characteristic among all discovered services.
    let state_char = peripheral
        .services()
        .into_iter()
        .flat_map(|service| service.characteristics)
        .find(|c| c.uuid == STATE_CHAR_UUID);

    let state_json = match &state_char {
        Some(c) if c.properties.contains(CharPropFlags::READ) => {
            match peripheral.read(c).await {
                Ok(bytes) => String::from_utf8(bytes).ok(),
                Err(e) => {
                    eprintln!("[hostsvc] ble: {id}: read: {e}");
                    None
                }
            }
        }
        _ => None,
    };

    // Subscribe to notifications when supported; the consumer task lives on
    // this node's runtime and keeps the peer table fresh.
    if let Some(_c) = state_char.filter(|c| c.properties.contains(CharPropFlags::NOTIFY)) {
        let task_peers = Arc::clone(peers);
        let task_key = key.clone();
        tokio::spawn(async move {
            match peripheral.notifications().await {
                Ok(mut stream) => {
                    while let Some(note) = stream.next().await {
                        if let Ok(json) = String::from_utf8(note.value) {
                            let mut table = task_peers.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(peer) = table.get_mut(&task_key) {
                                peer.state_json = Some(json);
                                peer.seen_unix = now_unix();
                            }
                        }
                    }
                }
                Err(e) => eprintln!("[hostsvc] ble: {task_key}: subscribe: {e}"),
            }
        });
    }

    let peer = BlePeer {
        id: key,
        name,
        state_json,
        seen_unix: now_unix(),
    };
    eprintln!("[hostsvc] ble: peer recorded {}", peer.id);
    peers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(peer.id.clone(), peer);
}

/// Re-read the state characteristic of every connected peer (belt and braces
/// against missed notifications).
async fn refresh_connected(adapter: &Adapter, peers: &Arc<Mutex<HashMap<String, BlePeer>>>) {
    let peripherals = match adapter.peripherals().await {
        Ok(list) => list,
        Err(_) => return,
    };
    for peripheral in peripherals {
        if !peripheral.is_connected().await.unwrap_or(false) {
            continue;
        }
        let state_char = peripheral
            .services()
            .into_iter()
            .flat_map(|service| service.characteristics)
            .find(|c| c.uuid == STATE_CHAR_UUID);
        let Some(c) = state_char.filter(|c| c.properties.contains(CharPropFlags::READ)) else {
            continue;
        };
        let Ok(bytes) = peripheral.read(&c).await else {
            continue;
        };
        let Ok(json) = String::from_utf8(bytes) else {
            continue;
        };
        let key = peripheral.id().to_string();
        let mut table = peers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(peer) = table.get_mut(&key) {
            peer.state_json = Some(json);
            peer.seen_unix = now_unix();
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}