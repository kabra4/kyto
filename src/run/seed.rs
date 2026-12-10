//! `pytest-randomly` seed resolution (CLI/config spec, `last`, fresh random seed).

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cache::CacheStore;
use crate::cli::Cli;
use crate::config::KytoConfig;

fn generate_random_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let rs = RandomState::new();
    let mut h = rs.build_hasher();
    h.write_u64(nanos);
    h.write_u32(std::process::id());
    // Use 32-bit unsigned range matching `pytest-randomly`
    h.finish() & 0xFFFF_FFFF
}

pub(super) fn resolve_randomly_seed(
    cli: &Cli,
    config: &KytoConfig,
    cache: &CacheStore,
) -> Option<u64> {
    let enabled = cli.randomly_enabled() || config.randomly || config.randomly_seed.is_some();
    if !enabled {
        return None;
    }
    let spec = cli
        .randomly_seed
        .as_deref()
        .or(config.randomly_seed.as_deref())
        .unwrap_or("default");

    let seed = match spec.trim() {
        "" | "default" => generate_random_seed(),
        "last" => cache
            .load_randomly_seed()
            .unwrap_or_else(generate_random_seed),
        other => {
            if let Ok(n) = other.parse::<u64>() {
                n
            } else if let Ok(n) = other.parse::<i64>() {
                n as u64
            } else {
                // Deterministic string seed hash
                let hash = blake3::hash(other.as_bytes());
                let bytes = hash.as_bytes();
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u64
            }
        }
    };
    let _ = cache.save_randomly_seed(seed);
    Some(seed)
}
