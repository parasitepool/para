use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct OrderEntry {
    pub(crate) status: OrderStatus,
    #[serde(default)]
    pub(crate) review: Review,
    pub(crate) upstream_target: UpstreamTarget,
    pub(crate) bucket: Option<BucketEntry>,
    #[serde(default)]
    pub(crate) sink: Option<SinkEntry>,
    #[serde(default)]
    pub(crate) referrer: Option<String>,
    pub(crate) created_at_secs: f64,
    pub(crate) stats: StatsEntry,
}

impl OrderEntry {
    pub(crate) fn kind(&self) -> OrderKind {
        if self.bucket.is_some() {
            OrderKind::Bucket
        } else if self.sink.is_some() {
            OrderKind::FundedSink
        } else {
            OrderKind::StaticSink
        }
    }

    pub(crate) fn tap_id(&self) -> Option<u32> {
        self.bucket
            .as_ref()
            .and_then(|bucket| bucket.tap_id)
            .or_else(|| self.sink.as_ref().map(|sink| sink.tap_id))
    }

    pub(crate) fn payment_address(&self) -> Option<&Address<NetworkUnchecked>> {
        self.bucket
            .as_ref()
            .map(|bucket| &bucket.address)
            .or_else(|| self.sink.as_ref().map(|sink| &sink.address))
    }

    pub(crate) fn payment_amount(&self) -> Option<Amount> {
        self.bucket
            .as_ref()
            .map(|bucket| Amount::from_sat(bucket.amount_sat))
            .or_else(|| {
                self.sink
                    .as_ref()
                    .map(|sink| Amount::from_sat(sink.amount_sat))
            })
    }

    pub(crate) fn requested_hash_days(&self) -> Option<HashDays> {
        self.bucket
            .as_ref()
            .map(|bucket| bucket.target)
            .or_else(|| self.sink.as_ref().map(|sink| sink.target))
    }

    pub(crate) fn target_hashrate(&self) -> Option<HashRate> {
        self.bucket
            .as_ref()
            .map(|bucket| Bucket::from(bucket).target_hashrate())
    }

    pub(crate) fn hash_price(&self) -> Option<HashPrice> {
        self.bucket
            .as_ref()
            .map(|bucket| HashPrice::from_total(Amount::from_sat(bucket.amount_sat), bucket.target))
            .or_else(|| {
                self.sink.as_ref().map(|sink| {
                    HashPrice::from_total(Amount::from_sat(sink.amount_sat), sink.target)
                })
            })
    }

    pub(crate) fn created_at_height(&self) -> Option<u32> {
        self.bucket
            .as_ref()
            .map(|bucket| bucket.created_at_height)
            .or_else(|| self.sink.as_ref().map(|sink| sink.created_at_height))
    }

    pub(crate) fn end_height(&self) -> Option<u32> {
        self.sink.as_ref().map(|sink| sink.end_height)
    }

    pub(crate) fn parent_order_id(&self) -> Option<u32> {
        self.sink.as_ref().and_then(|sink| sink.parent_order_id)
    }

    pub(crate) fn remaining_amount(&self, delivered: HashWork) -> Option<Amount> {
        self.sink.as_ref().map(|sink| {
            if self.status == OrderStatus::Fulfilled {
                Amount::ZERO
            } else {
                sink.remaining_amount(delivered)
            }
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BucketEntry {
    pub(crate) target: HashDays,
    pub(crate) hash_rate: Option<HashRate>,
    pub(crate) address: Address<NetworkUnchecked>,
    pub(crate) derivation_index: u32,
    pub(crate) amount_sat: u64,
    pub(crate) created_at_height: u32,
    #[serde(default)]
    pub(crate) outpoint: Option<OutPoint>,
    #[serde(default)]
    pub(crate) tap_id: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SinkEntry {
    pub(crate) tap_id: u32,
    pub(crate) address: Address<NetworkUnchecked>,
    pub(crate) derivation_index: u32,
    pub(crate) amount_sat: u64,
    pub(crate) target: HashDays,
    pub(crate) created_at_height: u32,
    pub(crate) end_height: u32,
    pub(crate) outpoint: OutPoint,
    #[serde(default)]
    pub(crate) parent_order_id: Option<u32>,
}

impl SinkEntry {
    pub(crate) fn remaining_amount(&self, delivered: HashWork) -> Amount {
        router::order::remaining_amount(Amount::from_sat(self.amount_sat), self.target, delivered)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct TapEntry {
    pub(crate) status: TapStatus,
    #[serde(default)]
    pub(crate) kind: TapKind,
    pub(crate) upstream_target: UpstreamTarget,
    pub(crate) address: Address<NetworkUnchecked>,
    pub(crate) derivation_index: u32,
    #[serde(default)]
    pub(crate) referrer: Option<String>,
    pub(crate) created_at_secs: f64,
    pub(crate) created_at_height: u32,
    #[serde(default)]
    pub(crate) processed_outpoints: BTreeMap<OutPoint, u32>,
    #[serde(default)]
    pub(crate) rollover_orders: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StatsEntry {
    pub(crate) accepted_shares: u64,
    pub(crate) rejected_shares: u64,
    pub(crate) accepted_work: HashWork,
    pub(crate) rejected_work: HashWork,
    pub(crate) last_share_secs: Option<f64>,
    pub(crate) best_share: Option<Difficulty>,
    pub(crate) dsps_1m: DecayingAverageEntry,
    pub(crate) dsps_5m: DecayingAverageEntry,
    pub(crate) dsps_15m: DecayingAverageEntry,
    pub(crate) dsps_1hr: DecayingAverageEntry,
    pub(crate) dsps_6hr: DecayingAverageEntry,
    pub(crate) dsps_1d: DecayingAverageEntry,
    pub(crate) dsps_7d: DecayingAverageEntry,
    pub(crate) sps_1m: DecayingAverageEntry,
    pub(crate) sps_5m: DecayingAverageEntry,
    pub(crate) sps_15m: DecayingAverageEntry,
    pub(crate) sps_1hr: DecayingAverageEntry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DecayingAverageEntry {
    pub(crate) value: f64,
    pub(crate) window_secs: f64,
    pub(crate) last_update_secs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WorkerEntry {
    pub(crate) workername: String,
    pub(crate) stats: StatsEntry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct UserEntry {
    pub(crate) authorized_secs: u64,
    pub(crate) workers: Vec<WorkerEntry>,
}

#[cfg(test)]
mod tests {
    use {super::*, crate::epoch::instant_to_epoch_secs};

    fn test_address() -> Address<NetworkUnchecked> {
        "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc"
            .parse()
            .unwrap()
    }

    fn test_stats(now: Instant) -> Stats {
        let mut stats = Stats::new();
        stats.record_accepted(Difficulty::from(100.0), Difficulty::from(200.0), now);
        stats.record_rejected(Difficulty::from(50.0));
        stats
    }

    #[test]
    fn order_entry_cbor_round_trips() {
        let now = Instant::now();
        let entry = OrderEntry {
            status: OrderStatus::Active,
            review: Review::Clean,
            upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333"
                .parse()
                .unwrap(),
            bucket: Some(BucketEntry {
                target: HashDays::new(1.0).unwrap(),
                hash_rate: None,
                address: test_address(),
                derivation_index: 9,
                amount_sat: 1_000,
                created_at_height: 100,
                outpoint: None,
                tap_id: None,
            }),
            sink: None,
            referrer: Some("foo".into()),
            created_at_secs: instant_to_epoch_secs(now, now),
            stats: test_stats(now).to_entry(now),
        };

        let mut bytes = Vec::new();
        ciborium::into_writer(&entry, &mut bytes).unwrap();
        let decoded: OrderEntry = ciborium::from_reader(bytes.as_slice()).unwrap();

        assert_eq!(decoded.status, OrderStatus::Active);
        assert_eq!(decoded.bucket.unwrap().derivation_index, 9);
        assert_eq!(decoded.referrer.as_deref(), Some("foo"));
        assert_eq!(decoded.stats.accepted_shares, 1);
        assert_eq!(decoded.stats.rejected_shares, 1);
    }

    #[test]
    fn order_entry_decodes_legacy_record_without_review_or_referrer() {
        #[derive(Serialize)]
        struct Legacy {
            status: OrderStatus,
            upstream_target: UpstreamTarget,
            bucket: Option<BucketEntry>,
            created_at_secs: f64,
            stats: StatsEntry,
        }

        let now = Instant::now();
        let legacy = Legacy {
            status: OrderStatus::Expired,
            upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333"
                .parse()
                .unwrap(),
            bucket: None,
            created_at_secs: instant_to_epoch_secs(now, now),
            stats: test_stats(now).to_entry(now),
        };

        let mut bytes = Vec::new();
        ciborium::into_writer(&legacy, &mut bytes).unwrap();
        let decoded: OrderEntry = ciborium::from_reader(bytes.as_slice()).unwrap();

        assert_eq!(decoded.status, OrderStatus::Expired);
        assert_eq!(decoded.review, Review::Clean);
        assert!(decoded.sink.is_none());
        assert_eq!(decoded.referrer, None);
    }

    #[test]
    fn sink_order_entry_cbor_round_trips() {
        let now = Instant::now();
        let outpoint = OutPoint {
            txid: Txid::from_byte_array([2; 32]),
            vout: 1,
        };

        for parent_order_id in [None, Some(1)] {
            let entry = OrderEntry {
                status: OrderStatus::Active,
                review: Review::Clean,
                upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@bar:3333"
                    .parse()
                    .unwrap(),
                bucket: None,
                sink: Some(SinkEntry {
                    tap_id: 3,
                    address: test_address(),
                    derivation_index: 7,
                    amount_sat: 100_000,
                    target: HashDays::new(100.0 * PETA).unwrap(),
                    created_at_height: 100,
                    end_height: 2016,
                    outpoint,
                    parent_order_id,
                }),
                referrer: Some("foo".into()),
                created_at_secs: instant_to_epoch_secs(now, now),
                stats: test_stats(now).to_entry(now),
            };

            let mut bytes = Vec::new();
            ciborium::into_writer(&entry, &mut bytes).unwrap();
            let decoded: OrderEntry = ciborium::from_reader(bytes.as_slice()).unwrap();

            let sink = decoded.sink.unwrap();
            assert_eq!(sink.tap_id, 3);
            assert_eq!(sink.amount_sat, 100_000);
            assert_eq!(sink.target, HashDays::new(100.0 * PETA).unwrap());
            assert_eq!(sink.end_height, 2016);
            assert_eq!(sink.outpoint, outpoint);
            assert_eq!(sink.parent_order_id, parent_order_id);
            assert_eq!(decoded.referrer.as_deref(), Some("foo"));
        }
    }

    #[test]
    fn bucket_entry_decodes_legacy_record_without_hash_rate() {
        #[derive(Serialize)]
        struct Legacy {
            target: HashDays,
            address: Address<NetworkUnchecked>,
            derivation_index: u32,
            amount_sat: u64,
            created_at_height: u32,
        }

        let legacy = Legacy {
            target: HashDays::new(1.0).unwrap(),
            address: test_address(),
            derivation_index: 9,
            amount_sat: 1_000,
            created_at_height: 100,
        };

        let mut bytes = Vec::new();
        ciborium::into_writer(&legacy, &mut bytes).unwrap();
        let decoded: BucketEntry = ciborium::from_reader(bytes.as_slice()).unwrap();

        assert_eq!(decoded.hash_rate, None);
        assert_eq!(decoded.derivation_index, 9);
        assert_eq!(decoded.outpoint, None);
        assert_eq!(decoded.tap_id, None);
    }

    #[test]
    fn tap_entry_cbor_round_trips() {
        let now = Instant::now();
        let outpoint = OutPoint {
            txid: Txid::from_byte_array([1; 32]),
            vout: 2,
        };
        let entry = TapEntry {
            status: TapStatus::Active,
            kind: TapKind::Sink,
            upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@bar:3333"
                .parse()
                .unwrap(),
            address: test_address(),
            derivation_index: 4,
            referrer: Some("bar".into()),
            created_at_secs: instant_to_epoch_secs(now, now),
            created_at_height: 55,
            processed_outpoints: BTreeMap::from([(outpoint, 12)]),
            rollover_orders: vec![15],
        };

        let mut bytes = Vec::new();
        ciborium::into_writer(&entry, &mut bytes).unwrap();
        let decoded: TapEntry = ciborium::from_reader(bytes.as_slice()).unwrap();

        assert_eq!(decoded.status, TapStatus::Active);
        assert_eq!(decoded.kind, TapKind::Sink);
        assert_eq!(decoded.derivation_index, 4);
        assert_eq!(decoded.referrer.as_deref(), Some("bar"));
        assert_eq!(decoded.created_at_height, 55);
        assert_eq!(decoded.processed_outpoints.get(&outpoint), Some(&12));
        assert_eq!(decoded.rollover_orders, vec![15]);
    }

    #[test]
    fn tap_entry_decodes_legacy_record_without_kind_or_referrer() {
        #[derive(Serialize)]
        struct Legacy {
            status: TapStatus,
            upstream_target: UpstreamTarget,
            address: Address<NetworkUnchecked>,
            derivation_index: u32,
            created_at_secs: f64,
            created_at_height: u32,
            processed_outpoints: BTreeMap<OutPoint, u32>,
        }

        let now = Instant::now();
        let legacy = Legacy {
            status: TapStatus::Active,
            upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@bar:3333"
                .parse()
                .unwrap(),
            address: test_address(),
            derivation_index: 4,
            created_at_secs: instant_to_epoch_secs(now, now),
            created_at_height: 55,
            processed_outpoints: BTreeMap::new(),
        };

        let mut bytes = Vec::new();
        ciborium::into_writer(&legacy, &mut bytes).unwrap();
        let decoded: TapEntry = ciborium::from_reader(bytes.as_slice()).unwrap();

        assert_eq!(decoded.status, TapStatus::Active);
        assert_eq!(decoded.derivation_index, 4);
        assert_eq!(decoded.kind, TapKind::Bucket);
        assert_eq!(decoded.referrer, None);
        assert!(decoded.rollover_orders.is_empty());
    }

    #[test]
    fn stats_entry_round_trip_preserves_values() {
        let now = Instant::now();
        let stats = test_stats(now);
        let restored = Stats::from_entry(stats.to_entry(now)).unwrap();

        assert_eq!(restored.accepted_shares, stats.accepted_shares);
        assert_eq!(restored.rejected_shares, stats.rejected_shares);
        assert_eq!(restored.accepted_work, stats.accepted_work);
        assert_eq!(restored.rejected_work, stats.rejected_work);
        assert_eq!(restored.best_share, stats.best_share);
        assert!(restored.last_share.is_some());
    }

    #[test]
    fn decay_entry_restore_applies_elapsed_decay() {
        let average = DecayingAverage::restore(
            10.0,
            Duration::from_secs(60),
            Instant::now() - Duration::from_secs(60),
        );

        let restored = DecayingAverage::from_entry(average.to_entry(Instant::now())).unwrap();

        let value = restored.value_at(Instant::now());
        assert!(value > 0.0);
        assert!(value < 10.0);
    }

    #[test]
    fn stats_entry_rejects_non_finite_durations() {
        let now = Instant::now();
        let mut entry = test_stats(now).to_entry(now);
        entry.dsps_1m.last_update_secs = f64::NAN;

        assert!(Stats::from_entry(entry).is_err());
    }

    #[test]
    fn stats_entry_restore_handles_huge_secs() {
        let now = Instant::now();
        let mut entry = test_stats(now).to_entry(now);
        entry.last_share_secs = Some(1e30);
        entry.dsps_1m.last_update_secs = 1e30;

        assert!(Stats::from_entry(entry).is_ok());
    }
}
