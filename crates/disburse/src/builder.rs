use super::*;

#[derive(Clone, Debug)]
pub struct TransactionBuilder {
    entries: Vec<Entry>,
    fundings: Vec<Funding>,
    funding_total: Amount,
    change_address: Address,
    fee_rate: FeeRate,
    payouts: Vec<Payout>,
    allow_dust: bool,
    max_weight: Weight,
    witness: Weight,
    leftover: Amount,
    outputs: Vec<TxOut>,
    fee: Amount,
    weight: Weight,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub class: Class,
    pub payout: Option<Payout>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Class {
    Standard,
    Dust { limit: Amount },
    Invalid { reason: String },
}

#[derive(Clone, Debug)]
pub struct Built {
    pub plan: Plan,
    pub included: Vec<usize>,
    pub trimmed: Vec<usize>,
}

const MAX_CLUSTER_WEIGHT_WU: u64 = 101 * 1_000 * 4;
const MAX_CLUSTER_TX_COUNT: usize = 25;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionPolicy {
    #[default]
    MinimizeWeight,
    Consolidate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Schedule {
    Immediate,
    AfterMempoolParent { parents: Vec<usize> },
    AfterConfirmation { parents: Vec<usize> },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlanOptions {
    pub policy: SelectionPolicy,
    pub max_outputs: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct PlannedTx {
    pub fundings: Vec<Funding>,
    pub plan: Plan,
    pub included: Vec<usize>,
    pub schedule: Schedule,
    pub change_index: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct DisbursePlan {
    pub entries: Vec<Entry>,
    pub transactions: Vec<PlannedTx>,
    pub unused_utxos: Vec<OutPoint>,
    pub trimmed: Vec<usize>,
}

#[derive(Clone, Copy)]
struct PendingParent {
    tx_index: usize,
    cluster_weight: Weight,
    cluster_count: usize,
}

#[derive(Clone)]
struct PoolUtxo {
    funding: Funding,
    parent: Option<PendingParent>,
}

#[derive(Clone, Copy)]
struct Candidate {
    index: usize,
    value: Amount,
    effective_value: Amount,
    weight: u64,
}

struct SelectionTarget {
    payouts_sum: Amount,
    base_with_change: Weight,
    base_no_change: Weight,
    change_dust: Amount,
    fee_rate: FeeRate,
    max_weight: Weight,
    policy: SelectionPolicy,
}

pub fn classify(payouts: &[(String, u64)], network: Network) -> Vec<Entry> {
    payouts
        .iter()
        .map(
            |(address, amount_sats)| match Payout::parse(address, *amount_sats, network) {
                Ok(parsed) => Entry {
                    class: if parsed.is_dust() {
                        Class::Dust {
                            limit: parsed.dust_limit(),
                        }
                    } else {
                        Class::Standard
                    },
                    payout: Some(parsed),
                },
                Err(err) => Entry {
                    class: Class::Invalid {
                        reason: err.to_string(),
                    },
                    payout: None,
                },
            },
        )
        .collect()
}

struct BatchStep {
    planned: PlannedTx,
    next_remaining: Vec<usize>,
    pending_change: Option<PoolUtxo>,
}

pub fn plan_standard<E: std::fmt::Display>(
    payouts: &[(String, u64)],
    network: Network,
    utxos: &[Funding],
    change_address: impl FnMut(usize) -> std::result::Result<Address, E>,
    fee_rate: FeeRate,
    options: PlanOptions,
) -> Result<DisbursePlan> {
    match options.max_outputs {
        Some(0) => return Err(Error::EmptyOutputs),
        Some(1) => return Err(Error::MaxOutputsTooSmall),
        _ => {}
    }

    let entries = classify(payouts, network);
    let mut remaining: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| matches!(entry.class, Class::Standard))
        .map(|(index, _)| index)
        .collect();

    if remaining.is_empty() {
        return Err(Error::EmptyOutputs);
    }

    let mut seen_outpoints = HashSet::with_capacity(utxos.len());
    for funding in utxos {
        if !seen_outpoints.insert(funding.outpoint) {
            return Err(Error::DuplicateFunding {
                outpoint: funding.outpoint,
            });
        }
        witness_weight(&funding.txout.script_pubkey)?;
    }

    let max_standard = Weight::from_wu(MAX_STANDARD_TX_WEIGHT as u64);
    let max_payouts = options.max_outputs.map(|n| n - 1);

    let mut confirmed: Vec<PoolUtxo> = utxos
        .iter()
        .cloned()
        .map(|funding| PoolUtxo {
            funding,
            parent: None,
        })
        .collect();
    let mut pending: Vec<PoolUtxo> = Vec::new();
    let mut transactions: Vec<PlannedTx> = Vec::new();
    let mut planner = Planner {
        entries: &entries,
        change_address,
        change_idx: 0,
        fee_rate,
        max_weight: max_standard,
        max_payouts,
    };

    while !remaining.is_empty() {
        let first_policy = if transactions.is_empty() {
            options.policy
        } else {
            SelectionPolicy::MinimizeWeight
        };

        let step =
            match planner.run_batch(&remaining, &confirmed, first_policy, transactions.len())? {
                Some(step) => Some(step),
                None if !pending.is_empty() => {
                    let mut combined = Vec::with_capacity(confirmed.len() + pending.len());
                    combined.extend(confirmed.iter().cloned());
                    combined.extend(pending.iter().cloned());
                    planner.run_batch(
                        &remaining,
                        &combined,
                        SelectionPolicy::MinimizeWeight,
                        transactions.len(),
                    )?
                }
                None => None,
            };

        let Some(step) = step else {
            break;
        };

        let spent: HashSet<OutPoint> = step.planned.fundings.iter().map(|f| f.outpoint).collect();
        confirmed.retain(|u| !spent.contains(&u.funding.outpoint));
        pending.retain(|u| !spent.contains(&u.funding.outpoint));
        if let Some(change_utxo) = step.pending_change {
            pending.push(change_utxo);
        }

        transactions.push(step.planned);
        remaining = step.next_remaining;
    }

    if transactions.is_empty() {
        return Err(empty_plan_error(
            &entries,
            &remaining,
            utxos,
            fee_rate,
            max_standard,
        ));
    }

    let unused_utxos = confirmed.into_iter().map(|u| u.funding.outpoint).collect();

    Ok(DisbursePlan {
        entries,
        transactions,
        unused_utxos,
        trimmed: remaining,
    })
}

fn empty_plan_error(
    entries: &[Entry],
    remaining: &[usize],
    utxos: &[Funding],
    fee_rate: FeeRate,
    max_standard: Weight,
) -> Error {
    let total = match remaining.iter().try_fold(Amount::ZERO, |sum, &i| {
        sum.checked_add(entries[i].payout.as_ref().unwrap().amount)
    }) {
        Some(total) => total,
        None => return Error::Overflow,
    };
    let total_funding = match utxos
        .iter()
        .try_fold(Amount::ZERO, |sum, f| sum.checked_add(f.txout.value))
    {
        Some(total) => total,
        None => return Error::Overflow,
    };

    if utxos.is_empty() {
        return Error::ExceedsFunding {
            payouts: total,
            funding: total_funding,
        };
    }

    let smallest_payout = remaining
        .iter()
        .map(|&i| entries[i].payout.as_ref().unwrap())
        .min_by_key(|payout| payout.amount)
        .unwrap();

    let Some(available) = total_funding.checked_sub(smallest_payout.amount) else {
        return Error::ExceedsFunding {
            payouts: total,
            funding: total_funding,
        };
    };

    let mut total_in_wu = 0u64;
    for funding in utxos {
        let Ok(in_w) = input_weight(&funding.txout.script_pubkey) else {
            return Error::UnsupportedScript;
        };
        let Some(next) = total_in_wu.checked_add(in_w.to_wu()) else {
            return Error::Overflow;
        };
        total_in_wu = next;
    }
    let base_w = base_tx_weight(
        1,
        txout_serialized_bytes(&smallest_payout.address.script_pubkey()),
    );
    let Some(total_wu) = base_w
        .to_wu()
        .checked_add(total_in_wu)
        .and_then(|w| w.checked_add(varint_extra_wu(utxos.len())))
    else {
        return Error::Overflow;
    };
    let total_weight = Weight::from_wu(total_wu);
    let Some(fee) = fee_rate.fee_wu(total_weight) else {
        return Error::Overflow;
    };

    if available < fee {
        Error::InsufficientForFee { available, fee }
    } else {
        Error::ExceedsWeight {
            weight: total_weight,
            max: max_standard,
        }
    }
}

struct Planner<'a, F> {
    entries: &'a [Entry],
    change_address: F,
    change_idx: usize,
    fee_rate: FeeRate,
    max_weight: Weight,
    max_payouts: Option<usize>,
}

impl<'a, F, E> Planner<'a, F>
where
    F: FnMut(usize) -> std::result::Result<Address, E>,
    E: std::fmt::Display,
{
    fn run_batch(
        &mut self,
        remaining: &[usize],
        pool: &[PoolUtxo],
        policy: SelectionPolicy,
        tx_index: usize,
    ) -> Result<Option<BatchStep>> {
        if pool.is_empty() || remaining.is_empty() {
            return Ok(None);
        }

        let mut candidates = Vec::with_capacity(pool.len());
        for (index, utxo) in pool.iter().enumerate() {
            let in_weight = input_weight(&utxo.funding.txout.script_pubkey)?;
            let in_fee = self.fee_rate.fee_wu(in_weight).ok_or(Error::Overflow)?;
            if let Some(effective_value) = utxo.funding.txout.value.checked_sub(in_fee)
                && effective_value > Amount::ZERO
            {
                candidates.push(Candidate {
                    index,
                    value: utxo.funding.txout.value,
                    effective_value,
                    weight: in_weight.to_wu(),
                });
            }
        }

        if candidates.is_empty() {
            return Ok(None);
        }

        candidates.sort_by(|a, b| {
            b.effective_value
                .cmp(&a.effective_value)
                .then_with(|| a.weight.cmp(&b.weight))
                .then_with(|| a.index.cmp(&b.index))
        });

        let prefixes = prefix_sums(&candidates)?;

        let change_addr =
            (self.change_address)(self.change_idx).map_err(|err| Error::ChangeAddress {
                message: err.to_string(),
            })?;
        let change_script = change_addr.script_pubkey();
        let change_bytes = txout_serialized_bytes(&change_script);
        let change_dust = change_script.minimal_non_dust();

        let mut order = remaining.to_vec();
        order.sort_by(|&a, &b| {
            let payout_a = self.entries[a].payout.as_ref().unwrap();
            let payout_b = self.entries[b].payout.as_ref().unwrap();
            payout_b.amount.cmp(&payout_a.amount).then_with(|| {
                payout_a
                    .address
                    .to_string()
                    .cmp(&payout_b.address.to_string())
            })
        });

        let mut selected = Vec::new();
        let mut deferred = Vec::new();
        let mut sum = Amount::ZERO;
        let mut outputs_bytes = 0usize;

        for idx in order {
            if self
                .max_payouts
                .is_some_and(|limit| selected.len() >= limit)
            {
                deferred.push(idx);
                continue;
            }
            let payout = self.entries[idx].payout.as_ref().unwrap();
            let Some(next_sum) = sum.checked_add(payout.amount) else {
                deferred.push(idx);
                continue;
            };
            let next_outputs_bytes =
                outputs_bytes + txout_serialized_bytes(&payout.address.script_pubkey());
            let next_count = selected.len() + 1;
            let base_no_change = base_tx_weight(next_count, next_outputs_bytes);
            if base_no_change >= self.max_weight {
                deferred.push(idx);
                continue;
            }
            let base_with_change =
                base_tx_weight(next_count + 1, next_outputs_bytes + change_bytes);

            let target = SelectionTarget {
                payouts_sum: next_sum,
                base_with_change,
                base_no_change,
                change_dust,
                fee_rate: self.fee_rate,
                max_weight: self.max_weight,
                policy: SelectionPolicy::MinimizeWeight,
            };

            if select_count(&prefixes, &target)?.is_none() {
                deferred.push(idx);
                continue;
            }

            sum = next_sum;
            outputs_bytes = next_outputs_bytes;
            selected.push(idx);
        }

        if selected.is_empty() {
            return Ok(None);
        }

        let base_no_change = base_tx_weight(selected.len(), outputs_bytes);
        let base_with_change = base_tx_weight(selected.len() + 1, outputs_bytes + change_bytes);
        let target = SelectionTarget {
            payouts_sum: sum,
            base_with_change,
            base_no_change,
            change_dust,
            fee_rate: self.fee_rate,
            max_weight: self.max_weight,
            policy,
        };

        let Some(count) = select_count(&prefixes, &target)? else {
            return Ok(None);
        };

        let mut chosen_indices: Vec<usize> = candidates[..count].iter().map(|c| c.index).collect();
        chosen_indices.sort_unstable();

        let fundings: Vec<Funding> = chosen_indices
            .iter()
            .map(|&i| pool[i].funding.clone())
            .collect();

        selected.sort_unstable();
        let batch_entries = selected.iter().map(|&i| self.entries[i].clone()).collect();
        let built = TransactionBuilder::from_entries(
            batch_entries,
            fundings.clone(),
            change_addr,
            self.fee_rate,
        )
        .build_standard()?;

        let included = built.included.iter().map(|&i| selected[i]).collect();
        let mut next_remaining: Vec<usize> = built.trimmed.iter().map(|&i| selected[i]).collect();
        next_remaining.extend(deferred);
        next_remaining.sort_unstable();

        let used_parents: Vec<PendingParent> = chosen_indices
            .iter()
            .filter_map(|&i| pool[i].parent)
            .collect();

        let max_cluster = Weight::from_wu(MAX_CLUSTER_WEIGHT_WU);
        let (schedule, cluster_weight, cluster_count) = if used_parents.is_empty() {
            (Schedule::Immediate, built.plan.weight, 1)
        } else {
            let mut parents: Vec<usize> = used_parents.iter().map(|p| p.tx_index).collect();
            parents.sort_unstable();
            parents.dedup();
            let combined_weight = used_parents
                .iter()
                .fold(built.plan.weight, |acc, p| acc + p.cluster_weight);
            let combined_count = used_parents
                .iter()
                .fold(1usize, |acc, p| acc + p.cluster_count);
            if combined_weight <= max_cluster && combined_count <= MAX_CLUSTER_TX_COUNT {
                (
                    Schedule::AfterMempoolParent { parents },
                    combined_weight,
                    combined_count,
                )
            } else {
                (
                    Schedule::AfterConfirmation { parents },
                    built.plan.weight,
                    1,
                )
            }
        };

        let (change_index, new_pending) = if let Some(change_amount) = built.plan.change {
            let used_idx = self.change_idx;
            self.change_idx += 1;
            let change_vout = (built.plan.transaction.output.len() - 1) as u32;
            (
                Some(used_idx),
                Some(PoolUtxo {
                    funding: Funding {
                        outpoint: OutPoint {
                            txid: built.plan.transaction.compute_txid(),
                            vout: change_vout,
                        },
                        txout: TxOut {
                            value: change_amount,
                            script_pubkey: change_script,
                        },
                    },
                    parent: Some(PendingParent {
                        tx_index,
                        cluster_weight,
                        cluster_count,
                    }),
                }),
            )
        } else {
            (None, None)
        };

        Ok(Some(BatchStep {
            planned: PlannedTx {
                fundings,
                plan: built.plan,
                included,
                schedule,
                change_index,
            },
            next_remaining,
            pending_change: new_pending,
        }))
    }
}

fn prefix_sums(candidates: &[Candidate]) -> Result<Vec<(Amount, u64)>> {
    let mut prefixes = Vec::with_capacity(candidates.len());
    let mut acc_raw = Amount::ZERO;
    let mut acc_wu = 0u64;
    for (idx, c) in candidates.iter().enumerate() {
        acc_raw = acc_raw.checked_add(c.value).ok_or(Error::Overflow)?;
        acc_wu = acc_wu.checked_add(c.weight).ok_or(Error::Overflow)?;
        let in_wu = acc_wu
            .checked_add(varint_extra_wu(idx + 1))
            .ok_or(Error::Overflow)?;
        prefixes.push((acc_raw, in_wu));
    }
    Ok(prefixes)
}

fn select_count(prefixes: &[(Amount, u64)], target: &SelectionTarget) -> Result<Option<usize>> {
    let max_wu = target.max_weight.to_wu();
    let base_no_change_wu = target.base_no_change.to_wu();

    match target.policy {
        SelectionPolicy::MinimizeWeight => {
            for (idx, &(acc_raw, in_wu)) in prefixes.iter().enumerate() {
                if base_no_change_wu.saturating_add(in_wu) > max_wu {
                    break;
                }
                if fits(acc_raw, in_wu, target)? {
                    return Ok(Some(idx + 1));
                }
            }
            Ok(None)
        }
        SelectionPolicy::Consolidate => {
            let mut best = None;
            for (idx, &(acc_raw, in_wu)) in prefixes.iter().enumerate() {
                if base_no_change_wu.saturating_add(in_wu) > max_wu {
                    break;
                }
                if fits(acc_raw, in_wu, target)? {
                    best = Some(idx + 1);
                }
            }
            Ok(best)
        }
    }
}

fn fits(acc_raw: Amount, in_wu: u64, target: &SelectionTarget) -> Result<bool> {
    let Some(leftover) = acc_raw.checked_sub(target.payouts_sum) else {
        return Ok(false);
    };
    let w_change = target
        .base_with_change
        .to_wu()
        .checked_add(in_wu)
        .ok_or(Error::Overflow)?;
    let fee_change = target
        .fee_rate
        .fee_wu(Weight::from_wu(w_change))
        .ok_or(Error::Overflow)?;
    let needs_change = leftover
        .checked_sub(fee_change)
        .is_some_and(|change| change >= target.change_dust);
    if needs_change {
        return Ok(w_change <= target.max_weight.to_wu());
    }
    let w_no_change = target
        .base_no_change
        .to_wu()
        .checked_add(in_wu)
        .ok_or(Error::Overflow)?;
    if w_no_change > target.max_weight.to_wu() {
        return Ok(false);
    }
    let fee_no_change = target
        .fee_rate
        .fee_wu(Weight::from_wu(w_no_change))
        .ok_or(Error::Overflow)?;
    Ok(leftover >= fee_no_change)
}

fn input_weight(script: &ScriptBuf) -> Result<Weight> {
    Ok(Weight::from_wu(41 * 4) + witness_weight(script)?)
}

fn varint_extra_wu(count: usize) -> u64 {
    VarInt(count.max(1) as u64).size().saturating_sub(1) as u64 * 4
}

fn txout_serialized_bytes(script: &ScriptBuf) -> usize {
    8 + VarInt(script.len() as u64).size() + script.len()
}

fn base_tx_weight(output_count: usize, outputs_bytes: usize) -> Weight {
    let non_witness_bytes = 9 + VarInt(output_count as u64).size() + outputs_bytes;
    Weight::from_wu(non_witness_bytes as u64 * 4 + 2)
}

impl TransactionBuilder {
    pub fn new(
        payouts: &[(String, u64)],
        network: Network,
        funding: Funding,
        change_address: Address,
        fee_rate: FeeRate,
    ) -> Self {
        Self::with_fundings(payouts, network, vec![funding], change_address, fee_rate)
    }

    pub fn with_fundings(
        payouts: &[(String, u64)],
        network: Network,
        fundings: Vec<Funding>,
        change_address: Address,
        fee_rate: FeeRate,
    ) -> Self {
        Self::from_entries(
            classify(payouts, network),
            fundings,
            change_address,
            fee_rate,
        )
    }

    fn from_entries(
        entries: Vec<Entry>,
        fundings: Vec<Funding>,
        change_address: Address,
        fee_rate: FeeRate,
    ) -> Self {
        Self {
            entries,
            fundings,
            funding_total: Amount::ZERO,
            change_address,
            fee_rate,
            payouts: Vec::new(),
            allow_dust: false,
            max_weight: Weight::ZERO,
            witness: Weight::ZERO,
            leftover: Amount::ZERO,
            outputs: Vec::new(),
            fee: Amount::ZERO,
            weight: Weight::ZERO,
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn build_standard(&self) -> Result<Built> {
        self.build_selected(
            self.select(|class| matches!(class, Class::Standard)),
            false,
            false,
            true,
        )
    }

    pub fn build_payable(&self) -> Result<Built> {
        self.build_selected(
            self.select(|class| !matches!(class, Class::Invalid { .. })),
            true,
            true,
            false,
        )
    }

    fn select(&self, keep: fn(&Class) -> bool) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| keep(&entry.class))
            .map(|(index, _)| index)
            .collect()
    }

    fn build_selected(
        &self,
        indices: Vec<usize>,
        allow_dust: bool,
        allow_overweight: bool,
        trim: bool,
    ) -> Result<Built> {
        if indices.is_empty() {
            return Err(Error::EmptyOutputs);
        }

        match self.build_with(&indices, allow_dust, allow_overweight) {
            Ok(plan) => Ok(Built {
                plan,
                included: indices,
                trimmed: Vec::new(),
            }),
            Err(err @ Error::ExceedsWeight { .. }) => {
                if !trim || indices.len() == 1 {
                    Err(err)
                } else {
                    self.build_trimmed(&indices)
                }
            }
            Err(err) => Err(err),
        }
    }

    fn build_trimmed(&self, indices: &[usize]) -> Result<Built> {
        let mut order = indices.to_vec();

        order.sort_by(|&a, &b| {
            let (payout_a, payout_b) = (self.payout(a), self.payout(b));

            payout_a.amount.cmp(&payout_b.amount).then_with(|| {
                payout_a
                    .address
                    .to_string()
                    .cmp(&payout_b.address.to_string())
            })
        });

        fn kept(order: &[usize], dropped: usize) -> Vec<usize> {
            let mut kept = order[dropped..].to_vec();
            kept.sort_unstable();
            kept
        }

        self.build_with(&kept(&order, order.len() - 1), false, false)?;

        let mut lo = 1;
        let mut hi = order.len() - 1;

        while lo < hi {
            let mid = (lo + hi) / 2;

            match self.build_with(&kept(&order, mid), false, false) {
                Ok(_) => hi = mid,
                Err(Error::ExceedsWeight { .. }) => lo = mid + 1,
                Err(err) => return Err(err),
            }
        }

        let included = kept(&order, lo);
        let plan = self.build_with(&included, false, false)?;

        let mut trimmed = order[..lo].to_vec();
        trimmed.sort_unstable();

        Ok(Built {
            plan,
            included,
            trimmed,
        })
    }

    fn payout(&self, index: usize) -> &Payout {
        self.entries[index]
            .payout
            .as_ref()
            .expect("selected entries always have a payout")
    }

    fn build_with(
        &self,
        indices: &[usize],
        allow_dust: bool,
        allow_overweight: bool,
    ) -> Result<Plan> {
        let mut builder = self.clone();

        builder.payouts = indices
            .iter()
            .map(|&index| self.payout(index).clone())
            .collect();
        builder.allow_dust = allow_dust;
        builder.max_weight = if allow_overweight {
            Weight::MAX_BLOCK
        } else {
            Weight::from_wu(MAX_STANDARD_TX_WEIGHT as u64)
        };

        builder.build()
    }

    fn build(self) -> Result<Plan> {
        self.validate()?
            .add_payouts()
            .add_change()
            .deduct_fee()?
            .require_outputs()?
            .check_weight()?
            .finish()
    }

    fn validate(mut self) -> Result<Self> {
        let sum = self
            .payouts
            .iter()
            .try_fold(Amount::ZERO, |sum, payout| sum.checked_add(payout.amount))
            .ok_or(Error::Overflow)?;

        if self.fundings.is_empty() {
            return Err(Error::ExceedsFunding {
                payouts: sum,
                funding: Amount::ZERO,
            });
        }

        let mut seen_outpoints = HashSet::with_capacity(self.fundings.len());
        let mut total_witness = Weight::ZERO;
        let mut total_funding = Amount::ZERO;
        for funding in &self.fundings {
            if !seen_outpoints.insert(funding.outpoint) {
                return Err(Error::DuplicateFunding {
                    outpoint: funding.outpoint,
                });
            }
            total_witness = total_witness
                .checked_add(witness_weight(&funding.txout.script_pubkey)?)
                .ok_or(Error::Overflow)?;
            total_funding = total_funding
                .checked_add(funding.txout.value)
                .ok_or(Error::Overflow)?;
        }

        self.witness = total_witness;
        self.funding_total = total_funding;

        self.leftover = total_funding
            .checked_sub(sum)
            .ok_or(Error::ExceedsFunding {
                payouts: sum,
                funding: total_funding,
            })?;

        if !self.allow_dust {
            for payout in &self.payouts {
                if payout.is_dust() {
                    return Err(Error::BelowDust {
                        address: payout.address.clone(),
                        amount: payout.amount,
                        limit: payout.dust_limit(),
                    });
                }
            }
        }

        Ok(self)
    }

    fn add_payouts(mut self) -> Self {
        self.outputs.extend(self.payouts.iter().map(|payout| TxOut {
            value: payout.amount,
            script_pubkey: payout.address.script_pubkey(),
        }));

        self
    }

    fn add_change(mut self) -> Self {
        if self.is_non_dust_change(self.leftover) {
            self.outputs.push(TxOut {
                value: self.leftover,
                script_pubkey: self.change_address.script_pubkey(),
            });
        }

        self
    }

    fn deduct_fee(mut self) -> Result<Self> {
        if self.has_change() {
            let (weight, fee) = self.estimate()?;

            if let Some(change) = self
                .leftover
                .checked_sub(fee)
                .filter(|change| self.is_non_dust_change(*change))
            {
                self.outputs.last_mut().unwrap().value = change;
                self.weight = weight;
                self.fee = fee;
                return Ok(self);
            }

            self.outputs.pop();
        }

        let (weight, fee) = self.estimate()?;

        if self.leftover < fee {
            return Err(Error::InsufficientForFee {
                available: self.leftover,
                fee,
            });
        }

        self.weight = weight;
        self.fee = self.leftover;

        Ok(self)
    }

    fn require_outputs(self) -> Result<Self> {
        if self.outputs.is_empty() {
            return Err(Error::EmptyOutputs);
        }

        Ok(self)
    }

    fn check_weight(self) -> Result<Self> {
        if self.weight > self.max_weight {
            return Err(Error::ExceedsWeight {
                weight: self.weight,
                max: self.max_weight,
            });
        }

        Ok(self)
    }

    fn finish(self) -> Result<Plan> {
        let tx = self.transaction();
        let weight = signed_weight(&tx, self.witness);

        assert!(!tx.output.is_empty(), "invariant: transaction has outputs");

        assert!(
            tx.output.len() >= self.payouts.len()
                && self
                    .payouts
                    .iter()
                    .zip(&tx.output)
                    .all(|(payout, output)| output.value == payout.amount
                        && output.script_pubkey == payout.address.script_pubkey()),
            "invariant: payouts appear in order with exact amounts",
        );

        let change = &tx.output[self.payouts.len()..];

        assert!(
            change.len() <= 1
                && change
                    .iter()
                    .all(|output| output.script_pubkey == self.change_address.script_pubkey()),
            "invariant: only non-payout output is change",
        );

        if !self.allow_dust {
            for output in &tx.output {
                assert!(
                    output.value >= output.script_pubkey.minimal_non_dust(),
                    "invariant: all outputs are above dust limit",
                );
            }
        }

        assert_eq!(
            tx.output.iter().map(|output| output.value).sum::<Amount>() + self.fee,
            self.funding_total,
            "invariant: value is conserved",
        );

        assert_eq!(
            self.weight, weight,
            "invariant: weight estimate matches transaction",
        );

        assert!(weight <= self.max_weight, "invariant: weight is within max",);

        let required = self.fee_rate.fee_wu(weight).ok_or(Error::Overflow)?;

        assert!(self.fee >= required, "invariant: fee meets fee rate");

        assert!(
            change.is_empty() || self.fee == required,
            "invariant: change absorbs excess fee",
        );

        let change_amount = change.first().map(|output| output.value);

        let mut psbt =
            Psbt::from_unsigned_tx(tx.clone()).map_err(|source| Error::Psbt { source })?;
        for (input, funding) in psbt.inputs.iter_mut().zip(&self.fundings) {
            input.witness_utxo = Some(funding.txout.clone());
        }

        Ok(Plan {
            transaction: tx,
            psbt,
            fee: self.fee,
            weight,
            change: change_amount,
        })
    }

    fn has_change(&self) -> bool {
        self.outputs.len() > self.payouts.len()
    }

    fn is_non_dust_change(&self, value: Amount) -> bool {
        value >= self.change_address.script_pubkey().minimal_non_dust()
    }

    fn estimate(&self) -> Result<(Weight, Amount)> {
        let weight = signed_weight(&self.transaction(), self.witness);
        let fee = self.fee_rate.fee_wu(weight).ok_or(Error::Overflow)?;
        Ok((weight, fee))
    }

    fn transaction(&self) -> Transaction {
        Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: self
                .fundings
                .iter()
                .map(|funding| TxIn {
                    previous_output: funding.outpoint,
                    script_sig: ScriptBuf::new(),
                    sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                    witness: Witness::new(),
                })
                .collect(),
            output: self.outputs.clone(),
        }
    }
}

fn signed_weight(tx: &Transaction, total_witness: Weight) -> Weight {
    tx.weight() + Weight::from_wu(2) + total_witness
}

pub(crate) fn witness_weight(script: &ScriptBuf) -> Result<Weight> {
    if script.is_p2tr() {
        Ok(Weight::from_wu(67))
    } else if script.is_p2wpkh() {
        Ok(Weight::from_wu(108))
    } else {
        Err(Error::UnsupportedScript)
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        bitcoin::{
            PubkeyHash, Txid, WPubkeyHash, WitnessProgram, WitnessVersion,
            hashes::{Hash, sha256},
        },
    };

    fn address(i: usize) -> Address {
        let program = sha256::Hash::hash(&i.to_le_bytes());

        Address::from_witness_program(
            WitnessProgram::new(WitnessVersion::V1, program.as_byte_array()).unwrap(),
            Network::Regtest,
        )
    }

    fn wpkh_script(byte: u8) -> ScriptBuf {
        ScriptBuf::new_p2wpkh(&WPubkeyHash::from_byte_array([byte; 20]))
    }

    fn fee_rate(sat_per_vb: u64) -> FeeRate {
        FeeRate::from_sat_per_vb(sat_per_vb).unwrap()
    }

    fn funding(value: u64) -> Funding {
        Funding {
            outpoint: OutPoint {
                txid: Txid::from_byte_array([1; 32]),
                vout: 0,
            },
            txout: TxOut {
                value: Amount::from_sat(value),
                script_pubkey: address(0).script_pubkey(),
            },
        }
    }

    fn pay(i: usize, sats: u64) -> Payout {
        Payout {
            address: address(i),
            amount: Amount::from_sat(sats),
        }
    }

    fn payout(i: u32, sats: u64) -> Payout {
        let mut program = [0; 32];
        program[..4].copy_from_slice(&i.to_le_bytes());

        Payout {
            address: Address::from_witness_program(
                WitnessProgram::new(WitnessVersion::V1, &program).unwrap(),
                Network::Bitcoin,
            ),
            amount: Amount::from_sat(sats),
        }
    }

    fn unverified(i: u32, sats: u64) -> (String, u64) {
        (payout(i, sats).address.to_string(), sats)
    }

    fn funding_for(payouts: &[(String, u64)]) -> Funding {
        let value = payouts
            .iter()
            .map(|(_, amount_sats)| Amount::from_sat(*amount_sats))
            .sum::<Amount>()
            + Amount::from_sat(10_000_000);

        Funding {
            outpoint: OutPoint::null(),
            txout: TxOut {
                value,
                script_pubkey: ScriptBuf::new_witness_program(
                    &WitnessProgram::new(WitnessVersion::V1, &[0; 32]).unwrap(),
                ),
            },
        }
    }

    fn change_address() -> Address {
        Address::from_witness_program(
            WitnessProgram::new(WitnessVersion::V1, &[0; 32]).unwrap(),
            Network::Bitcoin,
        )
    }

    fn builder(payouts: &[(String, u64)]) -> TransactionBuilder {
        TransactionBuilder::new(
            payouts,
            Network::Bitcoin,
            funding_for(payouts),
            change_address(),
            fee_rate(1),
        )
    }

    fn pipeline(payouts: Vec<Payout>, funding_value: u64, sat_per_vb: u64) -> TransactionBuilder {
        TransactionBuilder {
            entries: Vec::new(),
            fundings: vec![funding(funding_value)],
            funding_total: Amount::ZERO,
            change_address: address(9_999),
            fee_rate: fee_rate(sat_per_vb),
            payouts,
            allow_dust: false,
            max_weight: Weight::from_wu(MAX_STANDARD_TX_WEIGHT as u64),
            witness: Weight::ZERO,
            leftover: Amount::ZERO,
            outputs: Vec::new(),
            fee: Amount::ZERO,
            weight: Weight::ZERO,
        }
    }

    fn plan(payouts: Vec<Payout>, funding_value: u64, sat_per_vb: u64) -> Result<Plan> {
        pipeline(payouts, funding_value, sat_per_vb).build()
    }

    fn ready(payouts: Vec<Payout>, funding_value: u64, sat_per_vb: u64) -> TransactionBuilder {
        pipeline(payouts, funding_value, sat_per_vb)
            .validate()
            .unwrap()
            .add_payouts()
            .add_change()
            .deduct_fee()
            .unwrap()
            .require_outputs()
            .unwrap()
            .check_weight()
            .unwrap()
    }

    #[track_caller]
    fn check(plan: &Plan, funding: &Funding) {
        let output = plan
            .transaction
            .output
            .iter()
            .map(|output| output.value)
            .sum::<Amount>();

        assert_eq!(output + plan.fee, funding.txout.value);
        assert_eq!(plan.psbt.unsigned_tx, plan.transaction);
        assert_eq!(
            plan.psbt.inputs[0].witness_utxo.as_ref(),
            Some(&funding.txout)
        );
        assert_eq!(
            plan.psbt.unsigned_tx.input[0].previous_output,
            funding.outpoint
        );
        assert_eq!(plan.transaction.input.len(), 1);
        assert_eq!(plan.transaction.lock_time, LockTime::ZERO);
        assert!(plan.transaction.is_explicitly_rbf());
    }

    #[track_caller]
    fn case<T: std::fmt::Debug>(result: Result<T>, expected: &str) {
        assert_eq!(result.unwrap_err().to_string(), expected);
    }

    #[test]
    fn new_classifies_payouts_in_order() {
        let builder = builder(&[unverified(1, 1_000), unverified(2, 100), unverified(3, 0)]);

        assert_eq!(builder.entries().len(), 3);
        assert_eq!(builder.entries()[0].class, Class::Standard);
        assert_eq!(
            builder.entries()[1].class,
            Class::Dust {
                limit: Amount::from_sat(330),
            },
        );
        assert_eq!(
            builder.entries()[2].class,
            Class::Dust {
                limit: Amount::from_sat(330),
            },
            "zero amounts are dust",
        );
        assert_eq!(
            builder.entries()[1].payout.as_ref().unwrap().amount,
            Amount::from_sat(100),
        );
    }

    #[test]
    fn new_classifies_invalid_addresses() {
        let builder = builder(&[
            unverified(1, 1_000),
            unverified(2, 100),
            ("not-an-address".into(), 1_000),
        ]);

        assert_eq!(builder.entries()[0].class, Class::Standard);
        assert!(matches!(builder.entries()[1].class, Class::Dust { .. }));
        assert!(builder.entries()[0].payout.is_some());
        assert!(builder.entries()[2].payout.is_none());

        let Class::Invalid { reason } = &builder.entries()[2].class else {
            panic!("expected invalid class");
        };
        assert!(reason.contains("invalid payout address"), "{reason}");
    }

    #[test]
    fn new_classifies_wrong_network() {
        let builder = TransactionBuilder::new(
            &[unverified(1, 1_000)],
            Network::Regtest,
            funding_for(&[]),
            change_address(),
            fee_rate(1),
        );

        let Class::Invalid { reason } = &builder.entries()[0].class else {
            panic!("expected invalid class");
        };
        assert!(reason.contains("not valid on"), "{reason}");
    }

    #[test]
    fn payable_pays_everything_valid() {
        let payouts = [unverified(1, 1_000), unverified(2, 100), unverified(3, 0)];
        let built = builder(&payouts).build_payable().unwrap();

        assert!(built.trimmed.is_empty());
        assert!(built.plan.includes_dust());
        assert!(!built.plan.is_standard());
        assert_eq!(built.plan.transaction.output.len(), 4);

        let paid = built.plan.transaction.output[..3]
            .iter()
            .map(|output| output.value.to_sat())
            .collect::<Vec<_>>();

        assert_eq!(paid, [1_000, 100, 0]);
    }

    #[test]
    fn standard_skips_dust_and_zero() {
        let payouts = [unverified(1, 1_000), unverified(2, 100), unverified(3, 0)];
        let built = builder(&payouts).build_standard().unwrap();

        assert!(built.trimmed.is_empty());
        assert!(built.plan.is_standard());
        assert_eq!(built.plan.transaction.output.len(), 2);
        assert_eq!(
            built.plan.transaction.output[0].value,
            Amount::from_sat(1_000),
        );
    }

    #[test]
    fn empty_selection_is_rejected() {
        let builder = builder(&[("not-an-address".to_string(), 1_000)]);

        assert!(matches!(builder.build_standard(), Err(Error::EmptyOutputs)));
        assert!(matches!(builder.build_payable(), Err(Error::EmptyOutputs)));
    }

    #[test]
    fn standard_trims_smallest_until_weight_fits() {
        let payouts = (0..2_500)
            .map(|i| unverified(i, 1_000 + u64::from(i as u16)))
            .collect::<Vec<_>>();

        let builder = builder(&payouts);

        let payable = builder.build_payable().unwrap();
        assert!(payable.plan.weight > Weight::from_wu(MAX_STANDARD_TX_WEIGHT as u64));

        let built = builder.build_standard().unwrap();

        assert!(!built.trimmed.is_empty());
        assert!(built.plan.is_standard());
        assert!(built.plan.weight <= Weight::from_wu(MAX_STANDARD_TX_WEIGHT as u64));
        assert_eq!(built.trimmed, (0..built.trimmed.len()).collect::<Vec<_>>());
    }

    #[test]
    fn trimming_is_deterministic() {
        let payouts = (0..2_500)
            .map(|i| unverified(i, 1_000 + u64::from(i as u16)))
            .collect::<Vec<_>>();

        let a = builder(&payouts).build_standard().unwrap();
        let b = builder(&payouts).build_standard().unwrap();

        assert_eq!(a.trimmed, b.trimmed);
        assert_eq!(a.plan.transaction, b.plan.transaction);
    }

    #[test]
    fn kept_payouts_stay_in_entry_order() {
        let payouts = (0..2_500)
            .map(|i| unverified(i, 1_000 + u64::from(i as u16)))
            .collect::<Vec<_>>();

        let built = builder(&payouts).build_standard().unwrap();

        let kept = (0..payouts.len())
            .filter(|index| !built.trimmed.contains(index))
            .collect::<Vec<_>>();

        assert_eq!(
            built.plan.transaction.output.len(),
            kept.len() + 1,
            "one output per kept payout plus change",
        );

        for (output, &index) in built.plan.transaction.output.iter().zip(&kept) {
            let payout = payout(index as u32, 0);
            assert_eq!(output.value, Amount::from_sat(payouts[index].1));
            assert_eq!(output.script_pubkey, payout.address.script_pubkey(),);
        }
    }

    #[test]
    fn payable_exceeding_consensus_weight_is_rejected() {
        let payouts = (0..25_000)
            .map(|i| unverified(i, 1_000))
            .collect::<Vec<_>>();

        assert!(matches!(
            builder(&payouts).build_payable(),
            Err(Error::ExceedsWeight { .. }),
        ));
    }

    #[test]
    fn validate_sets_witness_and_leftover() {
        let builder = pipeline(vec![pay(1, 1_000)], 10_000, 0).validate().unwrap();

        assert_eq!(builder.witness, Weight::from_wu(67));
        assert_eq!(builder.leftover, Amount::from_sat(9_000));
        assert!(builder.outputs.is_empty());
    }

    #[test]
    fn add_payouts_preserves_order() {
        let builder = pipeline(vec![pay(2, 2_000), pay(1, 1_000)], 10_000, 0)
            .validate()
            .unwrap()
            .add_payouts();

        assert_eq!(
            builder.outputs,
            [
                TxOut {
                    value: Amount::from_sat(2_000),
                    script_pubkey: address(2).script_pubkey(),
                },
                TxOut {
                    value: Amount::from_sat(1_000),
                    script_pubkey: address(1).script_pubkey(),
                },
            ]
        );
    }

    #[test]
    fn add_change_requires_leftover_above_dust() {
        #[track_caller]
        fn case(funding: u64, outputs: usize) {
            let builder = pipeline(vec![pay(1, 1_000)], funding, 0)
                .validate()
                .unwrap()
                .add_payouts()
                .add_change();

            assert_eq!(builder.outputs.len(), outputs);
        }

        case(1_000, 1);
        case(1_329, 1);
        case(1_330, 2);
    }

    #[test]
    fn exact_spend_has_no_change() {
        let plan = plan(vec![pay(1, 10_000)], 10_000, 0).unwrap();

        assert_eq!(
            plan.transaction.output,
            [TxOut {
                value: Amount::from_sat(10_000),
                script_pubkey: address(1).script_pubkey(),
            }]
        );
        assert_eq!(plan.fee, Amount::ZERO);
        check(&plan, &funding(10_000));
    }

    #[test]
    fn payouts_with_change() {
        let plan = plan(vec![pay(1, 1_000), pay(2, 2_000)], 10_000, 0).unwrap();

        assert_eq!(plan.fee, Amount::ZERO);
        assert_eq!(
            plan.transaction.output,
            [
                TxOut {
                    value: Amount::from_sat(1_000),
                    script_pubkey: address(1).script_pubkey(),
                },
                TxOut {
                    value: Amount::from_sat(2_000),
                    script_pubkey: address(2).script_pubkey(),
                },
                TxOut {
                    value: Amount::from_sat(7_000),
                    script_pubkey: address(9_999).script_pubkey(),
                },
            ]
        );
        check(&plan, &funding(10_000));
    }

    #[test]
    fn fee_is_deducted_from_change() {
        let plan = plan(vec![pay(1, 1_000), pay(2, 2_000)], 10_000, 1).unwrap();

        assert_eq!(plan.fee, fee_rate(1).fee_wu(plan.weight).unwrap());
        assert_eq!(
            plan.transaction
                .output
                .iter()
                .map(|output| output.value.to_sat())
                .collect::<Vec<_>>(),
            [1_000, 2_000, 7_000 - plan.fee.to_sat()],
        );
        check(&plan, &funding(10_000));
    }

    #[test]
    fn sub_dust_change_folds_into_fee() {
        #[track_caller]
        fn case(sat_per_vb: u64) {
            let plan = plan(vec![pay(1, 1_500), pay(2, 1_500)], 3_300, sat_per_vb).unwrap();

            assert_eq!(plan.transaction.output.len(), 2);
            assert_eq!(plan.fee, Amount::from_sat(300));
            check(&plan, &funding(3_300));
        }

        case(0);
        case(1);
    }

    #[test]
    fn change_dropped_when_fee_exceeds_leftover() {
        let with_change = pipeline(vec![pay(1, 1_000)], 1_400, 3)
            .validate()
            .unwrap()
            .add_payouts()
            .add_change();

        assert!(with_change.estimate().unwrap().1 > Amount::from_sat(400));

        let plan = plan(vec![pay(1, 1_000)], 1_400, 3).unwrap();

        assert_eq!(plan.transaction.output.len(), 1);
        assert_eq!(plan.fee, Amount::from_sat(400));
        assert!(plan.fee >= fee_rate(3).fee_wu(plan.weight).unwrap());
        check(&plan, &funding(1_400));
    }

    #[test]
    fn empty_payouts_sweep_funding_to_change() {
        let plan = plan(vec![], 10_000, 0).unwrap();

        assert_eq!(plan.transaction.output.len(), 1);
        assert_eq!(plan.transaction.output[0].value, Amount::from_sat(10_000));
        assert_eq!(plan.fee, Amount::ZERO);
        check(&plan, &funding(10_000));
    }

    #[test]
    fn below_dust_payouts_are_rejected() {
        #[track_caller]
        fn case(sats: u64) {
            let result = plan(vec![pay(1, sats)], 10_000, 0);

            assert!(result.unwrap_err().to_string().contains("dust"));
        }

        case(1);
        case(329);
    }

    #[test]
    fn dust_limit_payout_is_accepted() {
        let plan = plan(vec![pay(1, 330)], 1_000, 0).unwrap();

        assert_eq!(plan.transaction.output.len(), 2);
        check(&plan, &funding(1_000));
    }

    #[test]
    fn zero_amounts_are_rejected_as_dust() {
        let result = plan(vec![pay(1, 0)], 10_000, 0);

        assert_eq!(
            result.unwrap_err().to_string(),
            format!(
                "payout of 0 sat to {} is below dust limit of 330 sat",
                address(1),
            ),
        );
    }

    #[test]
    fn payouts_exceeding_funding_are_rejected() {
        let result = plan(vec![pay(1, 6_000), pay(2, 5_000)], 10_000, 0);

        case(
            result,
            "payouts sum to 11000 sat but funding is only 10000 sat",
        );
    }

    #[test]
    fn fees_exceeding_leftover_are_rejected() {
        let result = plan(vec![pay(1, 5_000), pay(2, 5_000)], 10_000, 1);

        assert!(result.unwrap_err().to_string().contains("cannot cover fee"));
    }

    #[test]
    fn non_witness_funding_is_rejected() {
        #[track_caller]
        fn case(script: ScriptBuf) {
            let mut builder = pipeline(vec![pay(1, 1_000)], 10_000, 0);
            builder.fundings[0].txout.script_pubkey = script;

            assert_eq!(
                builder.build().unwrap_err().to_string(),
                "funding script must be p2wpkh or p2tr",
            );
        }

        case(ScriptBuf::new_p2pkh(&PubkeyHash::from_byte_array([0; 20])));
        case(ScriptBuf::new_op_return([0; 8]));
    }

    #[test]
    fn ten_thousand_payouts_exceed_standard_weight() {
        let payouts = (1..=10_000).map(|i| pay(i, 1_000)).collect::<Vec<_>>();

        assert!(
            plan(payouts, 10_000_000, 0)
                .unwrap_err()
                .to_string()
                .contains("exceeds maximum of 400000")
        );
    }

    #[test]
    fn overweight_is_allowed_with_flag() {
        let payouts = (1..=10_000).map(|i| pay(i, 1_000)).collect::<Vec<_>>();

        let mut builder = pipeline(payouts, 10_000_000, 0);
        builder.max_weight = Weight::MAX_BLOCK;

        let plan = builder.build().unwrap();

        assert!(plan.weight > Weight::from_wu(MAX_STANDARD_TX_WEIGHT as u64));
        assert_eq!(plan.transaction.output.len(), 10_000);
        check(&plan, &funding(10_000_000));
    }

    #[test]
    fn consensus_weight_limit_is_always_enforced() {
        let payouts = (1..=25_000).map(|i| pay(i, 1_000)).collect::<Vec<_>>();

        let mut builder = pipeline(payouts, 25_000_000, 0);
        builder.max_weight = Weight::MAX_BLOCK;

        assert!(
            builder
                .build()
                .unwrap_err()
                .to_string()
                .contains("exceeds maximum of 4000000")
        );
    }

    #[test]
    fn below_dust_payout_is_allowed_with_flag() {
        let mut builder = pipeline(vec![pay(1, 100)], 10_000, 0);
        builder.allow_dust = true;

        let plan = builder.build().unwrap();

        assert_eq!(plan.transaction.output[0].value, Amount::from_sat(100));
        check(&plan, &funding(10_000));
    }

    #[test]
    fn exceeds_funding_is_rejected_regardless_of_flags() {
        let mut builder = pipeline(vec![pay(1, 6_000), pay(2, 5_000)], 10_000, 0);
        builder.allow_dust = true;
        builder.max_weight = Weight::MAX_BLOCK;

        case(
            builder.build(),
            "payouts sum to 11000 sat but funding is only 10000 sat",
        );
    }

    #[test]
    fn empty_outputs_are_rejected() {
        let result = plan(vec![], 0, 0);

        case(result, "transaction would have no outputs");
    }

    #[test]
    fn duplicate_addresses_are_paid_independently() {
        let plan = plan(vec![pay(1, 500), pay(1, 500)], 2_000, 0).unwrap();

        assert_eq!(plan.transaction.output.len(), 3);
        assert_eq!(
            plan.transaction.output[..2]
                .iter()
                .map(|output| output.value.to_sat())
                .sum::<u64>(),
            1_000,
        );
        check(&plan, &funding(2_000));
    }

    #[test]
    fn planning_is_deterministic() {
        let a = plan(vec![pay(1, 1_000), pay(2, 2_000)], 10_000, 1).unwrap();
        let b = plan(vec![pay(1, 1_000), pay(2, 2_000)], 10_000, 1).unwrap();

        assert_eq!(
            encode::serialize_hex(&a.transaction),
            encode::serialize_hex(&b.transaction),
        );
        assert_eq!(
            encode::serialize_hex(&a.psbt.unsigned_tx),
            encode::serialize_hex(&b.psbt.unsigned_tx),
        );
    }

    #[test]
    fn dummy_outpoint_is_allowed() {
        let mut builder = pipeline(vec![pay(1, 1_000)], 10_000, 0);
        builder.fundings[0].outpoint = OutPoint::null();

        let funding = builder.fundings[0].clone();
        let plan = builder.build().unwrap();

        assert_eq!(plan.transaction.input[0].previous_output, OutPoint::null());
        check(&plan, &funding);
    }

    #[test]
    fn witness_weight_matches_script_type() {
        assert_eq!(
            witness_weight(&address(0).script_pubkey()).unwrap(),
            Weight::from_wu(67)
        );
        assert_eq!(
            witness_weight(&wpkh_script(0)).unwrap(),
            Weight::from_wu(108)
        );

        let taproot = plan(vec![pay(1, 1_000)], 10_000, 0).unwrap();

        let mut builder = pipeline(vec![pay(1, 1_000)], 10_000, 0);
        builder.fundings[0].txout.script_pubkey = wpkh_script(0);

        let wpkh = builder.build().unwrap();

        assert_eq!(wpkh.weight - taproot.weight, Weight::from_wu(41));
    }

    #[test]
    fn overflow_is_rejected() {
        let max = Amount::from_sat(u64::MAX);
        let payouts = vec![
            Payout {
                address: address(1),
                amount: max,
            },
            Payout {
                address: address(2),
                amount: max,
            },
        ];

        let result = plan(payouts, 10_000, 0);

        assert!(result.unwrap_err().to_string().contains("overflow"));
    }

    #[test]
    #[should_panic(expected = "invariant: transaction has outputs")]
    fn invariant_transaction_has_outputs() {
        let mut builder = ready(vec![], 10_000, 0);
        builder.outputs.clear();
        builder.finish().unwrap();
    }

    #[test]
    #[should_panic(expected = "invariant: payouts appear in order with exact amounts")]
    fn invariant_payouts_appear_in_order() {
        let mut builder = ready(vec![pay(1, 1_000), pay(2, 2_000)], 10_000, 0);
        builder.outputs.swap(0, 1);
        builder.finish().unwrap();
    }

    #[test]
    #[should_panic(expected = "invariant: only non-payout output is change")]
    fn invariant_only_non_payout_output_is_change() {
        let mut builder = ready(vec![pay(1, 1_000)], 10_000, 0);
        builder.outputs.last_mut().unwrap().script_pubkey = address(2).script_pubkey();
        builder.finish().unwrap();
    }

    #[test]
    #[should_panic(expected = "invariant: only non-payout output is change")]
    fn invariant_change_appears_at_most_once() {
        let mut builder = ready(vec![pay(1, 1_000)], 10_000, 0);
        let change = builder.outputs.last().unwrap().clone();
        builder.outputs.push(change);
        builder.finish().unwrap();
    }

    #[test]
    #[should_panic(expected = "invariant: all outputs are above dust limit")]
    fn invariant_outputs_are_above_dust() {
        let mut builder = ready(vec![pay(1, 1_000)], 10_000, 0);
        builder.outputs.last_mut().unwrap().value = Amount::from_sat(1);
        builder.finish().unwrap();
    }

    #[test]
    #[should_panic(expected = "invariant: value is conserved")]
    fn invariant_value_is_conserved() {
        let mut builder = ready(vec![pay(1, 1_000)], 10_000, 1);
        builder.fee += Amount::from_sat(1);
        builder.finish().unwrap();
    }

    #[test]
    #[should_panic(expected = "invariant: weight estimate matches transaction")]
    fn invariant_weight_estimate_matches_transaction() {
        let mut builder = ready(vec![pay(1, 1_000)], 10_000, 1);
        builder.weight += Weight::from_wu(1);
        builder.finish().unwrap();
    }

    #[test]
    #[should_panic(expected = "invariant: weight is within max")]
    fn invariant_weight_is_within_max() {
        let payouts = (1..=3_000).map(|i| pay(i, 1_000)).collect::<Vec<_>>();

        pipeline(payouts, 3_000_000, 0)
            .validate()
            .unwrap()
            .add_payouts()
            .add_change()
            .deduct_fee()
            .unwrap()
            .require_outputs()
            .unwrap()
            .finish()
            .unwrap();
    }

    #[test]
    #[should_panic(expected = "invariant: fee meets fee rate")]
    fn invariant_fee_meets_fee_rate() {
        let mut builder = ready(vec![pay(1, 1_000)], 10_000, 1);
        builder.outputs.last_mut().unwrap().value += builder.fee;
        builder.fee = Amount::ZERO;
        builder.finish().unwrap();
    }

    #[test]
    #[should_panic(expected = "invariant: change absorbs excess fee")]
    fn invariant_change_absorbs_excess_fee() {
        let mut builder = ready(vec![pay(1, 1_000)], 10_000, 1);
        builder.outputs.last_mut().unwrap().value -= Amount::from_sat(1);
        builder.fee += Amount::from_sat(1);
        builder.finish().unwrap();
    }

    #[test]
    fn base_tx_weight_plus_input_matches_signed_weight() {
        for count in [1usize, 252, 253, 2_500] {
            let payouts = (1..=count).map(|i| pay(i, 1_000)).collect::<Vec<_>>();
            let outputs_bytes: usize = payouts
                .iter()
                .map(|p| txout_serialized_bytes(&p.address.script_pubkey()))
                .sum();
            let script = funding(10_000_000).txout.script_pubkey;
            let witness = witness_weight(&script).unwrap();
            let in_weight = input_weight(&script).unwrap();
            let tx = Transaction {
                version: Version::TWO,
                lock_time: LockTime::ZERO,
                input: vec![TxIn {
                    previous_output: OutPoint::null(),
                    script_sig: ScriptBuf::new(),
                    sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                    witness: Witness::new(),
                }],
                output: payouts
                    .iter()
                    .map(|p| TxOut {
                        value: p.amount,
                        script_pubkey: p.address.script_pubkey(),
                    })
                    .collect(),
            };
            assert_eq!(
                base_tx_weight(count, outputs_bytes) + in_weight,
                signed_weight(&tx, witness),
                "mismatch for {count} outputs"
            );
        }
    }

    fn ok_change(_: usize) -> std::result::Result<Address, std::convert::Infallible> {
        Ok(change_address())
    }

    #[test]
    fn classify_separates_standard_dust_and_invalid() {
        let payouts = [
            unverified(1, 1_000),
            unverified(2, 100),
            ("foo".to_string(), 5_000),
        ];
        let entries = classify(&payouts, Network::Bitcoin);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].class, Class::Standard);
        assert!(matches!(entries[1].class, Class::Dust { .. }));
        assert!(matches!(entries[2].class, Class::Invalid { .. }));
    }

    #[test]
    fn built_reports_included_and_plan_change() {
        let payouts = [
            unverified(1, 1_000),
            unverified(2, 100),
            unverified(3, 2_000),
        ];
        let built = builder(&payouts).build_standard().unwrap();
        assert_eq!(built.included, vec![0, 2]);
        assert!(built.trimmed.is_empty());
        assert_eq!(
            built.plan.change,
            Some(built.plan.transaction.output[2].value)
        );
    }

    fn test_utxo(vout: u32, sats: u64) -> Funding {
        Funding {
            outpoint: OutPoint {
                txid: Txid::from_byte_array([2; 32]),
                vout,
            },
            txout: TxOut {
                value: Amount::from_sat(sats),
                script_pubkey: ScriptBuf::new_witness_program(
                    &WitnessProgram::new(WitnessVersion::V1, &[0; 32]).unwrap(),
                ),
            },
        }
    }

    #[test]
    fn plan_standard_selects_largest_first_and_consolidate_spends_all() {
        let payouts = [unverified(1, 25_000)];
        let utxos = vec![
            test_utxo(0, 50_000),
            test_utxo(1, 40_000),
            test_utxo(2, 30_000),
            test_utxo(3, 20_000),
        ];

        let minimal = plan_standard(
            &payouts,
            Network::Bitcoin,
            &utxos,
            ok_change,
            fee_rate(1),
            PlanOptions::default(),
        )
        .unwrap();
        assert_eq!(minimal.transactions.len(), 1);
        assert_eq!(minimal.transactions[0].fundings.len(), 1);
        assert_eq!(minimal.transactions[0].fundings[0].outpoint.vout, 0);
        assert_eq!(minimal.transactions[0].schedule, Schedule::Immediate);
        assert_eq!(minimal.unused_utxos.len(), 3);
        assert!(minimal.trimmed.is_empty());

        let consolidated = plan_standard(
            &payouts,
            Network::Bitcoin,
            &utxos,
            ok_change,
            fee_rate(1),
            PlanOptions {
                policy: SelectionPolicy::Consolidate,
                max_outputs: None,
            },
        )
        .unwrap();
        assert_eq!(consolidated.transactions.len(), 1);
        assert_eq!(consolidated.transactions[0].fundings.len(), 4);
        assert!(consolidated.unused_utxos.is_empty());
    }

    #[test]
    fn plan_standard_splits_overweight_across_multi_input_parallel_batches() {
        let payouts = (0..3_000)
            .map(|i| unverified(i, 1_000 + u64::from(i)))
            .collect::<Vec<_>>();
        let utxos = (0..6).map(|i| test_utxo(i, 3_000_000)).collect::<Vec<_>>();

        let planned = plan_standard(
            &payouts,
            Network::Bitcoin,
            &utxos,
            ok_change,
            fee_rate(1),
            PlanOptions::default(),
        )
        .unwrap();

        assert_eq!(planned.transactions.len(), 2);
        assert!(planned.trimmed.is_empty());
        let total_included: usize = planned.transactions.iter().map(|t| t.included.len()).sum();
        assert_eq!(total_included, 3_000);
        for tx in &planned.transactions {
            assert!(tx.plan.is_standard());
            assert_eq!(tx.schedule, Schedule::Immediate);
            assert!(!tx.fundings.is_empty());
        }
    }

    #[test]
    fn plan_standard_chains_from_change_when_single_utxo_exceeds_standard_weight() {
        let payouts = (0..3_000)
            .map(|i| unverified(i, 1_000 + u64::from(i)))
            .collect::<Vec<_>>();
        let utxos = vec![test_utxo(0, 50_000_000)];

        let planned = plan_standard(
            &payouts,
            Network::Bitcoin,
            &utxos,
            ok_change,
            fee_rate(1),
            PlanOptions::default(),
        )
        .unwrap();

        assert_eq!(planned.transactions.len(), 2);
        assert!(planned.trimmed.is_empty());
        assert_eq!(planned.transactions[0].schedule, Schedule::Immediate);
        assert_eq!(
            planned.transactions[1].schedule,
            Schedule::AfterConfirmation { parents: vec![0] }
        );
        assert_eq!(
            planned.transactions[1].fundings[0].outpoint.txid,
            planned.transactions[0].plan.transaction.compute_txid()
        );
    }

    #[test]
    fn plan_standard_merges_multiple_pending_changes() {
        let payouts = [
            unverified(1, 100_000),
            unverified(2, 100_000),
            unverified(3, 150_000),
        ];
        let utxos = vec![test_utxo(0, 190_000), test_utxo(1, 190_000)];

        let planned = plan_standard(
            &payouts,
            Network::Bitcoin,
            &utxos,
            ok_change,
            fee_rate(1),
            PlanOptions {
                policy: SelectionPolicy::MinimizeWeight,
                max_outputs: Some(2),
            },
        )
        .unwrap();

        assert!(planned.trimmed.is_empty());
        assert_eq!(planned.transactions.len(), 3);
        assert_eq!(
            planned.transactions[2].schedule,
            Schedule::AfterMempoolParent {
                parents: vec![0, 1]
            }
        );
    }

    #[test]
    fn plan_standard_respects_max_outputs_parallel_and_chained() {
        let payouts = (0..25)
            .map(|i| unverified(i, 2_000 + u64::from(i)))
            .collect::<Vec<_>>();

        let parallel_utxos = (0..5).map(|i| test_utxo(i, 100_000)).collect::<Vec<_>>();
        let parallel = plan_standard(
            &payouts,
            Network::Bitcoin,
            &parallel_utxos,
            ok_change,
            fee_rate(1),
            PlanOptions {
                policy: SelectionPolicy::MinimizeWeight,
                max_outputs: Some(10),
            },
        )
        .unwrap();

        assert_eq!(parallel.transactions.len(), 3);
        assert!(parallel.trimmed.is_empty());
        for tx in &parallel.transactions {
            assert!(tx.plan.transaction.output.len() <= 10);
            assert_eq!(tx.schedule, Schedule::Immediate);
        }

        let chained = plan_standard(
            &payouts,
            Network::Bitcoin,
            &[test_utxo(0, 500_000)],
            ok_change,
            fee_rate(1),
            PlanOptions {
                policy: SelectionPolicy::MinimizeWeight,
                max_outputs: Some(10),
            },
        )
        .unwrap();

        assert_eq!(chained.transactions.len(), 3);
        assert!(chained.trimmed.is_empty());
        assert_eq!(chained.transactions[0].schedule, Schedule::Immediate);
        assert_eq!(
            chained.transactions[1].schedule,
            Schedule::AfterMempoolParent { parents: vec![0] }
        );
        assert_eq!(
            chained.transactions[2].schedule,
            Schedule::AfterMempoolParent { parents: vec![1] }
        );
        for tx in &chained.transactions {
            assert!(tx.plan.transaction.output.len() <= 10);
        }
    }

    #[test]
    fn plan_standard_errors() {
        let one = [unverified(1, 10_000)];
        let dust_only = [unverified(1, 100)];

        #[track_caller]
        fn case(
            payouts: &[(String, u64)],
            utxos: &[Funding],
            rate: FeeRate,
            options: PlanOptions,
            expected: &str,
        ) {
            let err = plan_standard(payouts, Network::Bitcoin, utxos, ok_change, rate, options)
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "expected {expected:?}, got {err:?}");
        }

        case(
            &one,
            &[test_utxo(0, 50_000)],
            fee_rate(1),
            PlanOptions {
                policy: SelectionPolicy::MinimizeWeight,
                max_outputs: Some(0),
            },
            "no outputs",
        );
        case(
            &one,
            &[test_utxo(0, 50_000)],
            fee_rate(1),
            PlanOptions {
                policy: SelectionPolicy::MinimizeWeight,
                max_outputs: Some(1),
            },
            "max_outputs must be at least 2",
        );
        case(
            &dust_only,
            &[test_utxo(0, 50_000)],
            fee_rate(1),
            PlanOptions::default(),
            "no outputs",
        );
        case(
            &one,
            &[],
            fee_rate(1),
            PlanOptions::default(),
            "funding is only 0 sat",
        );
        case(
            &one,
            &[test_utxo(0, 5_000)],
            fee_rate(1),
            PlanOptions::default(),
            "funding is only 5000 sat",
        );
        case(
            &one,
            &[test_utxo(0, 10_010)],
            fee_rate(10),
            PlanOptions::default(),
            "cannot cover fee",
        );

        let too_many_small = (0..2_000u32)
            .map(|vout| test_utxo(vout, 1_000))
            .collect::<Vec<_>>();
        case(
            &[unverified(1, 1_800_000)],
            &too_many_small,
            fee_rate(1),
            PlanOptions::default(),
            "exceeds maximum of 400000",
        );

        case(
            &one,
            &[test_utxo(0, u64::MAX), test_utxo(1, u64::MAX)],
            fee_rate(1),
            PlanOptions::default(),
            "overflow",
        );

        let err = plan_standard(
            &one,
            Network::Bitcoin,
            &[test_utxo(0, 50_000)],
            |_| Err::<Address, _>("foo"),
            fee_rate(1),
            PlanOptions::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("foo"), "{err}");
    }

    #[test]
    fn with_fundings_combines_multiple_inputs() {
        let payouts = [unverified(1, 40_000), unverified(2, 30_000)];
        let fundings = vec![
            Funding {
                outpoint: OutPoint {
                    txid: Txid::from_byte_array([4; 32]),
                    vout: 0,
                },
                txout: TxOut {
                    value: Amount::from_sat(50_000),
                    script_pubkey: address(0).script_pubkey(),
                },
            },
            Funding {
                outpoint: OutPoint {
                    txid: Txid::from_byte_array([5; 32]),
                    vout: 1,
                },
                txout: TxOut {
                    value: Amount::from_sat(50_000),
                    script_pubkey: wpkh_script(0),
                },
            },
        ];

        let built = TransactionBuilder::with_fundings(
            &payouts,
            Network::Bitcoin,
            fundings.clone(),
            change_address(),
            fee_rate(2),
        )
        .build_standard()
        .unwrap();

        assert_eq!(built.plan.transaction.input.len(), 2);
        assert_eq!(built.plan.psbt.inputs.len(), 2);
        assert_eq!(
            built.plan.psbt.inputs[0].witness_utxo,
            Some(fundings[0].txout.clone())
        );
        assert_eq!(
            built.plan.psbt.inputs[1].witness_utxo,
            Some(fundings[1].txout.clone())
        );
        assert_eq!(built.included, vec![0, 1]);
        assert!(built.plan.change.is_some());
        assert_eq!(
            built
                .plan
                .transaction
                .output
                .iter()
                .map(|o| o.value)
                .sum::<Amount>()
                + built.plan.fee,
            Amount::from_sat(100_000)
        );
    }

    #[test]
    fn plan_standard_consolidate_skips_negative_effective_value_utxos() {
        let payouts = [unverified(1, 50_000)];
        let mut utxos = vec![test_utxo(0, 100_000)];
        for vout in 1..=200 {
            utxos.push(test_utxo(vout, 100));
        }

        let planned = plan_standard(
            &payouts,
            Network::Bitcoin,
            &utxos,
            ok_change,
            fee_rate(10),
            PlanOptions {
                policy: SelectionPolicy::Consolidate,
                max_outputs: None,
            },
        )
        .unwrap();

        assert_eq!(planned.transactions.len(), 1);
        assert_eq!(planned.transactions[0].fundings.len(), 1);
        assert_eq!(planned.transactions[0].fundings[0].outpoint.vout, 0);
        assert_eq!(planned.unused_utxos.len(), 200);
    }

    #[test]
    fn plan_standard_consolidate_handles_tight_weight_without_change() {
        let script = address(1).script_pubkey();
        let in_wu = input_weight(&script).unwrap().to_wu();
        let base_no_change = base_tx_weight(1, txout_serialized_bytes(&script)).to_wu();
        let max_inputs = ((MAX_STANDARD_TX_WEIGHT as u64 - base_no_change - 8) / in_wu) as usize;
        let total_w = Weight::from_wu(
            base_no_change + (max_inputs as u64) * in_wu + varint_extra_wu(max_inputs),
        );
        assert!(total_w.to_wu() <= MAX_STANDARD_TX_WEIGHT as u64);
        assert!(
            total_w.to_wu()
                + (txout_serialized_bytes(&change_address().script_pubkey()) as u64 * 4)
                > MAX_STANDARD_TX_WEIGHT as u64
        );

        let utxo_val = 1_000u64;
        let utxos = (0..max_inputs as u32)
            .map(|vout| test_utxo(vout, utxo_val))
            .collect::<Vec<_>>();
        let exact_fee = fee_rate(1).fee_wu(total_w).unwrap().to_sat();
        let payout_sats = (max_inputs as u64) * utxo_val - exact_fee;

        let planned = plan_standard(
            &[unverified(1, payout_sats)],
            Network::Bitcoin,
            &utxos,
            ok_change,
            fee_rate(1),
            PlanOptions {
                policy: SelectionPolicy::Consolidate,
                max_outputs: None,
            },
        )
        .unwrap();

        assert_eq!(planned.transactions.len(), 1);
        assert_eq!(planned.transactions[0].fundings.len(), max_inputs);
        assert_eq!(planned.transactions[0].plan.change, None);
    }

    #[test]
    fn plan_standard_accounts_for_varint_fee_above_252_inputs() {
        let rate = fee_rate(10);
        let in_w = input_weight(&address(0).script_pubkey()).unwrap();
        let base_w = base_tx_weight(1, txout_serialized_bytes(&address(1).script_pubkey()));
        let w_253 = Weight::from_wu(base_w.to_wu() + 253 * in_w.to_wu() + varint_extra_wu(253));
        let fee_253 = rate.fee_wu(w_253).unwrap().to_sat();
        let utxo_val = 10_000u64;
        let utxos = (0..253u32)
            .map(|vout| test_utxo(vout, utxo_val))
            .collect::<Vec<_>>();
        let payout_amount = 253 * utxo_val - fee_253 + 1;
        let payouts = [unverified(1, payout_amount)];

        assert!(matches!(
            plan_standard(
                &payouts,
                Network::Bitcoin,
                &utxos,
                ok_change,
                rate,
                PlanOptions::default(),
            ),
            Err(Error::InsufficientForFee { .. })
        ));

        let mut utxos_with_extra = utxos;
        utxos_with_extra.push(test_utxo(253, utxo_val));
        let planned = plan_standard(
            &payouts,
            Network::Bitcoin,
            &utxos_with_extra,
            ok_change,
            rate,
            PlanOptions::default(),
        )
        .unwrap();
        assert_eq!(planned.transactions.len(), 1);
        assert!(planned.transactions[0].plan.is_standard());
    }

    #[test]
    fn plan_standard_trims_when_funding_is_partial() {
        let payouts = [
            unverified(1, 200_000),
            unverified(2, 50_000),
            unverified(3, 30_000),
        ];
        let utxos = vec![test_utxo(0, 100_000)];

        let planned = plan_standard(
            &payouts,
            Network::Bitcoin,
            &utxos,
            ok_change,
            fee_rate(1),
            PlanOptions::default(),
        )
        .unwrap();

        assert_eq!(planned.transactions.len(), 1);
        assert_eq!(planned.transactions[0].included, vec![1, 2]);
        assert_eq!(planned.transactions[0].change_index, Some(0));
        assert_eq!(planned.trimmed, vec![0]);
    }

    #[test]
    fn plan_standard_prefers_lower_weight_p2tr_over_p2wpkh() {
        let payouts = [unverified(1, 20_000)];
        let utxos = vec![
            Funding {
                outpoint: OutPoint {
                    txid: Txid::from_byte_array([7; 32]),
                    vout: 0,
                },
                txout: TxOut {
                    value: Amount::from_sat(100_000),
                    script_pubkey: wpkh_script(0),
                },
            },
            Funding {
                outpoint: OutPoint {
                    txid: Txid::from_byte_array([7; 32]),
                    vout: 1,
                },
                txout: TxOut {
                    value: Amount::from_sat(100_000),
                    script_pubkey: address(0).script_pubkey(),
                },
            },
        ];

        let planned = plan_standard(
            &payouts,
            Network::Bitcoin,
            &utxos,
            ok_change,
            fee_rate(1),
            PlanOptions::default(),
        )
        .unwrap();

        assert_eq!(planned.transactions.len(), 1);
        assert_eq!(planned.transactions[0].fundings.len(), 1);
        assert_eq!(planned.transactions[0].fundings[0].outpoint.vout, 1);
    }

    #[test]
    fn with_fundings_rejects_duplicate_outpoints() {
        let payouts = [unverified(1, 10_000)];
        let dup = test_utxo(0, 50_000);

        assert!(matches!(
            TransactionBuilder::with_fundings(
                &payouts,
                Network::Bitcoin,
                vec![dup.clone(), dup.clone()],
                change_address(),
                fee_rate(1),
            )
            .build_standard(),
            Err(Error::DuplicateFunding { .. })
        ));

        assert!(matches!(
            plan_standard(
                &payouts,
                Network::Bitcoin,
                &[dup.clone(), dup],
                ok_change,
                fee_rate(1),
                PlanOptions::default(),
            ),
            Err(Error::DuplicateFunding { .. })
        ));
    }
}
