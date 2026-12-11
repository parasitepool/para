use {
    super::*,
    bitcoin::{WitnessProgram, WitnessVersion},
    std::{
        io::Write,
        time::{SystemTime, UNIX_EPOCH},
    },
};

pub const NORMAL_TICK_TOTAL_DIFF: u64 = 25_000_000;
pub const DUST_TICK_DIFF: u64 = 1;

const SLEEP_SLICE: Duration = Duration::from_millis(200);

const COPY_SQL: &str = "COPY shares (
    blockheight, workinfoid, clientid, enonce1, nonce2, nonce, ntime,
    diff, sdiff, hash, result, createby, workername, username, lnurl,
    address, agent
) FROM STDIN";

#[derive(Debug, Clone)]
pub struct FakeMineConfig {
    pub database_url: String,
    pub network: Network,
    pub miners: usize,
    pub dust_count: usize,
    pub interval: Duration,
    pub seed: u64,
    pub once: bool,
}

#[derive(Debug, Clone)]
pub struct Miner {
    pub username: String,
    pub lnurl: Option<String>,
    pub diff: u64,
    pub is_dust: bool,
}

pub fn build_roster(config: &FakeMineConfig) -> Result<Vec<Miner>> {
    if config.miners == 0 {
        bail!("miners must be at least 1");
    }
    if config.dust_count >= config.miners {
        bail!(
            "miners ({}) must exceed dust_count ({})",
            config.miners,
            config.dust_count
        );
    }

    let normal_count = config.miners - config.dust_count;
    let normal_diffs = distribute_diff(NORMAL_TICK_TOTAL_DIFF, normal_count);
    let mut roster = Vec::with_capacity(config.miners);

    for i in 0..config.dust_count {
        let username = synthetic_address(config.network, config.seed, i, true);
        roster.push(Miner {
            username,
            lnurl: Some(format!("dust-{i}@test.local")),
            diff: DUST_TICK_DIFF,
            is_dust: true,
        });
    }

    for (rank, diff) in normal_diffs.into_iter().enumerate() {
        let idx = config.dust_count + rank;
        let username = synthetic_address(config.network, config.seed, idx, idx.is_multiple_of(2));
        let lnurl = if rank == 0 {
            None
        } else {
            Some(format!("miner-{idx}@test.local"))
        };
        roster.push(Miner {
            username,
            lnurl,
            diff,
            is_dust: false,
        });
    }

    Ok(roster)
}

pub async fn run_loop(
    config: &FakeMineConfig,
    bitcoind: &Bitcoind,
    shutdown: &AtomicBool,
) -> Result {
    let roster = build_roster(config)?;

    eprintln!(
        "Fake-mining to {} every {:?}: {} miners ({} dust, network={})",
        config.database_url,
        config.interval,
        roster.len(),
        config.dust_count,
        config.network,
    );

    let mut tick_seq = 0u64;
    while !shutdown.load(Ordering::Relaxed) {
        tick_seq += 1;
        match run_tick(config, &roster, bitcoind, tick_seq).await {
            Ok((tip, height, inserted)) => {
                println!(
                    "tick #{tick_seq}: seeded {inserted} shares at height {height} (bitcoind tip {tip})"
                );
            }
            Err(err) => {
                if config.once {
                    return Err(err);
                }
                eprintln!("tick #{tick_seq} failed: {err:#}");
            }
        }

        if config.once {
            break;
        }

        let mut remaining = config.interval;
        while !remaining.is_zero() && !shutdown.load(Ordering::Relaxed) {
            let step = remaining.min(SLEEP_SLICE);
            sleep(step).await;
            remaining = remaining.saturating_sub(step);
        }
    }

    Ok(())
}

fn format_copy_rows(roster: &[Miner], blockheight: i32, tick_seq: u64, ts: u64) -> String {
    let mut out = String::with_capacity(roster.len() * 220);
    for (idx, miner) in roster.iter().enumerate() {
        let nonce_val = ts.wrapping_add(tick_seq.wrapping_mul(10_000) + idx as u64);
        let lnurl = miner.lnurl.as_deref().unwrap_or("\\N");
        let _ = std::fmt::Write::write_fmt(
            &mut out,
            format_args!(
                "{blockheight}\t{blockheight}\t{}\t00000001\t{nonce_val:016x}\t00000000\t00000000\t{}\t{}\t{nonce_val:064x}\tt\tharness\t{}.rig0\t{}\t{lnurl}\t127.0.0.1\tharness/0.0.1\n",
                idx + 1,
                miner.diff,
                miner.diff,
                miner.username,
                miner.username,
            ),
        );
    }
    out
}

fn copy_shares_to_postgres(database_url: &str, payload: &str) -> Result {
    let mut child = Command::new("psql")
        .arg(database_url)
        .args(["-v", "ON_ERROR_STOP=1", "-q", "-c", COPY_SQL])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| anyhow!("failed to spawn psql: {err}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload.as_bytes())?;
    }

    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("psql COPY shares failed: {}", stderr.trim());
    }

    Ok(())
}

async fn run_tick(
    config: &FakeMineConfig,
    roster: &[Miner],
    bitcoind: &Bitcoind,
    tick_seq: u64,
) -> Result<(i32, i32, usize)> {
    let tip = i32::try_from(bitcoind.client()?.get_block_count().await?)
        .map_err(|e| anyhow!("invalid block count: {e}"))?;
    let height = tip + 1;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let payload = format_copy_rows(roster, height, tick_seq, ts);
    let database_url = config.database_url.clone();

    tokio::task::spawn_blocking(move || copy_shares_to_postgres(&database_url, &payload))
        .await
        .map_err(|err| anyhow!("psql task failed: {err}"))??;

    Ok((tip, height, roster.len()))
}

fn synthetic_address(network: Network, seed: u64, index: usize, taproot: bool) -> String {
    let mut engine = sha256::Hash::engine();
    engine.input(&seed.to_le_bytes());
    engine.input(&(index as u64).to_le_bytes());
    let digest = sha256::Hash::from_engine(engine);

    let program = if taproot {
        WitnessProgram::new(WitnessVersion::V1, digest.as_byte_array()).unwrap()
    } else {
        WitnessProgram::new(WitnessVersion::V0, &digest.as_byte_array()[..20]).unwrap()
    };

    Address::from_witness_program(program, network).to_string()
}

fn distribute_diff(total: u64, count: usize) -> Vec<u64> {
    let raw_weights = (0..count)
        .map(|i| 1.0 / ((i + 1) as f64).sqrt())
        .collect::<Vec<_>>();
    let weight_sum: f64 = raw_weights.iter().sum();

    let mut diffs = raw_weights
        .iter()
        .map(|w| ((total as f64) * (*w / weight_sum)).floor() as u64)
        .collect::<Vec<_>>();

    let allocated: u64 = diffs.iter().sum();
    if let Some(first) = diffs.first_mut() {
        *first += total - allocated;
    }

    diffs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config(network: Network, miners: usize, dust_count: usize) -> FakeMineConfig {
        FakeMineConfig {
            database_url: "postgres://localhost/foo".into(),
            network,
            miners,
            dust_count,
            interval: Duration::from_secs(1),
            seed: 42,
            once: true,
        }
    }

    #[test]
    fn roster_keeps_dust_miner_below_dust_limit_after_ten_minutes() {
        let roster = build_roster(&test_config(Network::Signet, 10, 1)).unwrap();
        assert_eq!(roster.len(), 10);
        assert_eq!(roster.iter().filter(|m| m.is_dust).count(), 1);
        assert!(roster.iter().all(|m| m.username.starts_with("tb1")));

        let ticks = 60u128;
        let total_diff: u128 = roster.iter().map(|m| u128::from(m.diff) * ticks).sum();
        let dust_diff: u128 = roster
            .iter()
            .find(|m| m.is_dust)
            .map(|m| u128::from(m.diff) * ticks)
            .unwrap();

        for pool_reward_sats in [312_500_000u128, 4_900_000_000u128] {
            let dust_payout = (dust_diff * pool_reward_sats) / total_diff;
            assert!(
                dust_payout > 0 && dust_payout < 330,
                "expected 0 < dust_payout < 330, got {dust_payout} for reward {pool_reward_sats}"
            );

            for miner in roster.iter().filter(|m| !m.is_dust) {
                let payout = (u128::from(miner.diff) * ticks * pool_reward_sats) / total_diff;
                assert!(
                    payout >= 330,
                    "normal miner payout {payout} should exceed dust limit"
                );
            }
        }
    }

    #[test]
    fn build_roster_validates_counts() {
        assert!(build_roster(&test_config(Network::Regtest, 0, 0)).is_err());
        assert!(build_roster(&test_config(Network::Regtest, 2, 2)).is_err());
        let ok = build_roster(&test_config(Network::Regtest, 10, 1)).unwrap();
        assert!(ok.iter().all(|m| m.username.starts_with("bcrt1")));
    }

    #[test]
    fn format_copy_rows_escapes_null_lnurl_and_sets_columns() {
        let roster = vec![
            Miner {
                username: "foo".into(),
                lnurl: None,
                diff: 100,
                is_dust: false,
            },
            Miner {
                username: "bar".into(),
                lnurl: Some("baz@test.local".into()),
                diff: 1,
                is_dust: true,
            },
        ];

        let rows = format_copy_rows(&roster, 50, 1, 7);
        let lines: Vec<&str> = rows.lines().collect();
        assert_eq!(lines.len(), 2);
        let cols_a: Vec<&str> = lines[0].split('\t').collect();
        let cols_b: Vec<&str> = lines[1].split('\t').collect();
        assert_eq!(cols_a.len(), 17);
        assert_eq!(cols_b.len(), 17);
        assert_eq!(cols_a[0], "50");
        assert_eq!(cols_a[13], "foo");
        assert_eq!(cols_a[14], "\\N");
        assert_eq!(cols_b[13], "bar");
        assert_eq!(cols_b[14], "baz@test.local");
    }
}
