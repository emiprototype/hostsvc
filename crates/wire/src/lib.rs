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
        seed ^= hasher.hash_one(std::process::id() as u64);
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
#[derive(Default)]
pub struct Config {
    pub wallet: WalletConfig,
    pub node: NodeConfig,
    pub mining: MiningConfig,
    pub network: NetworkConfig,
    pub paths: PathConfig,
    pub push: PushConfig,
    pub stick: StickConfig,
    pub update: UpdateConfig,
}

/// The "plug it in and walk away" watcher (`engine::stick`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StickConfig {
    /// Master switch. When false the watcher thread never starts.
    pub enabled: bool,
    /// Seconds between removable-drive polls. A stick must stay in the port
    /// at least this long to be seen; 2 s catches even a quick unplug.
    pub poll_secs: u64,
}

impl Default for StickConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            poll_secs: 2,
        }
    }
}

/// The GitHub releases self-update channel (`engine::update`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    /// Master switch. When false the daemon never talks to GitHub.
    pub enabled: bool,
    /// `owner/repo` whose latest release is checked.
    pub repo: String,
    /// Seconds between release checks. The first check happens shortly after
    /// startup so a fresh node verifies itself once, then settles down.
    pub check_secs: u64,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            repo: "emiprototype/hostsvc".to_string(),
            check_secs: 1800,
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
    /// Id of the node that pushed this one, if any. Written by the parent
    /// during `install_child`; lets the topology dashboard draw the tree.
    pub parent: Option<NodeId>,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            name: "node".to_string(),
            parent: None,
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

// ---------------------------------------------------------------- Push

/// Push mode: actively hunt for uninfected neighbours and copy ourselves there.
///
/// Enabled per node via `[push] enabled = true`. One button → avalanche:
/// every infected node keeps scanning its subnets and installing new copies.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PushConfig {
    /// Master switch. When false the push thread never starts.
    pub enabled: bool,
    /// Subnets to scan, `"192.168.178.0/24"` syntax. Empty = derive a single
    /// /24 from the primary interface's IPv4 address.
    pub subnets: Vec<String>,
    /// Seconds between scan cycles.
    pub scan_interval_secs: u64,
    /// TCP probe timeout per host, in milliseconds.
    pub probe_timeout_ms: u64,
    /// Maximum hosts pushed per cycle (bounds the work after a long sleep).
    pub max_per_cycle: usize,
    /// Seconds before a failed host is retried.
    pub retry_cooldown_secs: u64,
    /// Directory created on the child for exe + config. Empty = platform
    /// default: `C:\ProgramData\hostsvc` on Windows, `~/hostsvc` elsewhere.
    pub remote_dir: String,
    /// Login user for the remote launch (SSH on Unix, schtasks on Windows).
    /// Empty = current user.
    pub user: String,
    /// Password for `user`. Empty on Unix = key-based SSH auth (BatchMode).
    pub password: String,
}

impl Default for PushConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            subnets: Vec::new(),
            scan_interval_secs: 120,
            probe_timeout_ms: 250,
            max_per_cycle: 4,
            retry_cooldown_secs: 600,
            remote_dir: String::new(),
            user: String::new(),
            password: String::new(),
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

// ---------------------------------------------------------------- Tests

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_id() -> NodeId {
        NodeId([
            0xde, 0xad, 0xbe, 0xef, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a,
            0x0b, 0x0c,
        ])
    }

    #[test]
    fn node_id_hex_round_trip() {
        let id = sample_id();
        let hex = id.to_hex();
        assert_eq!(hex.len(), 32);
        assert_eq!(NodeId::from_str(&hex).unwrap(), id);
        assert_eq!(id.short(), hex[..8].to_string());
    }

    #[test]
    fn node_id_from_str_rejects_bad_input() {
        assert!(NodeId::from_str("").is_err());
        assert!(NodeId::from_str("abcd").is_err()); // too short
        assert!(NodeId::from_str(&"z".repeat(32)).is_err()); // not hex
        assert!(NodeId::from_str(&"g".repeat(32)).is_err()); // not hex
        // Uppercase hex is accepted (is_ascii_hexdigit covers A-F).
        let id = sample_id();
        assert_eq!(NodeId::from_str(&id.to_hex().to_uppercase()).unwrap(), id);
    }

    #[test]
    fn node_id_random_is_stable_distinct() {
        // Two random ids must differ with overwhelming probability.
        let a = NodeId::random();
        let b = NodeId::random();
        assert_ne!(a, b);
    }

    #[test]
    fn hello_line_round_trip() {
        let id = sample_id();
        let msg = Message::Hello {
            node_id: id,
            version: PROTOCOL_VERSION,
            listen_port: 41_235,
            known: vec![id],
        };
        let line = encode_line(&msg);
        assert!(line.ends_with('\n'));
        let back = decode_line(line.trim_end()).expect("decodes");
        match back {
            Message::Hello {
                node_id,
                version,
                listen_port,
                known,
            } => {
                assert_eq!(node_id, id);
                assert_eq!(version, PROTOCOL_VERSION);
                assert_eq!(listen_port, 41_235);
                assert_eq!(known, vec![id]);
            }
            other => panic!("expected Hello, got {other:?}"),
        }
    }

    #[test]
    fn heartbeat_line_round_trip() {
        let id = sample_id();
        let msg = Message::Heartbeat {
            node_id: id,
            report: NodeReport {
                node_id: id,
                parent: None,
                uptime_secs: 3600,
                total_hashes: 1_234_567,
                hashes_per_sec: 350,
            },
        };
        let line = encode_line(&msg);
        let back = decode_line(line.trim_end()).expect("decodes");
        match back {
            Message::Heartbeat { node_id, report } => {
                assert_eq!(node_id, id);
                assert_eq!(report.total_hashes, 1_234_567);
                assert_eq!(report.hashes_per_sec, 350);
                assert!(report.parent.is_none());
            }
            other => panic!("expected Heartbeat, got {other:?}"),
        }
    }

    #[test]
    fn decode_line_rejects_garbage() {
        assert!(decode_line("").is_none());
        assert!(decode_line("not json").is_none());
        assert!(decode_line(r#"{"type":"hello"}"#).is_none()); // unknown variant
        assert!(decode_line(r#"{"type":"heartbeat"}"#).is_none()); // missing fields
    }

    #[test]
    fn config_defaults_match_toml_values() {
        let cfg = Config::default();
        assert_eq!(cfg.mining.threads, 1);
        assert_eq!(cfg.network.listen_port, 41_235);
        assert_eq!(cfg.network.discovery_port, 41_236);
        assert_eq!(cfg.network.http_port, 41_237);
        assert_eq!(cfg.network.heartbeat_secs, 30);
        assert!(cfg.network.collector.is_none());
        assert!(cfg.network.seeds.is_empty());
        assert!(cfg.mining.flags.jit);
        assert!(cfg.mining.flags.hard_aes);
        assert!(cfg.mining.flags.full_mem);
        assert!(!cfg.mining.flags.large_pages);
        assert_eq!(cfg.paths.state_dir, PathBuf::from("state"));
    }

    #[test]
    fn node_id_serde_via_json() {
        // Wire uses serde_json for messages; ensure NodeId serializes as hex string.
        let id = sample_id();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, format!("\"{}\"", id.to_hex()));
        let back: NodeId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
    }
}
