//! `pytest-randomly` seed resolution (CLI/config spec, `last`, fresh random seed) and
//! `pytest-random-order` option resolution.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cache::CacheStore;
use crate::cli::Cli;
use crate::config::KytoConfig;

/// `--random-order-bucket` choices, in the plugin's order.
const RANDOM_ORDER_BUCKETS: &[&str] = &[
    "global",
    "package",
    "module",
    "class",
    "parent",
    "grandparent",
    "none",
];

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

/// Resolve `pytest-random-order` options in place. When on, fill in the plugin defaults: bucket
/// `module` and a fresh seed in `1..=1_000_000` (`random.randint(1, 1000000)`). When off or
/// disabled with `-p no:random_order`, clear them so later code sees one state.
pub(super) fn resolve_random_order(cli: &mut Cli, disabled: bool) -> Result<(), String> {
    if disabled || !cli.random_order_enabled() {
        cli.random_order = false;
        cli.random_order_bucket = None;
        cli.random_order_seed = None;
        return Ok(());
    }
    if let Some(bucket) = cli.random_order_bucket.as_deref()
        && !RANDOM_ORDER_BUCKETS.contains(&bucket)
    {
        return Err(format!(
            "argument --random-order-bucket: invalid choice: {bucket:?} (choose from {})",
            RANDOM_ORDER_BUCKETS.join(", ")
        ));
    }
    cli.random_order = true;
    cli.random_order_bucket
        .get_or_insert_with(|| "module".to_string());
    cli.random_order_seed
        .get_or_insert_with(|| (generate_random_seed() % 1_000_000 + 1).to_string());
    Ok(())
}

/// `pytest_report_header` lines of `pytest-random-order`: bucket and seed when on, else the
/// "NOT enabled" hint when the plugin is installed.
pub(super) fn random_order_header(cli: &Cli, plugin_installed: bool) -> Vec<String> {
    match (&cli.random_order_bucket, &cli.random_order_seed) {
        (Some(bucket), Some(seed)) if cli.random_order => vec![
            format!("Using --random-order-bucket={bucket}"),
            format!("Using --random-order-seed={seed}"),
        ],
        _ if plugin_installed => vec![
            "Test order randomisation NOT enabled. Enable with --random-order or \
             --random-order-bucket=<bucket_type>"
                .to_string(),
        ],
        _ => Vec::new(),
    }
}
