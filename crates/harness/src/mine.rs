use {
    super::*,
    bitcoin::{
        Block, BlockHash, CompactTarget, TxMerkleNode, Wtxid,
        block::{self, Header},
        blockdata::opcodes::all::OP_RETURN,
        consensus::encode,
        hashes::sha256d,
        merkle_tree,
    },
    std::{collections::HashSet, sync::atomic::AtomicU32, thread, time::Instant},
};

#[derive(Debug, Deserialize)]
struct BlockTemplate {
    version: i32,
    previousblockhash: BlockHash,
    bits: String,
    curtime: u32,
    height: u64,
    coinbasevalue: u64,
    #[serde(default)]
    transactions: Vec<TemplateTx>,
}

#[derive(Debug, Deserialize)]
struct TemplateTx {
    data: String,
}

#[derive(Debug, Serialize)]
pub struct MinedBlock {
    pub height: u64,
    pub hash: BlockHash,
    pub tx_count: usize,
    pub elapsed_ms: u128,
}

pub async fn run(bitcoind: &Bitcoind, args: MineArgs) -> Result<Vec<MinedBlock>> {
    let payout_address = args.address.require_network(bitcoind.network)?;

    let mut mined = Vec::with_capacity(args.count as usize);

    for _ in 0..args.count {
        let block = mine_one(bitcoind, &payout_address).await?;
        mined.push(block);
    }

    Ok(mined)
}

async fn mine_one(bitcoind: &Bitcoind, payout_address: &Address) -> Result<MinedBlock> {
    let start = Instant::now();
    let rules = match bitcoind.network {
        Network::Signet => json!({ "rules": ["segwit", "signet"] }),
        _ => json!({ "rules": ["segwit"] }),
    };

    let template: BlockTemplate = bitcoind
        .client()?
        .call_raw("getblocktemplate", &[rules])
        .await?;

    let mut body_txs = Vec::with_capacity(template.transactions.len());
    let mut seen = HashSet::new();

    for entry in &template.transactions {
        let tx = encode::deserialize_hex::<Transaction>(&entry.data)
            .map_err(|e| anyhow!("failed to decode template tx: {e}"))?;
        if seen.insert(tx.compute_txid()) {
            body_txs.push(tx);
        }
    }

    let bits = CompactTarget::from_consensus(
        u32::from_str_radix(&template.bits, 16)
            .map_err(|e| anyhow!("invalid bits {}: {e}", template.bits))?,
    );

    let height = template.height;
    let payout_address = payout_address.clone();
    let block = tokio::task::spawn_blocking(move || {
        grind_block(&template, bits, &payout_address, body_txs)
    })
    .await
    .map_err(|err| anyhow!("block grinding task failed: {err}"))??;

    let hash = block.block_hash();
    let tx_count = block.txdata.len();
    let raw_block = encode::serialize_hex(&block);

    let submit_result: std::result::Result<serde_json::Value, _> = bitcoind
        .client()?
        .call_raw("submitblock", &[json!(raw_block)])
        .await;

    match submit_result {
        Ok(result) if !result.is_null() => {
            bail!("submitblock rejected block {height}: {result}");
        }
        Ok(_) => {}
        Err(err) => {
            let best: BlockHash = bitcoind
                .client()?
                .call_raw("getblockhash", &[json!(height)])
                .await
                .map_err(|_| anyhow!("submitblock failed for height {height}: {err}"))?;
            if best != hash {
                bail!(
                    "submitblock did not advance tip to {hash} at height {height} (got {best}): {err}",
                );
            }
        }
    }

    Ok(MinedBlock {
        height,
        hash,
        tx_count,
        elapsed_ms: start.elapsed().as_millis(),
    })
}

fn grind_block(
    template: &BlockTemplate,
    bits: CompactTarget,
    payout_address: &Address,
    body_txs: Vec<Transaction>,
) -> Result<Block> {
    let witness_commitment = build_witness_commitment(&body_txs);
    let version = block::Version::from_consensus(template.version);
    let threads = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(16);
    let mut extra_nonce = 0u64;

    loop {
        let coinbase = build_coinbase(
            template.height,
            extra_nonce,
            template.coinbasevalue,
            payout_address,
            &witness_commitment,
        );

        let mut txdata = Vec::with_capacity(body_txs.len() + 1);
        txdata.push(coinbase);
        txdata.extend(body_txs.iter().cloned());

        let merkle_root = TxMerkleNode::from_raw_hash(
            merkle_tree::calculate_root(txdata.iter().map(|tx| tx.compute_txid().to_raw_hash()))
                .ok_or_else(|| anyhow!("failed to compute merkle root"))?,
        );

        let base_header = Header {
            version,
            prev_blockhash: template.previousblockhash,
            merkle_root,
            time: template.curtime,
            bits,
            nonce: 0,
        };
        let target = base_header.target();
        let found = AtomicBool::new(false);
        let winning_nonce = AtomicU32::new(0);
        let stride = threads as u64;

        thread::scope(|scope| {
            for worker in 0..threads {
                let found = &found;
                let winning_nonce = &winning_nonce;
                scope.spawn(move || {
                    let mut header = base_header;
                    let mut nonce = worker as u64;
                    let mut iter = 0u32;
                    while nonce <= u64::from(u32::MAX) {
                        if iter.is_multiple_of(1024)
                            && (found.load(Ordering::Relaxed)
                                || SHUTTING_DOWN.load(Ordering::Relaxed))
                        {
                            return;
                        }
                        header.nonce = nonce as u32;
                        if target.is_met_by(header.block_hash()) {
                            if !found.swap(true, Ordering::AcqRel) {
                                winning_nonce.store(nonce as u32, Ordering::Release);
                            }
                            return;
                        }
                        nonce += stride;
                        iter = iter.wrapping_add(1);
                    }
                });
            }
        });

        if found.load(Ordering::Acquire) {
            let mut header = base_header;
            header.nonce = winning_nonce.load(Ordering::Acquire);
            return Ok(Block { header, txdata });
        }

        if SHUTTING_DOWN.load(Ordering::Relaxed) {
            bail!("mining interrupted");
        }

        extra_nonce += 1;
    }
}

fn build_witness_commitment(body_txs: &[Transaction]) -> ScriptBuf {
    let wtxids = std::iter::once(Wtxid::all_zeros().to_raw_hash())
        .chain(body_txs.iter().map(|tx| tx.compute_wtxid().to_raw_hash()));
    let witness_root = merkle_tree::calculate_root(wtxids).unwrap();

    let mut engine = sha256d::Hash::engine();
    engine.input(witness_root.as_byte_array());
    engine.input(&[0u8; 32]);
    let commitment = sha256d::Hash::from_engine(engine);

    let mut payload = [0u8; 36];
    payload[..4].copy_from_slice(&[0xaa, 0x21, 0xa9, 0xed]);
    payload[4..].copy_from_slice(commitment.as_byte_array());

    Builder::new()
        .push_opcode(OP_RETURN)
        .push_slice(payload)
        .into_script()
}

fn build_coinbase(
    height: u64,
    extra_nonce: u64,
    coinbase_value: u64,
    payout_address: &Address,
    witness_commitment: &ScriptBuf,
) -> Transaction {
    let script_sig = Builder::new()
        .push_int(height as i64)
        .push_slice(extra_nonce.to_le_bytes())
        .into_script();

    Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::null(),
            script_sig,
            sequence: Sequence::MAX,
            witness: Witness::from_slice(&[[0u8; 32]]),
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(coinbase_value),
                script_pubkey: payout_address.script_pubkey(),
            },
            TxOut {
                value: Amount::ZERO,
                script_pubkey: witness_commitment.clone(),
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        bitcoin::{WitnessProgram, WitnessVersion},
    };

    fn signet_address(byte: u8) -> Address {
        Address::from_witness_program(
            WitnessProgram::new(WitnessVersion::V1, &[byte; 32]).unwrap(),
            Network::Signet,
        )
    }

    #[test]
    fn witness_commitment_starts_with_bip141_magic_and_changes_with_txs() {
        let empty = build_witness_commitment(&[]);
        let bytes = empty.as_bytes();
        assert_eq!(bytes[0], OP_RETURN.to_u8());
        assert_eq!(bytes[1], 36);
        assert_eq!(&bytes[2..6], &[0xaa, 0x21, 0xa9, 0xed]);
        assert_eq!(bytes.len(), 38);

        let dummy_tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::null(),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::MAX,
                witness: Witness::new(),
            }],
            output: vec![TxOut {
                value: Amount::from_sat(1_000),
                script_pubkey: signet_address(1).script_pubkey(),
            }],
        };

        let with_tx = build_witness_commitment(&[dummy_tx]);
        assert_ne!(empty, with_tx);
    }

    #[test]
    fn coinbase_encodes_height_extra_nonce_and_witness_reserved_value() {
        let addr = signet_address(2);
        let commitment = build_witness_commitment(&[]);
        let cb_a = build_coinbase(105, 0, 5_000_000_000, &addr, &commitment);
        let cb_b = build_coinbase(105, 1, 5_000_000_000, &addr, &commitment);

        assert!(cb_a.is_coinbase());
        assert_eq!(cb_a.output.len(), 2);
        assert_eq!(cb_a.output[0].value, Amount::from_sat(5_000_000_000));
        assert_eq!(cb_a.output[0].script_pubkey, addr.script_pubkey());
        assert_eq!(cb_a.output[1].value, Amount::ZERO);
        assert_eq!(cb_a.output[1].script_pubkey, commitment);
        assert_eq!(cb_a.input[0].witness.len(), 1);
        assert_eq!(cb_a.input[0].witness.nth(0), Some([0u8; 32].as_slice()));
        assert_ne!(cb_a.compute_txid(), cb_b.compute_txid());
    }

    #[test]
    fn grind_block_finds_valid_pow() {
        let template = BlockTemplate {
            version: 0x2000_0000,
            previousblockhash: BlockHash::all_zeros(),
            bits: "207fffff".into(),
            curtime: 1_700_000_000,
            height: 1,
            coinbasevalue: 5_000_000_000,
            transactions: Vec::new(),
        };
        let bits = CompactTarget::from_consensus(0x207f_ffff);
        let block = grind_block(&template, bits, &signet_address(3), Vec::new()).unwrap();

        assert!(block.header.target().is_met_by(block.block_hash()));
        assert_eq!(block.txdata.len(), 1);
        assert!(block.txdata[0].is_coinbase());
        assert_eq!(block.compute_merkle_root(), Some(block.header.merkle_root));
    }
}
