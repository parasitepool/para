use {
    super::*,
    bytes::BytesMut,
    futures::{SinkExt, StreamExt},
    session::{ClientEncoder, Command, CountingDecoder, PendingState, reader_task, writer_task},
    std::{
        collections::{HashMap, VecDeque},
        net::SocketAddr,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    },
    tokio::{
        net::TcpStream,
        sync::{mpsc, oneshot, watch},
    },
    tokio_util::{
        codec::{Decoder, Encoder, FramedRead, FramedWrite},
        sync::CancellationToken,
    },
    tracing::{debug, error, info, warn},
};

pub use {
    channel::{ActiveJob, ChannelTracker, ChannelUpdate},
    error::ClientError,
};

mod channel;
mod error;
mod session;

pub type Result<T = (), E = ClientError> = std::result::Result<T, E>;

const COMMAND_CHANNEL_SIZE: usize = 1024;
const EVENT_CHANNEL_SIZE: usize = 256;
const MAX_EXTRANONCE_LEN: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    NewExtendedMiningJob(NewExtendedMiningJob),
    SetNewPrevHash(SetNewPrevHash),
    SetTarget(SetTarget),
    SetExtranoncePrefix(SetExtranoncePrefix),
    SetGroupChannel(SetGroupChannel),
    CloseChannel(CloseChannel),
    ChannelEndpointChanged(ChannelEndpointChanged),
    Reconnect(Reconnect),
    UpdateChannelError(UpdateChannelError),
    Disconnected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Noise(AuthorityPublicKey),
    Plaintext,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionInfo {
    pub upstream_address: SocketAddr,
    pub tcp_connect: Duration,
    pub noise_handshake: Option<Duration>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetupConfig {
    pub vendor: String,
    pub hardware_version: String,
    pub firmware: String,
    pub device_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitExtended {
    pub channel_id: u32,
    pub job_id: u32,
    pub nonce: u32,
    pub ntime: u32,
    pub version: u32,
    pub extranonce: Vec<u8>,
}

#[derive(Debug)]
pub struct EventReceiver {
    rx: mpsc::Receiver<Event>,
}

impl EventReceiver {
    pub async fn recv(&mut self) -> Option<Event> {
        self.rx.recv().await
    }

    pub fn try_recv(&mut self) -> Option<Event> {
        self.rx.try_recv().ok()
    }
}

#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

struct ClientInner {
    address: String,
    transport: Transport,
    setup: SetupConfig,
    timeout: Duration,
    info: ConnectionInfo,
    tx: mpsc::Sender<Command>,
    cancel: CancellationToken,
    reader_done: watch::Receiver<bool>,
    writer_done: watch::Receiver<bool>,
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Client {
    pub async fn connect(
        address: String,
        transport: Transport,
        setup: SetupConfig,
        timeout: Duration,
    ) -> Result<(Self, EventReceiver)> {
        Self::connect_with_cancel(address, transport, setup, timeout, CancellationToken::new())
            .await
    }

    pub async fn connect_with_cancel(
        address: String,
        transport: Transport,
        setup: SetupConfig,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<(Self, EventReceiver)> {
        let tcp_start = Instant::now();
        let stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ClientError::Disconnected),
            res = tokio::time::timeout(timeout, TcpStream::connect(&address)) => {
                res.map_err(|source| ClientError::Timeout { source })?
                    .map_err(|source| ClientError::Io { source })?
            }
        };

        stream
            .set_nodelay(true)
            .map_err(|source| ClientError::Io { source })?;

        let tcp_connect = tcp_start.elapsed();
        let upstream_address = stream
            .peer_addr()
            .map_err(|source| ClientError::Io { source })?;

        let (writer, reader, noise_handshake) = match transport {
            Transport::Noise(authority) => {
                let hs_start = Instant::now();
                let (stream, noise) = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(ClientError::Disconnected),
                    res = tokio::time::timeout(timeout, handshake_initiator(stream, authority)) => {
                        res.map_err(|source| ClientError::HandshakeTimeout {
                            upstream_address,
                            tcp_connect,
                            source,
                        })?
                        .map_err(|source| ClientError::Handshake {
                            upstream_address,
                            tcp_connect,
                            source,
                        })?
                    }
                };
                let (read_half, write_half) = stream.into_split();
                let (enc, dec) = noise.into_split();
                (
                    FramedWrite::new(write_half, ClientEncoder::Noise(enc)),
                    FramedRead::new(read_half, CountingDecoder::noise(dec)),
                    Some(hs_start.elapsed()),
                )
            }
            Transport::Plaintext => {
                let (read_half, write_half) = stream.into_split();
                (
                    FramedWrite::new(
                        write_half,
                        ClientEncoder::Plaintext(PlaintextCodec::default()),
                    ),
                    FramedRead::new(
                        read_half,
                        CountingDecoder::plaintext(PlaintextCodec::default()),
                    ),
                    None,
                )
            }
        };

        let info = ConnectionInfo {
            upstream_address,
            tcp_connect,
            noise_handshake,
        };
        let session_cancel = cancel.child_token();
        let pending = Arc::new(Mutex::new(PendingState::default()));
        let (tx, rx) = mpsc::channel(COMMAND_CHANNEL_SIZE);
        let (events_tx, events_rx) = mpsc::channel(EVENT_CHANNEL_SIZE);
        let (reader_done_tx, reader_done) = watch::channel(false);
        let (writer_done_tx, writer_done) = watch::channel(false);

        tokio::spawn(writer_task(
            writer,
            rx,
            pending.clone(),
            timeout,
            session_cancel.clone(),
            writer_done_tx,
        ));
        tokio::spawn(reader_task(
            reader,
            pending,
            events_tx,
            session_cancel.clone(),
            reader_done_tx,
        ));

        Ok((
            Self {
                inner: Arc::new(ClientInner {
                    address,
                    transport,
                    setup,
                    timeout,
                    info,
                    tx,
                    cancel: session_cancel,
                    reader_done,
                    writer_done,
                }),
            },
            EventReceiver { rx: events_rx },
        ))
    }

    pub fn address(&self) -> &str {
        &self.inner.address
    }

    pub fn transport(&self) -> Transport {
        self.inner.transport
    }

    pub fn connection_info(&self) -> ConnectionInfo {
        self.inner.info
    }

    pub fn upstream_address(&self) -> SocketAddr {
        self.inner.info.upstream_address
    }

    pub async fn disconnect(&self) {
        self.inner.cancel.cancel();
        let mut reader_done = self.inner.reader_done.clone();
        let mut writer_done = self.inner.writer_done.clone();
        let _ = reader_done.wait_for(|done| *done).await;
        let _ = writer_done.wait_for(|done| *done).await;
    }

    async fn send_request(&self, message: Message) -> Result<(Message, Duration, usize)> {
        let (respond_to, rx) = oneshot::channel();
        let start = Instant::now();
        let deadline = tokio::time::Instant::now() + self.inner.timeout;

        tokio::time::timeout_at(
            deadline,
            self.inner.tx.send(Command::Request {
                message,
                respond_to,
            }),
        )
        .await
        .map_err(|source| ClientError::Timeout { source })?
        .map_err(|_| ClientError::Disconnected)?;

        let (reply, bytes_read) = tokio::time::timeout_at(deadline, rx)
            .await
            .map_err(|source| ClientError::Timeout { source })?
            .map_err(|_| ClientError::Disconnected)??;

        Ok((reply, start.elapsed(), bytes_read))
    }

    async fn send_one_way(&self, message: Message) -> Result {
        let (respond_to, rx) = oneshot::channel();
        let deadline = tokio::time::Instant::now() + self.inner.timeout;

        tokio::time::timeout_at(
            deadline,
            self.inner.tx.send(Command::OneWay {
                message,
                respond_to,
            }),
        )
        .await
        .map_err(|source| ClientError::Timeout { source })?
        .map_err(|_| ClientError::Disconnected)?;

        tokio::time::timeout_at(deadline, rx)
            .await
            .map_err(|source| ClientError::Timeout { source })?
            .map_err(|_| ClientError::Disconnected)?
    }

    pub async fn setup_connection(
        &self,
        flags: ClientFlags,
    ) -> Result<(SetupConnectionSuccess, Duration, usize)> {
        let (endpoint_host, endpoint_port) = parse_host_port(&self.inner.address)?;
        let msg = Message::from(SetupConnection {
            protocol: Protocol::Mining,
            min_version: 2,
            max_version: 2,
            flags: flags.bits(),
            endpoint_host,
            endpoint_port,
            vendor: self.inner.setup.vendor.clone(),
            hardware_version: self.inner.setup.hardware_version.clone(),
            firmware: self.inner.setup.firmware.clone(),
            device_id: self.inner.setup.device_id.clone(),
        });

        match self.send_request(msg).await? {
            (Message::SetupConnectionSuccess(ok), rtt, bytes) => {
                if ok.used_version != 2 {
                    return Err(ClientError::UnsupportedVersion {
                        version: ok.used_version,
                    });
                }
                Ok((ok, rtt, bytes))
            }
            _ => Err(ClientError::UnhandledResponse {
                method: "SetupConnection",
            }),
        }
    }

    pub async fn open_extended_mining_channel(
        &self,
        user_identity: String,
        nominal_hash_rate: f32,
        max_target: U256,
        min_extranonce_size: u16,
    ) -> Result<(OpenExtendedMiningChannelSuccess, Duration, usize)> {
        let msg = Message::from(OpenExtendedMiningChannel {
            request_id: 0,
            user_identity,
            nominal_hash_rate,
            max_target,
            min_extranonce_size,
        });

        let (channel, rtt, bytes) = match self.send_request(msg).await? {
            (Message::OpenExtendedMiningChannelSuccess(ok), rtt, bytes) => (ok, rtt, bytes),
            _ => {
                return Err(ClientError::UnhandledResponse {
                    method: "OpenExtendedMiningChannel",
                });
            }
        };

        if channel.extranonce_size < min_extranonce_size
            || channel.extranonce_prefix.len() + usize::from(channel.extranonce_size)
                > MAX_EXTRANONCE_LEN
        {
            return Err(ClientError::InvalidExtranonceSize {
                extranonce_size: channel.extranonce_size,
                min_extranonce_size,
                prefix_len: channel.extranonce_prefix.len(),
                max_total: MAX_EXTRANONCE_LEN,
            });
        }

        Ok((channel, rtt, bytes))
    }

    pub async fn submit_shares_extended(
        &self,
        share: SubmitExtended,
    ) -> Result<(SubmitSharesSuccess, Duration)> {
        let msg = Message::from(SubmitSharesExtended {
            channel_id: share.channel_id,
            sequence_number: 0,
            job_id: share.job_id,
            nonce: share.nonce,
            ntime: share.ntime,
            version: share.version,
            extranonce: share.extranonce,
        });
        match self.send_request(msg).await? {
            (Message::SubmitSharesSuccess(ok), rtt, _) => Ok((ok, rtt)),
            _ => Err(ClientError::UnhandledResponse {
                method: "SubmitSharesExtended",
            }),
        }
    }

    pub async fn update_channel(
        &self,
        channel_id: u32,
        nominal_hash_rate: f32,
        max_target: U256,
    ) -> Result {
        self.send_one_way(Message::from(UpdateChannel {
            channel_id,
            nominal_hash_rate,
            max_target,
        }))
        .await
    }

    pub async fn close_channel(&self, channel_id: u32, reason_code: String) -> Result {
        self.send_one_way(Message::from(CloseChannel {
            channel_id,
            reason_code,
        }))
        .await
    }
}

fn parse_host_port(address: &str) -> Result<(String, u16)> {
    let (host, port) = if let Some(rest) = address.strip_prefix('[') {
        rest.split_once("]:")
    } else {
        address
            .rsplit_once(':')
            .filter(|(host, _)| !host.contains(':'))
    }
    .ok_or_else(|| ClientError::InvalidAddress {
        address: address.to_string(),
    })?;

    if host.is_empty() {
        return Err(ClientError::InvalidAddress {
            address: address.to_string(),
        });
    }

    let port = port
        .parse::<u16>()
        .map_err(|_| ClientError::InvalidAddress {
            address: address.to_string(),
        })?;

    Ok((host.to_string(), port))
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        pretty_assertions::assert_eq,
        tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        },
        tokio_util::codec::Framed,
    };

    fn unix_now() -> u32 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as u32
    }

    async fn spawn_noise_server<F, Fut>(handler: F) -> (SocketAddr, AuthorityPublicKey)
    where
        F: FnOnce(Framed<TcpStream, NoiseTransport>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let authority = generate_keypair();
        let authority_pk = AuthorityPublicKey::from_keypair(&authority);
        let now = unix_now();
        let responder =
            Responder::from_authority(&authority, generate_keypair(), now - 60, now + 3600);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (stream, transport) = handshake_responder(stream, responder).await.unwrap();
            handler(Framed::new(stream, transport)).await;
        });

        (addr, authority_pk)
    }

    async fn spawn_plaintext_server<F, Fut>(handler: F) -> SocketAddr
    where
        F: FnOnce(Framed<TcpStream, PlaintextCodec>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            handler(Framed::new(stream, PlaintextCodec::default())).await;
        });
        addr
    }

    async fn send_msg<S>(sink: &mut S, msg: impl Into<Message>)
    where
        S: futures::Sink<Message> + Unpin,
        S::Error: fmt::Debug,
    {
        sink.send(msg.into()).await.unwrap();
    }

    async fn connect_plain(addr: SocketAddr, timeout: Duration) -> (Client, EventReceiver) {
        Client::connect(
            addr.to_string(),
            Transport::Plaintext,
            SetupConfig::default(),
            timeout,
        )
        .await
        .unwrap()
    }

    #[test]
    fn parse_host_port_cases() {
        #[track_caller]
        fn case(input: &str, expected: Option<(&str, u16)>) {
            match expected {
                Some((host, port)) => {
                    assert_eq!(parse_host_port(input).unwrap(), (host.to_string(), port))
                }
                None => assert!(matches!(
                    parse_host_port(input),
                    Err(ClientError::InvalidAddress { .. })
                )),
            }
        }

        case("foo:34254", Some(("foo", 34254)));
        case("127.0.0.1:42069", Some(("127.0.0.1", 42069)));
        case("[::1]:34254", Some(("::1", 34254)));
        case("foo", None);
        case(":34254", None);
        case("foo:bar", None);
        case("[::1]", None);
        case("::1", None);
        case("2001:db8::8080", None);
    }

    #[tokio::test]
    async fn noise_session_events_batched_submit_and_one_way() {
        let (addr, authority_pk) = spawn_noise_server(|mut framed| async move {
            assert!(matches!(
                framed.next().await.unwrap().unwrap(),
                Message::SetupConnection(_)
            ));
            send_msg(
                &mut framed,
                SetupConnectionSuccess {
                    used_version: 2,
                    flags: 0,
                },
            )
            .await;

            let Message::OpenExtendedMiningChannel(req) = framed.next().await.unwrap().unwrap()
            else {
                panic!("expected OpenExtendedMiningChannel");
            };
            send_msg(
                &mut framed,
                OpenExtendedMiningChannelSuccess {
                    request_id: req.request_id,
                    channel_id: 7,
                    target: U256([0x10; 32]),
                    extranonce_size: 4,
                    extranonce_prefix: vec![0xAA, 0xBB],
                    group_channel_id: 1,
                },
            )
            .await;

            send_msg(
                &mut framed,
                NewExtendedMiningJob {
                    channel_id: 7,
                    job_id: 42,
                    ntime_start: None,
                    version: 0x2000_0000,
                    version_rolling_allowed: true,
                    merkle_path: vec![],
                    coinbase_tx_prefix: vec![1, 2],
                    coinbase_tx_suffix: vec![3, 4],
                },
            )
            .await;
            send_msg(
                &mut framed,
                SetNewPrevHash {
                    channel_id: 1,
                    job_id: 42,
                    prev_hash: U256([0xEE; 32]),
                    ntime_start: 1_750_000_000,
                    nbits: 0x1D00_FFFF,
                },
            )
            .await;

            let Message::SubmitSharesExtended(s1) = framed.next().await.unwrap().unwrap() else {
                panic!("expected SubmitSharesExtended");
            };
            let Message::SubmitSharesExtended(s2) = framed.next().await.unwrap().unwrap() else {
                panic!("expected SubmitSharesExtended");
            };
            assert_eq!(s2.sequence_number, s1.sequence_number + 1);
            send_msg(
                &mut framed,
                SubmitSharesSuccess {
                    channel_id: 7,
                    last_sequence_number: s2.sequence_number,
                    new_submits_accepted_count: 2,
                    new_shares_sum: 2,
                },
            )
            .await;

            let Message::SubmitSharesExtended(s3) = framed.next().await.unwrap().unwrap() else {
                panic!("expected SubmitSharesExtended");
            };
            send_msg(
                &mut framed,
                SubmitSharesError {
                    channel_id: 7,
                    sequence_number: s3.sequence_number,
                    error_code: "stale-share".into(),
                },
            )
            .await;

            assert!(matches!(
                framed.next().await.unwrap().unwrap(),
                Message::UpdateChannel(_)
            ));
            assert!(matches!(
                framed.next().await.unwrap().unwrap(),
                Message::CloseChannel(_)
            ));
        })
        .await;

        let (client, mut events) = Client::connect(
            addr.to_string(),
            Transport::Noise(authority_pk),
            SetupConfig {
                vendor: "foo".into(),
                hardware_version: "bar".into(),
                firmware: "baz".into(),
                device_id: "".into(),
            },
            Duration::from_secs(5),
        )
        .await
        .unwrap();

        assert_eq!(client.upstream_address(), addr);
        assert!(client.connection_info().noise_handshake.is_some());

        let (setup_ok, _, setup_bytes) =
            client.setup_connection(ClientFlags::empty()).await.unwrap();
        assert_eq!(setup_ok.used_version, 2);
        assert_eq!(setup_bytes, ENCRYPTED_HEADER_LEN + 6 + 16);

        let (ch, _, _) = client
            .open_extended_mining_channel("foo".into(), 1.0, U256::MAX, 4)
            .await
            .unwrap();
        assert_eq!(
            (ch.channel_id, ch.group_channel_id, ch.extranonce_size),
            (7, 1, 4)
        );

        assert!(
            matches!(events.recv().await, Some(Event::NewExtendedMiningJob(j)) if j.job_id == 42)
        );
        assert!(matches!(events.recv().await, Some(Event::SetNewPrevHash(p)) if p.job_id == 42));

        let submit = |nonce| SubmitExtended {
            channel_id: 7,
            job_id: 42,
            nonce,
            ntime: 1_750_000_000 + nonce,
            version: 0x2000_0000,
            extranonce: vec![0, 0, 0, nonce as u8],
        };
        let (r1, r2) = tokio::join!(
            client.submit_shares_extended(submit(1)),
            client.submit_shares_extended(submit(2))
        );
        assert_eq!(
            (
                r1.unwrap().0.new_submits_accepted_count,
                r2.unwrap().0.new_submits_accepted_count
            ),
            (2, 2)
        );

        assert!(matches!(
            client.submit_shares_extended(submit(3)).await,
            Err(ClientError::SubmitRejected { channel_id: 7, error_code, .. }) if error_code == "stale-share"
        ));

        client.update_channel(7, 50.0, U256::MAX).await.unwrap();
        client.close_channel(7, "foo".into()).await.unwrap();
        client.disconnect().await;
    }

    #[tokio::test]
    async fn rejections_and_cancel() {
        let addr = spawn_plaintext_server(|mut framed| async move {
            let _ = framed.next().await.unwrap().unwrap();
            send_msg(
                &mut framed,
                SetupConnectionError {
                    flags: ClientFlags::REQUIRES_WORK_SELECTION.bits(),
                    error_code: "unsupported-feature-flags".into(),
                },
            )
            .await;
            let _ = framed.next().await.unwrap().unwrap();
            send_msg(
                &mut framed,
                SetupConnectionSuccess {
                    used_version: 1,
                    flags: 0,
                },
            )
            .await;
            let Message::OpenExtendedMiningChannel(ext) = framed.next().await.unwrap().unwrap()
            else {
                panic!()
            };
            send_msg(
                &mut framed,
                OpenMiningChannelError {
                    request_id: ext.request_id,
                    error_code: "bad-user".into(),
                },
            )
            .await;
        })
        .await;

        let cancel = CancellationToken::new();
        let (client, mut events) = Client::connect_with_cancel(
            addr.to_string(),
            Transport::Plaintext,
            SetupConfig::default(),
            Duration::from_secs(5),
            cancel.clone(),
        )
        .await
        .unwrap();

        assert!(matches!(
            client.setup_connection(ClientFlags::REQUIRES_WORK_SELECTION).await,
            Err(ClientError::SetupRejected { error_code, .. }) if error_code == "unsupported-feature-flags"
        ));
        assert!(matches!(
            client.setup_connection(ClientFlags::empty()).await,
            Err(ClientError::UnsupportedVersion { version: 1 })
        ));
        assert!(matches!(
            client.open_extended_mining_channel("foo".into(), 1.0, U256::MAX, 4).await,
            Err(ClientError::OpenChannelRejected { error_code }) if error_code == "bad-user"
        ));

        cancel.cancel();
        assert_eq!(events.recv().await, Some(Event::Disconnected));
        assert!(events.recv().await.is_none());
    }

    #[tokio::test]
    async fn timeouts_disconnect_drop_handshake_and_cancel() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let _ = stream.read(&mut buf).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let (client, _) = connect_plain(addr, Duration::from_millis(100)).await;
        assert!(matches!(
            client.setup_connection(ClientFlags::empty()).await,
            Err(ClientError::Timeout { .. })
        ));
        let c = client.clone();
        let pending = tokio::spawn(async move { c.setup_connection(ClientFlags::empty()).await });
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert!(matches!(
            client.setup_connection(ClientFlags::empty()).await,
            Err(ClientError::SetupAlreadyPending)
        ));
        client.disconnect().await;
        assert!(matches!(
            pending.await.unwrap(),
            Err(ClientError::Disconnected)
        ));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (eof_tx, eof_rx) = oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 16];
            let _ = eof_tx.send(stream.read(&mut buf).await.unwrap());
        });
        let (client, _events) = connect_plain(addr, Duration::from_secs(5)).await;
        drop(client);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), eof_rx)
                .await
                .unwrap()
                .unwrap(),
            0
        );

        let wrong = AuthorityPublicKey::from_keypair(&generate_keypair());
        let (addr, _) = spawn_noise_server(|_| async {}).await;
        assert!(matches!(
            Client::connect(addr.to_string(), Transport::Noise(wrong), SetupConfig::default(), Duration::from_secs(5)).await,
            Err(ClientError::Handshake { upstream_address, .. }) if upstream_address == addr
        ));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let _stream = stream;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                });
            }
        });
        assert!(matches!(
            Client::connect(addr.to_string(), Transport::Noise(wrong), SetupConfig::default(), Duration::from_millis(100)).await,
            Err(ClientError::HandshakeTimeout { upstream_address, .. }) if upstream_address == addr
        ));

        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            cancel_clone.cancel();
        });
        assert!(matches!(
            Client::connect_with_cancel(
                addr.to_string(),
                Transport::Noise(wrong),
                SetupConfig::default(),
                Duration::from_secs(5),
                cancel
            )
            .await,
            Err(ClientError::Disconnected)
        ));
    }

    #[tokio::test]
    async fn open_extended_validates_extranonce_size() {
        async fn case(extranonce_size: u16, prefix_len: usize, valid: bool) {
            let addr = spawn_plaintext_server(move |mut framed| async move {
                let Message::OpenExtendedMiningChannel(req) = framed.next().await.unwrap().unwrap()
                else {
                    panic!()
                };
                send_msg(
                    &mut framed,
                    OpenExtendedMiningChannelSuccess {
                        request_id: req.request_id,
                        channel_id: 1,
                        target: U256::MAX,
                        extranonce_size,
                        extranonce_prefix: vec![0xAA; prefix_len],
                        group_channel_id: 0,
                    },
                )
                .await;
            })
            .await;

            let (client, _) = connect_plain(addr, Duration::from_secs(5)).await;
            let result = client
                .open_extended_mining_channel("foo".into(), 1.0, U256::MAX, 4)
                .await;
            if valid {
                assert_eq!(result.unwrap().0.extranonce_size, extranonce_size);
            } else {
                assert!(matches!(
                    result,
                    Err(ClientError::InvalidExtranonceSize { .. })
                ));
            }
        }

        case(4, 4, true).await;
        case(28, 4, true).await;
        case(0, 4, false).await;
        case(3, 4, false).await;
        case(29, 4, false).await;
        case(u16::MAX, 0, false).await;
    }

    #[tokio::test]
    async fn unknown_message_recovery_and_validation_rollback() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut framed = Framed::new(&mut stream, PlaintextCodec::default());

            let Message::SetupConnection(_) = framed.next().await.unwrap().unwrap() else {
                panic!()
            };
            let mut raw = FrameHeader::new(0, 0xFE, 2).unwrap().to_bytes().to_vec();
            raw.extend_from_slice(&[0xAA, 0xBB]);
            framed.get_mut().write_all(&raw).await.unwrap();
            send_msg(
                &mut framed,
                SetupConnectionSuccess {
                    used_version: 2,
                    flags: 0,
                },
            )
            .await;

            let Message::SubmitSharesExtended(sub) = framed.next().await.unwrap().unwrap() else {
                panic!()
            };
            assert_eq!(sub.sequence_number, 1);
            send_msg(
                &mut framed,
                SubmitSharesSuccess {
                    channel_id: sub.channel_id,
                    last_sequence_number: sub.sequence_number,
                    new_submits_accepted_count: 1,
                    new_shares_sum: 1,
                },
            )
            .await;
        });

        let (client, _) = connect_plain(addr, Duration::from_secs(5)).await;
        let (setup_ok, _, setup_bytes) =
            client.setup_connection(ClientFlags::empty()).await.unwrap();
        assert_eq!(
            (setup_ok.used_version, setup_bytes),
            (2, FRAME_HEADER_LEN + 6)
        );

        assert!(matches!(
            client
                .submit_shares_extended(SubmitExtended {
                    channel_id: 1,
                    job_id: 1,
                    nonce: 1,
                    ntime: 1,
                    version: 0x2000_0000,
                    extranonce: vec![0u8; 33],
                })
                .await,
            Err(ClientError::Protocol {
                source: Error::BytesTooLong { len: 33, max: 32 }
            })
        ));

        let (ack, _) = client
            .submit_shares_extended(SubmitExtended {
                channel_id: 1,
                job_id: 1,
                nonce: 42,
                ntime: 1_750_000_000,
                version: 0x2000_0000,
                extranonce: vec![0, 0, 0, 1],
            })
            .await
            .unwrap();
        assert_eq!(ack.new_submits_accepted_count, 1);
    }
}
