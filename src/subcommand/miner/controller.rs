use {super::*, bitcoin::TxMerkleNode};

pub(crate) enum Backend {
    Stratum(stratum::client::Client),
    Sv2 {
        endpoint: String,
        transport: sv2::client::Transport,
        timeout: Duration,
    },
}

enum Session {
    Stratum {
        client: stratum::client::Client,
        events: stratum::client::EventReceiver,
        enonce1: Extranonce,
        version_mask: Option<Version>,
    },
    Sv2 {
        client: sv2::client::Client,
        events: sv2::client::EventReceiver,
        tracker: Box<sv2::client::ChannelTracker>,
        server_flags: sv2::ServerFlags,
    },
}

enum SessionEvent {
    Work(Work),
    Target(Target),
    ExtranoncePrefix(Vec<u8>),
    Reconnect,
    Shutdown,
}

impl Session {
    async fn disconnect(&self) {
        match self {
            Self::Stratum { client, .. } => client.disconnect().await,
            Self::Sv2 { client, .. } => client.disconnect().await,
        }
    }

    async fn next_event(&mut self, disable_version_rolling: bool) -> SessionEvent {
        loop {
            match self {
                Self::Stratum {
                    events,
                    enonce1,
                    version_mask,
                    ..
                } => match events.recv().await {
                    Ok(stratum::client::Event::Notify(notify)) => {
                        return SessionEvent::Work(Work {
                            job_id: notify.job_id,
                            prev_blockhash: notify.prevhash.into(),
                            version: notify.version,
                            ntime: notify.ntime.into(),
                            nbits: notify.nbits.into(),
                            version_mask: *version_mask,
                            merkle: MerkleSource::Stratum {
                                coinb1: notify.coinb1,
                                coinb2: notify.coinb2,
                                enonce1: enonce1.clone(),
                                merkle_branches: notify.merkle_branches,
                            },
                        });
                    }
                    Ok(stratum::client::Event::SetDifficulty(diff)) => {
                        return SessionEvent::Target(diff.to_target());
                    }
                    Ok(stratum::client::Event::Reconnect(_)) => {
                        info!("Received client.reconnect from server");
                        return SessionEvent::Reconnect;
                    }
                    Ok(stratum::client::Event::Disconnected) => {
                        info!("Disconnected from stratum server");
                        return SessionEvent::Reconnect;
                    }
                    Err(stratum::client::ClientError::EventsLagged { count }) => {
                        warn!("Event loop lagged, missed {count} messages");
                    }
                    Err(stratum::client::ClientError::EventChannelClosed) => {
                        info!("Client event channel closed, shutting down");
                        return SessionEvent::Shutdown;
                    }
                    Err(err) => warn!("Unexpected event error: {err}"),
                },
                Self::Sv2 {
                    events,
                    tracker,
                    server_flags,
                    ..
                } => match events.recv().await {
                    Some(event) => match tracker.apply(event) {
                        Some(sv2::client::ChannelUpdate::NewJob(active)) => {
                            return SessionEvent::Work(Work::from_sv2(
                                active,
                                tracker,
                                *server_flags,
                                disable_version_rolling,
                            ));
                        }
                        Some(sv2::client::ChannelUpdate::TargetChanged(target)) => {
                            return SessionEvent::Target(target);
                        }
                        Some(sv2::client::ChannelUpdate::ExtranoncePrefixChanged(prefix)) => {
                            return SessionEvent::ExtranoncePrefix(prefix);
                        }
                        Some(sv2::client::ChannelUpdate::Reconnect(reconnect)) => {
                            info!(
                                "Received SV2 Reconnect from server ({}:{})",
                                reconnect.new_host, reconnect.new_port
                            );
                            return SessionEvent::Reconnect;
                        }
                        Some(sv2::client::ChannelUpdate::Closed(close)) => {
                            info!(
                                "SV2 channel {} closed: {}",
                                close.channel_id, close.reason_code
                            );
                            return SessionEvent::Reconnect;
                        }
                        Some(sv2::client::ChannelUpdate::Disconnected) => {
                            info!("Disconnected from SV2 server");
                            return SessionEvent::Reconnect;
                        }
                        None => {}
                    },
                    None => {
                        info!("Disconnected from SV2 server");
                        return SessionEvent::Reconnect;
                    }
                },
            }
        }
    }

    async fn submit_share(&self, found: &FoundShare) -> ShareSubmission {
        match self {
            Self::Stratum { client, .. } => {
                match client
                    .submit(
                        found.job_id,
                        found.enonce2.clone(),
                        found.header.time.into(),
                        found.header.nonce.into(),
                        found.version_bits,
                    )
                    .await
                {
                    Err(err) => {
                        warn!("Failed to submit share for job {}: {err}", found.job_id);
                        ShareSubmission::Rejected
                    }
                    Ok(_) => {
                        info!("Share for job {} submitted successfully", found.job_id);
                        ShareSubmission::Accepted
                    }
                }
            }
            Self::Sv2 {
                client, tracker, ..
            } => {
                let result = client
                    .submit_shares_extended(sv2::client::SubmitExtended {
                        channel_id: tracker.channel_id(),
                        job_id: u64::from(found.job_id) as u32,
                        nonce: found.header.nonce,
                        ntime: found.header.time,
                        version: found.header.version.to_consensus() as u32,
                        extranonce: found.enonce2.as_bytes().to_vec(),
                    })
                    .await;
                match result {
                    Err(err) => {
                        warn!("Failed to submit SV2 share for job {}: {err}", found.job_id);
                        ShareSubmission::Rejected
                    }
                    Ok(_) => {
                        info!("SV2 share for job {} submitted successfully", found.job_id);
                        ShareSubmission::Accepted
                    }
                }
            }
        }
    }
}

#[derive(Clone)]
enum MerkleSource {
    Stratum {
        coinb1: String,
        coinb2: String,
        enonce1: Extranonce,
        merkle_branches: Vec<MerkleNode>,
    },
    Sv2 {
        coinbase_tx_prefix: Vec<u8>,
        extranonce_prefix: Vec<u8>,
        coinbase_tx_suffix: Vec<u8>,
        merkle_path: Vec<sv2::U256>,
    },
}

#[derive(Clone)]
struct Work {
    job_id: JobId,
    prev_blockhash: BlockHash,
    version: Version,
    ntime: u32,
    nbits: CompactTarget,
    version_mask: Option<Version>,
    merkle: MerkleSource,
}

impl Work {
    fn from_sv2(
        active: sv2::client::ActiveJob,
        tracker: &sv2::client::ChannelTracker,
        server_flags: sv2::ServerFlags,
        disable_version_rolling: bool,
    ) -> Self {
        let rolling_permitted = !disable_version_rolling
            && !server_flags.contains(sv2::ServerFlags::REQUIRES_FIXED_VERSION)
            && active.job.version_rolling_allowed;
        let version_mask =
            rolling_permitted.then_some(Version::from(sv2::BIP323_VERSION_MASK as i32));

        Self {
            job_id: JobId::from(u64::from(active.job.job_id)),
            prev_blockhash: active.prevhash.prev_hash.to_block_hash(),
            version: Version::from(active.job.version as i32),
            ntime: active.ntime,
            nbits: CompactTarget::from_consensus(active.prevhash.nbits),
            version_mask,
            merkle: MerkleSource::Sv2 {
                coinbase_tx_prefix: active.job.coinbase_tx_prefix,
                extranonce_prefix: tracker.extranonce_prefix().to_vec(),
                coinbase_tx_suffix: active.job.coinbase_tx_suffix,
                merkle_path: active.job.merkle_path,
            },
        }
    }

    fn enonce1(&self) -> Extranonce {
        match &self.merkle {
            MerkleSource::Stratum { enonce1, .. } => enonce1.clone(),
            MerkleSource::Sv2 {
                extranonce_prefix, ..
            } => Extranonce::from_bytes(extranonce_prefix),
        }
    }
}

struct FoundShare {
    job_id: JobId,
    header: Header,
    enonce1: Extranonce,
    enonce2: Extranonce,
    version_bits: Option<Version>,
}

enum ShareSubmission {
    Accepted,
    Rejected,
}

enum Action {
    Shutdown,
    Reconnect,
}

pub(crate) struct Controller {
    backend: Backend,
    cpu_cores: usize,
    disable_version_rolling: bool,
    enonce2: Arc<Mutex<Extranonce>>,
    hasher_cancel: Option<CancellationToken>,
    hashers: TaskTracker,
    hasher_handles: Vec<JoinHandle<()>>,
    metrics: Arc<Metrics>,
    work_tx: watch::Sender<Option<(Work, CancellationToken)>>,
    work_rx: watch::Receiver<Option<(Work, CancellationToken)>>,
    mode: Mode,
    pool_target: Arc<Mutex<Target>>,
    cancel: CancellationToken,
    share_tx: mpsc::Sender<FoundShare>,
    share_rx: mpsc::Receiver<FoundShare>,
    shares: Vec<Share>,
    throttle: f64,
    nominal_hash_rate: f32,
    username: Username,
}

impl Controller {
    pub(crate) async fn run(
        backend: Backend,
        username: Username,
        cpu_cores: usize,
        throttle: Option<HashRate>,
        mode: Mode,
        disable_version_rolling: bool,
        cancel_token: CancellationToken,
    ) -> Result<Vec<Share>> {
        let (share_tx, share_rx) = mpsc::channel(256);
        let (work_tx, work_rx) = watch::channel(None);

        let nominal_hash_rate = throttle
            .map(|hash_rate| (hash_rate.as_hps() as f32).clamp(1.0, f32::MAX))
            .unwrap_or(1.0);

        let throttle = throttle
            .map(|hash_rate| hash_rate.as_hps() / cpu_cores as f64)
            .unwrap_or(f64::MAX);

        let mut controller = Self {
            backend,
            cpu_cores,
            disable_version_rolling,
            enonce2: Arc::new(Mutex::new(Extranonce::zeros(0))),
            hasher_cancel: None,
            hashers: TaskTracker::new(),
            hasher_handles: Vec::new(),
            metrics: Arc::new(Metrics::new()),
            work_rx,
            work_tx,
            mode,
            pool_target: Arc::new(Mutex::new(Difficulty::default().to_target())),
            cancel: cancel_token.clone(),
            share_rx,
            share_tx,
            shares: Vec::new(),
            throttle,
            nominal_hash_rate,
            username,
        };

        let mut session = controller.connect().await?;

        info!("Controller initialized with {} CPU cores", cpu_cores);

        controller.spawn_hashers();
        controller.maybe_spawn_throbber(&cancel_token);

        loop {
            match controller
                .event_loop(&mut session, cancel_token.clone())
                .await?
            {
                Action::Shutdown => break,
                Action::Reconnect => {
                    controller.cancel_hashers();
                    controller.work_tx.send_replace(None);
                    controller.stop_hashers().await;
                    while controller.share_rx.try_recv().is_ok() {}
                    tokio::select! {
                        _ = session.disconnect() => {}
                        _ = cancel_token.cancelled() => {
                            return Ok(controller.shares);
                        }
                    }

                    let mut backoff = Backoff::new();

                    session = loop {
                        match controller.connect().await {
                            Ok(session) => break session,
                            Err(err) => {
                                warn!("upstream attempt failed: {err}");
                                if let Backend::Stratum(client) = &controller.backend {
                                    client.disconnect().await;
                                }
                            }
                        }

                        match backoff.wait(&cancel_token, "upstream").await {
                            Ok(()) => {}
                            Err(BackoffEnd::Cancelled) => return Ok(controller.shares),
                            Err(BackoffEnd::Exhausted) => {
                                bail!("Upstream unreachable after max backoff attempts")
                            }
                        }
                    };

                    controller.reset_hashers();
                    controller.spawn_hashers();
                    controller.maybe_spawn_throbber(&cancel_token);
                }
            }
        }

        controller.cancel.cancel();
        controller.stop_hashers().await;
        drop(controller.work_tx);
        session.disconnect().await;

        Ok(controller.shares)
    }

    async fn connect(&mut self) -> Result<Session> {
        match &self.backend {
            Backend::Stratum(client) => {
                let events = client
                    .connect()
                    .await
                    .context("failed to connect to stratum server")?;

                let version_mask = if self.disable_version_rolling {
                    info!("Version rolling disabled");
                    None
                } else {
                    match client
                        .configure(
                            vec!["version-rolling".to_string()],
                            Some(Version::from_str("ffffffff")?),
                        )
                        .await
                    {
                        Ok((response, _, _)) if response.version_rolling => {
                            info!(
                                "Version rolling enabled: mask={:?}",
                                response.version_rolling_mask
                            );
                            response.version_rolling_mask
                        }
                        Ok(_) => {
                            info!("Server does not support version rolling");
                            None
                        }
                        Err(err) => {
                            warn!("Failed to configure version rolling: {err}");
                            None
                        }
                    }
                };

                let (subscribe, _, _) = client
                    .subscribe()
                    .await
                    .context("stratum mining.subscribe failed")?;

                client
                    .authorize()
                    .await
                    .context("stratum mining.authorize failed")?;

                info!(
                    "Authorized: enonce1={}, enonce2_size={}",
                    subscribe.enonce1, subscribe.enonce2_size
                );

                self.enonce2 = Arc::new(Mutex::new(Extranonce::zeros(subscribe.enonce2_size)));

                Ok(Session::Stratum {
                    client: client.clone(),
                    events,
                    enonce1: subscribe.enonce1,
                    version_mask,
                })
            }
            Backend::Sv2 {
                endpoint,
                transport,
                timeout,
            } => {
                let (client, events) = sv2::client::Client::connect_with_cancel(
                    endpoint.clone(),
                    *transport,
                    sv2_setup_config(),
                    *timeout,
                    self.cancel.clone(),
                )
                .await
                .context("failed to connect to SV2 server")?;

                let (setup, _, _) = client
                    .setup_connection(sv2::ClientFlags::empty())
                    .await
                    .context("SV2 SetupConnection failed")?;

                let server_flags = sv2::ServerFlags::from_bits_truncate(setup.flags);

                let (channel, _, _) = client
                    .open_extended_mining_channel(
                        self.username.as_str().to_string(),
                        self.nominal_hash_rate,
                        sv2::U256::MAX,
                        4,
                    )
                    .await
                    .context("SV2 OpenExtendedMiningChannel failed")?;

                self.handle_set_target(channel.target.to_target());
                self.enonce2 = Arc::new(Mutex::new(Extranonce::zeros(usize::from(
                    channel.extranonce_size,
                ))));

                info!(
                    "Opened SV2 extended channel {}: enonce_prefix={}, enonce_size={}",
                    channel.channel_id,
                    Extranonce::from_bytes(&channel.extranonce_prefix),
                    channel.extranonce_size
                );

                Ok(Session::Sv2 {
                    client,
                    events,
                    tracker: Box::new(sv2::client::ChannelTracker::new(&channel)),
                    server_flags,
                })
            }
        }
    }

    async fn event_loop(
        &mut self,
        session: &mut Session,
        cancel_token: CancellationToken,
    ) -> Result<Action> {
        loop {
            tokio::select! {
                biased;
                _ = cancel_token.cancelled() => {
                    info!("Shutting down miner client and hasher");
                    return Ok(Action::Shutdown);
                }
                event = session.next_event(self.disable_version_rolling) => match event {
                    SessionEvent::Work(work) => self.publish_work(work),
                    SessionEvent::Target(target) => self.handle_set_target(target),
                    SessionEvent::ExtranoncePrefix(prefix) => self.update_active_sv2_prefix(prefix),
                    SessionEvent::Reconnect => {
                        self.cancel_hashers();
                        return Ok(Action::Reconnect);
                    }
                    SessionEvent::Shutdown => return Ok(Action::Shutdown),
                },
                maybe = self.share_rx.recv() => {
                    if let Some(action) = self.handle_found_share(maybe, session).await {
                        return Ok(action);
                    }
                }
            }
        }
    }

    async fn handle_found_share(
        &mut self,
        maybe: Option<FoundShare>,
        session: &Session,
    ) -> Option<Action> {
        let Some(found) = maybe else {
            info!("Share channel closed");
            return Some(Action::Shutdown);
        };

        info!(
            "Valid share found with difficulty={} version_bits={:?}",
            Difficulty::from(found.header.block_hash()),
            found.version_bits
        );

        let submission = session.submit_share(&found).await;

        self.record_submitted_share(found, submission)
    }

    fn record_submitted_share(
        &mut self,
        found: FoundShare,
        submission: ShareSubmission,
    ) -> Option<Action> {
        if matches!(submission, ShareSubmission::Rejected) {
            self.metrics.add_rejected_share();
            return None;
        }

        self.shares.push(Share {
            enonce1: found.enonce1,
            enonce2: found.enonce2,
            job_id: found.job_id,
            nonce: found.header.nonce.into(),
            ntime: found.header.time.into(),
            username: self.username.clone(),
            version_bits: found.version_bits,
        });

        match self.mode {
            Mode::ShareFound => {
                info!("Share found, exiting");
                Some(Action::Shutdown)
            }
            Mode::BlockFound => {
                if found.header.validate_pow(found.header.bits.into()).is_ok() {
                    info!("Block found, exiting");
                    Some(Action::Shutdown)
                } else {
                    None
                }
            }
            Mode::Continuous => None,
        }
    }

    fn spawn_hashers(&mut self) {
        for core_id in 0..self.cpu_cores {
            let mut work_rx = self.work_rx.clone();
            let share_tx = self.share_tx.clone();
            let enonce2 = self.enonce2.clone();
            let pool_target = self.pool_target.clone();
            let metrics = self.metrics.clone();
            let throttle = self.throttle;

            info!("Starting hasher for core {core_id}");
            let handle = self.hashers.spawn(async move {
                loop {
                    if work_rx.changed().await.is_err() {
                        break;
                    }

                    let Some((work, cancel)) = work_rx.borrow().clone() else {
                        continue;
                    };

                    let enonce1 = work.enonce1();

                    loop {
                        if cancel.is_cancelled() {
                            break;
                        }

                        let enonce2 = next_enonce2(&enonce2);
                        let merkle_root = match &work.merkle {
                            MerkleSource::Stratum {
                                coinb1,
                                coinb2,
                                enonce1,
                                merkle_branches,
                            } => match stratum::merkle_root(
                                coinb1,
                                coinb2,
                                enonce1,
                                &enonce2,
                                merkle_branches,
                            ) {
                                Ok(root) => TxMerkleNode::from(root),
                                Err(err) => {
                                    warn!("Skipping job {}: {err}", work.job_id);
                                    break;
                                }
                            },
                            MerkleSource::Sv2 {
                                coinbase_tx_prefix,
                                extranonce_prefix,
                                coinbase_tx_suffix,
                                merkle_path,
                            } => sv2::merkle_root(
                                coinbase_tx_prefix,
                                extranonce_prefix,
                                enonce2.as_bytes(),
                                coinbase_tx_suffix,
                                merkle_path,
                            )
                            .to_merkle_node(),
                        };

                        let mut hasher = Hasher {
                            version: work.version,
                            header: Header {
                                version: work.version.into(),
                                prev_blockhash: work.prev_blockhash,
                                merkle_root,
                                time: work.ntime,
                                bits: work.nbits,
                                nonce: 0,
                            },
                            pool_target: *pool_target.lock(),
                            enonce2,
                            job_id: work.job_id,
                            version_mask: work.version_mask,
                        };

                        let cancel_clone = cancel.clone();
                        let metrics_clone = metrics.clone();

                        match task::spawn_blocking(move || {
                            hasher.hash(cancel_clone, metrics_clone, throttle)
                        })
                        .await
                        {
                            Ok(Ok((job_id, header, enonce2, version_bits))) => {
                                let _ = share_tx
                                    .send(FoundShare {
                                        job_id,
                                        header,
                                        enonce1: enonce1.clone(),
                                        enonce2,
                                        version_bits,
                                    })
                                    .await;
                            }
                            Ok(Err(HasherError::Cancelled { .. })) => break,
                            Ok(Err(err)) => {
                                warn!("Hasher failed on core {core_id}: {err}");
                                if cancel.is_cancelled() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
            });
            self.hasher_handles.push(handle);
        }
    }

    fn update_active_sv2_prefix(&mut self, new_prefix: Vec<u8>) {
        let updated = self
            .work_rx
            .borrow()
            .as_ref()
            .and_then(|(work, _)| match &work.merkle {
                MerkleSource::Sv2 {
                    coinbase_tx_prefix,
                    coinbase_tx_suffix,
                    merkle_path,
                    ..
                } => Some(Work {
                    merkle: MerkleSource::Sv2 {
                        coinbase_tx_prefix: coinbase_tx_prefix.clone(),
                        extranonce_prefix: new_prefix.clone(),
                        coinbase_tx_suffix: coinbase_tx_suffix.clone(),
                        merkle_path: merkle_path.clone(),
                    },
                    ..work.clone()
                }),
                _ => None,
            });

        if let Some(work) = updated {
            self.publish_work(work);
        }
    }

    fn publish_work(&mut self, work: Work) {
        info!("New job: job_id={}", work.job_id);

        let cancel = self.cancel_hashers();

        self.work_tx.send_replace(Some((work, cancel)));
    }

    fn handle_set_target(&mut self, target: Target) {
        *self.pool_target.lock() = target;
        info!("Updated pool difficulty: {}", Difficulty::from(target));
        info!("Updated pool target:\t{}", target_as_block_hash(target));
    }

    fn maybe_spawn_throbber(&mut self, cancel_token: &CancellationToken) {
        if !integration_test() && !logs_enabled() {
            let handle = spawn_throbber(self.metrics.clone(), cancel_token.clone(), &self.hashers);
            self.hasher_handles.push(handle);
        }
    }

    fn reset_hashers(&mut self) {
        self.hashers.close();
        self.hashers = TaskTracker::new();
        self.hasher_handles.clear();
    }

    async fn stop_hashers(&mut self) {
        self.hashers.close();

        for handle in &self.hasher_handles {
            handle.abort();
        }

        self.hashers.wait().await;
        self.hasher_handles.clear();
    }

    fn cancel_hashers(&mut self) -> CancellationToken {
        if let Some(cancel) = &self.hasher_cancel {
            cancel.cancel();
        }
        let cancel = self.cancel.child_token();
        self.hasher_cancel = Some(cancel.clone());
        cancel
    }
}

fn next_enonce2(enonce2: &Mutex<Extranonce>) -> Extranonce {
    let mut guard = enonce2.lock();
    let current = guard.clone();
    guard.increment_wrapping();
    current
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        bitcoin::{WitnessProgram, WitnessVersion},
        serde_json::Value,
        tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    };

    fn test_controller(mode: Mode) -> Controller {
        let (share_tx, share_rx) = mpsc::channel(8);
        let (work_tx, work_rx) = watch::channel(None);
        let cancel = CancellationToken::new();
        let addr = Address::from_witness_program(
            WitnessProgram::new(WitnessVersion::V1, &[0; 32]).unwrap(),
            Network::Regtest,
        );

        Controller {
            backend: Backend::Sv2 {
                endpoint: "127.0.0.1:42071".to_string(),
                transport: sv2::client::Transport::Plaintext,
                timeout: Duration::from_secs(1),
            },
            cpu_cores: 1,
            disable_version_rolling: false,
            enonce2: Arc::new(Mutex::new(Extranonce::zeros(4))),
            hasher_cancel: None,
            hashers: TaskTracker::new(),
            hasher_handles: Vec::new(),
            metrics: Arc::new(Metrics::new()),
            work_rx,
            work_tx,
            mode,
            pool_target: Arc::new(Mutex::new(Difficulty::default().to_target())),
            cancel,
            share_rx,
            share_tx,
            shares: Vec::new(),
            throttle: f64::MAX,
            nominal_hash_rate: 1.0,
            username: format!("{addr}.foo").parse().unwrap(),
        }
    }

    fn test_work(job_id: u64) -> Work {
        Work {
            job_id: JobId::from(job_id),
            prev_blockhash: BlockHash::all_zeros(),
            version: Version::from(0x2000_0000),
            ntime: 1,
            nbits: CompactTarget::from_consensus(0x207f_ffff),
            version_mask: None,
            merkle: MerkleSource::Sv2 {
                coinbase_tx_prefix: Vec::new(),
                extranonce_prefix: vec![1, 2, 3, 4],
                coinbase_tx_suffix: Vec::new(),
                merkle_path: Vec::new(),
            },
        }
    }

    fn found_share(job_id: u64, meets_block_pow: bool) -> FoundShare {
        let mut header = Header {
            version: block::Version::TWO,
            prev_blockhash: BlockHash::all_zeros(),
            merkle_root: TxMerkleNode::all_zeros(),
            time: 1,
            bits: CompactTarget::from_consensus(0x207f_ffff),
            nonce: 0,
        };
        while header.validate_pow(header.bits.into()).is_ok() != meets_block_pow {
            header.nonce += 1;
        }
        FoundShare {
            job_id: JobId::from(job_id),
            header,
            enonce1: Extranonce::zeros(4),
            enonce2: Extranonce::zeros(4),
            version_bits: None,
        }
    }

    #[test]
    fn publish_work_cancels_previous_job_on_every_update() {
        let mut controller = test_controller(Mode::BlockFound);

        controller.publish_work(test_work(1));
        let (work1, cancel1) = controller.work_rx.borrow().clone().unwrap();
        assert_eq!(work1.job_id, JobId::from(1));
        assert!(!cancel1.is_cancelled());

        controller.publish_work(test_work(2));
        assert!(cancel1.is_cancelled());

        let (work2, cancel2) = controller.work_rx.borrow().clone().unwrap();
        assert_eq!(work2.job_id, JobId::from(2));
        assert!(!cancel2.is_cancelled());
    }

    #[test]
    fn rejected_share_does_not_record_or_shutdown() {
        #[track_caller]
        fn case(mode: Mode) {
            let mut controller = test_controller(mode);
            let found = found_share(1, true);

            assert!(
                controller
                    .record_submitted_share(found, ShareSubmission::Rejected)
                    .is_none()
            );
            assert!(controller.shares.is_empty());
            assert_eq!(controller.metrics.total_rejected_shares(), 1);

            let found = found_share(2, true);
            assert!(matches!(
                controller.record_submitted_share(found, ShareSubmission::Accepted),
                Some(Action::Shutdown)
            ));
            assert_eq!(controller.shares.len(), 1);
            assert_eq!(controller.shares[0].job_id, JobId::from(2));
        }

        case(Mode::BlockFound);
        case(Mode::ShareFound);
    }

    #[test]
    fn accepted_share_keeps_mining_when_exit_condition_unmet() {
        #[track_caller]
        fn case(mode: Mode, meets_block_pow: bool) {
            let mut controller = test_controller(mode);

            assert!(
                controller
                    .record_submitted_share(
                        found_share(1, meets_block_pow),
                        ShareSubmission::Rejected
                    )
                    .is_none()
            );
            assert!(controller.shares.is_empty());
            assert_eq!(controller.metrics.total_rejected_shares(), 1);

            assert!(
                controller
                    .record_submitted_share(
                        found_share(2, meets_block_pow),
                        ShareSubmission::Accepted
                    )
                    .is_none()
            );
            assert_eq!(controller.shares.len(), 1);
            assert_eq!(controller.shares[0].job_id, JobId::from(2));
        }

        case(Mode::Continuous, true);
        case(Mode::BlockFound, false);
    }

    #[tokio::test]
    async fn handle_found_share_submits_and_handles_reject_then_accept() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (read_half, mut write_half) = socket.into_split();
            let mut reader = BufReader::new(read_half);

            for accepted in [false, true] {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();

                let response = if accepted {
                    json!({
                        "id": request["id"],
                        "result": true,
                        "error": null,
                    })
                } else {
                    json!({
                        "id": request["id"],
                        "result": null,
                        "error": [21, "Job not found", null],
                    })
                };

                write_half
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });

        let mut controller = test_controller(Mode::BlockFound);
        let client = stratum::client::Client::new(
            addr.to_string(),
            controller.username.clone(),
            None,
            "foo".into(),
            Duration::from_secs(5),
        );
        let events = client.connect().await.unwrap();

        let session = Session::Stratum {
            client,
            events,
            enonce1: Extranonce::zeros(4),
            version_mask: None,
        };

        assert!(
            controller
                .handle_found_share(Some(found_share(1, true)), &session)
                .await
                .is_none()
        );
        assert!(controller.shares.is_empty());
        assert_eq!(controller.metrics.total_rejected_shares(), 1);

        assert!(matches!(
            controller
                .handle_found_share(Some(found_share(2, true)), &session)
                .await,
            Some(Action::Shutdown)
        ));
        assert_eq!(controller.shares.len(), 1);
        assert_eq!(controller.shares[0].job_id, JobId::from(2));
    }
}
