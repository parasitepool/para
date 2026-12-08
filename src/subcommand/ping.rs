use super::*;

#[derive(Parser, Debug)]
pub(crate) struct Ping {
    #[arg(help = "Stratum <HOST:PORT>.")]
    stratum_endpoint: String,
    #[arg(long, help = "Stop after <COUNT> replies.")]
    count: Option<u64>,
    #[arg(long, default_value = "5", help = "Fail after <TIMEOUT> seconds.")]
    timeout: u64,
    #[arg(long, help = "Stratum <USERNAME>.")]
    username: Option<Username>,
    #[arg(long, help = "Stratum <PASSWORD>.")]
    password: Option<String>,
    #[arg(long, help = "SV2 server <AUTHORITY_PUBKEY> (enables Stratum V2).")]
    authority_pubkey: Option<AuthorityPublicKey>,
}

impl Ping {
    pub(crate) async fn run(&self, cancel_token: CancellationToken) -> Result {
        let endpoint = ensure_port(&self.stratum_endpoint);

        let ping_type = PingType::new(
            self.username.clone(),
            self.password.as_deref(),
            self.authority_pubkey.is_some(),
        );

        println!("{} {}", ping_type, endpoint);

        let stats = Arc::new(PingStats::new());
        let sequence = AtomicU64::new(0);

        let mut reply_count = 0;
        let mut success = false;

        let mut interval = ticker(Duration::from_secs(1));
        interval.tick().await;

        loop {
            tokio::select! {
                _ = cancel_token.cancelled() => break,
                _ = interval.tick() => {
                    let seq = sequence.fetch_add(1, Ordering::Relaxed);
                    stats.record_attempt();

                    tokio::select! {
                        _ = cancel_token.cancelled() => {
                            println!("Ping cancelled for seq={seq}");
                            break;
                        }
                        result = self.ping_once(&endpoint, &ping_type) => {
                            match result {
                                Ok((duration, size)) => {
                                    success = true;
                                    stats.record_success(duration);
                                    println!("Response from {endpoint}: seq={seq} size={size} time={:.3}ms", duration.as_secs_f64() * 1000.0);
                                }
                                Err(e) => {
                                    println!("Request timeout for seq={seq} ({e})");
                                }
                            }
                        }
                    }

                    reply_count += 1;
                    if let Some(count) = self.count && count == reply_count {
                        break;
                    }
                }
            }
        }

        print_final_stats(&self.stratum_endpoint, &stats);

        if success {
            Ok(())
        } else {
            Err(anyhow!("Ping timed out"))
        }
    }

    async fn ping_once(&self, endpoint: &str, ping_type: &PingType) -> Result<(Duration, usize)> {
        if let Some(authority) = self.authority_pubkey {
            return self.ping_once_sv2(endpoint, authority, ping_type).await;
        }

        match ping_type {
            PingType::Handshake { .. } => {
                let client = stratum::client::Client::new(
                    endpoint.to_string(),
                    "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.ping"
                        .parse()
                        .unwrap(),
                    None,
                    USER_AGENT.into(),
                    Duration::from_secs(self.timeout),
                );

                let _events = client.connect().await?;

                let (_, duration, size) = client.subscribe().await?;

                client.disconnect().await;

                Ok((duration, size))
            }
            PingType::Authorized { username, password } => {
                let client = stratum::client::Client::new(
                    endpoint.to_string(),
                    username.clone(),
                    Some(password.clone()),
                    USER_AGENT.into(),
                    Duration::from_secs(self.timeout),
                );

                let mut events = client.connect().await?;

                client.subscribe().await?;
                let (duration, size) = client.authorize().await?;

                let instant = Instant::now();

                loop {
                    match events.recv().await {
                        Ok(stratum::client::Event::Notify(_)) => {
                            break;
                        }
                        Ok(stratum::client::Event::Disconnected) => {
                            return Err(anyhow!("Disconnected before notify"));
                        }
                        Err(e) => {
                            return Err(anyhow!("Stratum event error: {}", e));
                        }
                        _ => continue,
                    }
                }

                let duration = duration + instant.elapsed();

                client.disconnect().await;

                Ok((duration, size))
            }
        }
    }

    async fn ping_once_sv2(
        &self,
        endpoint: &str,
        authority: AuthorityPublicKey,
        ping_type: &PingType,
    ) -> Result<(Duration, usize)> {
        let timeout = Duration::from_secs(self.timeout);
        let (client, mut events) = sv2::client::Client::connect(
            endpoint.to_string(),
            sv2::client::Transport::Noise(authority),
            sv2_setup_config(),
            timeout,
        )
        .await?;

        let (_, setup_duration, setup_size) =
            client.setup_connection(sv2::ClientFlags::empty()).await?;

        match ping_type {
            PingType::Handshake { .. } => {
                drop(events);
                client.disconnect().await;
                Ok((setup_duration, setup_size))
            }
            PingType::Authorized { username, .. } => {
                let (channel, duration, size) = client
                    .open_extended_mining_channel(
                        username.as_str().to_string(),
                        1.0,
                        sv2::U256::MAX,
                        4,
                    )
                    .await?;

                let mut tracker = sv2::client::ChannelTracker::new(&channel);
                let instant = Instant::now();

                tokio::time::timeout(timeout, async {
                    while let Some(event) = events.recv().await {
                        match tracker.apply(event) {
                            Some(sv2::client::ChannelUpdate::NewJob(_)) => return Ok(()),
                            Some(sv2::client::ChannelUpdate::Closed(close)) => {
                                bail!("Channel closed before job: {}", close.reason_code);
                            }
                            Some(sv2::client::ChannelUpdate::Reconnect(reconnect)) => {
                                bail!(
                                    "Server requested reconnect before job ({}:{})",
                                    reconnect.new_host,
                                    reconnect.new_port
                                );
                            }
                            Some(sv2::client::ChannelUpdate::Disconnected) => {
                                bail!("Disconnected before job");
                            }
                            _ => {}
                        }
                    }
                    bail!("Disconnected before job")
                })
                .await
                .map_err(|_| anyhow!("Timed out waiting for SV2 job"))??;

                let duration = duration + instant.elapsed();
                client.disconnect().await;
                Ok((duration, size))
            }
        }
    }
}

#[derive(Debug, Clone)]
enum PingType {
    Handshake {
        sv2: bool,
    },
    Authorized {
        username: Username,
        password: String,
    },
}

impl PingType {
    fn new(username: Option<Username>, password: Option<&str>, sv2: bool) -> Self {
        match username {
            Some(username) => Self::Authorized {
                username,
                password: password.unwrap_or("x").to_string(),
            },
            None => Self::Handshake { sv2 },
        }
    }
}

impl fmt::Display for PingType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PingType::Handshake { sv2: false } => write!(f, "SUBSCRIBE PING"),
            PingType::Handshake { sv2: true } => write!(f, "SETUP PING"),
            PingType::Authorized { .. } => write!(f, "AUTHORIZED PING"),
        }
    }
}

struct PingStats {
    sent: AtomicU64,
    received: AtomicU64,
    total_time_ns: AtomicU64,
    min_time_ns: AtomicU64,
    max_time_ns: AtomicU64,
}

impl PingStats {
    fn new() -> Self {
        Self {
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            total_time_ns: AtomicU64::new(0),
            min_time_ns: AtomicU64::new(u64::MAX),
            max_time_ns: AtomicU64::new(0),
        }
    }

    fn record_attempt(&self) {
        self.sent.fetch_add(1, Ordering::Relaxed);
    }

    fn record_success(&self, duration: Duration) {
        self.received.fetch_add(1, Ordering::Relaxed);

        let duration_ns = duration.as_nanos() as u64;
        self.total_time_ns.fetch_add(duration_ns, Ordering::Relaxed);

        let mut current = self.min_time_ns.load(Ordering::Relaxed);
        while duration_ns < current
            && self
                .min_time_ns
                .compare_exchange(current, duration_ns, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            current = self.min_time_ns.load(Ordering::Relaxed);
        }

        let mut current = self.max_time_ns.load(Ordering::Relaxed);
        while duration_ns > current
            && self
                .max_time_ns
                .compare_exchange(current, duration_ns, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            current = self.max_time_ns.load(Ordering::Relaxed);
        }
    }

    fn get_stats(&self) -> (u64, u64, f64, f64, f64, f64) {
        let sent = self.sent.load(Ordering::Relaxed);
        let received = self.received.load(Ordering::Relaxed);
        let total_time_ns = self.total_time_ns.load(Ordering::Relaxed);
        let min_time_ns = self.min_time_ns.load(Ordering::Relaxed);
        let max_time_ns = self.max_time_ns.load(Ordering::Relaxed);

        let loss_percent = if sent > 0 {
            100.0 * (sent - received) as f64 / sent as f64
        } else {
            0.0
        };

        let avg_ms = if received > 0 {
            (total_time_ns as f64 / received as f64) / 1_000_000.0
        } else {
            0.0
        };

        let min_ms = if min_time_ns != u64::MAX {
            min_time_ns as f64 / 1_000_000.0
        } else {
            0.0
        };

        let max_ms = max_time_ns as f64 / 1_000_000.0;

        (sent, received, loss_percent, min_ms, avg_ms, max_ms)
    }
}

impl fmt::Display for PingStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (sent, received, loss_percent, min_ms, avg_ms, max_ms) = self.get_stats();

        writeln!(
            f,
            "{sent} packets transmitted, {received} received, {loss_percent:.1}% packet loss"
        )?;

        if received > 0 {
            writeln!(
                f,
                "round-trip min/avg/max = {min_ms:.3}/{avg_ms:.3}/{max_ms:.3} ms"
            )?;
        }

        Ok(())
    }
}

fn print_final_stats(stratum_endpoint: &str, stats: &PingStats) {
    println!("\n--- {stratum_endpoint} ping statistics ---");
    print!("{stats}");
}
