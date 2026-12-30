use {
    super::*,
    crate::hash::{SECONDS_PER_DAY, price::blocks_until_adjustment},
    epoch,
};

pub(crate) const HYSTERESIS_LOW: f64 = 0.95;
pub(crate) const TRIM_FLOOR: f64 = 1.05;
pub(crate) const HYSTERESIS_HIGH: f64 = 1.3;

const MIN_DELIVERY: Duration = Duration::from_hours(1);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    Pending,
    InMempool,
    Active,
    Fulfilled,
    Cancelled,
    Disconnected,
    Expired,
}

impl OrderStatus {
    pub(crate) fn is_terminal(self) -> bool {
        matches!(
            self,
            OrderStatus::Fulfilled
                | OrderStatus::Cancelled
                | OrderStatus::Disconnected
                | OrderStatus::Expired
        )
    }

    pub(crate) fn awaiting_payment(self) -> bool {
        matches!(self, OrderStatus::Pending | OrderStatus::InMempool)
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Review {
    #[default]
    Clean,
    Flagged,
    Cleared,
}

#[derive(Copy, Clone)]
pub(crate) struct Lifecycle {
    pub(crate) status: OrderStatus,
    pub(crate) review: Review,
    pub(crate) dirty: bool,
    pub(crate) rolling_over: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum TerminateOutcome {
    Transitioned,
    Ignored,
    RollingOver,
}

pub(crate) struct RolloverGuard<'a> {
    order: &'a Order,
    committed: bool,
}

impl RolloverGuard<'_> {
    pub(crate) fn commit_fulfilled(self, persisted_review: Review) {
        self.commit(OrderStatus::Fulfilled, false, persisted_review);
    }

    pub(crate) fn commit_cancelled_flagged(self, persisted_review: Review) {
        self.commit(OrderStatus::Cancelled, true, persisted_review);
    }

    fn commit(mut self, status: OrderStatus, flag: bool, persisted_review: Review) {
        let (previous, flagged) = {
            let mut lifecycle = self.order.lifecycle.lock();
            let previous = lifecycle.status;
            lifecycle.status = status;
            let flagged = if flag && lifecycle.review == Review::Clean {
                lifecycle.review = Review::Flagged;
                true
            } else {
                false
            };
            lifecycle.dirty = lifecycle.review != persisted_review;
            lifecycle.rolling_over = false;
            (previous, flagged)
        };

        self.committed = true;

        info!(
            "Order {} at {} transitioned from {:?} to {:?}",
            self.order.id, self.order.upstream_target, previous, status,
        );

        if flagged {
            warn!(
                "Order {} at {} flagged for review",
                self.order.id, self.order.upstream_target,
            );
        }

        self.order.cancel.cancel();
    }
}

impl Drop for RolloverGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.order.lifecycle.lock().rolling_over = false;
        }
    }
}

pub struct Payment {
    pub(crate) address: Address,
    pub(crate) derivation_index: u32,
    pub(crate) amount: Amount,
    pub(crate) created_at_height: u32,
    pub(crate) outpoint: Option<OutPoint>,
    pub(crate) tap_id: Option<u32>,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Bucket {
    pub(crate) target: HashDays,
    pub(crate) hash_rate: Option<HashRate>,
}

impl Bucket {
    pub(crate) fn new(
        target: HashDays,
        hash_rate: Option<HashRate>,
        tip: u32,
    ) -> RouterResult<Self> {
        if let Some(hash_rate) = hash_rate {
            let default = target.target_hashrate();

            let days_until_adjustment = f64::from(blocks_until_adjustment(tip.into()) - 1)
                * f64::from(TARGET_BLOCK_SPACING)
                / SECONDS_PER_DAY;

            let min = default / days_until_adjustment.max(1.0);
            let max = default * (SECONDS_PER_DAY / MIN_DELIVERY.as_secs_f64());

            if hash_rate < min || hash_rate > max {
                return Err(RouterError::HashRateOutOfRange {
                    hash_rate,
                    min,
                    max,
                });
            }
        }

        Ok(Self { target, hash_rate })
    }

    pub(crate) fn target_hashrate(self) -> HashRate {
        self.hash_rate
            .unwrap_or_else(|| self.target.target_hashrate())
    }
}

impl From<&entry::BucketEntry> for Bucket {
    fn from(entry: &entry::BucketEntry) -> Self {
        Self {
            target: entry.target,
            hash_rate: entry.hash_rate,
        }
    }
}

pub struct Terms {
    pub(crate) payment: Payment,
    pub(crate) bucket: Bucket,
}

impl Terms {
    pub(crate) fn hash_price(&self) -> HashPrice {
        HashPrice::from_total(self.payment.amount, self.bucket.target)
    }
}

pub(crate) fn remaining_amount(amount: Amount, target: HashDays, delivered: HashWork) -> Amount {
    let target = target.as_f64();
    let delivered = delivered.to_hash_days().as_f64();

    if target <= 0.0 || delivered >= target {
        return Amount::ZERO;
    }

    if delivered <= 0.0 {
        return amount;
    }

    let fraction = (1.0 - delivered / target).clamp(0.0, 1.0);
    Amount::from_sat((amount.to_sat() as f64 * fraction).floor() as u64)
}

pub struct SinkTerms {
    pub(crate) tap_id: u32,
    pub(crate) address: Address,
    pub(crate) derivation_index: u32,
    pub(crate) amount: Amount,
    pub(crate) target: HashDays,
    pub(crate) created_at_height: u32,
    pub(crate) end_height: u32,
    pub(crate) outpoint: OutPoint,
    pub(crate) parent_order_id: Option<u32>,
}

impl SinkTerms {
    pub(crate) fn hash_price(&self) -> HashPrice {
        HashPrice::from_total(self.amount, self.target)
    }

    pub(crate) fn remaining_amount(&self, delivered: HashWork) -> Amount {
        remaining_amount(self.amount, self.target, delivered)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderKind {
    Bucket,
    FundedSink,
    StaticSink,
}

pub enum OrderTerms {
    StaticSink,
    Bucket(Terms),
    FundedSink(SinkTerms),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Trim {
    pub(crate) sessions: Vec<SessionDetail>,
}

impl Trim {
    pub(crate) fn hashrate(&self) -> HashRate {
        self.sessions
            .iter()
            .fold(HashRate::ZERO, |sum, detail| sum + detail.hashrate)
    }
}

impl Add for Trim {
    type Output = Self;

    fn add(mut self, rhs: Self) -> Self {
        self += rhs;
        self
    }
}

impl AddAssign for Trim {
    fn add_assign(&mut self, rhs: Self) {
        self.sessions.extend(rhs.sessions);
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SessionDetail {
    pub(crate) id: SessionId,
    pub(crate) hashrate: HashRate,
}

pub(crate) struct SessionRegistration {
    pub(crate) session: Arc<Session>,
    pub(crate) cancel: CancellationToken,
}

pub struct Order {
    pub(crate) id: u32,
    pub(crate) upstream_target: UpstreamTarget,
    pub(crate) terms: OrderTerms,
    pub(crate) referrer: Option<Referrer>,
    pub(crate) upstream: Mutex<Option<Arc<Upstream>>>,
    pub(crate) allocator: OnceLock<Arc<EnonceAllocator>>,
    pub(crate) lifecycle: Mutex<Lifecycle>,
    pub(crate) created_at: Instant,
    pub(crate) cancel: CancellationToken,
    pub(crate) metatron: Arc<Metatron>,
    pub(crate) sessions: Mutex<HashMap<SessionId, SessionRegistration>>,
}

impl Order {
    pub(crate) fn new(
        id: u32,
        upstream_target: UpstreamTarget,
        terms: OrderTerms,
        referrer: Option<Referrer>,
        cancel: CancellationToken,
        metatron: Arc<Metatron>,
    ) -> Arc<Self> {
        let now = Instant::now();

        Arc::new(Self {
            id,
            upstream_target,
            terms,
            referrer,
            upstream: Mutex::new(None),
            allocator: OnceLock::new(),
            lifecycle: Mutex::new(Lifecycle {
                status: OrderStatus::Pending,
                review: Review::Clean,
                dirty: true,
                rolling_over: false,
            }),
            created_at: now,
            cancel,
            metatron,
            sessions: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn to_entry(&self) -> entry::OrderEntry {
        let now = Instant::now();
        let lifecycle = self.lifecycle();

        let (bucket, sink) = match &self.terms {
            OrderTerms::StaticSink => (None, None),
            OrderTerms::Bucket(Terms { payment, bucket }) => (
                Some(entry::BucketEntry {
                    target: bucket.target,
                    hash_rate: bucket.hash_rate,
                    address: payment.address.as_unchecked().clone(),
                    derivation_index: payment.derivation_index,
                    amount_sat: payment.amount.to_sat(),
                    created_at_height: payment.created_at_height,
                    outpoint: payment.outpoint,
                    tap_id: payment.tap_id,
                }),
                None,
            ),
            OrderTerms::FundedSink(sink) => (
                None,
                Some(entry::SinkEntry {
                    tap_id: sink.tap_id,
                    address: sink.address.as_unchecked().clone(),
                    derivation_index: sink.derivation_index,
                    amount_sat: sink.amount.to_sat(),
                    target: sink.target,
                    created_at_height: sink.created_at_height,
                    end_height: sink.end_height,
                    outpoint: sink.outpoint,
                    parent_order_id: sink.parent_order_id,
                }),
            ),
        };

        entry::OrderEntry {
            status: lifecycle.status,
            review: lifecycle.review,
            upstream_target: self.upstream_target.clone(),
            bucket,
            sink,
            referrer: self.referrer().map(str::to_string),
            created_at_secs: epoch::instant_to_epoch_secs(self.created_at, now),
            stats: self.stats().to_entry(now),
        }
    }

    pub(crate) fn restore(
        id: u32,
        order_entry: entry::OrderEntry,
        network: Network,
        cancel: CancellationToken,
        metatron: Arc<Metatron>,
    ) -> Result<Arc<Self>> {
        let stats = Stats::from_entry(order_entry.stats)?;

        ensure!(
            !(order_entry.bucket.is_some() && order_entry.sink.is_some()),
            "order {id} has both bucket and sink terms",
        );

        let terms = if let Some(bucket) = &order_entry.bucket {
            let address = bucket
                .address
                .clone()
                .require_network(network)
                .with_context(|| format!("restore order {id} payment address"))?;

            OrderTerms::Bucket(Terms {
                payment: Payment {
                    address,
                    derivation_index: bucket.derivation_index,
                    amount: Amount::from_sat(bucket.amount_sat),
                    created_at_height: bucket.created_at_height,
                    outpoint: bucket.outpoint,
                    tap_id: bucket.tap_id,
                },
                bucket: bucket.into(),
            })
        } else if let Some(sink) = &order_entry.sink {
            let address = sink
                .address
                .clone()
                .require_network(network)
                .with_context(|| format!("restore order {id} sink payment address"))?;

            OrderTerms::FundedSink(SinkTerms {
                tap_id: sink.tap_id,
                address,
                derivation_index: sink.derivation_index,
                amount: Amount::from_sat(sink.amount_sat),
                target: sink.target,
                created_at_height: sink.created_at_height,
                end_height: sink.end_height,
                outpoint: sink.outpoint,
                parent_order_id: sink.parent_order_id,
            })
        } else {
            OrderTerms::StaticSink
        };

        metatron.restore_order_stats(id, stats);

        Ok(Arc::new(Self {
            id,
            upstream_target: order_entry.upstream_target,
            terms,
            referrer: order_entry.referrer.map(Referrer::from_raw),
            upstream: Mutex::new(None),
            allocator: OnceLock::new(),
            lifecycle: Mutex::new(Lifecycle {
                status: order_entry.status,
                review: order_entry.review,
                dirty: false,
                rolling_over: false,
            }),
            created_at: epoch::epoch_secs_to_instant(order_entry.created_at_secs),
            cancel,
            metatron,
            sessions: Mutex::new(HashMap::new()),
        }))
    }

    pub(crate) fn add_session(&self, session: Arc<Session>, cancel: CancellationToken) {
        self.sessions
            .lock()
            .insert(session.id(), SessionRegistration { session, cancel });
    }

    pub(crate) fn remove_session(&self, id: SessionId) {
        self.sessions.lock().remove(&id);
    }

    pub(crate) fn cancel_all_sessions(&self) {
        self.sessions
            .lock()
            .values()
            .for_each(|registration| registration.cancel.cancel());
    }

    pub(crate) fn lifecycle(&self) -> Lifecycle {
        *self.lifecycle.lock()
    }

    pub(crate) fn clear_dirty(&self) {
        self.lifecycle.lock().dirty = false;
    }

    pub(crate) fn mark_dirty(&self) {
        self.lifecycle.lock().dirty = true;
    }

    pub(crate) fn note_payment_seen(&self, seen: bool) {
        let mut lifecycle = self.lifecycle.lock();

        match (lifecycle.status, seen) {
            (OrderStatus::Pending, true) => lifecycle.status = OrderStatus::InMempool,
            (OrderStatus::InMempool, false) => lifecycle.status = OrderStatus::Pending,
            _ => {}
        }
    }

    pub(crate) fn activate(&self) -> Result {
        let mut lifecycle = self.lifecycle.lock();

        if lifecycle.status.is_terminal() || lifecycle.rolling_over {
            bail!(
                "order in unexpected status {:?} during activation",
                lifecycle.status
            );
        }

        lifecycle.status = OrderStatus::Active;

        info!("Order {} activated", self.id);

        Ok(())
    }

    pub(crate) fn begin_rollover(&self) -> Option<RolloverGuard<'_>> {
        {
            let mut lifecycle = self.lifecycle.lock();

            if lifecycle.status.is_terminal()
                || lifecycle.rolling_over
                || lifecycle.review == Review::Flagged
            {
                return None;
            }

            lifecycle.rolling_over = true;
        }

        self.cancel_all_sessions();

        Some(RolloverGuard {
            order: self,
            committed: false,
        })
    }

    pub(crate) fn terminate(&self, status: OrderStatus) -> TerminateOutcome {
        if !status.is_terminal() {
            return TerminateOutcome::Ignored;
        }

        let previous = {
            let mut lifecycle = self.lifecycle.lock();

            if lifecycle.status.is_terminal() {
                return TerminateOutcome::Ignored;
            }

            if lifecycle.rolling_over {
                return TerminateOutcome::RollingOver;
            }

            let previous = lifecycle.status;
            lifecycle.status = status;
            lifecycle.dirty = true;
            previous
        };

        info!(
            "Order {} at {} transitioned from {:?} to {:?}",
            self.id, self.upstream_target, previous, status,
        );

        self.cancel.cancel();

        TerminateOutcome::Transitioned
    }

    #[cfg(test)]
    pub(crate) fn force_status(&self, status: OrderStatus) {
        self.lifecycle.lock().status = status;
    }

    #[cfg(test)]
    pub(crate) fn is_flagged(&self) -> bool {
        self.lifecycle.lock().review == Review::Flagged
    }

    #[cfg(test)]
    pub(crate) fn is_cleared(&self) -> bool {
        self.lifecycle.lock().review == Review::Cleared
    }

    pub(crate) fn review(&self) -> Review {
        self.lifecycle.lock().review
    }

    pub(crate) fn set_flagged(&self) -> bool {
        {
            let mut lifecycle = self.lifecycle.lock();

            if lifecycle.review != Review::Clean {
                return false;
            }

            lifecycle.review = Review::Flagged;
            lifecycle.dirty = true;
        }

        warn!(
            "Order {} at {} flagged for review",
            self.id, self.upstream_target,
        );

        true
    }

    pub(crate) fn set_cleared(&self) -> bool {
        let cleared = {
            let mut lifecycle = self.lifecycle.lock();

            if lifecycle.review != Review::Flagged {
                return false;
            }

            lifecycle.review = Review::Cleared;
            lifecycle.dirty = true;

            true
        };

        info!("Order {} at {} cleared", self.id, self.upstream_target);

        cleared
    }

    pub(crate) fn kind(&self) -> OrderKind {
        match self.terms {
            OrderTerms::Bucket(_) => OrderKind::Bucket,
            OrderTerms::FundedSink(_) => OrderKind::FundedSink,
            OrderTerms::StaticSink => OrderKind::StaticSink,
        }
    }

    pub(crate) fn is_sink(&self) -> bool {
        matches!(
            self.terms,
            OrderTerms::StaticSink | OrderTerms::FundedSink(_)
        )
    }

    pub(crate) fn is_static_sink(&self) -> bool {
        matches!(self.terms, OrderTerms::StaticSink)
    }

    pub(crate) fn is_funded_sink(&self) -> bool {
        matches!(self.terms, OrderTerms::FundedSink(_))
    }

    pub(crate) fn bucket_terms(&self) -> Option<&Terms> {
        match &self.terms {
            OrderTerms::Bucket(terms) => Some(terms),
            _ => None,
        }
    }

    pub(crate) fn payment(&self) -> Option<&Payment> {
        self.bucket_terms().map(|terms| &terms.payment)
    }

    pub(crate) fn bucket(&self) -> Option<Bucket> {
        self.bucket_terms().map(|terms| terms.bucket)
    }

    pub(crate) fn sink(&self) -> Option<&SinkTerms> {
        match &self.terms {
            OrderTerms::FundedSink(sink) => Some(sink),
            _ => None,
        }
    }

    pub(crate) fn tap_id(&self) -> Option<u32> {
        match &self.terms {
            OrderTerms::Bucket(terms) => terms.payment.tap_id,
            OrderTerms::FundedSink(sink) => Some(sink.tap_id),
            OrderTerms::StaticSink => None,
        }
    }

    pub(crate) fn payment_address(&self) -> Option<&Address> {
        match &self.terms {
            OrderTerms::Bucket(terms) => Some(&terms.payment.address),
            OrderTerms::FundedSink(sink) => Some(&sink.address),
            OrderTerms::StaticSink => None,
        }
    }

    pub(crate) fn payment_amount(&self) -> Option<Amount> {
        match &self.terms {
            OrderTerms::Bucket(terms) => Some(terms.payment.amount),
            OrderTerms::FundedSink(sink) => Some(sink.amount),
            OrderTerms::StaticSink => None,
        }
    }

    pub(crate) fn created_at_height(&self) -> Option<u32> {
        match &self.terms {
            OrderTerms::Bucket(terms) => Some(terms.payment.created_at_height),
            OrderTerms::FundedSink(sink) => Some(sink.created_at_height),
            OrderTerms::StaticSink => None,
        }
    }

    pub(crate) fn end_height(&self) -> Option<u32> {
        self.sink().map(|sink| sink.end_height)
    }

    pub(crate) fn parent_order_id(&self) -> Option<u32> {
        self.sink().and_then(|sink| sink.parent_order_id)
    }

    pub(crate) fn remaining_amount(
        &self,
        lifecycle: Lifecycle,
        delivered: HashWork,
    ) -> Option<Amount> {
        let sink = self.sink()?;

        Some(if lifecycle.status == OrderStatus::Fulfilled {
            Amount::ZERO
        } else {
            sink.remaining_amount(delivered)
        })
    }

    pub(crate) fn referrer(&self) -> Option<&str> {
        self.referrer.as_ref().map(Referrer::as_str)
    }

    pub(crate) fn hash_price(&self) -> Option<HashPrice> {
        match &self.terms {
            OrderTerms::Bucket(terms) => Some(terms.hash_price()),
            OrderTerms::FundedSink(sink) => Some(sink.hash_price()),
            OrderTerms::StaticSink => None,
        }
    }

    pub(crate) fn target(&self) -> Option<HashDays> {
        match &self.terms {
            OrderTerms::Bucket(terms) => Some(terms.bucket.target),
            OrderTerms::FundedSink(sink) => Some(sink.target),
            OrderTerms::StaticSink => None,
        }
    }

    pub(crate) fn target_hashrate(&self) -> Option<HashRate> {
        self.bucket().map(Bucket::target_hashrate)
    }

    pub(crate) fn is_starving(&self, hashrate: HashRate) -> bool {
        self.target_hashrate()
            .is_some_and(|target| hashrate < target * HYSTERESIS_LOW)
    }

    pub(crate) fn upstream(&self) -> Option<Arc<Upstream>> {
        self.upstream.lock().clone()
    }

    pub(crate) fn upstream_route(&self) -> Option<(Arc<Upstream>, Arc<EnonceAllocator>)> {
        let upstream = self.upstream.lock().clone()?;
        let allocator = self.allocator.get()?.clone();

        Some((upstream, allocator))
    }

    pub(crate) fn has_connected_upstream(&self) -> bool {
        self.upstream
            .lock()
            .as_ref()
            .is_some_and(|upstream| upstream.is_connected())
    }

    pub(crate) fn status(&self) -> OrderStatus {
        self.lifecycle.lock().status
    }

    pub(crate) fn hashrate_1m(&self, now: Instant) -> HashRate {
        self.metatron
            .downstream_stats(self.id, now)
            .hashrate_1m(now)
    }

    pub(crate) fn hashrate_shortfall(&self, supplied: HashRate) -> HashRate {
        let Some(target) = self.target_hashrate() else {
            return HashRate::ZERO;
        };

        if supplied >= target {
            HashRate::ZERO
        } else {
            target - supplied
        }
    }

    pub(crate) fn hashrate_surplus(&self, supplied: HashRate) -> HashRate {
        let Some(target) = self.target_hashrate() else {
            return HashRate::ZERO;
        };

        if supplied > target {
            supplied - target
        } else {
            HashRate::ZERO
        }
    }

    pub(crate) fn relative_load(&self, supplied: HashRate) -> f64 {
        let Some(target) = self.target_hashrate() else {
            return f64::INFINITY;
        };

        if target == HashRate::ZERO {
            return f64::INFINITY;
        }

        supplied.as_hps() / target.as_hps()
    }

    pub(crate) fn stats(&self) -> Stats {
        self.metatron.order_stats(self.id)
    }

    pub(crate) fn delivered_work(&self) -> HashWork {
        self.metatron.order_delivered_work(self.id)
    }

    pub(crate) fn is_fulfilled(&self) -> bool {
        let Some(target) = self.target() else {
            return false;
        };

        self.delivered_work() >= target.to_hash_work()
    }

    pub(crate) fn available_enonce_slots(&self) -> usize {
        let Some(allocator) = self.allocator.get() else {
            return 0;
        };

        let free = allocator.available_slots();

        if free == usize::MAX {
            return usize::MAX;
        }

        free.saturating_add(self.metatron.evictable_disconnected_count(self.id))
    }

    pub(crate) fn has_enonce_capacity(&self) -> bool {
        self.allocator.get().is_some_and(|allocator| {
            allocator.has_capacity() || self.metatron.evictable_disconnected_count(self.id) > 0
        })
    }

    pub(crate) fn is_routable(&self) -> bool {
        let lifecycle = self.lifecycle();

        lifecycle.status == OrderStatus::Active
            && !lifecycle.rolling_over
            && self.has_connected_upstream()
            && self.has_enonce_capacity()
            && !self.is_fulfilled()
    }

    pub(crate) fn hashrate_deficit(&self, now: Instant) -> HashRate {
        if self.is_sink() {
            return HashRate::ZERO;
        }

        if !self.has_connected_upstream() || self.is_fulfilled() || !self.has_enonce_capacity() {
            return HashRate::ZERO;
        }

        let measured = self.hashrate_1m(now);

        if self.is_starving(measured) {
            self.hashrate_shortfall(measured)
        } else {
            HashRate::ZERO
        }
    }

    pub(crate) fn residual_deficit(&self, now: Instant) -> HashRate {
        if self.is_sink() {
            return HashRate::ZERO;
        }

        if !self.has_connected_upstream() || self.is_fulfilled() || !self.has_enonce_capacity() {
            return HashRate::ZERO;
        }

        self.hashrate_shortfall(self.hashrate_1m(now))
    }

    pub(crate) fn is_overflowing(&self, now: Instant) -> bool {
        if !self.has_connected_upstream() || self.is_fulfilled() {
            return false;
        }

        self.target_hashrate()
            .is_some_and(|target| self.hashrate_1m(now) > target * HYSTERESIS_HIGH)
    }

    pub(crate) fn has_sessions(&self) -> bool {
        self.sessions
            .lock()
            .values()
            .any(|registration| !registration.cancel.is_cancelled())
    }

    pub(crate) fn session_details(&self, now: Instant) -> Vec<SessionDetail> {
        self.sessions
            .lock()
            .values()
            .map(|registration| SessionDetail {
                id: registration.session.id(),
                hashrate: registration.session.hashrate_1m(now),
            })
            .collect()
    }

    pub(super) fn trim(&self, max_sessions: Option<usize>, now: Instant) -> Trim {
        let Some(target) = self.target_hashrate() else {
            return Trim::default();
        };

        let current = self.hashrate_1m(now);
        let ceiling = target * HYSTERESIS_HIGH;

        if current <= ceiling {
            return Trim::default();
        }

        let mut min_trim = current - ceiling;
        let mut max_trim = current - target * TRIM_FLOOR;
        let mut trimmed = Trim::default();

        let mut sessions = self.session_details(now);
        sessions.sort_by_key(|detail| Reverse(detail.hashrate));

        for detail in sessions {
            if min_trim <= HashRate::ZERO || Some(trimmed.sessions.len()) == max_sessions {
                break;
            }

            if detail.hashrate == HashRate::ZERO {
                break;
            }

            if detail.hashrate > max_trim {
                continue;
            }

            if !self.trim_session(detail.id, now) {
                continue;
            }

            min_trim -= detail.hashrate;
            max_trim -= detail.hashrate;
            trimmed.sessions.push(detail);
        }

        trimmed
    }

    pub(crate) fn trim_session(&self, id: SessionId, now: Instant) -> bool {
        let sessions = self.sessions.lock();

        let Some(registration) = sessions.get(&id) else {
            return false;
        };

        if registration.cancel.is_cancelled() {
            return false;
        }

        info!(
            "Trimming session {id} ({}) from order {} at {}",
            registration.session.hashrate_1m(now),
            self.id,
            self.upstream_target,
        );

        registration.session.mark_trimmed();
        registration.cancel.cancel();
        true
    }

    pub(crate) async fn connect(
        &self,
        timeout: Duration,
        enonce1_extension_size: usize,
        tasks: &TaskTracker,
    ) -> Result {
        let upstream = Upstream::connect(
            self.id,
            &self.upstream_target,
            timeout,
            NOTIFY_TIMEOUT,
            self.cancel.clone(),
            tasks,
            self.metatron.clone(),
        )
        .await?;

        let extranonces = Extranonces::Proxy(ProxyExtranonces::new(
            upstream.enonce1().clone(),
            upstream.enonce2_size(),
            enonce1_extension_size,
        )?);

        if let Some(allocator) = self.allocator.get() {
            allocator.update_extranonces(extranonces);
            self.metatron.prune_disconnected(self.id);
        } else {
            let allocator = Arc::new(EnonceAllocator::new(extranonces, self.id));

            self.allocator
                .set(allocator)
                .map_err(|_| anyhow!("allocator already initialized"))?;
        }

        if self.status() != OrderStatus::Active {
            self.activate()?;
        }

        *self.upstream.lock() = Some(upstream);

        info!("Upstream {} connected", self.upstream_target);

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_address() -> Address {
        "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc"
            .parse::<Address<NetworkUnchecked>>()
            .unwrap()
            .assume_checked()
    }

    fn test_order(metatron: &Arc<Metatron>, target: Option<HashDays>) -> Arc<Order> {
        test_bucket_order(
            metatron,
            target.map(|target| Bucket {
                target,
                hash_rate: None,
            }),
        )
    }

    fn rated_order(metatron: &Arc<Metatron>, target: f64, hash_rate: f64) -> Arc<Order> {
        test_bucket_order(
            metatron,
            Some(Bucket {
                target: HashDays::new(target).unwrap(),
                hash_rate: Some(HashRate::from_hps(hash_rate)),
            }),
        )
    }

    fn test_bucket_order(metatron: &Arc<Metatron>, bucket: Option<Bucket>) -> Arc<Order> {
        let terms = match bucket {
            Some(bucket) => OrderTerms::Bucket(Terms {
                payment: Payment {
                    address: test_address(),
                    derivation_index: 0,
                    amount: Amount::from_sat(1000),
                    created_at_height: 0,
                    outpoint: None,
                    tap_id: None,
                },
                bucket,
            }),
            None => OrderTerms::StaticSink,
        };
        Order::new(
            0,
            "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333"
                .parse()
                .unwrap(),
            terms,
            None,
            CancellationToken::new(),
            metatron.clone(),
        )
    }

    fn test_authorization(enonce1: &str) -> Arc<crate::stratifier::state::Authorization> {
        Arc::new(crate::stratifier::state::Authorization {
            enonce1: enonce1.parse().unwrap(),
            address: test_address(),
            workername: "foo".into(),
            username: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo"
                .parse()
                .unwrap(),
            version_mask: None,
        })
    }

    fn register_session(
        metatron: &Metatron,
        bucket: &Order,
        enonce1: &str,
        difficulty: f64,
    ) -> CancellationToken {
        let session = metatron.new_session(
            test_authorization(enonce1),
            0,
            SocketAddr::from(([127, 0, 0, 1], 4444)),
        );
        session.record_accepted(Difficulty::from(difficulty), Difficulty::from(difficulty));
        let cancel = CancellationToken::new();
        bucket.add_session(session, cancel.clone());
        cancel
    }

    #[test]
    fn trim_session_marks_the_session_trimmed() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let session = metatron.new_session(
            test_authorization("deadbeef"),
            0,
            SocketAddr::from(([127, 0, 0, 1], 4444)),
        );
        session.record_accepted(Difficulty::from(1000.0), Difficulty::from(1000.0));

        let cancel = CancellationToken::new();
        bucket.add_session(session.clone(), cancel.clone());

        assert!(!session.is_trimmed());
        assert!(bucket.trim_session(session.id(), Instant::now()));
        assert!(session.is_trimmed());
        assert!(cancel.is_cancelled());
    }

    #[test]
    fn trim_sink_is_noop() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let sink = test_order(&metatron, None);
        sink.trim(None, Instant::now());
    }

    #[test]
    fn trim_noop_when_not_overshooting() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let cancel = register_session(&metatron, &bucket, "deadbeef", 1.0);

        bucket.trim(None, Instant::now());
        assert!(!cancel.is_cancelled());
    }

    #[test]
    fn trim_noop_when_single_session_overshoots() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1.0).unwrap()));

        let cancel = register_session(&metatron, &bucket, "deadbeef", 10_000.0);

        bucket.trim(None, Instant::now());
        assert!(!cancel.is_cancelled());
    }

    #[test]
    fn trim_noop_when_all_sessions_too_fat() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let cancel_a = register_session(&metatron, &bucket, "aaaa", 12.0);
        let cancel_b = register_session(&metatron, &bucket, "bbbb", 12.0);

        bucket.trim(None, Instant::now());
        assert!(!cancel_a.is_cancelled());
        assert!(!cancel_b.is_cancelled());
    }

    #[test]
    fn trim_picks_fattest_in_band() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let cancel_fat = register_session(&metatron, &bucket, "aaaa", 13.0);
        let cancel_mid = register_session(&metatron, &bucket, "bbbb", 7.0);
        let cancel_small = register_session(&metatron, &bucket, "cccc", 4.0);

        bucket.trim(None, Instant::now());
        assert!(!cancel_fat.is_cancelled());
        assert!(cancel_mid.is_cancelled());
        assert!(!cancel_small.is_cancelled());
    }

    #[test]
    fn trim_sheds_many_small_sessions() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let cancels: Vec<CancellationToken> = (0..10)
            .map(|i| {
                let enonce = format!("{i:08x}");
                register_session(&metatron, &bucket, &enonce, 3.0)
            })
            .collect();

        bucket.trim(None, Instant::now());

        let cancelled = cancels.iter().filter(|c| c.is_cancelled()).count();
        assert!(
            cancelled >= 2,
            "expected multiple small sessions trimmed, got {cancelled}",
        );
    }

    #[test]
    fn trim_respects_session_limit() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let cancels: Vec<CancellationToken> = (0..10)
            .map(|i| {
                let enonce = format!("{i:08x}");
                register_session(&metatron, &bucket, &enonce, 3.0)
            })
            .collect();

        let trimmed = bucket.trim(Some(1), Instant::now());

        assert_eq!(trimmed.sessions.len(), 1);
        assert_eq!(cancels.iter().filter(|c| c.is_cancelled()).count(), 1);
    }

    #[test]
    fn trim_sheds_overflow_above_lowered_ceiling() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let cancels = [
            register_session(&metatron, &bucket, "aaaa", 5.0),
            register_session(&metatron, &bucket, "bbbb", 5.0),
            register_session(&metatron, &bucket, "cccc", 5.0),
            register_session(&metatron, &bucket, "dddd", 4.5),
        ];

        bucket.trim(None, Instant::now());

        let cancelled = cancels.iter().filter(|c| c.is_cancelled()).count();
        assert_eq!(cancelled, 1);
    }

    #[test]
    fn trim_stops_at_hysteresis_ceiling() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let cancels: Vec<CancellationToken> = (0..8)
            .map(|i| {
                let enonce = format!("{i:08x}");
                register_session(&metatron, &bucket, &enonce, 3.0)
            })
            .collect();

        bucket.trim(None, Instant::now());

        let surviving = cancels.iter().filter(|c| !c.is_cancelled()).count();
        assert!(
            surviving >= 1,
            "trim drained below ceiling instead of stopping at it",
        );
    }

    #[test]
    fn trim_skips_sessions_larger_than_headroom() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let cancel_huge = register_session(&metatron, &bucket, "aaaa", 20.0);
        let cancel_a = register_session(&metatron, &bucket, "bbbb", 3.0);
        let cancel_b = register_session(&metatron, &bucket, "cccc", 3.0);
        let cancel_c = register_session(&metatron, &bucket, "dddd", 3.0);
        let cancel_d = register_session(&metatron, &bucket, "eeee", 3.0);

        bucket.trim(None, Instant::now());

        assert!(!cancel_huge.is_cancelled());
        let trimmed = [&cancel_a, &cancel_b, &cancel_c, &cancel_d]
            .iter()
            .filter(|c| c.is_cancelled())
            .count();
        assert!(trimmed >= 1);
    }

    #[test]
    fn trim_skips_session_after_max_trim_shrinks() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let cancel_a = register_session(&metatron, &bucket, "aaaa", 18.0);
        let cancel_b = register_session(&metatron, &bucket, "bbbb", 17.0);
        let cancel_c = register_session(&metatron, &bucket, "cccc", 7.0);

        bucket.trim(None, Instant::now());

        assert!(cancel_a.is_cancelled());
        assert!(!cancel_b.is_cancelled());
        assert!(cancel_c.is_cancelled());
    }

    #[test]
    fn trim_respects_floor() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        let cancel_keep = register_session(&metatron, &bucket, "aaaa", 14.3);
        let cancel_over_floor = register_session(&metatron, &bucket, "bbbb", 5.2);

        bucket.trim(None, Instant::now());

        assert!(!cancel_keep.is_cancelled());
        assert!(!cancel_over_floor.is_cancelled());
    }

    #[test]
    fn has_sessions() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let bucket = test_order(&metatron, Some(HashDays::new(1e9).unwrap()));

        assert!(!bucket.has_sessions());

        let cancel = register_session(&metatron, &bucket, "deadbeef", 1.0);
        assert!(bucket.has_sessions());

        cancel.cancel();
        assert!(!bucket.has_sessions());
    }

    #[test]
    fn is_starving() {
        fn starving(order: &Order) -> bool {
            order.is_starving(order.hashrate_1m(Instant::now()))
        }

        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        assert!(!starving(&test_order(&metatron, None)));
        assert!(starving(&test_order(
            &metatron,
            Some(HashDays::new(1e20).unwrap())
        )));

        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let fed = test_order(&metatron, Some(HashDays::new(1.0).unwrap()));
        register_session(&metatron, &fed, "deadbeef", 10_000.0);
        assert!(!starving(&fed));
    }

    #[test]
    fn is_fulfilled_compares_hash_work_to_hash_days_target() {
        #[track_caller]
        fn case(target: Option<f64>, delivered: Option<f64>, expected: bool) {
            let (metatron, _dir) = Metatron::test();
            let metatron = Arc::new(metatron);
            let order = test_order(
                &metatron,
                target.map(|target| HashDays::new(target).unwrap()),
            );

            if let Some(delivered) = delivered {
                metatron.set_order_delivered_work(
                    order.id,
                    HashDays::new(delivered).unwrap().to_hash_work(),
                );
            }

            assert_eq!(order.is_fulfilled(), expected);
        }

        case(None, None, false);
        case(Some(1e15), None, false);
        case(Some(1e12), Some(1e12), true);
        case(Some(1e12), Some(2e12), true);
    }

    #[test]
    fn hashrate_shortfall_sums_without_netting_surplus() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order_a = test_order(&metatron, Some(HashDays::new(1e15).unwrap()));
        let order_b = test_order(&metatron, Some(HashDays::new(3e15).unwrap()));

        let deficit = order_a.hashrate_shortfall(HashRate::from_hps(1.5e15))
            + order_b.hashrate_shortfall(HashRate::from_hps(2e15));

        assert_eq!(deficit, HashRate::from_hps(1e15));
    }

    #[test]
    fn hashrate_shortfall_does_not_apply_starvation_hysteresis() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order = test_order(&metatron, Some(HashDays::new(100.0).unwrap()));
        let measured = HashRate::from_hps(97.0);

        assert!(!order.is_starving(measured));
        assert_eq!(order.hashrate_shortfall(measured), HashRate::from_hps(3.0));
    }

    #[test]
    fn hashrate_surplus() {
        #[track_caller]
        fn case(target: Option<f64>, supplied: f64, expected: f64) {
            let (metatron, _dir) = Metatron::test();
            let metatron = Arc::new(metatron);
            let order = test_order(
                &metatron,
                target.map(|target| HashDays::new(target).unwrap()),
            );

            assert_eq!(
                order.hashrate_surplus(HashRate::from_hps(supplied)),
                HashRate::from_hps(expected),
            );
        }

        case(None, 200.0, 0.0);
        case(Some(100.0), 50.0, 0.0);
        case(Some(100.0), 100.0, 0.0);
        case(Some(100.0), 150.0, 50.0);
    }

    #[test]
    fn relative_load() {
        #[track_caller]
        fn case(target: Option<f64>, supplied: f64, expected: f64) {
            let (metatron, _dir) = Metatron::test();
            let metatron = Arc::new(metatron);
            let order = test_order(
                &metatron,
                target.map(|target| HashDays::new(target).unwrap()),
            );

            assert_eq!(order.relative_load(HashRate::from_hps(supplied)), expected,);
        }

        case(None, 200.0, f64::INFINITY);
        case(Some(0.0), 0.0, f64::INFINITY);
        case(Some(0.0), 200.0, f64::INFINITY);
        case(Some(100.0), 50.0, 0.5);
        case(Some(100.0), 100.0, 1.0);
        case(Some(100.0), 200.0, 2.0);
    }

    #[test]
    fn bucket_new_bounds_requested_hash_rate() {
        #[track_caller]
        fn case(tip: u32, hash_rate: Option<f64>, accepted: bool) {
            let result = Bucket::new(
                HashDays::new(100.0).unwrap(),
                hash_rate.map(HashRate::from_hps),
                tip,
            );

            assert_eq!(
                result.is_ok(),
                accepted,
                "tip {tip}, hash_rate {hash_rate:?}"
            );
        }

        let three_days_out = 2015 - 432;
        let half_day_out = 2015 - 72;
        let last_block = 2015;

        for tip in [0, three_days_out, half_day_out, last_block] {
            case(tip, None, true);
            case(tip, Some(100.0), true);
            case(tip, Some(2400.0), true);
            case(tip, Some(2401.0), false);
            case(tip, Some(0.0), false);
        }

        case(three_days_out, Some(100.0 / 3.0), true);
        case(three_days_out, Some(25.0), false);
        case(half_day_out, Some(99.0), false);
        case(last_block, Some(99.0), false);
    }

    #[test]
    fn bucket_new_reports_bounds() {
        let target = HashDays::new(100.0).unwrap();
        let tip = 2015 - 432;
        let error = Bucket::new(target, Some(HashRate::ZERO), tip).unwrap_err();

        assert_eq!(
            error.to_string(),
            "hash rate 0 H/s must be between 33.34 H/s and 2.4 KH/s"
        );
        assert!(matches!(
            error,
            RouterError::HashRateOutOfRange { min, max, .. }
                if min == HashRate::from_hps(100.0 / 3.0) && max == HashRate::from_hps(2400.0)
        ));
        assert!(Bucket::new(target, Some("33.34 H/s".parse().unwrap()), tip).is_ok());
    }

    #[test]
    fn requested_hash_rate_overrides_default_target() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order = rated_order(&metatron, 100.0, 50.0);

        assert_eq!(order.target_hashrate(), Some(HashRate::from_hps(50.0)));
        assert!(order.is_starving(HashRate::from_hps(47.0)));
        assert!(!order.is_starving(HashRate::from_hps(48.0)));
        assert_eq!(
            order.hashrate_shortfall(HashRate::from_hps(20.0)),
            HashRate::from_hps(30.0)
        );
        assert_eq!(
            order.hashrate_surplus(HashRate::from_hps(80.0)),
            HashRate::from_hps(30.0)
        );
        assert_eq!(order.relative_load(HashRate::from_hps(25.0)), 0.5);
    }

    #[test]
    fn requested_hash_rate_drives_overflow_and_trim() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);

        let default = test_order(&metatron, Some(HashDays::new(1e15).unwrap()));
        connect_upstream(&default, &metatron);
        register_session(&metatron, &default, "aaaa", 13.0);
        let default_mid = register_session(&metatron, &default, "bbbb", 7.0);
        register_session(&metatron, &default, "cccc", 4.0);

        assert!(!default.is_overflowing(Instant::now()));
        default.trim(None, Instant::now());
        assert!(!default_mid.is_cancelled());

        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);

        let rated = rated_order(&metatron, 1e15, 1e9);
        connect_upstream(&rated, &metatron);
        let fat = register_session(&metatron, &rated, "aaaa", 13.0);
        let mid = register_session(&metatron, &rated, "bbbb", 7.0);
        let small = register_session(&metatron, &rated, "cccc", 4.0);

        assert!(rated.is_overflowing(Instant::now()));
        rated.trim(None, Instant::now());
        assert!(!fat.is_cancelled());
        assert!(mid.is_cancelled());
        assert!(!small.is_cancelled());
    }

    #[test]
    fn hashrate_deficit() {
        #[track_caller]
        fn case(
            target: Option<f64>,
            session_diff: Option<f64>,
            delivered: Option<f64>,
            expected: f64,
        ) {
            let (metatron, _dir) = Metatron::test();
            let metatron = Arc::new(metatron);
            let order = test_order(
                &metatron,
                target.map(|target| HashDays::new(target).unwrap()),
            );
            connect_upstream(&order, &metatron);

            if let Some(diff) = session_diff {
                register_session(&metatron, &order, "deadbeef", diff);
            }

            if let Some(delivered) = delivered {
                metatron.set_order_delivered_work(
                    order.id,
                    HashDays::new(delivered).unwrap().to_hash_work(),
                );
            }

            assert_eq!(order.hashrate_deficit(Instant::now()).as_hps(), expected);
        }

        case(None, None, None, 0.0);
        case(Some(100.0), None, None, 100.0);
        case(Some(1.0), Some(10_000.0), None, 0.0);
        case(Some(100.0), None, Some(100.0), 0.0);

        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let starving = test_order(&metatron, Some(HashDays::new(100.0).unwrap()));
        assert_eq!(starving.hashrate_deficit(Instant::now()), HashRate::ZERO);
        connect_upstream(&starving, &metatron);
        assert!(starving.hashrate_deficit(Instant::now()) > HashRate::ZERO);
        starving.upstream().unwrap().set_connected(false);
        assert_eq!(starving.hashrate_deficit(Instant::now()), HashRate::ZERO);
    }

    #[test]
    fn residual_deficit() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let sink = test_order(&metatron, None);
        connect_upstream(&sink, &metatron);
        assert_eq!(sink.residual_deficit(Instant::now()), HashRate::ZERO);

        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order = test_order(&metatron, Some(HashDays::new(100.0).unwrap()));
        connect_upstream(&order, &metatron);

        assert_eq!(
            order.residual_deficit(Instant::now()),
            HashRate::from_hps(100.0)
        );

        order.upstream().unwrap().set_connected(false);
        assert_eq!(order.residual_deficit(Instant::now()), HashRate::ZERO);

        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let fulfilled = test_order(&metatron, Some(HashDays::new(100.0).unwrap()));
        connect_upstream(&fulfilled, &metatron);
        metatron
            .set_order_delivered_work(fulfilled.id, HashDays::new(100.0).unwrap().to_hash_work());
        assert_eq!(fulfilled.residual_deficit(Instant::now()), HashRate::ZERO);
    }

    #[test]
    fn is_overflowing() {
        #[track_caller]
        fn case(
            target: Option<f64>,
            session_diff: f64,
            connected: bool,
            delivered: Option<f64>,
            expected: bool,
        ) {
            let (metatron, _dir) = Metatron::test();
            let metatron = Arc::new(metatron);
            let order = test_order(
                &metatron,
                target.map(|target| HashDays::new(target).unwrap()),
            );

            if connected {
                connect_upstream(&order, &metatron);
            }

            register_session(&metatron, &order, "deadbeef", session_diff);

            if let Some(delivered) = delivered {
                metatron.set_order_delivered_work(
                    order.id,
                    HashDays::new(delivered).unwrap().to_hash_work(),
                );
            }

            assert_eq!(order.is_overflowing(Instant::now()), expected);
        }

        case(None, 20.0, true, None, false);
        case(Some(1e9), 10.0, true, None, false);
        case(Some(1e9), 20.0, true, None, true);
        case(Some(1e9), 20.0, false, None, false);
        case(Some(1e9), 20.0, true, Some(1e9), false);
    }

    #[test]
    fn to_entry_round_trip_preserves_payment_and_target() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order = test_order(&metatron, Some(HashDays::new(100.0).unwrap()));
        let entry = order.to_entry();
        let restored = Order::restore(
            0,
            entry,
            Network::Testnet,
            CancellationToken::new(),
            metatron,
        )
        .unwrap();

        assert_eq!(restored.payment().unwrap().address, test_address());
        assert_eq!(restored.payment().unwrap().amount, Amount::from_sat(1000));
        assert_eq!(restored.target(), Some(HashDays::new(100.0).unwrap()));
        assert_eq!(restored.bucket().unwrap().hash_rate, None);
        assert_eq!(restored.target_hashrate(), Some(HashRate::from_hps(100.0)));
    }

    #[test]
    fn to_entry_round_trip_preserves_hash_rate() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order = rated_order(&metatron, 100.0, 50.0);
        let entry = order.to_entry();

        assert_eq!(
            entry.bucket.as_ref().unwrap().hash_rate,
            Some(HashRate::from_hps(50.0))
        );

        let restored = Order::restore(
            0,
            entry,
            Network::Testnet,
            CancellationToken::new(),
            metatron,
        )
        .unwrap();

        assert_eq!(restored.target_hashrate(), Some(HashRate::from_hps(50.0)));
    }

    #[test]
    fn to_entry_round_trip_preserves_referrer() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order = Order::new(
            0,
            "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333"
                .parse()
                .unwrap(),
            OrderTerms::StaticSink,
            Referrer::parse("foo").unwrap(),
            CancellationToken::new(),
            metatron.clone(),
        );
        let entry = order.to_entry();
        assert_eq!(entry.referrer.as_deref(), Some("foo"));

        let restored = Order::restore(
            0,
            entry,
            Network::Testnet,
            CancellationToken::new(),
            metatron,
        )
        .unwrap();

        assert_eq!(restored.referrer(), Some("foo"));
    }

    #[test]
    fn sink_to_entry_has_no_payment() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let sink = test_order(&metatron, None);

        assert!(sink.is_sink());
        assert!(sink.is_static_sink());
        assert!(!sink.is_funded_sink());
        assert!(sink.to_entry().bucket.is_none());
        assert!(sink.to_entry().sink.is_none());
    }

    #[test]
    fn sink_remaining_amount_cases() {
        #[track_caller]
        fn case(amount_sat: u64, target_phd: f64, delivered_phd: f64, expected_sats: u64) {
            let amount = Amount::from_sat(amount_sat);
            let target = HashDays::new(target_phd * PETA).unwrap();
            let delivered = HashDays::new(delivered_phd * PETA).unwrap().to_hash_work();
            assert_eq!(
                remaining_amount(amount, target, delivered),
                Amount::from_sat(expected_sats),
            );
        }

        case(100_000, 100.0, 0.0, 100_000);
        case(100_000, 100.0, 25.0, 75_000);
        case(100_000, 100.0, 50.0, 50_000);
        case(100_000, 100.0, 100.0, 0);
        case(100_000, 100.0, 150.0, 0);
        case(100_000, 0.0, 0.0, 0);
        case(100, 3.0, 1.0, 66);
        case(1_000, 1_000.0, 999.5, 0);
    }

    #[test]
    fn order_kind_serde() {
        #[track_caller]
        fn case(kind: OrderKind, expected: &str) {
            assert_eq!(serde_json::to_string(&kind).unwrap(), expected);
            assert_eq!(serde_json::from_str::<OrderKind>(expected).unwrap(), kind);
        }

        case(OrderKind::Bucket, "\"bucket\"");
        case(OrderKind::FundedSink, "\"funded_sink\"");
        case(OrderKind::StaticSink, "\"static_sink\"");
    }

    #[test]
    fn funded_sink_round_trips_and_rejects_mixed_entry() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let outpoint = OutPoint {
            txid: Txid::from_byte_array([3; 32]),
            vout: 1,
        };
        let target = HashDays::new(50.0 * PETA).unwrap();
        let order = Order::new(
            7,
            "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@bar:3333"
                .parse()
                .unwrap(),
            OrderTerms::FundedSink(SinkTerms {
                tap_id: 2,
                address: test_address(),
                derivation_index: 4,
                amount: Amount::from_sat(50_000),
                target,
                created_at_height: 100,
                end_height: 2016,
                outpoint,
                parent_order_id: None,
            }),
            Referrer::parse("foo").unwrap(),
            CancellationToken::new(),
            metatron.clone(),
        );

        assert_eq!(order.kind(), OrderKind::FundedSink);
        assert!(order.is_sink());
        assert!(order.is_funded_sink());
        assert!(!order.is_static_sink());
        assert_eq!(order.target(), Some(target));
        assert_eq!(order.target_hashrate(), None);
        assert_eq!(order.hash_price(), Some(HashPrice::from_sats(1_000)));
        assert_eq!(order.end_height(), Some(2016));
        assert_eq!(order.parent_order_id(), None);
        assert_eq!(order.sink().unwrap().outpoint, outpoint);
        assert_eq!(
            order.remaining_amount(order.lifecycle(), order.delivered_work()),
            Some(Amount::from_sat(50_000)),
        );

        let restored = Order::restore(
            7,
            order.to_entry(),
            Network::Testnet,
            CancellationToken::new(),
            metatron.clone(),
        )
        .unwrap();

        assert!(restored.is_funded_sink());
        assert_eq!(restored.target(), Some(target));
        assert_eq!(restored.end_height(), Some(2016));
        assert_eq!(restored.parent_order_id(), None);
        assert_eq!(restored.sink().unwrap().outpoint, outpoint);
        assert_eq!(restored.tap_id(), Some(2));
        assert_eq!(restored.referrer(), Some("foo"));

        restored.force_status(OrderStatus::Fulfilled);
        assert_eq!(
            restored.remaining_amount(restored.lifecycle(), restored.delivered_work()),
            Some(Amount::ZERO),
        );
        assert_eq!(
            restored
                .to_entry()
                .remaining_amount(restored.delivered_work()),
            Some(Amount::ZERO),
        );

        let mut mixed = test_order(&metatron, Some(HashDays::new(10.0).unwrap())).to_entry();
        mixed.sink = order.to_entry().sink;
        assert!(
            Order::restore(
                9,
                mixed,
                Network::Testnet,
                CancellationToken::new(),
                metatron
            )
            .is_err()
        );
    }

    #[test]
    fn rollover_guard_blocks_routing_activation_and_termination_until_commit_or_abort() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order = test_order(&metatron, Some(HashDays::new(100.0).unwrap()));
        order.force_status(OrderStatus::Active);
        connect_upstream(&order, &metatron);
        let session_cancel = register_session(&metatron, &order, "deadbeef", 10.0);

        assert!(order.is_routable());

        {
            let guard = order.begin_rollover().unwrap();
            assert!(session_cancel.is_cancelled());
            assert!(!order.is_routable());
            assert!(order.begin_rollover().is_none());
            assert!(order.activate().is_err());

            assert_eq!(
                order.terminate(OrderStatus::Cancelled),
                TerminateOutcome::RollingOver,
            );
            assert_eq!(order.status(), OrderStatus::Active);

            drop(guard);
        }

        assert!(order.is_routable());

        let guard = order.begin_rollover().unwrap();
        guard.commit_cancelled_flagged(Review::Flagged);
        assert_eq!(order.status(), OrderStatus::Cancelled);
        assert!(order.is_flagged());
        assert!(!order.lifecycle().dirty);
        assert!(order.cancel.is_cancelled());
        assert!(order.begin_rollover().is_none());
        assert_eq!(
            order.terminate(OrderStatus::Cancelled),
            TerminateOutcome::Ignored,
        );
    }

    #[test]
    fn rollover_guard_skips_flagged_preserves_cleared_and_marks_dirty_on_concurrent_review() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);

        let flagged = test_order(&metatron, Some(HashDays::new(100.0).unwrap()));
        flagged.force_status(OrderStatus::Active);
        flagged.set_flagged();
        assert!(flagged.begin_rollover().is_none());

        assert!(flagged.set_cleared());
        let guard = flagged.begin_rollover().unwrap();
        guard.commit_cancelled_flagged(Review::Cleared);
        assert_eq!(flagged.status(), OrderStatus::Cancelled);
        assert!(flagged.is_cleared());
        assert!(!flagged.lifecycle().dirty);

        let concurrent = test_order(&metatron, Some(HashDays::new(100.0).unwrap()));
        concurrent.force_status(OrderStatus::Active);
        let guard = concurrent.begin_rollover().unwrap();
        concurrent.set_flagged();
        guard.commit_fulfilled(Review::Clean);
        assert_eq!(concurrent.status(), OrderStatus::Fulfilled);
        assert!(concurrent.is_flagged());
        assert!(concurrent.lifecycle().dirty);
    }

    #[tokio::test]
    async fn connect_activates_on_retry_after_aborted_rollover() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for _ in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let (read_half, mut write_half) = socket.into_split();
                let mut reader = BufReader::new(read_half);
                let mut line = String::new();

                loop {
                    line.clear();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let Ok(request) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                        continue;
                    };
                    let id = request["id"].clone();
                    let response = match request["method"].as_str() {
                        Some("mining.configure") => {
                            json!({"id": id, "result": {}, "error": null})
                        }
                        Some("mining.subscribe") => json!({
                            "id": id,
                            "result": [[["mining.notify", "ae6812eb4cd7735a302a8a9dd95cf71f"]], "08000002", 8],
                            "error": null,
                        }),
                        Some("mining.authorize") => {
                            write_half
                                .write_all(
                                    format!(
                                        "{}\n",
                                        json!({"id": id, "result": true, "error": null})
                                    )
                                    .as_bytes(),
                                )
                                .await
                                .unwrap();
                            write_half
                                .write_all(
                                    b"{\"id\":null,\"method\":\"mining.set_difficulty\",\"params\":[2]}\n",
                                )
                                .await
                                .unwrap();
                            write_half
                                .write_all(
                                    b"{\"id\":null,\"method\":\"mining.notify\",\"params\":[\"bf\",\"4d16b6f85af6e2198f44ae2a6de67f78487ae5611b77c6c0440b921e00000000\",\"01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff20020862062f503253482f04b8864e5008\",\"072f736c7573682f000000000100f2052a010000001976a914d23fcdf86f7e756a64a7a9688ef9903327048ed988ac00000000\",[],\"00000002\",\"1c2ac4af\",\"504e86b9\",false]}\n",
                                )
                                .await
                                .unwrap();
                            break;
                        }
                        _ => continue,
                    };
                    write_half
                        .write_all(format!("{response}\n").as_bytes())
                        .await
                        .unwrap();
                }
            }
        });

        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let tasks = TaskTracker::new();
        let cancel = CancellationToken::new();
        let order = Order::new(
            0,
            format!("tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@{endpoint}")
                .parse()
                .unwrap(),
            OrderTerms::FundedSink(SinkTerms {
                tap_id: 0,
                address: test_address(),
                derivation_index: 0,
                amount: Amount::from_sat(10_000),
                target: HashDays::new(100.0).unwrap(),
                created_at_height: 1,
                end_height: 2016,
                outpoint: OutPoint {
                    txid: Txid::from_byte_array([1; 32]),
                    vout: 0,
                },
                parent_order_id: None,
            }),
            None,
            cancel.child_token(),
            metatron,
        );

        let guard = order.begin_rollover().unwrap();
        assert!(
            order
                .connect(Duration::from_secs(5), 2, &tasks)
                .await
                .is_err()
        );
        assert_eq!(order.status(), OrderStatus::Pending);
        assert!(order.allocator.get().is_some());
        drop(guard);

        order
            .connect(Duration::from_secs(5), 2, &tasks)
            .await
            .unwrap();
        assert_eq!(order.status(), OrderStatus::Active);
        assert!(order.is_routable());

        cancel.cancel();
        tasks.close();
        tasks.wait().await;
    }

    fn connect_upstream(order: &Order, metatron: &Arc<Metatron>) {
        *order.upstream.lock() = Some(Upstream::test(order.id, metatron.clone()));
        let _ = order.allocator.set(Arc::new(EnonceAllocator::new(
            Extranonces::Pool(PoolExtranonces::new(4, 4).unwrap()),
            order.id,
        )));
    }

    #[test]
    fn cancel_all_sessions() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order = test_order(&metatron, None);

        let cancel_a = register_session(&metatron, &order, "aaaa", 1.0);
        let cancel_b = register_session(&metatron, &order, "bbbb", 1.0);
        let cancel_c = register_session(&metatron, &order, "cccc", 1.0);

        order.cancel_all_sessions();

        assert!(cancel_a.is_cancelled());
        assert!(cancel_b.is_cancelled());
        assert!(cancel_c.is_cancelled());
    }

    #[test]
    fn enonce_saturation_controls_routability_and_deficit() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order = test_order(&metatron, Some(HashDays::new(100.0).unwrap()));
        order.force_status(OrderStatus::Active);
        *order.upstream.lock() = Some(Upstream::test(order.id, metatron.clone()));

        let upstream_enonce1 = Extranonce::from_bytes(&[0xde, 0xad, 0xbe, 0xef]);
        let allocator = Arc::new(EnonceAllocator::new(
            Extranonces::Proxy(ProxyExtranonces::new(upstream_enonce1, 8, 1).unwrap()),
            order.id,
        ));
        assert!(order.allocator.set(allocator.clone()).is_ok());

        let now = Instant::now();
        assert_eq!(order.available_enonce_slots(), 256);
        assert!(order.is_routable());
        assert!(order.hashrate_deficit(now) > HashRate::ZERO);
        assert!(order.residual_deficit(now) > HashRate::ZERO);

        let first = allocator.next_enonce1().unwrap();
        for _ in 1..256 {
            allocator.next_enonce1().unwrap();
        }

        assert_eq!(order.available_enonce_slots(), 0);
        assert!(!order.is_routable());
        assert_eq!(order.hashrate_deficit(now), HashRate::ZERO);
        assert_eq!(order.residual_deficit(now), HashRate::ZERO);

        let session = metatron.new_session(
            test_authorization(&first.to_string()),
            order.id,
            SocketAddr::from(([127, 0, 0, 1], 4444)),
        );
        metatron.retire_session(session, allocator.clone());

        assert_eq!(order.available_enonce_slots(), 1);
        assert!(order.is_routable());
        assert!(order.hashrate_deficit(now) > HashRate::ZERO);
        assert!(order.residual_deficit(now) > HashRate::ZERO);

        assert!(metatron.evict_oldest_disconnected(order.id));
        let reallocated = allocator.next_enonce1().unwrap();
        assert_eq!(order.available_enonce_slots(), 0);
        assert!(!order.is_routable());

        allocator.release_enonce1(&reallocated);
        assert_eq!(order.available_enonce_slots(), 1);
        assert!(order.is_routable());
    }
}
