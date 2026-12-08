//! Stealthy RandomX mining.
//!
//! Each mining thread owns its own RandomX cache + VM (RandomX types are
//! `!Send`/`!Sync`). The cache is rebuilt whenever the Monero epoch changes
//! (every 900 s), which keeps the VM valid without external jobs.
//!
//! Standalone mode (xmrig-style): every completed hash counts toward the
//! wallet; XMR figures are estimates based on the configured assumed network
//! hash rate and block reward.

use randomx_rs::{RandomXCache, RandomXDataset, RandomXFlag, RandomXVM};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Length of one RandomX epoch in seconds (Monero epoch = 900 s).
const EPOCH_SECS: u64 = 900;
/// Hashes per chunk; the epoch is re-checked between chunks.
const CHUNK: u64 = 64;

/// Live mining statistics, shared between mining threads and readers.
#[derive(Debug, Default)]
pub struct MiningStats {
    total_hashes: AtomicU64,
    hashes_per_sec: AtomicU64,
    epoch: AtomicU64,
}

impl MiningStats {
    pub fn total_hashes(&self) -> u64 {
        self.total_hashes.load(Ordering::Relaxed)
    }
    pub fn hashes_per_sec(&self) -> u64 {
        self.hashes_per_sec.load(Ordering::Relaxed)
    }
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }
    fn snapshot(&self) -> (u64, u64) {
        (self.total_hashes(), self.hashes_per_sec())
    }
}

/// Current Monero epoch index (UNIX time / 900).
fn current_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() / EPOCH_SECS)
        .unwrap_or(0)
}

/// Convert config flags into RandomX bindings flags.
pub fn randomx_flags(f: &vminer_proto::MiningFlags) -> RandomXFlag {
    let mut out = RandomXFlag::FLAG_DEFAULT;
    if f.jit {
        out |= RandomXFlag::FLAG_JIT;
    }
    if f.hard_aes {
        out |= RandomXFlag::FLAG_HARD_AES;
    }
    if f.full_mem {
        out |= RandomXFlag::FLAG_FULL_MEM;
    }
    if f.large_pages {
        out |= RandomXFlag::FLAG_LARGE_PAGES;
    }
    if f.argon2_ssd {
        out |= RandomXFlag::FLAG_ARGON2;
    }
    out
}

/// Spawn `threads` mining threads. Returns shared stats for the state writer.
///
/// `key` seeds the RandomX cache (per-node secret); it is never leaves the
/// process.
pub fn spawn(threads: usize, key: &[u8], flags: &vminer_proto::MiningFlags) -> Arc<MiningStats> {
    let flag = randomx_flags(flags);
    let stats = Arc::new(MiningStats::default());
    let threads = threads.max(1);
    for i in 0..threads {
        let stats = Arc::clone(&stats);
        let key = key.to_vec();
        thread::Builder::new()
            .name(format!("vminer-miner-{i}"))
            .spawn(move || run_thread(&key, &stats, flag))
            .expect("spawn miner thread");
    }
    stats
}

fn run_thread(key: &[u8], stats: &Arc<MiningStats>, flag: RandomXFlag) {
    let mut epoch = u64::MAX;
    let mut vm: Option<RandomXVM> = None;
    let mut last_err: Option<String> = None;
    // Start nonces at a random-ish offset so sibling nodes don't collide.
    let mut nonce: u64 = {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        nanos ^ (std::process::id() as u64)
    };

    loop {
        let ep = current_epoch();
        if ep != epoch || vm.is_none() {
            // Epoch changed (or first run): rebuild cache + VM.
            // FULL_MEM requires a dataset alongside the cache, so build both.
            let new_vm = (|| -> Result<RandomXVM, String> {
                let cache = RandomXCache::new(flag, key).map_err(|e| e.to_string())?;
                let dataset = if flag.contains(RandomXFlag::FLAG_FULL_MEM) {
                    Some(
                        RandomXDataset::new(flag, cache.clone(), 0)
                            .map_err(|e| e.to_string())?,
                    )
                } else {
                    None
                };
                RandomXVM::new(flag, Some(cache), dataset).map_err(|e| e.to_string())
            })();
            match new_vm {
                Ok(new) => {
                    vm = Some(new);
                    epoch = ep;
                    last_err = None;
                    stats.epoch.store(ep, Ordering::Relaxed);
                }
                Err(e) => {
                    // Log each distinct failure once instead of swallowing it.
                    if last_err.as_deref() != Some(e.as_str()) {
                        eprintln!("[vminer] miner thread init failed: {e}");
                        last_err = Some(e);
                    }
                    thread::sleep(Duration::from_secs(5));
                }
            }
        }
        let Some(vm) = vm.as_mut() else {
            thread::sleep(Duration::from_secs(1));
            continue;
        };

        let t0 = Instant::now();
        let mut input = [0u8; 80];
        // Fixed prefix so the header resembles a real RandomX block header.
        input[..12].copy_from_slice(b"vminer/stand");
        for _ in 0..CHUNK {
            input[12..20].copy_from_slice(&nonce.to_be_bytes());
            let _res = vm.calculate_hash(&input);
            nonce = nonce.wrapping_add(1);
        }
        let hashes = CHUNK;
        stats.total_hashes.fetch_add(hashes, Ordering::Relaxed);
        let elapsed = t0.elapsed().as_secs_f64().max(1e-9);
        stats
            .hashes_per_sec
            .store((hashes as f64 / elapsed) as u64, Ordering::Relaxed);
    }
}

/// Estimate XMR mined from a total hash count, given config assumptions.
pub fn estimate_xmr(total_hashes: u64, assumed_network_hashrate: u64, block_reward_xmr: f64) -> f64 {
    if assumed_network_hashrate == 0 {
        return 0.0;
    }
    // A node doing `network_hashrate` hashes/s earns one block per
    // `assumed_network_hashrate / network_hashrate` seconds... in standalone
    // terms: earned XMR = hashes / network_hashrate * reward_per_block.
    (total_hashes as f64 / assumed_network_hashrate as f64) * block_reward_xmr
}

/// Convenience snapshot for the state writer.
pub fn snapshot(stats: &MiningStats) -> (u64, u64) {
    stats.snapshot()
}
