use super::*;

#[derive(Debug, Parser)]
pub struct Probe {
    #[arg(help = "Stratum <HOST:PORT>.")]
    stratum_endpoint: String,
    #[arg(long, help = "Stratum <USERNAME>.")]
    pub username: Username,
    #[arg(long, help = "Stratum <PASSWORD>.")]
    pub password: Option<String>,
    #[arg(long, help = "SV2 server <AUTHORITY_PUBKEY> (enables Stratum V2).")]
    pub authority_pubkey: Option<AuthorityPublicKey>,
    #[arg(long, help = "Continue watching for template updates.")]
    pub watch: bool,
    #[arg(long, help = "Show raw job message.")]
    pub raw: bool,
    #[arg(long, default_value = "5", help = "Fail after <TIMEOUT> seconds.")]
    pub timeout: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Stratum1,
    Stratum2,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Output {
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Protocol>,
    pub dns: Option<DnsInfo>,
    pub tcp: Option<TcpInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise: Option<NoiseInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<SetupInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<ChannelInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscribe: Option<SubscribeInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorize: Option<AuthorizeInfo>,
    pub notify: Option<NotifyInfo>,
    pub coinbase: Option<CoinbaseInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DnsInfo {
    pub resolved: Vec<IpAddr>,
    pub lookup_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TcpInfo {
    pub upstream_address: SocketAddr,
    pub connect_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoiseInfo {
    pub handshake_ms: f64,
    pub authority_pubkey: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupInfo {
    pub rtt_ms: f64,
    pub used_version: u16,
    pub flags: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub rtt_ms: f64,
    pub channel_id: u32,
    pub group_channel_id: u32,
    pub extranonce_prefix: Extranonce,
    pub extranonce_size: usize,
    pub target: String,
    pub difficulty: Difficulty,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubscribeInfo {
    pub rtt_ms: f64,
    pub enonce1: Extranonce,
    pub enonce2_size: usize,
    pub subscriptions: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorizeInfo {
    pub rtt_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifyInfo {
    pub wait_ms: f64,
    pub job_id: JobId,
    pub prevhash: PrevHash,
    pub previous_block_hash: BlockHash,
    pub merkle_root: MerkleNode,
    pub merkle_branches: Vec<MerkleNode>,
    pub ntime: Ntime,
    pub ntime_human: String,
    pub ntime_skew_seconds: i64,
    pub nbits: Nbits,
    pub network_difficulty: Difficulty,
    pub pool_difficulty: Option<Difficulty>,
    pub version: Version,
    pub clean_jobs: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoinbaseInfo {
    pub size_bytes: usize,
    pub ascii_tag: Option<String>,
    pub outputs: Vec<CoinbaseOutput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoinbaseOutput {
    pub value: Amount,
    pub script_pubkey: ScriptBuf,
    pub address: Option<String>,
}

impl Output {
    fn new(endpoint: String, protocol: Protocol) -> Self {
        Self {
            endpoint,
            protocol: Some(protocol),
            dns: None,
            tcp: None,
            noise: None,
            setup: None,
            channel: None,
            subscribe: None,
            authorize: None,
            notify: None,
            coinbase: None,
        }
    }
}

enum ProbeSession {
    Stratum {
        client: stratum::client::Client,
        events: stratum::client::EventReceiver,
        subscription: SubscribeResponse,
        pool_difficulty: Option<Difficulty>,
    },
    Sv2 {
        client: sv2::client::Client,
        events: sv2::client::EventReceiver,
        tracker: Box<sv2::client::ChannelTracker>,
    },
}

enum ProbeJob {
    Stratum {
        notify: Notify,
        pool_difficulty: Option<Difficulty>,
    },
    Sv2(sv2::client::ActiveJob),
}

impl ProbeSession {
    async fn disconnect(&self) {
        match self {
            Self::Stratum { client, .. } => client.disconnect().await,
            Self::Sv2 { client, .. } => client.disconnect().await,
        }
    }

    async fn next_job(&mut self) -> Result<ProbeJob> {
        loop {
            match self {
                Self::Stratum {
                    events,
                    pool_difficulty,
                    ..
                } => match events.recv().await {
                    Ok(stratum::client::Event::Notify(notify)) => {
                        return Ok(ProbeJob::Stratum {
                            notify,
                            pool_difficulty: *pool_difficulty,
                        });
                    }
                    Ok(stratum::client::Event::SetDifficulty(diff)) => {
                        *pool_difficulty = Some(diff);
                    }
                    Ok(stratum::client::Event::Disconnected) => {
                        bail!("disconnected from stratum server");
                    }
                    Ok(_) => {}
                    Err(err) => return Err(anyhow!(err).context("stratum event error")),
                },
                Self::Sv2 {
                    events, tracker, ..
                } => match events.recv().await {
                    Some(event) => match tracker.apply(event) {
                        Some(sv2::client::ChannelUpdate::NewJob(active)) => {
                            return Ok(ProbeJob::Sv2(active));
                        }
                        Some(sv2::client::ChannelUpdate::Closed(close)) => {
                            bail!("SV2 channel closed: {}", close.reason_code);
                        }
                        Some(sv2::client::ChannelUpdate::Reconnect(reconnect)) => {
                            bail!(
                                "SV2 server requested reconnect ({}:{})",
                                reconnect.new_host,
                                reconnect.new_port
                            );
                        }
                        Some(sv2::client::ChannelUpdate::Disconnected) => {
                            bail!("disconnected from SV2 server");
                        }
                        _ => {}
                    },
                    None => bail!("disconnected from SV2 server"),
                },
            }
        }
    }
}

impl Probe {
    fn report_error(&self, output: &Output, err: Error) -> Result {
        if !self.raw {
            println!("{}", serde_json::to_string_pretty(output)?);
        }
        Err(err)
    }

    pub async fn run(self, cancel_token: CancellationToken) -> Result {
        info!(
            "Connecting to {} with user {}",
            self.stratum_endpoint, self.username
        );

        let endpoint = ensure_port(&self.stratum_endpoint);
        let timeout = Duration::from_secs(self.timeout);
        let protocol = if self.authority_pubkey.is_some() {
            Protocol::Stratum2
        } else {
            Protocol::Stratum1
        };
        let mut output = Output::new(endpoint.clone(), protocol);

        let start = Instant::now();
        match tokio::time::timeout(timeout, tokio::net::lookup_host(&endpoint))
            .await
            .with_context(|| format!("DNS lookup for `{endpoint}` timed out"))
            .and_then(|res| res.with_context(|| format!("failed to resolve `{endpoint}`")))
        {
            Ok(addrs) => {
                output.dns = Some(DnsInfo {
                    resolved: addrs.map(|addr| addr.ip()).collect(),
                    lookup_ms: start.elapsed().as_secs_f64() * 1000.0,
                });
            }
            Err(err) => return self.report_error(&output, err),
        }

        let mut session = match if let Some(authority) = self.authority_pubkey {
            self.connect_sv2(&endpoint, authority, timeout, &mut output, &cancel_token)
                .await
        } else {
            self.connect_stratum(&endpoint, timeout, &mut output).await
        } {
            Ok(session) => session,
            Err(err) => return self.report_error(&output, err),
        };

        let mut wait_start = Instant::now();
        let mut first_deadline = Some(tokio::time::Instant::now() + timeout);

        loop {
            let job = tokio::select! {
                _ = cancel_token.cancelled() => {
                    info!("Shutting down probe");
                    break;
                }
                res = async {
                    match first_deadline {
                        Some(deadline) => tokio::time::timeout_at(deadline, session.next_job()).await.ok(),
                        None => Some(session.next_job().await),
                    }
                } => match res {
                    Some(Ok(job)) => job,
                    Some(Err(err)) => return self.report_error(&output, err),
                    None => {
                        let msg = if self.authority_pubkey.is_some() {
                            "timed out waiting for SV2 mining job"
                        } else {
                            "timed out waiting for mining.notify"
                        };
                        return self.report_error(&output, anyhow!(msg));
                    }
                }
            };

            let wait_ms = wait_start.elapsed().as_secs_f64() * 1000.0;
            match (&session, job) {
                (
                    ProbeSession::Stratum { subscription, .. },
                    ProbeJob::Stratum {
                        notify,
                        pool_difficulty,
                    },
                ) => {
                    if self.raw {
                        println!("{}", serde_json::to_string_pretty(&notify)?);
                    } else {
                        self.interpret_notify(
                            &mut output,
                            subscription,
                            &notify,
                            pool_difficulty,
                            wait_ms,
                        )?;
                        println!("{}", serde_json::to_string_pretty(&output)?);
                    }
                }
                (ProbeSession::Sv2 { tracker, .. }, ProbeJob::Sv2(active)) => {
                    if self.raw {
                        println!("{}", serde_json::to_string_pretty(&raw_sv2_job(&active))?);
                    } else {
                        self.interpret_sv2_job(&mut output, tracker, &active, wait_ms)?;
                        println!("{}", serde_json::to_string_pretty(&output)?);
                    }
                }
                _ => unreachable!(),
            }

            if !self.watch {
                break;
            }
            first_deadline = None;
            wait_start = Instant::now();
        }

        session.disconnect().await;

        Ok(())
    }

    async fn connect_stratum(
        &self,
        endpoint: &str,
        timeout: Duration,
        output: &mut Output,
    ) -> Result<ProbeSession> {
        let client = stratum::client::Client::new(
            endpoint.to_string(),
            self.username.clone(),
            self.password.clone(),
            USER_AGENT.into(),
            timeout,
        );

        let start = Instant::now();
        let events = client
            .connect()
            .await
            .with_context(|| format!("failed to connect to stratum server at `{endpoint}`"))?;
        let upstream_address = client
            .upstream_address()
            .await
            .context("failed to get upstream address")?;
        output.tcp = Some(TcpInfo {
            upstream_address,
            connect_ms: start.elapsed().as_secs_f64() * 1000.0,
        });

        let (subscription, rtt, _) = client
            .subscribe()
            .await
            .context("stratum mining.subscribe failed")?;
        output.subscribe = Some(SubscribeInfo {
            rtt_ms: rtt.as_secs_f64() * 1000.0,
            enonce1: subscription.enonce1.clone(),
            enonce2_size: subscription.enonce2_size,
            subscriptions: subscription.subscriptions.clone(),
        });

        let (rtt, _) = client
            .authorize()
            .await
            .context("stratum mining.authorize failed")?;
        output.authorize = Some(AuthorizeInfo {
            rtt_ms: rtt.as_secs_f64() * 1000.0,
        });

        Ok(ProbeSession::Stratum {
            client,
            events,
            subscription,
            pool_difficulty: None,
        })
    }

    async fn connect_sv2(
        &self,
        endpoint: &str,
        authority: AuthorityPublicKey,
        timeout: Duration,
        output: &mut Output,
        cancel_token: &CancellationToken,
    ) -> Result<ProbeSession> {
        let (client, events) = match sv2::client::Client::connect_with_cancel(
            endpoint.to_string(),
            sv2::client::Transport::Noise(authority),
            sv2_setup_config(),
            timeout,
            cancel_token.clone(),
        )
        .await
        {
            Ok(connected) => connected,
            Err(err) => {
                if let sv2::client::ClientError::Handshake {
                    upstream_address,
                    tcp_connect,
                    ..
                }
                | sv2::client::ClientError::HandshakeTimeout {
                    upstream_address,
                    tcp_connect,
                    ..
                } = &err
                {
                    output.tcp = Some(TcpInfo {
                        upstream_address: *upstream_address,
                        connect_ms: tcp_connect.as_secs_f64() * 1000.0,
                    });
                }
                return Err(anyhow!(err)
                    .context(format!("failed to connect to SV2 server at `{endpoint}`")));
            }
        };

        let info = client.connection_info();
        output.tcp = Some(TcpInfo {
            upstream_address: info.upstream_address,
            connect_ms: info.tcp_connect.as_secs_f64() * 1000.0,
        });
        if let Some(handshake) = info.noise_handshake {
            output.noise = Some(NoiseInfo {
                handshake_ms: handshake.as_secs_f64() * 1000.0,
                authority_pubkey: authority.to_string(),
            });
        }

        let (setup, rtt, _) = client
            .setup_connection(sv2::ClientFlags::empty())
            .await
            .context("SV2 SetupConnection failed")?;
        output.setup = Some(SetupInfo {
            rtt_ms: rtt.as_secs_f64() * 1000.0,
            used_version: setup.used_version,
            flags: setup.flags,
        });

        let (channel, rtt, _) = client
            .open_extended_mining_channel(
                self.username.as_str().to_string(),
                1.0,
                sv2::U256::MAX,
                4,
            )
            .await
            .context("SV2 OpenExtendedMiningChannel failed")?;
        output.channel = Some(ChannelInfo {
            rtt_ms: rtt.as_secs_f64() * 1000.0,
            channel_id: channel.channel_id,
            group_channel_id: channel.group_channel_id,
            extranonce_prefix: Extranonce::from_bytes(&channel.extranonce_prefix),
            extranonce_size: usize::from(channel.extranonce_size),
            target: channel.target.to_string(),
            difficulty: Difficulty::from(channel.target.to_target()),
        });

        Ok(ProbeSession::Sv2 {
            client,
            events,
            tracker: Box::new(sv2::client::ChannelTracker::new(&channel)),
        })
    }

    fn interpret_notify(
        &self,
        output: &mut Output,
        subscription: &SubscribeResponse,
        notify: &Notify,
        pool_difficulty: Option<Difficulty>,
        wait_ms: f64,
    ) -> Result {
        let enonce2 = Extranonce::random(subscription.enonce2_size);
        let coinbase_bin = hex::decode(format!(
            "{}{}{}{}",
            notify.coinb1, subscription.enonce1, enonce2, notify.coinb2
        ))?;
        let coinbase = self.decode_coinbase(&coinbase_bin)?;
        let merkle_root = merkle_root(
            &notify.coinb1,
            &notify.coinb2,
            &subscription.enonce1,
            &enonce2,
            &notify.merkle_branches,
        )?;
        let (ntime_human, ntime_skew_seconds) = Self::format_ntime(u32::from(notify.ntime));

        output.notify = Some(NotifyInfo {
            wait_ms,
            job_id: notify.job_id,
            prevhash: notify.prevhash.clone(),
            previous_block_hash: BlockHash::from(notify.prevhash.clone()),
            merkle_root,
            merkle_branches: notify.merkle_branches.clone(),
            ntime: notify.ntime,
            ntime_human,
            ntime_skew_seconds,
            nbits: notify.nbits,
            network_difficulty: Difficulty::from(notify.nbits),
            pool_difficulty,
            version: notify.version,
            clean_jobs: notify.clean_jobs,
        });
        output.coinbase = Some(coinbase);
        Ok(())
    }

    fn interpret_sv2_job(
        &self,
        output: &mut Output,
        tracker: &sv2::client::ChannelTracker,
        active: &sv2::client::ActiveJob,
        wait_ms: f64,
    ) -> Result {
        let job = &active.job;
        let previous_block_hash = active.prevhash.prev_hash.to_block_hash();
        let nbits = Nbits::from(CompactTarget::from_consensus(active.prevhash.nbits));
        let (ntime_human, ntime_skew_seconds) = Self::format_ntime(active.ntime);

        let enonce_prefix = tracker.extranonce_prefix();
        let enonce2 = Extranonce::random(tracker.extranonce_size());
        let coinbase_bin = [
            job.coinbase_tx_prefix.as_slice(),
            enonce_prefix,
            enonce2.as_bytes(),
            job.coinbase_tx_suffix.as_slice(),
        ]
        .concat();
        let root = sv2::merkle_root(
            &job.coinbase_tx_prefix,
            enonce_prefix,
            enonce2.as_bytes(),
            &job.coinbase_tx_suffix,
            &job.merkle_path,
        );
        let merkle_branches = job
            .merkle_path
            .iter()
            .map(|b| MerkleNode::from_byte_array(b.to_le_bytes()))
            .collect();

        output.notify = Some(NotifyInfo {
            wait_ms,
            job_id: JobId::from(u64::from(job.job_id)),
            prevhash: PrevHash::from(previous_block_hash),
            previous_block_hash,
            merkle_root: MerkleNode::from_byte_array(root.to_le_bytes()),
            merkle_branches,
            ntime: Ntime::from(active.ntime),
            ntime_human,
            ntime_skew_seconds,
            nbits,
            network_difficulty: Difficulty::from(nbits),
            pool_difficulty: Some(Difficulty::from(tracker.target())),
            version: Version::from(job.version as i32),
            clean_jobs: active.clean_jobs,
        });
        output.coinbase = Some(self.decode_coinbase(&coinbase_bin)?);
        Ok(())
    }

    fn decode_coinbase(&self, coinbase_bin: &[u8]) -> Result<CoinbaseInfo> {
        let mut cursor = bitcoin::io::Cursor::new(coinbase_bin);
        let coinbase_tx = bitcoin::Transaction::consensus_decode_from_finite_reader(&mut cursor)?;
        let network = self.username.infer_network()?;

        let outputs = coinbase_tx
            .output
            .iter()
            .map(|txout| CoinbaseOutput {
                value: txout.value,
                script_pubkey: txout.script_pubkey.clone(),
                address: Address::from_script(&txout.script_pubkey, network)
                    .map(|address| address.to_string())
                    .ok(),
            })
            .collect();

        Ok(CoinbaseInfo {
            size_bytes: coinbase_bin.len(),
            ascii_tag: Self::extract_coinbase_text(&coinbase_tx),
            outputs,
        })
    }

    fn format_ntime(ntime_unix: u32) -> (String, i64) {
        let ntime_human = jiff::Timestamp::from_second(ntime_unix.into())
            .map(|ts| ts.display_with_offset(jiff::tz::Offset::UTC).to_string())
            .unwrap_or_else(|_| ntime_unix.to_string());
        let ntime_skew_seconds = i64::from(ntime_unix) - jiff::Timestamp::now().as_second();
        (ntime_human, ntime_skew_seconds)
    }

    fn extract_coinbase_text(tx: &Transaction) -> Option<String> {
        let bytes = tx.input.first()?.script_sig.as_bytes();
        let skip_bytes = 1 + *bytes.first()? as usize;
        if bytes.len() <= skip_bytes {
            return None;
        }

        let mut ascii_parts = Vec::new();
        let mut current = String::new();
        for &byte in &bytes[skip_bytes..] {
            if (0x20..=0x7e).contains(&byte) {
                current.push(byte as char);
            } else if !current.is_empty() {
                if current.len() >= 3 {
                    ascii_parts.push(current.clone());
                }
                current.clear();
            }
        }
        if current.len() >= 3 {
            ascii_parts.push(current);
        }

        (!ascii_parts.is_empty()).then(|| ascii_parts.join(" "))
    }
}

fn raw_sv2_job(active: &sv2::client::ActiveJob) -> serde_json::Value {
    let job = &active.job;
    serde_json::json!({
        "channel_id": job.channel_id,
        "job_id": job.job_id,
        "ntime": active.ntime,
        "nbits": Nbits::from(CompactTarget::from_consensus(active.prevhash.nbits)),
        "prev_hash": active.prevhash.prev_hash.to_block_hash(),
        "version": Version::from(job.version as i32),
        "clean_jobs": active.clean_jobs,
        "version_rolling_allowed": job.version_rolling_allowed,
        "merkle_path": job
            .merkle_path
            .iter()
            .map(|b| MerkleNode::from_byte_array(b.to_le_bytes()))
            .collect::<Vec<_>>(),
        "coinbase_tx_prefix": hex::encode(&job.coinbase_tx_prefix),
        "coinbase_tx_suffix": hex::encode(&job.coinbase_tx_suffix),
    })
}
