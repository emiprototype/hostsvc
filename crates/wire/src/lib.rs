//! Shared types and wire format for hostsvc nodes.
//!
//! Wire format: newline-delimited JSON — one [`Message`] per line over TCP.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

/// Protocol version exchanged in `Hello` messages.
pub const PROTOCOL_VERSION: u32 = 1;

// ---------------------------------------------------------------- NodeId

/// 128-bit node identifier, hex-encoded on the wire.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub [u8; 16]);

impl NodeId {
    /// Generate a new id from OS-ish entropy (clock + hasher state).
    pub fn random() -> Self {
        use std::hash::BuildHasher;
        let hasher = std::collections::hash_map::RandomState::new();
        let mut seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        seed ^= hasher.hash_one(b"node-id-seed");
        seed ^= hasher.hash_one(&(std::process::id() as u64));
        let mut out = [0u8; 16];
        let mut h = seed;
        for b in out.iter_mut() {
            // splitmix64 step
            h = h.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = h;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            *b = (z >> 32) as u8;
        }
        NodeId(out)
    }

    pub fn to_hex(&self) -> String {
        let mut s = String::with_capacity(32);
        for b in &self.0 {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    /// First 8 hex chars — for compact display.
    pub fn short(&self) -> String {
        self.to_hex()[..8].to_string()
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeId({})", self.short())
    }
}

impl FromStr for NodeId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() != 32 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("bad node id: {s:?}"));
        }
        let mut out = [0u8; 16];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
                .map_err(|e| format!("{e} in {s:?}"))?;
        }
        Ok(NodeId(out))
    }
}

impl Serialize for NodeId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for NodeId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------- Config

/// Full daemon configuration (mirrors `config.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub wallet: WalletConfig,
    pub node: NodeConfig,
    pub mining: MiningConfig,
    pub network: NetworkConfig,
    pub paths: PathConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            wallet: WalletConfig::default(),
            node: NodeConfig::default(),
            mining: MiningConfig::default(),
            network: NetworkConfig::default(),
            paths: PathConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WalletConfig {
    /// Monero address that receives all mined funds.
    pub address: String,
    /// Optional view key (for the console to show balance later).
    pub view_key: String,
}

impl Default for WalletConfig {
    fn default() -> Self {
        Self {
            address: "PLACEHOLDER-xmr-address".to_string(),
            view_key: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeConfig {
    /// Human-friendly node name shown in reports.
    pub name: String,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            name: "node".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MiningConfig {
    /// Number of mining threads. Each thread owns its own RandomX VM (~2 GiB dataset).
    pub threads: usize,
    /// Assumed Monero network hash rate (H/s); used only to estimate XMR earned.
    pub assumed_network_hashrate: u64,
    /// Assumed per-block reward in XMR; used only for estimation.
    pub block_reward_xmr: f64,
    /// RandomX execution flags, applied to every mining thread.
    pub flags: MiningFlags,
}

impl Default for MiningConfig {
    fn default() -> Self {
        Self {
            threads: 1,
            assumed_network_hashrate: 3_000_000_000,
            block_reward_xmr: 0.6,
            flags: MiningFlags::default(),
        }
    }
}

/// RandomX execution flags for a mining thread.
///
/// Defaults from measurements on an AMD Ryzen 5 5600: JIT + HARD_AES +
/// FULL_MEM ≈ 350 H/s per thread, vs 21 H/s interpreter, 147 H/s soft AES,
/// 54 H/s without FULL_MEM.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MiningFlags {
    /// JIT-compiled program cache — ~17x faster than interpreter mode.
    pub jit: bool,
    /// Hardware AES (AES-NI) — ~2.4x faster than software AES.
    pub hard_aes: bool,
    /// Full dataset (2080 MiB per thread); much faster than cache-only.
    pub full_mem: bool,
    /// Large pages; needs the "Lock Pages in Memory" privilege.
    pub large_pages: bool,
    /// Reference Argon2 instead of AES-argron2 in the cache.
    pub argon2_ssd: bool,
}

impl Default for MiningFlags {
    fn default() -> Self {
        Self {
            jit: true,
            hard_aes: true,
            full_mem: true,
            large_pages: false,
            argon2_ssd: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    /// TCP port this node listens on for spread + heartbeats.
    pub listen_port: u16,
    /// UDP port for LAN discovery broadcasts. Set to 0 to disable.
    pub discovery_port: u16,
    /// HTTP status port (JSON + tiny HTML dashboard). Set to 0 to disable.
    pub http_port: u16,
    /// Collector ("hive") address `host:port` this node reports to. `None` = no collector.
    pub collector: Option<String>,
    /// Seconds between heartbeats to the collector.
    pub heartbeat_secs: u64,
    /// Explicit bootstrap peers `host:port` dialed on startup (useful when
    /// UDP discovery cannot work, e.g. several nodes on one host).
    pub seeds: Vec<String>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            listen_port: 41_235,
            discovery_port: 41_236,
            http_port: 41_237,
            collector: None,
            heartbeat_secs: 30,
            seeds: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PathConfig {
    /// Directory holding `node_id.txt` and per-node state files.
    pub state_dir: PathBuf,
}

impl Default for PathConfig {
    fn default() -> Self {
        Self {
            state_dir: PathBuf::from("state"),
        }
    }
}

// ---------------------------------------------------------------- Messages

/// One line on the wire: a greeting or a status report.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// Introduces a node and lists peers it already knows.
    /// `listen_port` carries the dial-back address (the TCP source port of an
    /// incoming connection is ephemeral and useless for dialing back).
    Hello {
        node_id: NodeId,
        version: u32,
        listen_port: u16,
        known: Vec<NodeId>,
    },
    /// Periodic status report (also sent immediately after `Hello`).
    Heartbeat { node_id: NodeId, report: NodeReport },
}

/// Status snapshot of a node, sent inside [`Message::Heartbeat`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeReport {
    pub node_id: NodeId,
    /// Node that first spread to this one, if known.
    pub parent: Option<NodeId>,
    pub uptime_secs: u64,
    pub total_hashes: u64,
    pub hashes_per_sec: u64,
}

/// Serialize one message + trailing newline.
pub fn encode_line(msg: &Message) -> String {
    let mut s = serde_json::to_string(msg).expect("Message always serializes");
    s.push('\n');
    s
}

/// Parse one wire line. Returns `None` on malformed input.
pub fn decode_line(line: &str) -> Option<Message> {
    serde_json::from_str(line).ok()
}

// ---------------------------------------------------------------- State file

/// Persisted state of one node, written by the daemon and read by the console.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeState {
    pub node_id: NodeId,
    pub name: String,
    pub parent: Option<NodeId>,
    pub protocol_version: u32,
    pub started_unix: u64,
    pub updated_unix: u64,
    pub uptime_secs: u64,
    pub total_hashes: u64,
    pub hashes_per_sec: u64,
    /// Estimated XMR mined so far (depends on `assumed_network_hashrate`).
    pub estimated_xmr: f64,
    pub known_peers: Vec<NodeId>,
}
