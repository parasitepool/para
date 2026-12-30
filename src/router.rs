use {
    super::*,
    crate::{
        api::{DownstreamStats, RouterStatus, UpstreamStats, UpstreamTotals, WalletInfo},
        event_sink::Event,
        hash::price::next_adjustment_height,
    },
    cashier::{Cashier, Refund, RefundTarget},
    control::Control,
    dispatcher::Dispatcher,
    error::{RouterError, RouterResult},
    order::{Bucket, Order, OrderStatus, Payment, Terms},
    order_book::OrderBook,
    price_feed::PriceFeed,
    runner::OrderRunner,
    tap::TapBook,
};

pub(crate) mod cashier;
pub(crate) mod control;
pub(crate) mod dispatcher;
pub(crate) mod error;
pub(crate) mod greeter;
pub mod order;
pub(crate) mod order_book;
pub(crate) mod price_feed;
pub(crate) mod referrer;
pub(crate) mod runner;
pub mod tap;

#[cfg(test)]
pub(crate) mod testkit;

pub(crate) const PAYMENT_TIMEOUT: u32 = 6;
pub(crate) const EXTENDED_PAYMENT_TIMEOUT: u32 = 36;
const MAX_ORDER_CREATIONS_PER_MINUTE: usize = 100;
const SWEEP_INTERVAL: Duration = Duration::from_hours(1);

struct RateWindow {
    start: Instant,
    count: usize,
}

pub(crate) struct Router {
    settings: Arc<Settings>,
    metatron: Arc<Metatron>,
    wallet: Option<Arc<Wallet>>,
    book: Arc<OrderBook>,
    taps: Arc<TapBook>,
    skipped_tap_outpoints: Mutex<HashSet<OutPoint>>,
    cashier: Option<Arc<Cashier>>,
    price_feed: PriceFeed,
    creation_window: Mutex<RateWindow>,
    halt: AtomicBool,
    pace: AtomicBool,
    capacity_work: AtomicU64,
    premium_percent: AtomicU64,
    control: Control,
    runner: Arc<OrderRunner>,
    tasks: TaskTracker,
    cancel: CancellationToken,
}

impl Router {
    pub(crate) fn new(
        settings: Arc<Settings>,
        metatron: Arc<Metatron>,
        wallet: Option<Arc<Wallet>>,
        tasks: TaskTracker,
        cancel: CancellationToken,
        price_feed: PriceFeed,
    ) -> Self {
        let halt = settings.halt();
        let pace = settings.pace();
        let capacity_work = settings.capacity_work();
        let premium_percent = settings.premium_percent();

        let control = Control::default();

        let book = Arc::new(OrderBook::new(
            settings.clone(),
            metatron.clone(),
            cancel.child_token(),
        ));

        let taps = Arc::new(TapBook::new());

        let cashier = wallet
            .clone()
            .map(|wallet| Arc::new(Cashier::new(wallet, settings.clone())));

        let runner = Arc::new(OrderRunner::new(
            settings.clone(),
            cashier.clone(),
            tasks.clone(),
            cancel.clone(),
        ));

        Self {
            settings,
            metatron,
            wallet,
            book,
            taps,
            skipped_tap_outpoints: Mutex::new(HashSet::new()),
            cashier,
            price_feed,
            creation_window: Mutex::new(RateWindow {
                start: Instant::now(),
                count: 0,
            }),
            halt: AtomicBool::new(halt),
            pace: AtomicBool::new(pace),
            capacity_work: AtomicU64::new(capacity_work.as_f64().to_bits()),
            premium_percent: AtomicU64::new(premium_percent.to_bits()),
            control,
            runner,
            tasks,
            cancel,
        }
    }

    pub(crate) fn hash_value(&self) -> HashValue {
        self.price_feed.hash_value()
    }

    #[cfg(test)]
    pub(crate) fn set_hash_value(&self, hash_value: HashValue) {
        self.price_feed.set_hash_value(hash_value);
    }

    pub(crate) fn hash_price(&self) -> HashPrice {
        self.price_feed.hash_price(self.premium_percent())
    }

    pub(crate) fn sink_snapshot(&self) -> (HashPrice, u64) {
        self.price_feed.sink_snapshot(self.premium_percent())
    }

    #[cfg(test)]
    pub(crate) fn set_height(&self, height: u64) {
        self.price_feed.set_height(height);
    }

    pub(crate) fn difficulty_multiplier(&self) -> f64 {
        self.price_feed.difficulty_multiplier()
    }

    #[cfg(test)]
    pub(crate) fn set_difficulty_multiplier(&self, multiplier: f64) {
        self.price_feed.set_difficulty_multiplier(multiplier);
    }

    pub(crate) fn wallet(&self) -> Option<&Wallet> {
        self.wallet.as_deref()
    }

    pub(crate) fn order_page(
        &self,
        cursor: Option<u32>,
        limit: usize,
        live_filter: impl Fn(&Order) -> bool,
        cold_filter: impl Fn(u32, &entry::OrderEntry) -> bool,
    ) -> (Vec<Arc<Order>>, Vec<(u32, entry::OrderEntry)>) {
        self.book
            .order_page(cursor, limit, live_filter, cold_filter)
    }

    pub(crate) fn count_orders(
        &self,
        live_filter: impl Fn(&Order) -> bool,
        cold_filter: impl Fn(u32, &entry::OrderEntry) -> bool,
    ) -> u64 {
        self.book.count_orders(live_filter, cold_filter)
    }

    #[cfg(test)]
    pub(crate) fn live_orders(&self) -> Vec<Arc<Order>> {
        self.book.live_orders()
    }

    pub(crate) fn persist(&self) -> Result {
        self.book.persist(self.wallet.as_deref())
    }

    pub(crate) async fn persist_blocking(self: &Arc<Self>) -> Result {
        self.blocking(|router| router.persist()).await?
    }

    pub(crate) async fn blocking<T: Send + 'static>(
        self: &Arc<Self>,
        operation: impl FnOnce(&Arc<Self>) -> T + Send + 'static,
    ) -> RouterResult<T> {
        let router = self.clone();
        self.tasks
            .spawn_blocking(move || {
                if router.cancel.is_cancelled() {
                    return Err(RouterError::ShuttingDown);
                }
                Ok(operation(&router))
            })
            .await
            .map_err(|error| RouterError::BlockingTask { error })?
    }

    pub(crate) fn retire_orders(&self) {
        self.book.retire_orders();
    }

    pub(crate) fn flag_orders(&self) {
        if let Some(wallet) = &self.wallet {
            self.book.flag_orders(wallet);
        }
    }

    #[cfg(test)]
    pub(crate) fn audit_receipts(&self) -> Vec<(u32, Amount)> {
        match &self.wallet {
            Some(wallet) => self.book.audit_receipts(wallet, &self.taps),
            None => Vec::new(),
        }
    }

    pub(crate) fn sweep_orphan_receipts(&self) {
        if let Some(wallet) = &self.wallet {
            self.book.sweep_orphan_receipts(wallet, &self.taps);
        }
    }

    fn funded_sink_refund_target(
        status: OrderStatus,
        parent_order_id: Option<u32>,
        delivered: HashWork,
        remaining_amount: Amount,
        target: RefundTarget,
    ) -> RouterResult<RefundTarget> {
        if !status.is_terminal() {
            return Err(RouterError::OrderNotTerminal { id: target.id });
        }

        if status == OrderStatus::Fulfilled {
            return Err(RouterError::OrderFulfilled { id: target.id });
        }

        if parent_order_id.is_none() && delivered == HashWork::ZERO {
            return Ok(target);
        }

        Err(RouterError::ManualRefundRequired {
            id: target.id,
            remaining_amount,
        })
    }

    fn refund_target(&self, id: u32) -> RouterResult<RefundTarget> {
        if let Some(order) = self.book.get_order(id) {
            return match &order.terms {
                OrderTerms::StaticSink => Err(RouterError::NotABucketOrder { id }),
                OrderTerms::Bucket(terms) => Ok(RefundTarget {
                    id,
                    derivation_index: terms.payment.derivation_index,
                    outpoint: terms.payment.outpoint,
                    default_destination: order.upstream_target.username().address().clone(),
                }),
                OrderTerms::FundedSink(sink) => {
                    let delivered = order.delivered_work();
                    Self::funded_sink_refund_target(
                        order.status(),
                        sink.parent_order_id,
                        delivered,
                        sink.remaining_amount(delivered),
                        RefundTarget {
                            id,
                            derivation_index: sink.derivation_index,
                            outpoint: Some(sink.outpoint),
                            default_destination: order.upstream_target.username().address().clone(),
                        },
                    )
                }
            };
        }

        let entry = self
            .book
            .cold_order(id)
            .ok_or(RouterError::OrderNotFound { id })?;

        if let Some(bucket) = entry.bucket {
            return Ok(RefundTarget {
                id,
                derivation_index: bucket.derivation_index,
                outpoint: bucket.outpoint,
                default_destination: entry.upstream_target.username().address().clone(),
            });
        }

        if let Some(sink) = entry.sink {
            let delivered = entry.stats.accepted_work + entry.stats.rejected_work;
            return Self::funded_sink_refund_target(
                entry.status,
                sink.parent_order_id,
                delivered,
                sink.remaining_amount(delivered),
                RefundTarget {
                    id,
                    derivation_index: sink.derivation_index,
                    outpoint: Some(sink.outpoint),
                    default_destination: entry.upstream_target.username().address().clone(),
                },
            );
        }

        Err(RouterError::NotABucketOrder { id })
    }

    pub(crate) fn build_refund(
        &self,
        id: u32,
        fee_rate: Option<FeeRate>,
        destination: Option<Address>,
    ) -> RouterResult<Refund> {
        let target = self.refund_target(id)?;

        self.cashier
            .as_ref()
            .ok_or(RouterError::WalletRequired)?
            .build_refund(&target, fee_rate, destination)
    }

    #[cfg(test)]
    async fn wait_for_payment(&self, order: &Arc<Order>, payment: &Payment) -> RouterResult<bool> {
        self.cashier
            .as_ref()
            .ok_or(RouterError::WalletRequired)?
            .wait_for_payment(order, payment)
            .await
    }

    fn rebalance(&self) {
        self.control.rebalance(&self.book.active(), self.pace());
    }

    #[cfg(test)]
    pub(crate) fn allocate_id(&self) -> RouterResult<u32> {
        self.book.allocate_id()
    }

    #[cfg(test)]
    pub(crate) async fn execute_order(self: &Arc<Self>, order: &Arc<Order>) -> RouterResult<()> {
        self.runner.execute(order).await
    }

    pub(crate) fn halt(&self) -> bool {
        self.halt.load(Ordering::Relaxed)
    }

    pub(crate) fn set_halt(&self, enabled: bool) {
        self.halt.store(enabled, Ordering::Relaxed);
    }

    pub(crate) fn pace(&self) -> bool {
        self.pace.load(Ordering::Relaxed)
    }

    pub(crate) fn set_pace(&self, enabled: bool) {
        self.pace.store(enabled, Ordering::Relaxed);
    }

    pub(crate) fn capacity_work(&self) -> HashDays {
        HashDays::from_raw(f64::from_bits(self.capacity_work.load(Ordering::Relaxed)))
    }

    pub(crate) fn set_capacity_work(&self, capacity: HashDays) {
        self.capacity_work
            .store(capacity.as_f64().to_bits(), Ordering::Relaxed);
    }

    pub(crate) fn premium_percent(&self) -> f64 {
        f64::from_bits(self.premium_percent.load(Ordering::Relaxed))
    }

    pub(crate) fn set_premium_percent(&self, premium_percent: f64) {
        self.premium_percent
            .store(premium_percent.to_bits(), Ordering::Relaxed);
    }

    pub(crate) fn cancel_order(&self, id: u32) -> RouterResult<Option<Arc<Order>>> {
        let Some(order) = self.book.get_order(id) else {
            return Ok(None);
        };

        if order.terminate(OrderStatus::Cancelled) == TerminateOutcome::RollingOver {
            return Err(RouterError::OrderRollingOver { id });
        }

        Ok(Some(order))
    }

    pub(crate) fn clear_order(&self, id: u32) -> Option<Arc<Order>> {
        let order = self.book.get_order(id)?;

        if !order.set_cleared() {
            return None;
        }

        Some(order)
    }

    pub(crate) fn get_order(&self, id: u32) -> Option<Arc<Order>> {
        self.book.get_order(id)
    }

    pub(crate) fn cold_order(&self, id: u32) -> Option<entry::OrderEntry> {
        self.book.cold_order(id)
    }

    pub(crate) fn metatron(&self) -> Arc<Metatron> {
        self.metatron.clone()
    }

    pub(crate) fn next_order(&self) -> Option<Arc<Order>> {
        self.control.next_order(&self.book.routable(), self.pace())
    }

    pub(crate) fn add_sink_order(
        self: &Arc<Self>,
        upstream_target: UpstreamTarget,
    ) -> RouterResult<Arc<Order>> {
        let id = self.book.allocate_id()?;

        let order = Order::new(
            id,
            upstream_target,
            OrderTerms::StaticSink,
            None,
            self.cancel.child_token(),
            self.metatron.clone(),
        );

        self.book.add(order.clone());
        self.runner.spawn(order.clone());

        Ok(order)
    }

    pub(crate) fn ensure_sink_order(self: &Arc<Self>, upstream_target: UpstreamTarget) {
        if self.book.live_orders().into_iter().any(|order| {
            order.is_static_sink()
                && !order.status().is_terminal()
                && order.upstream_target == upstream_target
        }) {
            return;
        }

        if let Err(err) = self.add_sink_order(upstream_target) {
            warn!("Failed to add sink order: {err}");
        }
    }

    fn check_creation_rate_limit(&self) -> RouterResult<()> {
        let mut window = self.creation_window.lock();

        if window.start.elapsed() >= Duration::from_secs(60) {
            *window = RateWindow {
                start: Instant::now(),
                count: 0,
            };
        }

        if window.count >= MAX_ORDER_CREATIONS_PER_MINUTE {
            return Err(RouterError::OrderRateLimited {
                limit: MAX_ORDER_CREATIONS_PER_MINUTE,
            });
        }

        window.count += 1;

        Ok(())
    }

    pub(crate) fn get_tap(&self, id: u32) -> Option<Arc<Tap>> {
        self.taps.get(id)
    }

    pub(crate) fn tap_page(
        &self,
        cursor: Option<u32>,
        limit: usize,
        filter: impl Fn(&Tap) -> bool,
    ) -> Vec<Arc<Tap>> {
        self.taps.tap_page(cursor, limit, filter)
    }

    pub(crate) fn count_taps(&self, filter: impl Fn(&Tap) -> bool) -> u64 {
        self.taps.count_taps(filter)
    }

    pub(crate) fn cancel_tap(&self, id: u32) -> RouterResult<Option<Arc<Tap>>> {
        let Some(tap) = self.taps.get(id) else {
            return Ok(None);
        };

        tap.cancel_with(|entry| self.metatron.persist_tap_entry(id, entry))?;

        Ok(Some(tap))
    }

    pub(crate) fn add_tap(
        self: &Arc<Self>,
        upstream_target: UpstreamTarget,
        kind: TapKind,
        referrer: Option<Referrer>,
    ) -> RouterResult<Arc<Tap>> {
        self.check_creation_rate_limit()?;

        if self.halt() {
            return Err(RouterError::Halted);
        }

        let wallet = self.wallet.as_ref().ok_or(RouterError::WalletRequired)?;

        if !wallet.is_synced() {
            return Err(RouterError::WalletSyncing);
        }

        let metatron = self.metatron.clone();

        self.taps.add_tap(|id| {
            wallet.reveal_address_with(|address_info, created_at_height, wallet_delta| {
                let tap = Tap::new(
                    id,
                    kind,
                    upstream_target,
                    address_info.address,
                    address_info.index,
                    created_at_height,
                    referrer,
                );

                metatron.persist_tap(id, &tap.to_entry(), wallet_delta)?;

                Ok(tap)
            })
        })
    }

    pub(crate) fn process_taps(self: &Arc<Self>) {
        let Some(wallet) = &self.wallet else {
            return;
        };

        let Some(snapshot) = wallet.snapshot() else {
            return;
        };

        let dust_limit = wallet.dust_limit();

        for tap in self.taps.all() {
            for (outpoint, amount, height) in snapshot.confirmed_outpoints(tap.derivation_index) {
                if self.cancel.is_cancelled() {
                    return;
                }

                if tap.is_processed(outpoint) {
                    continue;
                }

                if amount < dust_limit {
                    if self.skipped_tap_outpoints.lock().insert(outpoint) {
                        warn!(
                            "Skipping dust deposit {amount} ({outpoint}) on tap {}",
                            tap.id,
                        );
                    }
                    continue;
                }

                let (price, end_height) = match tap.kind {
                    TapKind::Bucket => (self.hash_price(), None),
                    TapKind::Sink => {
                        let (price, current_height) = self.sink_snapshot();
                        (price, Some(next_adjustment_height(current_height)))
                    }
                };

                let Some(target) = price.hash_days(amount) else {
                    warn!(
                        "Cannot price deposit {amount} ({outpoint}) on tap {} at {price}",
                        tap.id,
                    );
                    continue;
                };

                let spawned = tap.process_outpoint_with(
                    outpoint,
                    || self.book.allocate_id(),
                    |order_id, status, tap_entry| {
                        let terms = match end_height {
                            None => OrderTerms::Bucket(Terms {
                                payment: Payment {
                                    address: tap.address.clone(),
                                    derivation_index: tap.derivation_index,
                                    amount,
                                    created_at_height: height,
                                    outpoint: Some(outpoint),
                                    tap_id: Some(tap.id),
                                },
                                bucket: Bucket {
                                    target,
                                    hash_rate: None,
                                },
                            }),
                            Some(end_height) => OrderTerms::FundedSink(SinkTerms {
                                tap_id: tap.id,
                                address: tap.address.clone(),
                                derivation_index: tap.derivation_index,
                                amount,
                                target,
                                created_at_height: height,
                                end_height,
                                outpoint,
                                parent_order_id: None,
                            }),
                        };

                        let order = Order::new(
                            order_id,
                            tap.upstream_target.clone(),
                            terms,
                            tap.referrer.clone(),
                            self.cancel.child_token(),
                            self.metatron.clone(),
                        );

                        if status == TapStatus::Cancelled {
                            order.terminate(OrderStatus::Cancelled);
                            order.set_flagged();
                        }

                        order.clear_dirty();
                        self.metatron.persist_tap_order(
                            order_id,
                            &order.to_entry(),
                            tap.id,
                            tap_entry,
                        )?;

                        Ok(order)
                    },
                );

                match spawned {
                    Ok(Some(order)) => {
                        self.book.add(order.clone());
                        info!(
                            "Tap {} spawned order {} for {amount} ({outpoint}) at {price}",
                            tap.id, order.id,
                        );
                        self.runner.spawn(order);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        warn!(
                            "Failed to process deposit {amount} ({outpoint}) on tap {}: {err}",
                            tap.id,
                        );
                    }
                }
            }
        }
    }

    fn finish_sink_without_rollover(
        &self,
        order: &Order,
        mut old_entry: entry::OrderEntry,
        remaining: Amount,
        guard: order::RolloverGuard<'_>,
    ) -> RouterResult<()> {
        if remaining > Amount::ZERO {
            old_entry.status = OrderStatus::Cancelled;
            if old_entry.review == Review::Clean {
                old_entry.review = Review::Flagged;
            }
            let persisted_review = old_entry.review;

            self.metatron
                .persist_order_entry(order.id, &old_entry)
                .map_err(|error| RouterError::WalletPersistence { error })?;

            guard.commit_cancelled_flagged(persisted_review);
        } else {
            old_entry.status = OrderStatus::Fulfilled;
            let persisted_review = old_entry.review;

            self.metatron
                .persist_order_entry(order.id, &old_entry)
                .map_err(|error| RouterError::WalletPersistence { error })?;

            guard.commit_fulfilled(persisted_review);
        }

        Ok(())
    }

    pub(crate) fn rollover_sinks(self: &Arc<Self>) {
        let (new_price, current_height) = self.sink_snapshot();

        for order in self.book.live_orders() {
            if self.cancel.is_cancelled() {
                return;
            }

            let lifecycle = order.lifecycle();
            if lifecycle.status.is_terminal() || lifecycle.review == Review::Flagged {
                continue;
            }

            let Some(sink) = order.sink() else {
                continue;
            };

            if current_height < u64::from(sink.end_height) {
                continue;
            }

            let Some(tap) = self.taps.get(sink.tap_id) else {
                warn!(
                    "Sink order {} references missing tap {}; terminating without rollover",
                    order.id, sink.tap_id,
                );
                let Some(guard) = order.begin_rollover() else {
                    continue;
                };
                let old_entry = order.to_entry();
                let delivered = old_entry.stats.accepted_work + old_entry.stats.rejected_work;
                let remaining = sink.remaining_amount(delivered);

                if let Err(err) =
                    self.finish_sink_without_rollover(&order, old_entry, remaining, guard)
                {
                    warn!("Failed to terminate sink order {}: {err}", order.id);
                }
                continue;
            };

            let result = tap.rollover_with(|status, make_entry| {
                let initial_remaining = sink.remaining_amount(order.delivered_work());
                if status == TapStatus::Active
                    && initial_remaining > Amount::ZERO
                    && new_price.hash_days(initial_remaining).is_none()
                {
                    warn!(
                        "Cannot price rollover {initial_remaining} for sink order {} at {new_price}",
                        order.id,
                    );
                    return Ok(None);
                }

                let Some(guard) = order.begin_rollover() else {
                    return Ok(None);
                };

                let mut old_entry = order.to_entry();
                let delivered = old_entry.stats.accepted_work + old_entry.stats.rejected_work;
                let remaining = sink.remaining_amount(delivered);

                if status == TapStatus::Active && remaining > Amount::ZERO {
                    let Some(new_target) = new_price.hash_days(remaining) else {
                        warn!(
                            "Cannot price rollover {remaining} for sink order {} at {new_price}",
                            order.id,
                        );
                        return Ok(None);
                    };

                    old_entry.status = OrderStatus::Fulfilled;
                    let persisted_review = old_entry.review;

                    let new_id = self.book.allocate_id()?;
                    let created_at_height = current_height.min(u64::from(u32::MAX)) as u32;
                    let end_height = next_adjustment_height(current_height);

                    let new_order = Order::new(
                        new_id,
                        order.upstream_target.clone(),
                        OrderTerms::FundedSink(SinkTerms {
                            tap_id: tap.id,
                            address: sink.address.clone(),
                            derivation_index: sink.derivation_index,
                            amount: remaining,
                            target: new_target,
                            created_at_height,
                            end_height,
                            outpoint: sink.outpoint,
                            parent_order_id: Some(order.id),
                        }),
                        tap.referrer.clone(),
                        self.cancel.child_token(),
                        self.metatron.clone(),
                    );

                    new_order.clear_dirty();

                    let tap_entry = make_entry(new_id);
                    self.metatron
                        .persist_rollover(
                            order.id,
                            &old_entry,
                            new_id,
                            &new_order.to_entry(),
                            tap.id,
                            &tap_entry,
                        )
                        .map_err(|error| RouterError::WalletPersistence { error })?;

                    guard.commit_fulfilled(persisted_review);

                    return Ok(Some((new_id, new_order)));
                }

                self.finish_sink_without_rollover(&order, old_entry, remaining, guard)?;

                Ok(None)
            });

            match result {
                Ok(Some(new_order)) => {
                    self.book.add(new_order.clone());
                    info!(
                        "Rolled over sink order {} into order {} at height {current_height}",
                        order.id, new_order.id,
                    );
                    self.runner.spawn(new_order);
                }
                Ok(None) => {}
                Err(err) => {
                    warn!("Failed to roll over sink order {}: {err}", order.id);
                }
            }
        }
    }

    pub(crate) fn add_bucket_order(
        self: &Arc<Self>,
        upstream_target: UpstreamTarget,
        target: HashDays,
        hash_rate: Option<HashRate>,
        price: HashPrice,
        referrer: Option<Referrer>,
    ) -> RouterResult<Arc<Order>> {
        self.check_creation_rate_limit()?;

        if self.halt() {
            return Err(RouterError::Halted);
        }

        let wallet = self.wallet.as_ref().ok_or(RouterError::WalletRequired)?;

        if !wallet.is_synced() {
            return Err(RouterError::WalletSyncing);
        }

        if target.as_f64() <= 0.0 {
            return Err(RouterError::InvalidHashdays);
        }

        let bucket = Bucket::new(target, hash_rate, wallet.last_snapshot().tip())?;

        let minimum = self.hash_price().tolerance();

        if price < minimum {
            return Err(RouterError::HashPriceBelowMinimum {
                bid: price,
                minimum,
            });
        }

        let amount = price.total(target).ok_or(RouterError::HashPriceOverflow)?;

        if amount < wallet.dust_limit() {
            return Err(RouterError::BelowDustLimit {
                amount,
                dust_limit: wallet.dust_limit(),
            });
        }

        let cancel = self.cancel.child_token();
        let metatron = self.metatron.clone();
        let capacity = self.capacity_work();

        let order = self.book.add_bucket_order(capacity, target, |id| {
            wallet.reveal_address_with(|address_info, created_at_height, wallet_delta| {
                let terms = Terms {
                    payment: Payment {
                        address: address_info.address,
                        derivation_index: address_info.index,
                        amount,
                        created_at_height,
                        outpoint: None,
                        tap_id: None,
                    },
                    bucket,
                };

                let order = Order::new(
                    id,
                    upstream_target,
                    OrderTerms::Bucket(terms),
                    referrer,
                    cancel,
                    metatron.clone(),
                );

                metatron.persist_order(id, &order.to_entry(), wallet_delta)?;

                Ok(order)
            })
        })?;

        self.runner.spawn(order.clone());

        Ok(order)
    }

    pub(crate) fn restore(self: &Arc<Self>, sink_orders: &[UpstreamTarget]) -> Result {
        self.taps
            .restore(self.metatron.store(), self.settings.chain().network())?;

        let restored = self.book.restore(sink_orders)?;

        self.rollover_sinks();

        for order in restored {
            self.runner.spawn(order);
        }

        for upstream_target in sink_orders {
            self.ensure_sink_order(upstream_target.clone());
        }

        Ok(())
    }

    pub(crate) fn status(&self) -> RouterStatus {
        let now = Instant::now();
        let metatron = &self.metatron;
        let upstream_disconnects = metatron.connections().upstream_disconnects(now);
        let snapshot = self.book.status_snapshot();
        let used = snapshot.used;
        let orders = snapshot.live;

        let mut active_order_count = 0;
        let mut bucket_order_count = 0;
        let mut starving_order_count = 0;
        let mut target_hashrate = HashRate::ZERO;
        let mut deficit_hashrate = HashRate::ZERO;
        let mut surplus_hashrate = HashRate::ZERO;
        let mut pending = 0;
        let mut disconnected = 0;

        let mut active_addresses: HashSet<&Address<NetworkUnchecked>> = HashSet::new();
        let mut active_workers: HashSet<&str> = HashSet::new();
        let mut active_last_share: Option<Instant> = None;

        let mut active = Stats::new();
        let mut live = Stats::new();
        let mut traffic = snapshot.cold_traffic;

        for order in &orders {
            let username = order.upstream_target.username();
            let stats = order.stats();

            match order.status() {
                OrderStatus::Active => {
                    active_order_count += 1;
                    active_addresses.insert(username.address());
                    active_workers.insert(username.as_str());

                    if stats
                        .last_share
                        .is_some_and(|last| active_last_share.is_none_or(|current| last > current))
                    {
                        active_last_share = stats.last_share;
                    }

                    if !order.is_sink() {
                        bucket_order_count += 1;
                        let measured = order.hashrate_1m(now);

                        if !order.is_fulfilled() {
                            if order.is_starving(measured) {
                                starving_order_count += 1;
                            }

                            if let Some(target) = order.target_hashrate() {
                                target_hashrate += target;
                            }

                            deficit_hashrate += order.hashrate_shortfall(measured);
                            surplus_hashrate += order.hashrate_surplus(measured);
                        }

                        active.absorb(stats.clone(), now);
                    }
                }
                OrderStatus::Pending | OrderStatus::InMempool => pending += 1,
                OrderStatus::Disconnected => disconnected += 1,
                _ => {}
            }

            traffic.absorb(stats.clone(), now);

            live.absorb(stats, now);
        }

        let cold = snapshot.cold;

        let total_users = snapshot.total_users;
        let total_orders = snapshot.cold_count + orders.len();

        let total_best_share = if cold
            .best_share
            .is_some_and(|best| live.best_share.is_none_or(|current| best > current))
        {
            cold.best_share
        } else {
            live.best_share
        };

        let live_last_share_secs = live
            .last_share
            .map(|time| epoch::instant_to_epoch_secs(time, now));

        let total_last_share_secs = if cold
            .last_share_secs
            .is_some_and(|last| live_last_share_secs.is_none_or(|current| last > current))
        {
            cold.last_share_secs
        } else {
            live_last_share_secs
        };

        let accepted_work = cold.accepted_work + live.accepted_work;
        let rejected_work = cold.rejected_work + live.rejected_work;
        let delivered_work = accepted_work + rejected_work;

        let totals = UpstreamTotals {
            users: total_users,
            orders: total_orders,
            accepted_shares: cold.accepted_shares + live.accepted_shares,
            rejected_shares: cold.rejected_shares + live.rejected_shares,
            accepted_work,
            rejected_work,
            delivered_hash_days: delivered_work.to_hash_days(),
            best_share: total_best_share,
            last_share: total_last_share_secs.map(|secs| secs as u64),
        };

        let total_capacity_hash_days = self.capacity_work();

        let used_capacity_hash_days =
            HashDays::from_raw(used.as_f64().min(total_capacity_hash_days.as_f64()));

        RouterStatus {
            uptime_secs: metatron.uptime().as_secs(),
            block_count: metatron.block_count() as u64,
            recent_blocks: metatron.recent_blocks(10),
            hash_price: self.hash_price(),
            hash_value: self.hash_value(),
            difficulty_multiplier: self.difficulty_multiplier(),
            total_capacity_hash_days,
            used_capacity_hash_days,
            halt: self.halt(),
            pace: self.pace(),
            wallet: WalletInfo {
                synced: self
                    .wallet
                    .as_ref()
                    .is_some_and(|wallet| wallet.is_synced()),
            },
            target_hashrate,
            deficit_hashrate,
            surplus_hashrate,
            bucket_order_count,
            starving_order_count,
            upstream: UpstreamStats {
                users: active_addresses.len(),
                workers: active_workers.len(),
                orders: active_order_count,
                pending,
                disconnected,
                disconnects_1h: upstream_disconnects,
                hashrate_1m: traffic.hashrate_1m(now),
                hashrate_5m: traffic.hashrate_5m(now),
                hashrate_15m: traffic.hashrate_15m(now),
                hashrate_1hr: traffic.hashrate_1hr(now),
                hashrate_6hr: traffic.hashrate_6hr(now),
                hashrate_1d: traffic.hashrate_1d(now),
                hashrate_7d: traffic.hashrate_7d(now),
                sps_1m: traffic.sps_1m(now),
                sps_5m: traffic.sps_5m(now),
                sps_15m: traffic.sps_15m(now),
                sps_1hr: traffic.sps_1hr(now),
                accepted_shares: active.accepted_shares,
                rejected_shares: active.rejected_shares,
                accepted_work: active.accepted_work,
                rejected_work: active.rejected_work,
                best_share: active.best_share,
                last_share: active_last_share
                    .map(|time| epoch::instant_to_epoch_secs(time, now) as u64),
                totals,
            },
            downstream: DownstreamStats::from_metatron(metatron, now),
            git_commit: env!("GIT_COMMIT").into(),
        }
    }

    pub(crate) async fn serve(
        self: &Arc<Self>,
        listener: TcpListener,
        event_tx: Option<mpsc::Sender<Event>>,
        bitcoin_client: Option<Arc<BitcoindClient>>,
        cancel_token: CancellationToken,
    ) -> Result {
        let router = self.clone();

        self.tasks.spawn(async move {
            let mut ticker = ticker(router.settings.tick_interval());
            loop {
                tokio::select! {
                    biased;
                    _ = router.cancel.cancelled() => break,
                    _ = ticker.tick() => {
                        router.rebalance();
                        router.flag_orders();

                        if let Some(bitcoin_client) = &bitcoin_client {
                            router.price_feed.update(bitcoin_client, &router.settings).await;
                        }

                        if let Err(err) = router.blocking(|router| router.rollover_sinks()).await
                            && !router.cancel.is_cancelled()
                        {
                            warn!("Router rollover error: {err}");
                        }

                        if let Err(err) = router.persist_blocking().await {
                            warn!("Router persistence error: {err}");
                        }

                        router.retire_orders();
                    }
                }
            }
        });

        let router = self.clone();

        self.tasks.spawn(async move {
            let mut ticker = ticker(SWEEP_INTERVAL);
            loop {
                tokio::select! {
                    biased;
                    _ = router.cancel.cancelled() => break,
                    _ = ticker.tick() => {
                        router.sweep_orphan_receipts();
                    }
                }
            }
        });

        if let Some(wallet) = self.wallet.clone() {
            let router = self.clone();

            self.tasks.spawn(async move {
                let mut sync_rx = wallet.subscribe_sync();

                loop {
                    if sync_rx.borrow_and_update().snapshot().is_some()
                        && let Err(err) = router.blocking(|router| router.process_taps()).await
                    {
                        if !router.cancel.is_cancelled() {
                            warn!("Tap watcher error: {err}");
                        }
                        break;
                    }

                    tokio::select! {
                        biased;
                        _ = router.cancel.cancelled() => break,
                        changed = sync_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }

        let selector = {
            let router = self.clone();
            move || router.next_order()
        };

        let on_shutdown = {
            let router = self.clone();
            move || router.persist()
        };

        Arc::new(Dispatcher::new(
            self.settings.clone(),
            self.metatron.clone(),
            self.tasks.clone(),
        ))
        .serve(listener, event_tx, selector, on_shutdown, cancel_token)
        .await
    }
}

impl StatusLine for Router {
    fn status_line(&self) -> String {
        let now = Instant::now();
        let stats = self.metatron.snapshot();

        format!(
            "orders={}  sessions={}  hashrate={:.2}  blocks={}",
            self.book.active().len(),
            self.metatron.total_sessions(),
            stats.hashrate_1m(now),
            self.metatron.block_count(),
        )
    }
}

#[cfg(test)]
mod tests {
    use {super::*, crate::router::testkit::*};

    #[tokio::test]
    async fn blocking_jobs_survive_dropped_waiters() {
        let router = test_router();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let job_router = router.router.clone();
        let waiter = tokio::spawn(async move {
            job_router
                .blocking(move |_| {
                    started.send(()).unwrap();
                    wait.recv().unwrap();
                })
                .await
                .unwrap();
        });
        ready.await.unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        router.cancel.cancel();
        router.tasks.close();
        assert!(
            timeout(Duration::from_millis(10), router.tasks.wait())
                .await
                .is_err()
        );
        release.send(()).unwrap();
        router.tasks.wait().await;
        assert!(matches!(
            router.blocking(|_| panic!("unexpected job")).await,
            Err(RouterError::ShuttingDown)
        ));
    }

    #[test]
    fn status_serde() {
        #[track_caller]
        fn case(status: OrderStatus, expected: &str) {
            assert_eq!(serde_json::to_string(&status).unwrap(), expected);
            assert_eq!(
                serde_json::from_str::<OrderStatus>(expected).unwrap(),
                status,
            );
        }

        case(OrderStatus::Pending, "\"pending\"");
        case(OrderStatus::InMempool, "\"in_mempool\"");
        case(OrderStatus::Active, "\"active\"");
        case(OrderStatus::Fulfilled, "\"fulfilled\"");
        case(OrderStatus::Cancelled, "\"cancelled\"");
        case(OrderStatus::Disconnected, "\"disconnected\"");
        case(OrderStatus::Expired, "\"expired\"");
    }

    #[test]
    fn status_separates_now_and_totals() {
        let router = test_router();
        let order = test_order(
            0,
            Some(hash_days(100.0)),
            OrderStatus::Active,
            &router.metatron,
        );
        add_orders(router.as_ref(), [order.clone()]);

        router.metatron.record_order_accepted(
            order.id,
            Difficulty::from(1.0),
            Difficulty::from(1.0),
        );

        let session = router.metatron.new_session(
            test_authorization("deadbeef", "foo"),
            order.id,
            addr(4444),
        );
        session.record_accepted(Difficulty::from(1.0), Difficulty::from(1.0));

        let status = router.status();
        assert_eq!(status.upstream.accepted_shares, 1);
        assert_eq!(status.upstream.totals.accepted_shares, 1);
        assert_eq!(status.upstream.totals.users, 1);
        assert_eq!(status.upstream.totals.orders, 1);
        assert_eq!(status.downstream.accepted_shares, 1);
        assert_eq!(status.downstream.totals.accepted_shares, 1);

        order.terminate(OrderStatus::Fulfilled);
        order.clear_dirty();

        let status = router.status();
        assert_eq!(status.upstream.accepted_shares, 0);
        assert_eq!(status.upstream.users, 0);
        assert_eq!(status.upstream.totals.accepted_shares, 1);
        assert_eq!(status.upstream.totals.users, 1);

        router.retire_orders();

        let status = router.status();
        assert_eq!(status.upstream.accepted_shares, 0);
        assert_eq!(status.upstream.totals.accepted_shares, 1);
        assert_eq!(status.upstream.totals.users, 1);
        assert_eq!(status.upstream.totals.orders, 1);
        assert_eq!(status.downstream.accepted_shares, 1);
        assert_eq!(status.downstream.totals.accepted_shares, 1);

        let json = serde_json::to_value(router.status()).unwrap();
        assert!(json["upstream"]["hashrate_1m"].is_number());
        assert!(json["upstream"]["totals"]["orders"].is_number());
        assert!(json["downstream"]["sessions"].is_number());
        assert!(json["downstream"]["totals"]["users"].is_number());
        assert!(json.get("traffic").is_none());
        assert!(json.get("history").is_none());
    }

    #[test]
    fn status_target_hashrate_sums_active_unfulfilled_targets() {
        let router = test_router();
        let metatron = &router.metatron;

        let supplied = test_order(0, Some(hash_days(100.0)), OrderStatus::Active, metatron);
        let rated = test_bucket_order(
            1,
            Some(Bucket {
                target: hash_days(100.0),
                hash_rate: Some(HashRate::from_hps(200.0)),
            }),
            OrderStatus::Active,
            metatron,
        );
        let fulfilled = test_order(2, Some(hash_days(1000.0)), OrderStatus::Active, metatron);
        let pending = test_order(3, Some(hash_days(1000.0)), OrderStatus::Pending, metatron);
        let in_mempool = test_order(4, Some(hash_days(1000.0)), OrderStatus::InMempool, metatron);
        let sink = test_order(5, None, OrderStatus::Active, metatron);

        set_delivered_work(metatron, &fulfilled, 1000.0);
        metatron
            .new_session(
                test_authorization("deadbeef", "foo"),
                supplied.id,
                addr(4444),
            )
            .record_accepted(Difficulty::from(1.0), Difficulty::from(1.0));

        add_orders(
            router.as_ref(),
            [
                supplied.clone(),
                rated,
                fulfilled,
                pending,
                in_mempool,
                sink,
            ],
        );

        let status = router.status();
        let measured = supplied.hashrate_1m(Instant::now()).as_hps();

        assert_eq!(status.used_capacity_hash_days, hash_days(2200.0));
        assert_eq!(status.target_hashrate, HashRate::from_hps(300.0));
        assert_eq!(status.deficit_hashrate, HashRate::from_hps(200.0));

        let identity = status.target_hashrate.as_hps() - status.deficit_hashrate.as_hps()
            + status.surplus_hashrate.as_hps();
        assert!((identity - measured).abs() <= measured * 1e-3);
    }

    #[test]
    fn status_sinks_included_in_traffic_except_active_share_counters() {
        let router = test_router();
        let sink = test_order(0, None, OrderStatus::Active, &router.metatron);
        add_orders(router.as_ref(), [sink.clone()]);

        router.metatron.record_order_accepted(
            sink.id,
            Difficulty::from(1.0),
            Difficulty::from(1.0),
        );
        router
            .metatron
            .record_order_rejected(sink.id, Difficulty::from(1.0));

        let status = router.status();
        assert_eq!(status.bucket_order_count, 0);
        assert_eq!(status.upstream.orders, 1);
        assert_eq!(status.upstream.users, 1);
        assert_eq!(status.upstream.workers, 1);
        assert!(status.upstream.last_share.is_some());
        assert_eq!(status.upstream.accepted_shares, 0);
        assert_eq!(status.upstream.rejected_shares, 0);
        assert_eq!(status.upstream.accepted_work, HashWork::ZERO);
        assert_eq!(status.upstream.rejected_work, HashWork::ZERO);
        assert_eq!(status.upstream.best_share, None);
        assert_eq!(status.upstream.totals.accepted_shares, 1);
        assert_eq!(status.upstream.totals.rejected_shares, 1);
        assert_eq!(status.upstream.totals.orders, 1);
        assert_eq!(status.upstream.totals.users, 1);
    }

    #[test]
    fn status_traffic_best_share_excludes_inactive_orders() {
        let router = test_router();
        let inactive = test_order(
            0,
            Some(hash_days(100.0)),
            OrderStatus::Fulfilled,
            &router.metatron,
        );
        let active = test_order(
            1,
            Some(hash_days(100.0)),
            OrderStatus::Active,
            &router.metatron,
        );
        add_orders(router.as_ref(), [inactive.clone(), active.clone()]);

        router.metatron.record_order_accepted(
            inactive.id,
            Difficulty::from(1.0),
            Difficulty::from(400.97e12),
        );
        router.metatron.record_order_accepted(
            active.id,
            Difficulty::from(1.0),
            Difficulty::from(100.0e12),
        );

        let status = router.status();

        assert_eq!(status.bucket_order_count, 1);
        assert_eq!(status.upstream.best_share, Some(Difficulty::from(100.0e12)));
        assert_eq!(
            status.upstream.totals.best_share,
            Some(Difficulty::from(400.97e12)),
        );
    }

    #[test]
    fn status_traffic_hashrate_includes_inactive_and_retired_orders() {
        let router = test_router();
        let order = test_order(
            0,
            Some(hash_days(100.0)),
            OrderStatus::Active,
            &router.metatron,
        );
        add_orders(router.as_ref(), [order.clone()]);
        set_hashrate(&router.metatron, &order);

        assert!(router.status().upstream.hashrate_1m > HashRate::ZERO);

        order.terminate(OrderStatus::Fulfilled);
        order.clear_dirty();

        assert!(router.status().upstream.hashrate_1m > HashRate::ZERO);

        router.retire_orders();

        assert_eq!(router.book.cold_count(), 1);
        assert!(router.status().upstream.hashrate_1m > HashRate::ZERO);
    }

    #[test]
    fn status_traffic_hashrate_includes_sinks() {
        let router = test_router();
        let sink = test_order(0, None, OrderStatus::Active, &router.metatron);
        add_orders(router.as_ref(), [sink.clone()]);
        set_hashrate(&router.metatron, &sink);

        assert!(router.status().upstream.hashrate_1m > HashRate::ZERO);

        sink.terminate(OrderStatus::Cancelled);
        sink.clear_dirty();
        router.retire_orders();

        assert_eq!(router.book.cold_count(), 1);
        assert!(router.status().upstream.hashrate_1m > HashRate::ZERO);
    }

    #[test]
    fn finish_order_changes_non_terminal_status_and_cancels() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Active, &router.metatron);

        order.terminate(OrderStatus::Fulfilled);

        assert_eq!(order.status(), OrderStatus::Fulfilled);
        assert!(order.cancel.is_cancelled());
    }

    #[test]
    fn finish_order_is_noop_for_terminal_status() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Fulfilled, &router.metatron);

        order.terminate(OrderStatus::Cancelled);

        assert_eq!(order.status(), OrderStatus::Fulfilled);
        assert!(!order.cancel.is_cancelled());
    }

    #[test]
    fn finish_order_does_not_change_terminal_statuses() {
        let router = test_router();
        let terminal = [
            OrderStatus::Fulfilled,
            OrderStatus::Cancelled,
            OrderStatus::Disconnected,
            OrderStatus::Expired,
        ];

        for from in terminal {
            for to in terminal {
                let order = test_order(0, None, from, &router.metatron);

                order.terminate(to);

                assert_eq!(order.status(), from, "{from:?} should ignore {to:?}");
                assert!(
                    !order.cancel.is_cancelled(),
                    "{from:?} should not cancel again for {to:?}",
                );
            }
        }
    }

    #[test]
    fn finish_order_ignores_non_terminal_status() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Active, &router.metatron);

        order.terminate(OrderStatus::Pending);

        assert_eq!(order.status(), OrderStatus::Active);
        assert!(!order.cancel.is_cancelled());
    }

    #[test]
    fn expired_order_is_terminal() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Pending, &router.metatron);

        order.terminate(OrderStatus::Expired);
        order.terminate(OrderStatus::Cancelled);

        assert_eq!(order.status(), OrderStatus::Expired);
        assert!(order.cancel.is_cancelled());
    }

    #[test]
    fn set_flagged_sets_and_logs_once() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Expired, &router.metatron);

        assert!(!order.is_flagged());

        assert!(order.set_flagged());
        assert!(order.is_flagged());

        assert!(!order.set_flagged());
        assert!(order.is_flagged());
    }

    #[test]
    fn set_flagged_is_noop_once_cleared() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Expired, &router.metatron);

        order.set_flagged();
        assert!(order.set_cleared());

        assert!(!order.set_flagged());
        assert!(!order.is_flagged());
        assert!(order.is_cleared());
    }

    #[test]
    fn terminate_marks_dirty_in_same_critical_section() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Active, &router.metatron);

        order.clear_dirty();
        order.terminate(OrderStatus::Cancelled);

        let lifecycle = order.lifecycle();
        assert_eq!(lifecycle.status, OrderStatus::Cancelled);
        assert!(lifecycle.dirty);
    }

    #[test]
    fn set_cleared() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Expired, &router.metatron);

        order.set_flagged();

        assert!(order.set_cleared());
        assert!(order.is_cleared());
        assert!(!order.is_flagged());
    }

    #[test]
    fn set_cleared_noop_when_not_flagged() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Expired, &router.metatron);

        assert!(!order.set_cleared());
        assert!(!order.is_cleared());
    }

    #[test]
    fn clear_order_requires_flagged() {
        let test = test_router();
        let router = test.router.clone();
        let order = test_order(0, None, OrderStatus::Expired, &router.metatron);

        add_orders(router.as_ref(), [order.clone()]);

        assert!(router.clear_order(0).is_none());

        order.set_flagged();

        assert!(router.clear_order(0).is_some());
        assert!(order.is_cleared());
        assert!(router.clear_order(0).is_none());
    }

    #[test]
    fn order_creation_rate_window_resets_after_one_minute() {
        let router = test_router();

        let attempt = || {
            router.add_bucket_order(
                test_upstream_target(),
                hash_days(1.0),
                None,
                HashPrice::from_sats(1),
                None,
            )
        };

        for _ in 0..MAX_ORDER_CREATIONS_PER_MINUTE {
            assert!(matches!(attempt(), Err(RouterError::WalletSyncing)));
        }

        assert!(matches!(
            attempt(),
            Err(RouterError::OrderRateLimited { .. })
        ));

        router.creation_window.lock().start = Instant::now() - Duration::from_secs(61);

        assert!(matches!(attempt(), Err(RouterError::WalletSyncing)));
    }

    #[tokio::test(start_paused = true)]
    async fn execute_order_disconnects_on_retry_exhaustion() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Pending, &router.metatron);
        add_orders(router.as_ref(), [order.clone()]);

        router.execute_order(&order).await.unwrap();

        assert_eq!(order.status(), OrderStatus::Disconnected);
    }

    #[tokio::test(start_paused = true)]
    async fn execute_order_cancels_on_cancellation_during_retry() {
        let router = test_router();
        let order = test_order(0, None, OrderStatus::Pending, &router.metatron);
        add_orders(router.as_ref(), [order.clone()]);

        let canceller = order.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            canceller.cancel.cancel();
        });

        router.execute_order(&order).await.unwrap();

        assert_eq!(order.status(), OrderStatus::Cancelled);
    }

    #[tokio::test(start_paused = true)]
    async fn execute_order_does_not_cancel_on_router_shutdown() {
        let (router, _directory) = router_with_wallet(None);
        let order = Order::new(
            0,
            test_upstream_target(),
            OrderTerms::StaticSink,
            None,
            router.cancel.child_token(),
            router.metatron.clone(),
        );
        add_orders(router.as_ref(), [order.clone()]);

        let shutdown = router.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            shutdown.cancel();
        });

        router.execute_order(&order).await.unwrap();

        assert_eq!(order.status(), OrderStatus::Pending);
    }

    #[tokio::test(start_paused = true)]
    async fn execute_order_requires_wallet_for_bucket_order() {
        let router = test_router_with_wallet(None);
        let order = Order::new(
            0,
            test_upstream_target(),
            OrderTerms::Bucket(Terms {
                payment: Payment {
                    address: test_address(),
                    derivation_index: 0,
                    amount: Amount::from_sat(1000),
                    created_at_height: 0,
                    outpoint: None,
                    tap_id: None,
                },
                bucket: Bucket {
                    target: hash_days(100.0),
                    hash_rate: None,
                },
            }),
            None,
            router.cancel.child_token(),
            router.metatron.clone(),
        );

        assert!(matches!(
            router.execute_order(&order).await,
            Err(RouterError::WalletRequired),
        ));
        assert_eq!(order.status(), OrderStatus::Pending);
    }

    #[tokio::test(start_paused = true)]
    async fn execute_order_waits_for_wallet_sync() {
        let router = test_router();
        let order = Order::new(
            0,
            test_upstream_target(),
            OrderTerms::Bucket(Terms {
                payment: Payment {
                    address: test_address(),
                    derivation_index: 0,
                    amount: Amount::from_sat(1000),
                    created_at_height: 0,
                    outpoint: None,
                    tap_id: None,
                },
                bucket: Bucket {
                    target: hash_days(100.0),
                    hash_rate: None,
                },
            }),
            None,
            router.cancel.child_token(),
            router.metatron.clone(),
        );
        order.force_status(OrderStatus::InMempool);
        add_orders(router.as_ref(), [order.clone()]);

        let order_clone = order.clone();
        let router_clone = router.router.clone();
        let handle = tokio::spawn(async move {
            router_clone.execute_order(&order_clone).await.unwrap();
        });

        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(order.status(), OrderStatus::InMempool);

        router.wallet.as_ref().unwrap().mark_synced();
        tokio::time::sleep(Duration::from_millis(1)).await;

        router.cancel.cancel();
        handle.await.unwrap();

        assert_eq!(order.status(), OrderStatus::Pending);
    }

    #[tokio::test]
    async fn execute_tap_order_waits_for_wallet_sync() {
        let router = test_router();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let upstream_target: UpstreamTarget =
            format!("tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@{endpoint}")
                .parse()
                .unwrap();

        let order = Order::new(
            0,
            upstream_target,
            OrderTerms::Bucket(Terms {
                payment: Payment {
                    address: test_address(),
                    derivation_index: 0,
                    amount: Amount::from_sat(1000),
                    created_at_height: 0,
                    outpoint: Some(OutPoint {
                        txid: Txid::from_byte_array([1; 32]),
                        vout: 0,
                    }),
                    tap_id: Some(0),
                },
                bucket: Bucket {
                    target: hash_days(100.0),
                    hash_rate: None,
                },
            }),
            None,
            router.cancel.child_token(),
            router.metatron.clone(),
        );
        add_orders(router.as_ref(), [order.clone()]);

        let order_clone = order.clone();
        let router_clone = router.router.clone();
        let handle = tokio::spawn(async move {
            router_clone.execute_order(&order_clone).await.unwrap();
        });

        assert!(
            timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );

        router.wallet.as_ref().unwrap().mark_synced();

        let (_stream, _) = timeout(Duration::from_secs(1), listener.accept())
            .await
            .unwrap()
            .unwrap();

        router.cancel.cancel();
        handle.await.unwrap();
    }

    #[test]
    fn next_order_none_when_only_fulfilled_bucket() {
        let router = test_router();
        let bucket = test_order(
            0,
            Some(hash_days(1.0)),
            OrderStatus::Active,
            &router.metatron,
        );
        set_delivered_work(&router.metatron, &bucket, 1.0);

        add_orders(router.as_ref(), [bucket]);

        assert!(router.next_order().is_none());
    }

    #[tokio::test]
    async fn restore_gives_each_order_its_own_cancel_token() {
        let directory = tempfile::tempdir().unwrap();
        let store =
            Arc::new(Store::open(&directory.path().join("test.redb"), Chain::Regtest).unwrap());
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));

        // id 4: sink at "worker@bar" (not configured -> orphan -> Cancelled on restore)
        let orphan_sink = test_order(4, None, OrderStatus::Pending, &metatron);
        // id 5: sink at the configured target -> must survive restore untouched
        let kept_sink = Order::new(
            5,
            test_upstream_target(),
            OrderTerms::StaticSink,
            None,
            CancellationToken::new(),
            metatron.clone(),
        );

        let txn = store.begin().unwrap();
        txn.insert_order(orphan_sink.id, &orphan_sink.to_entry())
            .unwrap();
        txn.insert_order(kept_sink.id, &kept_sink.to_entry())
            .unwrap();
        txn.commit().unwrap();

        let router = Arc::new(Router::new(
            Arc::new(Settings::default()),
            metatron,
            None,
            TaskTracker::new(),
            CancellationToken::new(),
            PriceFeed::new(HashValue::from_sats(1), 1.0, 1),
        ));

        router.restore(&[test_upstream_target()]).unwrap();

        assert_eq!(
            router.get_order(4).unwrap().status(),
            OrderStatus::Cancelled
        );

        let kept = router.get_order(5).unwrap();
        assert!(
            !kept.cancel.is_cancelled(),
            "cancelling orphan sink 4 must not cancel unrelated restored order 5"
        );
        assert!(!kept.status().is_terminal());
    }

    #[test]
    fn restore_terminates_orphan_sink_orders() {
        let directory = tempfile::tempdir().unwrap();
        let store =
            Arc::new(Store::open(&directory.path().join("test.redb"), Chain::Regtest).unwrap());
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));
        let order = test_order(4, None, OrderStatus::Pending, &metatron);

        let txn = store.begin().unwrap();
        txn.insert_order(order.id, &order.to_entry()).unwrap();
        txn.commit().unwrap();

        let router = Arc::new(Router::new(
            Arc::new(Settings::default()),
            metatron,
            None,
            TaskTracker::new(),
            CancellationToken::new(),
            PriceFeed::new(HashValue::from_sats(1), 1.0, 1),
        ));

        router.restore(&[]).unwrap();

        assert_eq!(
            router.get_order(4).unwrap().status(),
            OrderStatus::Cancelled
        );
        assert!(router.tasks.is_empty());
        assert_eq!(router.book.next_id(), 5);
    }

    #[tokio::test]
    async fn restore_keeps_configured_sink_orders() {
        let directory = tempfile::tempdir().unwrap();
        let store =
            Arc::new(Store::open(&directory.path().join("test.redb"), Chain::Regtest).unwrap());
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));
        let order = test_order(4, None, OrderStatus::Pending, &metatron);
        let target = order.upstream_target.clone();

        let txn = store.begin().unwrap();
        txn.insert_order(order.id, &order.to_entry()).unwrap();
        txn.commit().unwrap();

        let router = Arc::new(Router::new(
            Arc::new(Settings::default()),
            metatron,
            None,
            TaskTracker::new(),
            CancellationToken::new(),
            PriceFeed::new(HashValue::from_sats(1), 1.0, 1),
        ));

        router.restore(std::slice::from_ref(&target)).unwrap();

        let sinks = router
            .live_orders()
            .into_iter()
            .filter(|order| order.is_sink() && order.upstream_target == target)
            .collect::<Vec<_>>();
        assert_eq!(sinks.len(), 1);
        assert_eq!(sinks[0].id, 4);
        assert!(!sinks[0].status().is_terminal());
        assert_eq!(router.book.next_id(), 5);

        router.cancel.cancel();
        router.tasks.close();
        timeout(Duration::from_secs(1), router.tasks.wait())
            .await
            .expect("configured sink execution should stop after cancellation");
    }

    #[test]
    fn ensure_sink_order_does_not_duplicate_live_sink_target() {
        let router = test_router();
        let restored = test_order(3, None, OrderStatus::Pending, &router.metatron);
        let target = restored.upstream_target.clone();
        add_orders(router.as_ref(), [restored]);

        router.ensure_sink_order(target);

        assert_eq!(router.live_orders().len(), 1);
    }

    #[test]
    fn order_detail_uses_restored_order_stats_without_live_sessions() {
        let router = test_router();
        let order = test_order(3, None, OrderStatus::Fulfilled, &router.metatron);
        let mut stats = Stats::new();
        stats.accepted_shares = 1;
        stats.accepted_work = HashWork::from_difficulty(Difficulty::from(100.0));
        stats.best_share = Some(Difficulty::from(200.0));
        stats.dsps_1m = DecayingAverage::restore(10.0, Duration::from_secs(60), Instant::now());
        router.metatron.restore_order_stats(order.id, stats);

        let detail = crate::api::OrderDetail::from_order(
            &order,
            &router.metatron,
            Instant::now(),
            Vec::new(),
        );

        assert!(detail.sessions.is_empty());
        assert_eq!(detail.upstream.accepted_shares, 1);
        assert!(detail.upstream.accepted_work > HashWork::ZERO);
        assert!(detail.upstream.hashrate_1m > HashRate::ZERO);
        assert_eq!(detail.downstream.accepted_work, HashWork::ZERO);
    }

    #[test]
    fn trim_session_cancels_matching_token() {
        let (metatron, _dir) = Metatron::test();
        let metatron = Arc::new(metatron);
        let order = test_order(0, None, OrderStatus::Pending, &metatron);

        let cancel_kept = CancellationToken::new();
        let cancel_trimmed = CancellationToken::new();
        let kept = metatron.new_session(test_authorization("deadbeef", "foo"), 0, addr(4444));
        let trimmed = metatron.new_session(test_authorization("cafebabe", "bar"), 0, addr(4444));
        order.add_session(kept.clone(), cancel_kept.clone());
        order.add_session(trimmed.clone(), cancel_trimmed.clone());

        assert!(order.trim_session(trimmed.id(), Instant::now()));
        assert!(!order.trim_session(trimmed.id(), Instant::now()));

        assert!(cancel_trimmed.is_cancelled());
        assert!(!cancel_kept.is_cancelled());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn add_order_rejects_bucket_before_sync() {
        let router = test_router();
        let target: UpstreamTarget = "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@bar:3333"
            .parse()
            .unwrap();
        let price = router.hash_price();

        let wallet = router.wallet.as_ref().unwrap();
        assert!(!wallet.is_synced());

        assert!(matches!(
            router.add_bucket_order(target.clone(), hash_days(1e18), None, price, None),
            Err(RouterError::WalletSyncing),
        ));

        wallet.mark_synced();

        router
            .add_bucket_order(target, hash_days(1e18), None, price, None)
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn add_bucket_order_bounds_requested_hash_rate() {
        let router = test_router();
        router.wallet.as_ref().unwrap().mark_synced();
        let price = router.hash_price();

        let add = |hash_rate: Option<f64>| {
            router.add_bucket_order(
                test_upstream_target(),
                hash_days(1e18),
                hash_rate.map(HashRate::from_hps),
                price,
                None,
            )
        };

        for hash_rate in [Some(0.0), Some(25e18)] {
            assert!(matches!(
                add(hash_rate),
                Err(RouterError::HashRateOutOfRange { .. }),
            ));
        }

        assert_eq!(
            add(None).unwrap().target_hashrate(),
            Some(HashRate::from_hps(1e18)),
        );
        assert_eq!(
            add(Some(24e18)).unwrap().target_hashrate(),
            Some(HashRate::from_hps(24e18)),
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn add_order_rejects_price_below_minimum() {
        let router = test_router();
        router.set_hash_value(HashValue::from_sats(100));
        router.wallet.as_ref().unwrap().mark_synced();

        let target: UpstreamTarget = "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@bar:3333"
            .parse()
            .unwrap();

        assert!(matches!(
            router.add_bucket_order(
                target.clone(),
                hash_days(1e18),
                None,
                HashPrice::from_sats(102),
                None,
            ),
            Err(RouterError::HashPriceBelowMinimum { .. }),
        ));

        let order = router
            .add_bucket_order(
                target.clone(),
                hash_days(1e18),
                None,
                HashPrice::from_sats(103),
                None,
            )
            .unwrap();

        assert_eq!(
            order.payment().unwrap().amount,
            HashPrice::from_sats(103).total(hash_days(1e18)).unwrap(),
        );

        router
            .add_bucket_order(
                target,
                hash_days(1e18),
                None,
                HashPrice::from_sats(105),
                None,
            )
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn add_bucket_order_charges_bid_price() {
        let router = test_router();
        router.set_hash_value(HashValue::from_sats(100));
        router.set_difficulty_multiplier(2.0);
        router.wallet.as_ref().unwrap().mark_synced();

        assert!(matches!(
            router.add_bucket_order(
                test_upstream_target(),
                hash_days(1e18),
                None,
                HashPrice::from_sats(206),
                None,
            ),
            Err(RouterError::HashPriceBelowMinimum { .. }),
        ));

        let order = router
            .add_bucket_order(
                test_upstream_target(),
                hash_days(1e18),
                None,
                HashPrice::from_sats(250),
                None,
            )
            .unwrap();

        assert_eq!(
            order.payment().unwrap().amount,
            HashPrice::from_sats(250).total(hash_days(1e18)).unwrap(),
        );
    }

    #[test]
    fn status_hash_price_adds_five_percent_to_hash_value() {
        let router = test_router();
        router.set_hash_value(HashValue::from_sats(100));

        assert_eq!(router.status().hash_price, HashPrice::from_sats(105));
        assert_eq!(router.status().hash_value, HashValue::from_sats(100));
        assert_eq!(router.status().difficulty_multiplier, 1.0);
    }

    #[test]
    fn set_premium_percent_updates_hash_price() {
        let router = test_router();
        router.set_hash_value(HashValue::from_sats(100));

        router.set_premium_percent(10.0);
        assert_eq!(router.premium_percent(), 10.0);
        assert_eq!(router.hash_price(), HashPrice::from_sats(110));

        router.set_premium_percent(1.0);
        assert_eq!(router.hash_price(), HashPrice::from_sats(101));

        router.set_premium_percent(0.0);
        assert_eq!(router.hash_price(), HashPrice::from_sats(100));
    }

    #[test]
    fn difficulty_multiplier_raises_hash_price() {
        let router = test_router();
        router.set_hash_value(HashValue::from_sats(100));
        router.set_premium_percent(0.0);

        router.set_difficulty_multiplier(2.0);
        assert_eq!(router.hash_price(), HashPrice::from_sats(200));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bucket_order_creation_persists_revealed_address_before_returning() {
        let directory = tempfile::tempdir().unwrap();
        let store =
            Arc::new(Store::open(&directory.path().join("test.redb"), Chain::Regtest).unwrap());
        let wallet = Arc::new(
            Wallet::open(
                wallet_settings_with_descriptors(directory.path()),
                store.clone(),
            )
            .unwrap(),
        );
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));
        let router = Arc::new(Router::new(
            test_settings(directory.path()),
            metatron,
            Some(wallet),
            TaskTracker::new(),
            CancellationToken::new(),
            PriceFeed::new(HashValue::from_sats(1), 1.0, 1),
        ));

        let order = add_test_bucket_order(&router);
        let payment = order.payment().unwrap();

        assert_eq!(
            persisted_next_external_index(&store),
            payment.derivation_index + 1,
        );
        assert_eq!(store.read_orders().unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn expired_unpaid_bucket_order_does_not_reuse_address() {
        let router = test_router();

        let first = add_test_bucket_order(&router);
        let first_payment = first.payment().unwrap();
        let first_index = first_payment.derivation_index;
        let first_address = first_payment.address.clone();

        first.force_status(OrderStatus::Expired);
        assert_eq!(first.status(), OrderStatus::Expired);

        let second = add_test_bucket_order(&router);
        let second_payment = second.payment().unwrap();

        assert_eq!(second_payment.derivation_index, first_index + 1);
        assert_ne!(second_payment.address, first_address);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restart_after_unpaid_bucket_order_continues_at_next_address() {
        let directory = tempfile::tempdir().unwrap();
        let store_path = directory.path().join("test.redb");
        let store = Arc::new(Store::open(&store_path, Chain::Regtest).unwrap());
        let wallet = Arc::new(
            Wallet::open(
                wallet_settings_with_descriptors(directory.path()),
                store.clone(),
            )
            .unwrap(),
        );
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));
        let router = Arc::new(Router::new(
            test_settings(directory.path()),
            metatron,
            Some(wallet),
            TaskTracker::new(),
            CancellationToken::new(),
            PriceFeed::new(HashValue::from_sats(1), 1.0, 1),
        ));

        let first = add_test_bucket_order(&router);
        let first_index = first.payment().unwrap().derivation_index;
        router.persist().unwrap();

        router.cancel_order(first.id).unwrap().unwrap();
        drop(first);
        router.persist().unwrap();
        router.tasks.close();
        timeout(Duration::from_secs(1), router.tasks.wait())
            .await
            .expect("order lifecycle should stop after cancellation");
        drop(router);
        drop(store);

        let store = Arc::new(Store::open(&store_path, Chain::Regtest).unwrap());
        let wallet =
            Arc::new(Wallet::open(wallet_settings_without_descriptors(), store.clone()).unwrap());
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));
        let restarted = TestRouter {
            router: Arc::new(Router::new(
                test_router_settings(),
                metatron,
                Some(wallet),
                TaskTracker::new(),
                CancellationToken::new(),
                PriceFeed::new(HashValue::from_sats(1), 1.0, 1),
            )),
            _wallet: None,
            _directory: None,
        };

        let second = add_test_bucket_order(&restarted);
        let second_index = second.payment().unwrap().derivation_index;

        assert_eq!(second_index, first_index + 1);
    }

    #[tokio::test]
    async fn add_order_requires_wallet_for_bucket() {
        let router = test_router_with_wallet(None);
        let target: UpstreamTarget = "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@bar:3333"
            .parse()
            .unwrap();

        assert!(matches!(
            router.add_bucket_order(target, hash_days(1.0), None, router.hash_price(), None),
            Err(RouterError::WalletRequired),
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn halt() {
        let router = test_router();
        router.wallet.as_ref().unwrap().mark_synced();

        assert!(!router.halt());
        assert!(!router.status().halt);

        router.set_halt(true);
        assert!(router.status().halt);

        let target = test_upstream_target();
        let price = router.hash_price();

        assert!(matches!(
            router.add_bucket_order(target.clone(), hash_days(1e18), None, price, None),
            Err(RouterError::Halted),
        ));

        router.set_halt(false);
        router
            .add_bucket_order(target, hash_days(1e18), None, price, None)
            .unwrap();
    }

    #[test]
    fn pace() {
        let router = test_router();
        let bucket = test_order(
            0,
            Some(hash_days(100.0)),
            OrderStatus::Active,
            &router.metatron,
        );
        let sink = test_order(1, None, OrderStatus::Active, &router.metatron);
        router
            .metatron
            .new_session(test_authorization("deadbeef", "foo"), bucket.id, addr(4444))
            .record_accepted(Difficulty::from(1.0), Difficulty::from(1.0));
        add_orders(router.as_ref(), [bucket, sink]);

        assert!(!router.pace());
        assert!(!router.status().pace);
        assert_eq!(router.next_order().unwrap().id, 0);

        router.set_pace(true);
        assert!(router.status().pace);
        assert_eq!(router.next_order().unwrap().id, 1);

        router.set_pace(false);
        assert!(!router.status().pace);
        assert_eq!(router.next_order().unwrap().id, 0);
    }

    #[test]
    fn next_order_skips_enonce_saturated_orders() {
        fn saturate(order: &Order) -> Extranonce {
            let upstream_enonce1 = Extranonce::from_bytes(&[0xde, 0xad, 0xbe, 0xef]);
            let allocator = order.allocator.get().unwrap();
            allocator.update_extranonces(Extranonces::Proxy(
                ProxyExtranonces::new(upstream_enonce1, 8, 1).unwrap(),
            ));
            let first = allocator.next_enonce1().unwrap();
            for _ in 1..256 {
                allocator.next_enonce1().unwrap();
            }
            first
        }

        let router = test_router();
        let bucket = test_order(
            0,
            Some(hash_days(100.0)),
            OrderStatus::Active,
            &router.metatron,
        );
        let full_sink = test_order(1, None, OrderStatus::Active, &router.metatron);
        let open_sink = test_order(2, None, OrderStatus::Active, &router.metatron);
        router
            .metatron
            .new_session(
                test_authorization("cafebabe", "foo"),
                open_sink.id,
                addr(4444),
            )
            .record_accepted(Difficulty::from(100.0), Difficulty::from(100.0));

        let bucket_enonce1 = saturate(&bucket);
        saturate(&full_sink);
        add_orders(
            router.as_ref(),
            [bucket.clone(), full_sink, open_sink.clone()],
        );

        assert_eq!(router.next_order().unwrap().id, open_sink.id);

        router.set_pace(true);
        assert_eq!(router.next_order().unwrap().id, open_sink.id);

        saturate(&open_sink);
        assert!(router.next_order().is_none());

        let session = router.metatron.new_session(
            test_authorization(&bucket_enonce1.to_string(), "bar"),
            bucket.id,
            addr(4444),
        );
        router
            .metatron
            .retire_session(session, bucket.allocator.get().unwrap().clone());

        assert_eq!(router.next_order().unwrap().id, bucket.id);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn capacity_enforcement() {
        let router = test_router();
        let wallet = router.wallet.as_ref().unwrap();
        wallet.mark_synced();
        let price = router.hash_price();
        router.set_capacity_work(hash_days(1e18));

        let order = router
            .add_bucket_order(test_upstream_target(), hash_days(6e17), None, price, None)
            .unwrap();
        order.force_status(OrderStatus::Active);

        assert!(matches!(
            router.add_bucket_order(test_upstream_target(), hash_days(6e17), None, price, None),
            Err(RouterError::InsufficientCapacity { .. }),
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn capacity_enforcement_exact_fit() {
        let router = test_router();
        let wallet = router.wallet.as_ref().unwrap();
        wallet.mark_synced();
        let price = router.hash_price();
        router.set_capacity_work(hash_days(1e18));

        let order = router
            .add_bucket_order(test_upstream_target(), hash_days(5e17), None, price, None)
            .unwrap();
        order.force_status(OrderStatus::Active);

        router
            .add_bucket_order(test_upstream_target(), hash_days(5e17), None, price, None)
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn capacity_ignores_pending_orders() {
        let router = test_router();
        let wallet = router.wallet.as_ref().unwrap();
        wallet.mark_synced();
        let price = router.hash_price();
        router.set_capacity_work(hash_days(1e18));

        router
            .add_bucket_order(test_upstream_target(), hash_days(6e17), None, price, None)
            .unwrap();

        router
            .add_bucket_order(test_upstream_target(), hash_days(6e17), None, price, None)
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rejected_order_does_not_burn_order_id() {
        let router = test_router();
        let wallet = router.wallet.as_ref().unwrap();
        wallet.mark_synced();
        let price = router.hash_price();
        router.set_capacity_work(hash_days(1e18));

        let order = router
            .add_bucket_order(test_upstream_target(), hash_days(6e17), None, price, None)
            .unwrap();
        order.force_status(OrderStatus::Active);

        assert!(matches!(
            router.add_bucket_order(test_upstream_target(), hash_days(6e17), None, price, None),
            Err(RouterError::InsufficientCapacity { .. }),
        ));

        let next = router
            .add_bucket_order(test_upstream_target(), hash_days(4e17), None, price, None)
            .unwrap();
        assert_eq!(next.id, order.id + 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn add_order_rate_limited() {
        let router = test_router();
        router.set_halt(true);

        for _ in 0..MAX_ORDER_CREATIONS_PER_MINUTE {
            assert!(matches!(
                router.add_bucket_order(
                    test_upstream_target(),
                    hash_days(1.0),
                    None,
                    HashPrice::from_sats(1),
                    None,
                ),
                Err(RouterError::Halted),
            ));
        }

        assert!(matches!(
            router.add_bucket_order(
                test_upstream_target(),
                hash_days(1.0),
                None,
                HashPrice::from_sats(1),
                None,
            ),
            Err(RouterError::OrderRateLimited { .. }),
        ));
    }

    #[test]
    fn set_capacity_work_updates_capacity() {
        let router = test_router();
        let wallet = router.wallet.as_ref().unwrap();
        wallet.mark_synced();

        router.set_capacity_work(hash_days(100.0));
        assert_eq!(router.capacity_work().as_f64(), 100.0);

        router.set_capacity_work(hash_days(200.0));
        assert_eq!(router.capacity_work().as_f64(), 200.0);
    }

    #[test]
    fn status_reports_used_capacity_hash_days() {
        let router = test_router();
        router.set_capacity_work(hash_days(500.0));

        let metatron = &router.metatron;
        let order = test_order(0, Some(hash_days(300.0)), OrderStatus::Active, metatron);
        add_orders(router.as_ref(), [order]);

        let status = router.status();
        assert_eq!(status.total_capacity_hash_days.as_f64(), 500.0);
        assert_eq!(status.used_capacity_hash_days.as_f64(), 300.0);
        assert_eq!(status.upstream.orders, 1);
    }

    #[test]
    fn status_deficit_and_starving_include_only_active_unfulfilled_buckets() {
        let router = test_router();
        let metatron = &router.metatron;

        let active = test_order(0, Some(hash_days(100.0)), OrderStatus::Active, metatron);
        let pending = test_order(1, Some(hash_days(200.0)), OrderStatus::Pending, metatron);
        let fulfilled = test_order(2, Some(hash_days(300.0)), OrderStatus::Active, metatron);
        set_delivered_work(metatron, &fulfilled, 300.0);
        let cancelled = test_order(3, Some(hash_days(400.0)), OrderStatus::Cancelled, metatron);
        let sink = test_order(4, None, OrderStatus::Active, metatron);

        add_orders(
            router.as_ref(),
            [active, pending, fulfilled, cancelled, sink],
        );

        let status = router.status();
        assert_eq!(status.deficit_hashrate, HashRate::from_hps(100.0));
        assert_eq!(status.starving_order_count, 1);
    }

    #[test]
    fn status_surplus_counts_only_active_unfulfilled_buckets() {
        let router = test_router();
        let metatron = &router.metatron;

        let over = test_order(0, Some(hash_days(1.0)), OrderStatus::Active, metatron);
        let session = metatron.new_session(test_authorization("deadbeef", "foo"), 0, addr(4444));
        session.record_accepted(Difficulty::from(10_000.0), Difficulty::from(10_000.0));

        let fulfilled = test_order(1, Some(hash_days(1.0)), OrderStatus::Active, metatron);
        set_delivered_work(metatron, &fulfilled, 1.0);
        let session = metatron.new_session(test_authorization("cafebabe", "bar"), 1, addr(4444));
        session.record_accepted(Difficulty::from(10_000.0), Difficulty::from(10_000.0));

        let sink = test_order(2, None, OrderStatus::Active, metatron);
        let session = metatron.new_session(test_authorization("feedface", "baz"), 2, addr(4444));
        session.record_accepted(Difficulty::from(10_000.0), Difficulty::from(10_000.0));

        add_orders(router.as_ref(), [over, fulfilled, sink]);

        let status = router.status();
        assert!(status.surplus_hashrate > HashRate::ZERO);
        assert_eq!(status.deficit_hashrate, HashRate::ZERO);
        assert_eq!(status.starving_order_count, 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn add_tap_validates_wallet_sync_halt_and_persists() {
        let without_wallet = test_router_with_wallet(None);
        assert!(matches!(
            without_wallet.add_tap(test_upstream_target(), TapKind::Bucket, None),
            Err(RouterError::WalletRequired),
        ));

        let router = test_router();
        assert!(matches!(
            router.add_tap(test_upstream_target(), TapKind::Bucket, None),
            Err(RouterError::WalletSyncing),
        ));

        let wallet = router.wallet.as_ref().unwrap();
        wallet.mark_synced();

        router.set_halt(true);
        assert!(matches!(
            router.add_tap(test_upstream_target(), TapKind::Bucket, None),
            Err(RouterError::Halted),
        ));

        router.set_halt(false);
        let tap = router
            .add_tap(test_upstream_target(), TapKind::Bucket, None)
            .unwrap();
        assert_eq!(tap.id, 0);
        assert_eq!(tap.status(), TapStatus::Active);
        assert_eq!(
            persisted_next_external_index(router.metatron.store()),
            tap.derivation_index + 1,
        );
        assert_eq!(router.metatron.store().read_taps().unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn process_taps_spawns_order_per_confirmed_utxo_at_spot_price() {
        let router = test_router();
        let wallet = router.wallet.clone().unwrap();
        wallet.mark_synced();
        router.set_hash_value(HashValue::from_sats(100));
        router.set_premium_percent(0.0);

        let tap = router
            .add_tap(
                test_upstream_target(),
                TapKind::Bucket,
                Referrer::parse("foo").unwrap(),
            )
            .unwrap();

        let tx1 =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(10_000), 1);
        let outpoint1 = OutPoint {
            txid: tx1.compute_txid(),
            vout: 0,
        };
        wallet.mark_synced();

        router.process_taps();
        assert!(router.live_orders().is_empty());

        wallet.test_confirm_tx(tx1);
        wallet.mark_synced();
        router.process_taps();

        assert_eq!(router.live_orders().len(), 1);
        let first = router.get_order(0).unwrap();
        assert_eq!(first.payment().unwrap().outpoint, Some(outpoint1));
        assert_eq!(first.payment().unwrap().tap_id, Some(tap.id));
        assert_eq!(first.referrer(), Some("foo"));
        assert_eq!(first.payment().unwrap().amount, Amount::from_sat(10_000));
        assert_eq!(
            first.target(),
            HashPrice::from_sats(100).hash_days(Amount::from_sat(10_000)),
        );
        assert_eq!(first.bucket().unwrap().hash_rate, None);
        assert!(router.audit_receipts().is_empty());

        router.set_hash_value(HashValue::from_sats(200));
        let tx2 =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(20_000), 2);
        let outpoint2 = OutPoint {
            txid: tx2.compute_txid(),
            vout: 0,
        };
        wallet.test_confirm_tx(tx2);
        wallet.mark_synced();

        router.process_taps();
        router.process_taps();

        assert_eq!(router.live_orders().len(), 2);
        let second = router.get_order(1).unwrap();
        assert_eq!(second.payment().unwrap().outpoint, Some(outpoint2));
        assert_eq!(
            second.target(),
            HashPrice::from_sats(200).hash_days(Amount::from_sat(20_000)),
        );
        assert_eq!(tap.order_ids(), vec![0, 1]);
        assert!(router.audit_receipts().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn process_taps_bypasses_halt_and_capacity_and_skips_dust() {
        let router = test_router();
        let wallet = router.wallet.clone().unwrap();
        wallet.mark_synced();
        router.set_hash_value(HashValue::from_sats(100));
        router.set_premium_percent(0.0);

        let tap = router
            .add_tap(test_upstream_target(), TapKind::Bucket, None)
            .unwrap();

        router.set_halt(true);
        router.set_capacity_work(HashDays::new(0.0).unwrap());

        let dust_amount = wallet.dust_limit() - Amount::from_sat(1);
        let dust_tx = wallet.test_receive_unconfirmed_with_salt(&tap.address, dust_amount, 1);
        wallet.test_confirm_tx(dust_tx);
        wallet.mark_synced();

        router.process_taps();
        assert!(router.live_orders().is_empty());
        assert!(router.audit_receipts().is_empty());

        let tx =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(5_000), 2);
        wallet.test_confirm_tx(tx);
        wallet.mark_synced();

        router.process_taps();
        assert_eq!(router.live_orders().len(), 1);
        assert_eq!(
            router.get_order(0).unwrap().payment().unwrap().amount,
            Amount::from_sat(5_000)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancelled_tap_spawns_flagged_cancelled_order_and_refunds_single_outpoint() {
        let router = test_router();
        let wallet = router.wallet.clone().unwrap();
        wallet.mark_synced();
        router.set_hash_value(HashValue::from_sats(100));
        router.set_premium_percent(0.0);

        let tap = router
            .add_tap(
                test_upstream_target(),
                TapKind::Bucket,
                Referrer::parse("foo").unwrap(),
            )
            .unwrap();

        let tx1 =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(5_000), 1);
        wallet.test_confirm_tx(tx1);
        wallet.mark_synced();
        router.process_taps();

        assert!(router.cancel_tap(tap.id).unwrap().is_some());
        assert_eq!(tap.status(), TapStatus::Cancelled);

        let first = router.get_order(0).unwrap();
        assert_ne!(first.status(), OrderStatus::Cancelled);

        let tx2 =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(8_000), 2);
        let outpoint2 = OutPoint {
            txid: tx2.compute_txid(),
            vout: 0,
        };
        wallet.test_confirm_tx(tx2);
        wallet.mark_synced();
        router.process_taps();

        let second = router.get_order(1).unwrap();
        assert_eq!(second.status(), OrderStatus::Cancelled);
        assert!(second.is_flagged());
        assert_eq!(second.referrer(), Some("foo"));
        assert_eq!(second.payment().unwrap().outpoint, Some(outpoint2));

        let destination = wallet.test_reveal_address().address;
        let refund = router
            .build_refund(
                second.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination),
            )
            .unwrap();
        assert_eq!(refund.outpoints, vec![outpoint2]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tap_and_orders_survive_restart_without_duplicate_spawn() {
        let directory = tempfile::tempdir().unwrap();
        let store_path = directory.path().join("test.redb");
        let store = Arc::new(Store::open(&store_path, Chain::Regtest).unwrap());
        let wallet = Arc::new(
            Wallet::open(
                wallet_settings_with_descriptors(directory.path()),
                store.clone(),
            )
            .unwrap(),
        );
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));
        let router = Arc::new(Router::new(
            test_settings(directory.path()),
            metatron,
            Some(wallet.clone()),
            TaskTracker::new(),
            CancellationToken::new(),
            PriceFeed::new(HashValue::from_sats(100), 1.0, 1),
        ));

        wallet.mark_synced();
        let tap = router
            .add_tap(
                test_upstream_target(),
                TapKind::Bucket,
                Referrer::parse("foo").unwrap(),
            )
            .unwrap();
        let tap_address = tap.address.clone();

        let tx1 =
            wallet.test_receive_unconfirmed_with_salt(&tap_address, Amount::from_sat(5_000), 1);
        wallet.test_confirm_tx(tx1);
        wallet.mark_synced();
        router.process_taps();
        assert_eq!(router.live_orders().len(), 1);

        router.persist().unwrap();
        router.cancel.cancel();
        router.tasks.close();
        timeout(Duration::from_secs(1), router.tasks.wait())
            .await
            .unwrap();
        drop(router);
        drop(wallet);
        drop(store);

        let store = Arc::new(Store::open(&store_path, Chain::Regtest).unwrap());
        let wallet =
            Arc::new(Wallet::open(wallet_settings_without_descriptors(), store.clone()).unwrap());
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));
        let restarted = Arc::new(Router::new(
            test_router_settings(),
            metatron,
            Some(wallet.clone()),
            TaskTracker::new(),
            CancellationToken::new(),
            PriceFeed::new(HashValue::from_sats(100), 1.0, 1),
        ));

        restarted.restore(&[]).unwrap();
        wallet.mark_synced();
        restarted.process_taps();

        assert_eq!(restarted.live_orders().len(), 1);
        assert_eq!(restarted.get_tap(0).unwrap().referrer(), Some("foo"));
        assert_eq!(restarted.get_order(0).unwrap().referrer(), Some("foo"));
        assert_eq!(restarted.get_tap(0).unwrap().order_ids(), vec![0]);

        let tx2 =
            wallet.test_receive_unconfirmed_with_salt(&tap_address, Amount::from_sat(6_000), 2);
        wallet.test_confirm_tx(tx2);
        wallet.mark_synced();
        restarted.process_taps();

        assert_eq!(restarted.live_orders().len(), 2);
        assert_eq!(restarted.get_order(1).unwrap().referrer(), Some("foo"));
        assert_eq!(restarted.get_tap(0).unwrap().order_ids(), vec![0, 1]);

        restarted.cancel.cancel();
        restarted.tasks.close();
        timeout(Duration::from_secs(1), restarted.tasks.wait())
            .await
            .unwrap();
    }

    #[test]
    fn flag_orders_flags_reorged_tap_order_despite_sibling_utxo() {
        let router = test_router();
        let wallet = router.wallet.clone().unwrap();
        wallet.mark_synced();

        let tap = router
            .add_tap(test_upstream_target(), TapKind::Bucket, None)
            .unwrap();
        let confirmed_tx =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(10_000), 1);
        let confirmed_outpoint = OutPoint {
            txid: confirmed_tx.compute_txid(),
            vout: 0,
        };
        wallet.test_confirm_tx(confirmed_tx);
        wallet.mark_synced();

        let missing_outpoint = OutPoint {
            txid: Txid::from_byte_array([9; 32]),
            vout: 0,
        };

        let intact = test_order_with_payment(
            0,
            Payment {
                address: tap.address.clone(),
                derivation_index: tap.derivation_index,
                amount: Amount::from_sat(10_000),
                created_at_height: 1,
                outpoint: Some(confirmed_outpoint),
                tap_id: Some(tap.id),
            },
            OrderStatus::Active,
            &router.metatron,
        );

        let vanished = test_order_with_payment(
            1,
            Payment {
                address: tap.address.clone(),
                derivation_index: tap.derivation_index,
                amount: Amount::from_sat(5_000),
                created_at_height: 1,
                outpoint: Some(missing_outpoint),
                tap_id: Some(tap.id),
            },
            OrderStatus::Active,
            &router.metatron,
        );

        add_orders(router.as_ref(), [intact.clone(), vanished.clone()]);

        router.flag_orders();

        assert!(!intact.is_flagged());
        assert!(vanished.is_flagged());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sink_tap_spawns_atomic_orders_rolls_over_and_refunds_unworked_utxos() {
        let router = test_router();
        let wallet = router.wallet.clone().unwrap();
        wallet.mark_synced();
        router.set_hash_value(HashValue::from_sats(1_000));
        router.set_premium_percent(0.0);
        router.set_difficulty_multiplier(2.0);
        router.set_height(100);

        let tap = router
            .add_tap(
                test_upstream_target(),
                TapKind::Sink,
                Referrer::parse("foo").unwrap(),
            )
            .unwrap();
        assert_eq!(tap.kind, TapKind::Sink);

        let tx1 =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(100_000), 1);
        let outpoint1 = OutPoint {
            txid: tx1.compute_txid(),
            vout: 0,
        };
        wallet.test_confirm_tx(tx1);
        wallet.mark_synced();
        router.process_taps();

        assert_eq!(router.live_orders().len(), 1);
        let first = router.get_order(0).unwrap();
        assert!(first.is_sink());
        assert!(first.is_funded_sink());
        assert!(!first.is_static_sink());
        assert_eq!(first.referrer(), Some("foo"));
        assert_eq!(first.end_height(), Some(2016));
        assert_eq!(first.hash_price(), Some(HashPrice::from_sats(1_000)));
        assert_eq!(first.sink().unwrap().outpoint, outpoint1);
        assert_eq!(first.parent_order_id(), None);
        assert_eq!(router.status().used_capacity_hash_days.as_f64(), 0.0);

        router.set_hash_value(HashValue::from_sats(2_000));
        let tx2 =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(100_000), 2);
        let outpoint2 = OutPoint {
            txid: tx2.compute_txid(),
            vout: 0,
        };
        wallet.test_confirm_tx(tx2);
        wallet.mark_synced();
        router.process_taps();

        assert_eq!(router.live_orders().len(), 2);
        let second = router.get_order(1).unwrap();
        assert_eq!(second.hash_price(), Some(HashPrice::from_sats(2_000)));
        assert_eq!(second.sink().unwrap().outpoint, outpoint2);
        assert_eq!(second.parent_order_id(), None);
        assert_eq!(second.referrer(), Some("foo"));
        assert_eq!(tap.order_ids(), vec![0, 1]);

        let tx_unworked =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(25_000), 4);
        wallet.test_confirm_tx(tx_unworked);
        wallet.mark_synced();
        router.process_taps();
        let unworked = router.get_order(2).unwrap();

        set_delivered_work(&router.metatron, &first, 50.0 * PETA);
        set_delivered_work(&router.metatron, &second, 50.0 * PETA);

        let destination = wallet.test_reveal_address().address;
        assert!(matches!(
            router.build_refund(
                first.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination.clone()),
            ),
            Err(RouterError::OrderNotTerminal { id: 0 }),
        ));
        assert!(matches!(
            router.build_refund(
                unworked.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination.clone()),
            ),
            Err(RouterError::OrderNotTerminal { id: 2 }),
        ));

        router.set_height(2015);
        router.rollover_sinks();
        assert_eq!(router.live_orders().len(), 3);

        let session_cancel = CancellationToken::new();
        let session = router.metatron.new_session(
            test_authorization("deadbeef", "foo"),
            first.id,
            addr(4444),
        );
        first.add_session(session, session_cancel.clone());

        router.set_hash_value(HashValue::from_sats(0));
        router.set_height(2016);
        router.rollover_sinks();
        assert!(!first.status().is_terminal());
        assert!(!session_cancel.is_cancelled());
        assert_eq!(second.status(), OrderStatus::Fulfilled);
        assert!(!second.is_flagged());
        assert_eq!(router.live_orders().len(), 3);

        router.set_hash_value(HashValue::from_sats(4_000));
        router.rollover_sinks();

        assert_eq!(first.status(), OrderStatus::Fulfilled);
        assert!(!first.is_flagged());
        assert_eq!(first.referrer(), Some("foo"));
        assert!(session_cancel.is_cancelled());
        assert_eq!(unworked.status(), OrderStatus::Fulfilled);
        assert!(!unworked.is_flagged());
        let rolled = router.get_order(3).unwrap();
        assert!(rolled.is_funded_sink());
        assert_eq!(rolled.referrer(), Some("foo"));
        assert_eq!(rolled.parent_order_id(), Some(0));
        assert_eq!(rolled.end_height(), Some(4032));
        assert_eq!(rolled.payment_amount(), Some(Amount::from_sat(50_000)));
        assert_eq!(rolled.sink().unwrap().outpoint, outpoint1);
        assert_eq!(rolled.hash_price(), Some(HashPrice::from_sats(4_000)));
        assert_eq!(
            rolled.target(),
            HashPrice::from_sats(4_000).hash_days(Amount::from_sat(50_000)),
        );
        assert_eq!(tap.order_ids(), vec![0, 1, 2, 3, 4]);

        assert!(matches!(
            router.build_refund(
                unworked.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination.clone()),
            ),
            Err(RouterError::OrderFulfilled { id: 2 }),
        ));

        router.persist().unwrap();
        router.retire_orders();
        assert!(router.get_order(unworked.id).is_none());
        assert!(matches!(
            router.build_refund(
                unworked.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination.clone()),
            ),
            Err(RouterError::OrderFulfilled { id: 2 }),
        ));

        assert!(matches!(
            router.build_refund(
                rolled.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination.clone()),
            ),
            Err(RouterError::OrderNotTerminal { id: 3 }),
        ));

        assert!(router.cancel_tap(tap.id).unwrap().is_some());

        router.set_height(4032);
        router.rollover_sinks();
        assert_eq!(rolled.status(), OrderStatus::Cancelled);
        assert!(rolled.is_flagged());
        assert!(router.get_order(5).is_none());

        assert!(matches!(
            router.build_refund(
                rolled.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination.clone()),
            ),
            Err(RouterError::ManualRefundRequired {
                id: 3,
                remaining_amount,
            }) if remaining_amount == Amount::from_sat(50_000),
        ));

        let tx3 =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(10_000), 3);
        let outpoint3 = OutPoint {
            txid: tx3.compute_txid(),
            vout: 0,
        };
        wallet.test_confirm_tx(tx3);
        wallet.mark_synced();
        router.process_taps();

        let late = router.get_order(5).unwrap();
        assert_eq!(late.status(), OrderStatus::Cancelled);
        assert!(late.is_flagged());
        assert_eq!(late.referrer(), Some("foo"));

        let refund = router
            .build_refund(
                late.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination.clone()),
            )
            .unwrap();
        assert_eq!(refund.outpoints, vec![outpoint3]);

        assert!(late.set_cleared());
        assert!(rolled.set_cleared());
        router.persist().unwrap();
        router.retire_orders();
        assert!(router.get_order(late.id).is_none());
        assert!(router.get_order(rolled.id).is_none());

        let cold_refund = router
            .build_refund(
                late.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination.clone()),
            )
            .unwrap();
        assert_eq!(cold_refund.outpoints, vec![outpoint3]);

        assert!(matches!(
            router.build_refund(
                rolled.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination.clone()),
            ),
            Err(RouterError::ManualRefundRequired {
                id: 3,
                remaining_amount,
            }) if remaining_amount == Amount::from_sat(50_000),
        ));

        let mut cold_partial = router.cold_order(first.id).unwrap();
        cold_partial.status = OrderStatus::Cancelled;
        cold_partial.review = Review::Cleared;
        router.book.add_cold(99, cold_partial);
        assert!(matches!(
            router.build_refund(
                99,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination),
            ),
            Err(RouterError::ManualRefundRequired {
                id: 99,
                remaining_amount,
            }) if remaining_amount == Amount::from_sat(50_000),
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sink_rollover_skips_flagged_order_and_blocks_double_refund_on_rolled_parent() {
        let router = test_router();
        let wallet = router.wallet.clone().unwrap();
        wallet.mark_synced();
        router.set_hash_value(HashValue::from_sats(1_000));
        router.set_premium_percent(0.0);
        router.set_height(100);

        let tap = router
            .add_tap(test_upstream_target(), TapKind::Sink, None)
            .unwrap();
        let tx =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(50_000), 1);
        wallet.test_confirm_tx(tx);
        wallet.mark_synced();
        router.process_taps();

        let order = router.get_order(0).unwrap();
        order.force_status(OrderStatus::Active);
        assert!(order.set_flagged());

        router.set_height(2016);
        router.rollover_sinks();
        assert_eq!(order.status(), OrderStatus::Active);
        assert!(router.get_order(1).is_none());

        assert!(order.set_cleared());
        router.rollover_sinks();
        assert_eq!(order.status(), OrderStatus::Fulfilled);
        assert!(order.is_cleared());
        assert!(router.get_order(1).is_some());

        let destination = wallet.test_reveal_address().address;
        assert!(matches!(
            router.build_refund(
                order.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination.clone()),
            ),
            Err(RouterError::OrderFulfilled { id: 0 }),
        ));

        router.persist().unwrap();
        router.retire_orders();
        assert!(router.get_order(order.id).is_none());
        assert!(matches!(
            router.build_refund(
                order.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination),
            ),
            Err(RouterError::OrderFulfilled { id: 0 }),
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sink_rollover_cancelled_tap_on_unworked_deposit_allows_auto_refund() {
        let router = test_router();
        let wallet = router.wallet.clone().unwrap();
        wallet.mark_synced();
        router.set_hash_value(HashValue::from_sats(1_000));
        router.set_premium_percent(0.0);
        router.set_height(100);

        let tap = router
            .add_tap(test_upstream_target(), TapKind::Sink, None)
            .unwrap();
        let tx =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(50_000), 1);
        let outpoint = OutPoint {
            txid: tx.compute_txid(),
            vout: 0,
        };
        wallet.test_confirm_tx(tx);
        wallet.mark_synced();
        router.process_taps();

        assert!(router.cancel_tap(tap.id).unwrap().is_some());

        router.set_height(2016);
        router.rollover_sinks();

        let order = router.get_order(0).unwrap();
        assert_eq!(order.status(), OrderStatus::Cancelled);
        assert!(order.is_flagged());
        assert!(router.get_order(1).is_none());

        let destination = wallet.test_reveal_address().address;
        let refund = router
            .build_refund(
                order.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination),
            )
            .unwrap();
        assert_eq!(refund.outpoints, vec![outpoint]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sink_rollover_missing_tap_cancels_unspent_and_fulfills_completed() {
        let router = test_router();
        let wallet = router.wallet.clone().unwrap();
        wallet.mark_synced();
        router.set_height(2016);

        let funded = wallet.test_reveal_address();
        let tx =
            wallet.test_receive_unconfirmed_with_salt(&funded.address, Amount::from_sat(50_000), 1);
        let outpoint = OutPoint {
            txid: tx.compute_txid(),
            vout: 0,
        };
        wallet.test_confirm_tx(tx);
        wallet.mark_synced();

        let unspent = Order::new(
            0,
            test_upstream_target(),
            OrderTerms::FundedSink(SinkTerms {
                tap_id: 99,
                address: funded.address.clone(),
                derivation_index: funded.index,
                amount: Amount::from_sat(50_000),
                target: hash_days(50.0 * PETA),
                created_at_height: 100,
                end_height: 2016,
                outpoint,
                parent_order_id: None,
            }),
            None,
            router.cancel.child_token(),
            router.metatron.clone(),
        );
        unspent.force_status(OrderStatus::Active);

        let completed = Order::new(
            1,
            test_upstream_target(),
            OrderTerms::FundedSink(SinkTerms {
                tap_id: 99,
                address: funded.address,
                derivation_index: funded.index,
                amount: Amount::from_sat(50_000),
                target: hash_days(50.0 * PETA),
                created_at_height: 100,
                end_height: 2016,
                outpoint,
                parent_order_id: None,
            }),
            None,
            router.cancel.child_token(),
            router.metatron.clone(),
        );
        completed.force_status(OrderStatus::Active);
        set_delivered_work(&router.metatron, &completed, 50.0 * PETA);

        add_orders(router.as_ref(), [unspent.clone(), completed.clone()]);

        router.rollover_sinks();

        assert_eq!(unspent.status(), OrderStatus::Cancelled);
        assert!(unspent.is_flagged());
        assert_eq!(completed.status(), OrderStatus::Fulfilled);
        assert!(!completed.is_flagged());

        let destination = wallet.test_reveal_address().address;
        let refund = router
            .build_refund(
                unspent.id,
                Some(FeeRate::from_sat_per_vb(1).unwrap()),
                Some(destination),
            )
            .unwrap();
        assert_eq!(refund.outpoints, vec![outpoint]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sink_multi_epoch_rollover_chain_preserves_outpoint_and_parent_links() {
        let router = test_router();
        let wallet = router.wallet.clone().unwrap();
        wallet.mark_synced();
        router.set_hash_value(HashValue::from_sats(1_000));
        router.set_premium_percent(0.0);
        router.set_height(100);

        let tap = router
            .add_tap(test_upstream_target(), TapKind::Sink, None)
            .unwrap();
        let tx =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(100_000), 1);
        let outpoint = OutPoint {
            txid: tx.compute_txid(),
            vout: 0,
        };
        wallet.test_confirm_tx(tx);
        wallet.mark_synced();
        router.process_taps();

        let order0 = router.get_order(0).unwrap();
        set_delivered_work(&router.metatron, &order0, 50.0 * PETA);

        router.set_hash_value(HashValue::from_sats(2_000));
        router.set_height(2016);
        router.rollover_sinks();

        let order1 = router.get_order(1).unwrap();
        assert_eq!(order0.status(), OrderStatus::Fulfilled);
        assert_eq!(
            order0.remaining_amount(order0.lifecycle(), order0.delivered_work()),
            Some(Amount::ZERO),
        );
        assert_eq!(order1.parent_order_id(), Some(0));
        assert_eq!(order1.sink().unwrap().outpoint, outpoint);
        assert_eq!(order1.payment_amount(), Some(Amount::from_sat(50_000)));
        assert_eq!(order1.end_height(), Some(4032));

        set_delivered_work(&router.metatron, &order1, 12.5 * PETA);

        router.set_hash_value(HashValue::from_sats(5_000));
        router.set_height(4032);
        router.rollover_sinks();

        let order2 = router.get_order(2).unwrap();
        assert_eq!(order1.status(), OrderStatus::Fulfilled);
        assert_eq!(
            order1.remaining_amount(order1.lifecycle(), order1.delivered_work()),
            Some(Amount::ZERO),
        );
        assert_eq!(order2.parent_order_id(), Some(1));
        assert_eq!(order2.sink().unwrap().outpoint, outpoint);
        assert_eq!(order2.payment_amount(), Some(Amount::from_sat(25_000)));
        assert_eq!(order2.end_height(), Some(6048));
        assert_eq!(tap.order_ids(), vec![0, 1, 2]);
        assert_eq!(tap.order_count(), 3);
    }

    #[test]
    fn cancel_order_returns_conflict_while_rolling_over() {
        let router = test_router();
        let order = test_order(
            0,
            Some(hash_days(100.0)),
            OrderStatus::Active,
            &router.metatron,
        );
        add_orders(router.as_ref(), [order.clone()]);

        let guard = order.begin_rollover().unwrap();
        assert!(matches!(
            router.cancel_order(order.id),
            Err(RouterError::OrderRollingOver { id: 0 }),
        ));
        drop(guard);

        assert!(router.cancel_order(order.id).unwrap().is_some());
        assert_eq!(order.status(), OrderStatus::Cancelled);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn execute_funded_sink_waits_for_wallet_sync_and_activates_rolled_over_order() {
        let router = test_router();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let upstream_target: UpstreamTarget =
            format!("tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@{endpoint}")
                .parse()
                .unwrap();

        let rolled = Order::new(
            0,
            upstream_target,
            OrderTerms::FundedSink(SinkTerms {
                tap_id: 0,
                address: test_address(),
                derivation_index: 0,
                amount: Amount::from_sat(10_000),
                target: hash_days(100.0),
                created_at_height: 2016,
                end_height: 4032,
                outpoint: OutPoint {
                    txid: Txid::from_byte_array([1; 32]),
                    vout: 0,
                },
                parent_order_id: Some(0),
            }),
            None,
            router.cancel.child_token(),
            router.metatron.clone(),
        );
        add_orders(router.as_ref(), [rolled.clone()]);

        let order_clone = rolled.clone();
        let router_clone = router.router.clone();
        let handle = tokio::spawn(async move {
            router_clone.execute_order(&order_clone).await.unwrap();
        });

        assert!(
            timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );

        router.wallet.as_ref().unwrap().mark_synced();

        let (_stream, _) = timeout(Duration::from_secs(1), listener.accept())
            .await
            .unwrap()
            .unwrap();

        router.cancel.cancel();
        timeout(Duration::from_secs(1), handle)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restore_preserves_funded_sink_and_rolls_over_if_past_adjustment() {
        let directory = tempfile::tempdir().unwrap();
        let store_path = directory.path().join("test.redb");
        let store = Arc::new(Store::open(&store_path, Chain::Regtest).unwrap());
        let wallet = Arc::new(
            Wallet::open(
                wallet_settings_with_descriptors(directory.path()),
                store.clone(),
            )
            .unwrap(),
        );
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));
        let router = Arc::new(Router::new(
            test_settings(directory.path()),
            metatron,
            Some(wallet.clone()),
            TaskTracker::new(),
            CancellationToken::new(),
            PriceFeed::new(HashValue::from_sats(1_000), 1.0, 100),
        ));
        router.set_premium_percent(0.0);

        wallet.mark_synced();
        let tap = router
            .add_tap(
                test_upstream_target(),
                TapKind::Sink,
                Referrer::parse("foo").unwrap(),
            )
            .unwrap();
        let tx =
            wallet.test_receive_unconfirmed_with_salt(&tap.address, Amount::from_sat(50_000), 1);
        wallet.test_confirm_tx(tx);
        wallet.mark_synced();
        router.process_taps();
        router.persist().unwrap();

        router.cancel.cancel();
        router.tasks.close();
        timeout(Duration::from_secs(1), router.tasks.wait())
            .await
            .unwrap();
        drop(router);
        drop(wallet);
        drop(store);

        let store = Arc::new(Store::open(&store_path, Chain::Regtest).unwrap());
        let wallet =
            Arc::new(Wallet::open(wallet_settings_without_descriptors(), store.clone()).unwrap());
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));
        let restarted = Arc::new(Router::new(
            test_router_settings(),
            metatron,
            Some(wallet.clone()),
            TaskTracker::new(),
            CancellationToken::new(),
            PriceFeed::new(HashValue::from_sats(1_000), 1.0, 200),
        ));

        restarted.restore(&[]).unwrap();
        let kept = restarted.get_order(0).unwrap();
        assert!(!kept.status().is_terminal());
        assert_eq!(kept.end_height(), Some(2016));
        assert_eq!(kept.referrer(), Some("foo"));
        assert_eq!(restarted.get_tap(0).unwrap().referrer(), Some("foo"));
        drop(kept);

        restarted.cancel.cancel();
        restarted.tasks.close();
        timeout(Duration::from_secs(1), restarted.tasks.wait())
            .await
            .unwrap();
        drop(restarted);
        drop(wallet);
        drop(store);

        let store = Arc::new(Store::open(&store_path, Chain::Regtest).unwrap());
        let wallet =
            Arc::new(Wallet::open(wallet_settings_without_descriptors(), store.clone()).unwrap());
        let metatron = Arc::new(Metatron::test_with_store(store.clone()));
        let after_adjustment = Arc::new(Router::new(
            test_router_settings(),
            metatron,
            Some(wallet),
            TaskTracker::new(),
            CancellationToken::new(),
            PriceFeed::new(HashValue::from_sats(2_000), 1.0, 2016),
        ));
        after_adjustment.set_premium_percent(0.0);

        after_adjustment.restore(&[]).unwrap();
        assert_eq!(
            after_adjustment.get_order(0).unwrap().status(),
            OrderStatus::Fulfilled
        );
        assert_eq!(
            after_adjustment.get_order(0).unwrap().referrer(),
            Some("foo")
        );
        let rolled = after_adjustment.get_order(1).unwrap();
        assert_eq!(rolled.parent_order_id(), Some(0));
        assert_eq!(rolled.end_height(), Some(4032));
        assert_eq!(rolled.payment_amount(), Some(Amount::from_sat(50_000)));
        assert_eq!(rolled.hash_price(), Some(HashPrice::from_sats(2_000)));
        assert_eq!(rolled.referrer(), Some("foo"));

        after_adjustment.cancel.cancel();
        after_adjustment.tasks.close();
        timeout(Duration::from_secs(1), after_adjustment.tasks.wait())
            .await
            .unwrap();
    }
}
