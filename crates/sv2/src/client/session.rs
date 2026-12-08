use super::*;

const MAX_PENDING_REQUESTS: usize = 1024;
const MAX_WRITE_BATCH: usize = 64;

pub(super) enum ClientEncoder {
    Noise(NoiseEncryptor),
    Plaintext(PlaintextCodec),
}

impl Encoder<Message> for ClientEncoder {
    type Error = Error;

    fn encode(&mut self, item: Message, dst: &mut BytesMut) -> crate::Result {
        match self {
            Self::Noise(enc) => enc.encode(item, dst),
            Self::Plaintext(codec) => codec.encode(item, dst),
        }
    }
}

enum InnerDecoder {
    Noise(NoiseDecryptor),
    Plaintext(PlaintextCodec),
}

pub(super) struct CountingDecoder {
    inner: InnerDecoder,
    pending_bytes: usize,
}

impl CountingDecoder {
    pub(super) fn noise(dec: NoiseDecryptor) -> Self {
        Self {
            inner: InnerDecoder::Noise(dec),
            pending_bytes: 0,
        }
    }

    pub(super) fn plaintext(codec: PlaintextCodec) -> Self {
        Self {
            inner: InnerDecoder::Plaintext(codec),
            pending_bytes: 0,
        }
    }

    fn track(
        &mut self,
        buf: &mut BytesMut,
        mut decode: impl FnMut(&mut InnerDecoder, &mut BytesMut) -> crate::Result<Option<Message>>,
    ) -> crate::Result<Option<(Message, usize)>> {
        loop {
            let before = buf.len();
            let result = decode(&mut self.inner, buf);
            self.pending_bytes += before.saturating_sub(buf.len());
            match result {
                Ok(Some(msg)) => return Ok(Some((msg, std::mem::take(&mut self.pending_bytes)))),
                Ok(None) => return Ok(None),
                Err(Error::UnknownMessage {
                    extension_type,
                    msg_type,
                }) => {
                    self.pending_bytes = 0;
                    warn!(
                        "Ignoring unknown SV2 message ext=0x{extension_type:04x} type=0x{msg_type:02x}"
                    );
                }
                Err(err) => {
                    self.pending_bytes = 0;
                    return Err(err);
                }
            }
        }
    }
}

impl Decoder for CountingDecoder {
    type Item = (Message, usize);
    type Error = Error;

    fn decode(&mut self, src: &mut BytesMut) -> crate::Result<Option<Self::Item>> {
        self.track(src, |inner, buf| match inner {
            InnerDecoder::Noise(dec) => dec.decode(buf),
            InnerDecoder::Plaintext(codec) => codec.decode(buf),
        })
    }

    fn decode_eof(&mut self, buf: &mut BytesMut) -> crate::Result<Option<Self::Item>> {
        self.track(buf, |inner, buf| match inner {
            InnerDecoder::Noise(dec) => dec.decode_eof(buf),
            InnerDecoder::Plaintext(codec) => codec.decode_eof(buf),
        })
    }
}

pub(super) enum Command {
    Request {
        message: Message,
        respond_to: oneshot::Sender<Result<(Message, usize)>>,
    },
    OneWay {
        message: Message,
        respond_to: oneshot::Sender<Result>,
    },
}

struct PendingEntry {
    respond_to: oneshot::Sender<Result<(Message, usize)>>,
    deadline: Instant,
}

impl PendingEntry {
    fn is_expired(&self, now: Instant) -> bool {
        now > self.deadline || self.respond_to.is_closed()
    }

    fn fail(self, err: ClientError) {
        let _ = self.respond_to.send(Err(err));
    }
}

#[derive(Default)]
struct ChannelSubmits {
    next_seq: u32,
    last_sent_seq: Option<u32>,
    pending: VecDeque<(u32, PendingEntry)>,
}

impl ChannelSubmits {
    fn next_sequence_number(&mut self) -> (u32, Option<u32>) {
        let prev_last_sent = self.last_sent_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.last_sent_seq = Some(self.next_seq);
        (self.next_seq, prev_last_sent)
    }

    fn evict_expired(&mut self, now: Instant) {
        while self
            .pending
            .front()
            .is_some_and(|(_, entry)| entry.is_expired(now))
        {
            if let Some((_, entry)) = self.pending.pop_front() {
                entry.fail(ClientError::RequestExpired);
            }
        }
    }

    fn resolve_success(&mut self, ok: SubmitSharesSuccess, bytes_read: usize) -> usize {
        let Some(last_sent) = self.last_sent_seq else {
            return 0;
        };
        if last_sent.wrapping_sub(ok.last_sequence_number) >= 0x8000_0000 {
            return 0;
        }
        let mut resolved = 0;
        while let Some(&(seq, _)) = self.pending.front() {
            if ok.last_sequence_number.wrapping_sub(seq) < 0x8000_0000 {
                if let Some((_, entry)) = self.pending.pop_front() {
                    let _ = entry.respond_to.send(Ok((Message::from(ok), bytes_read)));
                    resolved += 1;
                }
            } else {
                break;
            }
        }
        resolved
    }

    fn resolve_error(&mut self, err: SubmitSharesError) -> bool {
        let Some(pos) = self
            .pending
            .iter()
            .position(|(seq, _)| *seq == err.sequence_number)
        else {
            return false;
        };
        if let Some((_, entry)) = self.pending.remove(pos) {
            entry.fail(ClientError::SubmitRejected {
                channel_id: err.channel_id,
                sequence_number: err.sequence_number,
                error_code: err.error_code,
            });
        }
        true
    }

    fn rollback(&mut self, seq: u32, prev_last_sent: Option<u32>) -> Option<PendingEntry> {
        if self.pending.back().is_some_and(|(s, _)| *s == seq) {
            self.next_seq = seq.wrapping_sub(1);
            self.last_sent_seq = prev_last_sent;
            self.pending.pop_back().map(|(_, entry)| entry)
        } else {
            None
        }
    }
}

#[derive(Default)]
pub(super) struct PendingState {
    disconnected: bool,
    request_id: u32,
    pending_setup: Option<PendingEntry>,
    pending_open: HashMap<u32, PendingEntry>,
    pending_submits: HashMap<u32, ChannelSubmits>,
}

enum Registered {
    Setup,
    Open(u32),
    Submit {
        channel_id: u32,
        seq: u32,
        prev_last_sent: Option<u32>,
    },
    OneWay(oneshot::Sender<Result>),
}

impl PendingState {
    fn pending_count(&self) -> usize {
        usize::from(self.pending_setup.is_some())
            + self.pending_open.len()
            + self
                .pending_submits
                .values()
                .map(|c| c.pending.len())
                .sum::<usize>()
    }

    fn evict_expired(&mut self, now: Instant) {
        if self
            .pending_setup
            .as_ref()
            .is_some_and(|e| e.is_expired(now))
            && let Some(entry) = self.pending_setup.take()
        {
            entry.fail(ClientError::RequestExpired);
        }

        let expired_open = self
            .pending_open
            .iter()
            .filter(|(_, e)| e.is_expired(now))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in expired_open {
            if let Some(entry) = self.pending_open.remove(&id) {
                entry.fail(ClientError::RequestExpired);
            }
        }

        for channel in self.pending_submits.values_mut() {
            channel.evict_expired(now);
        }
    }

    fn register(&mut self, command: Command, deadline: Instant) -> Option<(Message, Registered)> {
        if self.disconnected {
            match command {
                Command::Request { respond_to, .. } => {
                    let _ = respond_to.send(Err(ClientError::Disconnected));
                }
                Command::OneWay { respond_to, .. } => {
                    let _ = respond_to.send(Err(ClientError::Disconnected));
                }
            }
            return None;
        }

        let (mut message, respond_to) = match command {
            Command::OneWay {
                message,
                respond_to,
            } => return Some((message, Registered::OneWay(respond_to))),
            Command::Request {
                message,
                respond_to,
            } => (message, respond_to),
        };

        let entry = PendingEntry {
            respond_to,
            deadline,
        };

        let registered = match &mut message {
            Message::SetupConnection(_) => {
                if self.pending_setup.is_some() {
                    entry.fail(ClientError::SetupAlreadyPending);
                    return None;
                }
                self.pending_setup = Some(entry);
                Registered::Setup
            }
            Message::OpenExtendedMiningChannel(m) => {
                let id = self.register_open(entry)?;
                m.request_id = id;
                Registered::Open(id)
            }
            Message::SubmitSharesExtended(m) => {
                let (seq, prev_last_sent) = self.register_submit(m.channel_id, entry)?;
                m.sequence_number = seq;
                Registered::Submit {
                    channel_id: m.channel_id,
                    seq,
                    prev_last_sent,
                }
            }
            _ => unreachable!("unsupported SV2 request message"),
        };

        Some((message, registered))
    }

    fn register_open(&mut self, entry: PendingEntry) -> Option<u32> {
        if self.pending_count() >= MAX_PENDING_REQUESTS {
            entry.fail(ClientError::TooManyPendingRequests);
            return None;
        }
        let id = self.request_id;
        self.request_id = self.request_id.wrapping_add(1);
        self.pending_open.insert(id, entry);
        Some(id)
    }

    fn register_submit(
        &mut self,
        channel_id: u32,
        entry: PendingEntry,
    ) -> Option<(u32, Option<u32>)> {
        if self.pending_count() >= MAX_PENDING_REQUESTS {
            entry.fail(ClientError::TooManyPendingRequests);
            return None;
        }
        let channel = self.pending_submits.entry(channel_id).or_default();
        let (seq, prev_last_sent) = channel.next_sequence_number();
        channel.pending.push_back((seq, entry));
        Some((seq, prev_last_sent))
    }

    fn rollback(&mut self, registered: Registered, err: Error) {
        let err = ClientError::Protocol { source: err };
        match registered {
            Registered::Setup => {
                if let Some(entry) = self.pending_setup.take() {
                    entry.fail(err);
                }
            }
            Registered::Open(id) => {
                if let Some(entry) = self.pending_open.remove(&id) {
                    entry.fail(err);
                }
            }
            Registered::Submit {
                channel_id,
                seq,
                prev_last_sent,
            } => {
                if let Some(channel) = self.pending_submits.get_mut(&channel_id)
                    && let Some(entry) = channel.rollback(seq, prev_last_sent)
                {
                    entry.fail(err);
                }
            }
            Registered::OneWay(respond_to) => {
                let _ = respond_to.send(Err(err));
            }
        }
    }

    fn fail_all(&mut self) {
        self.disconnected = true;

        if let Some(entry) = self.pending_setup.take() {
            entry.fail(ClientError::Disconnected);
        }
        for (_, entry) in std::mem::take(&mut self.pending_open) {
            entry.fail(ClientError::Disconnected);
        }
        for (_, channel) in std::mem::take(&mut self.pending_submits) {
            for (_, entry) in channel.pending {
                entry.fail(ClientError::Disconnected);
            }
        }
    }

    fn dispatch(&mut self, msg: Message, bytes_read: usize) -> Option<Event> {
        match msg {
            Message::SetupConnectionSuccess(_) => {
                if let Some(entry) = self.pending_setup.take() {
                    let _ = entry.respond_to.send(Ok((msg, bytes_read)));
                } else {
                    warn!("Unmatched SetupConnection.Success");
                }
                None
            }
            Message::SetupConnectionError(err) => {
                if let Some(entry) = self.pending_setup.take() {
                    entry.fail(ClientError::SetupRejected {
                        flags: err.flags,
                        error_code: err.error_code,
                    });
                } else {
                    warn!("Unmatched SetupConnection.Error: {}", err.error_code);
                }
                None
            }
            Message::OpenExtendedMiningChannelSuccess(ref ok) => {
                self.resolve_open(ok.request_id, Ok((msg, bytes_read)));
                None
            }
            Message::OpenMiningChannelError(err) => {
                self.resolve_open(
                    err.request_id,
                    Err(ClientError::OpenChannelRejected {
                        error_code: err.error_code,
                    }),
                );
                None
            }
            Message::SubmitSharesSuccess(ok) => {
                let resolved = self
                    .pending_submits
                    .get_mut(&ok.channel_id)
                    .map(|ch| ch.resolve_success(ok, bytes_read))
                    .unwrap_or(0);
                if resolved == 0 {
                    warn!(
                        "Unmatched SubmitShares.Success channel={} last_seq={}",
                        ok.channel_id, ok.last_sequence_number
                    );
                }
                None
            }
            Message::SubmitSharesError(err) => {
                let matched = self
                    .pending_submits
                    .get_mut(&err.channel_id)
                    .is_some_and(|ch| ch.resolve_error(err.clone()));
                if !matched {
                    warn!(
                        "Unmatched SubmitShares.Error channel={} seq={}: {}",
                        err.channel_id, err.sequence_number, err.error_code
                    );
                }
                None
            }
            Message::NewExtendedMiningJob(m) => Some(Event::NewExtendedMiningJob(m)),
            Message::SetNewPrevHash(m) => Some(Event::SetNewPrevHash(m)),
            Message::SetTarget(m) => Some(Event::SetTarget(m)),
            Message::SetExtranoncePrefix(m) => Some(Event::SetExtranoncePrefix(m)),
            Message::SetGroupChannel(m) => Some(Event::SetGroupChannel(m)),
            Message::CloseChannel(m) => Some(Event::CloseChannel(m)),
            Message::ChannelEndpointChanged(m) => Some(Event::ChannelEndpointChanged(m)),
            Message::Reconnect(m) => Some(Event::Reconnect(m)),
            Message::UpdateChannelError(m) => Some(Event::UpdateChannelError(m)),
            other => {
                warn!("Unhandled SV2 message: {}", other.name());
                None
            }
        }
    }

    fn resolve_open(&mut self, request_id: u32, result: Result<(Message, usize)>) {
        if let Some(entry) = self.pending_open.remove(&request_id) {
            let _ = entry.respond_to.send(result);
        } else {
            warn!("Unmatched OpenMiningChannel response request_id={request_id}");
        }
    }
}

fn is_fatal_write_error(err: &Error) -> bool {
    matches!(
        err,
        Error::Io { .. } | Error::Aead | Error::NonceExhausted | Error::TransportPoisoned
    )
}

async fn write_batch(
    writer: &mut FramedWrite<tokio::net::tcp::OwnedWriteHalf, ClientEncoder>,
    batch: &mut Vec<Command>,
    one_way_acks: &mut Vec<oneshot::Sender<Result>>,
    pending: &Mutex<PendingState>,
    timeout: Duration,
    cancel: &CancellationToken,
) -> bool {
    let now = Instant::now();
    let req_deadline = now + timeout;
    let io_deadline = tokio::time::Instant::now() + timeout;
    pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .evict_expired(now);

    let mut has_buffered = false;
    for cmd in batch.drain(..) {
        let Some((msg, registered)) = pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .register(cmd, req_deadline)
        else {
            continue;
        };

        let feed_result = tokio::select! {
            biased;
            _ = cancel.cancelled() => return false,
            res = tokio::time::timeout_at(io_deadline, writer.feed(msg)) => res,
        };

        match feed_result {
            Ok(Ok(())) => {
                has_buffered = true;
                if let Registered::OneWay(tx) = registered {
                    one_way_acks.push(tx);
                }
            }
            Ok(Err(err)) if !is_fatal_write_error(&err) => {
                pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .rollback(registered, err);
            }
            Ok(Err(err)) => {
                error!("SV2 write error: {err}");
                return false;
            }
            Err(source) => {
                error!("SV2 write timeout: {source}");
                return false;
            }
        }
    }

    if !has_buffered {
        return true;
    }

    let flush_result = tokio::select! {
        biased;
        _ = cancel.cancelled() => return false,
        res = tokio::time::timeout_at(io_deadline, writer.flush()) => res,
    };

    match flush_result {
        Ok(Ok(())) => {
            for tx in one_way_acks.drain(..) {
                let _ = tx.send(Ok(()));
            }
            true
        }
        Ok(Err(err)) => {
            error!("SV2 flush error: {err}");
            false
        }
        Err(source) => {
            error!("SV2 flush timeout: {source}");
            false
        }
    }
}

pub(super) async fn writer_task(
    mut writer: FramedWrite<tokio::net::tcp::OwnedWriteHalf, ClientEncoder>,
    mut rx: mpsc::Receiver<Command>,
    pending: Arc<Mutex<PendingState>>,
    timeout: Duration,
    cancel: CancellationToken,
    done: watch::Sender<bool>,
) {
    let mut batch = Vec::with_capacity(MAX_WRITE_BATCH);
    let mut one_way_acks = Vec::new();

    loop {
        batch.clear();
        one_way_acks.clear();

        let first = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            cmd = rx.recv() => match cmd {
                Some(cmd) => cmd,
                None => break,
            },
        };
        batch.push(first);

        while batch.len() < MAX_WRITE_BATCH {
            match rx.try_recv() {
                Ok(cmd) => batch.push(cmd),
                Err(_) => break,
            }
        }

        if !write_batch(
            &mut writer,
            &mut batch,
            &mut one_way_acks,
            &pending,
            timeout,
            &cancel,
        )
        .await
        {
            break;
        }
    }

    for tx in one_way_acks.drain(..) {
        let _ = tx.send(Err(ClientError::Disconnected));
    }
    cancel.cancel();
    pending.lock().unwrap_or_else(|e| e.into_inner()).fail_all();
    drop(writer);
    let _ = done.send(true);
}

pub(super) async fn reader_task(
    mut reader: FramedRead<tokio::net::tcp::OwnedReadHalf, CountingDecoder>,
    pending: Arc<Mutex<PendingState>>,
    events_tx: mpsc::Sender<Event>,
    cancel: CancellationToken,
    done: watch::Sender<bool>,
) {
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            item = reader.next() => match item {
                Some(Ok((msg, bytes_read))) => {
                    let event = pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .dispatch(msg, bytes_read);
                    if let Some(event) = event {
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => break,
                            res = events_tx.send(event) => {
                                if res.is_err() {
                                    debug!("SV2 event dropped: receiver closed");
                                }
                            }
                        }
                    }
                }
                Some(Err(err)) => {
                    error!("SV2 reader error: {err}");
                    break;
                }
                None => break,
            }
        }
    }

    cancel.cancel();
    pending.lock().unwrap_or_else(|e| e.into_inner()).fail_all();
    let _ = events_tx.try_send(Event::Disconnected);
    drop(reader);
    drop(events_tx);
    let _ = done.send(true);
}

#[cfg(test)]
mod tests {
    use {super::*, pretty_assertions::assert_eq};

    fn ext_submit_cmd(nonce: u32) -> (Command, oneshot::Receiver<Result<(Message, usize)>>) {
        let (respond_to, rx) = oneshot::channel();
        let message = Message::from(SubmitSharesExtended {
            channel_id: 1,
            sequence_number: 0,
            job_id: 1,
            nonce,
            ntime: 1,
            version: 0x2000_0000,
            extranonce: vec![0, 0, 0, 1],
        });
        (
            Command::Request {
                message,
                respond_to,
            },
            rx,
        )
    }

    #[test]
    fn channel_submits_wraparound_rollback_and_rejects_future_ack() {
        let mut ch = ChannelSubmits {
            next_seq: u32::MAX - 1,
            last_sent_seq: None,
            pending: VecDeque::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(10);

        let (tx1, mut rx1) = oneshot::channel();
        let (s1, _) = ch.next_sequence_number();
        assert_eq!(s1, u32::MAX);
        ch.pending.push_back((
            s1,
            PendingEntry {
                respond_to: tx1,
                deadline,
            },
        ));

        let (tx2, mut rx2) = oneshot::channel();
        let (s2, _) = ch.next_sequence_number();
        assert_eq!(s2, 0);
        ch.pending.push_back((
            s2,
            PendingEntry {
                respond_to: tx2,
                deadline,
            },
        ));

        let (tx3, mut rx3) = oneshot::channel();
        let (s3, prev3) = ch.next_sequence_number();
        assert_eq!(s3, 1);
        ch.pending.push_back((
            s3,
            PendingEntry {
                respond_to: tx3,
                deadline,
            },
        ));

        assert!(ch.rollback(s3, prev3).is_some());
        assert_eq!(ch.last_sent_seq, Some(0));
        assert_eq!(ch.next_seq, 0);

        let (s3, _) = ch.next_sequence_number();
        assert_eq!(s3, 1);
        let (tx3_new, mut rx3_new) = oneshot::channel();
        ch.pending.push_back((
            s3,
            PendingEntry {
                respond_to: tx3_new,
                deadline,
            },
        ));
        assert!(rx3.try_recv().is_err());

        assert_eq!(
            ch.resolve_success(
                SubmitSharesSuccess {
                    channel_id: 1,
                    last_sequence_number: 500,
                    new_submits_accepted_count: 1,
                    new_shares_sum: 1,
                },
                16,
            ),
            0
        );
        assert_eq!(
            ch.resolve_success(
                SubmitSharesSuccess {
                    channel_id: 1,
                    last_sequence_number: 0,
                    new_submits_accepted_count: 2,
                    new_shares_sum: 2,
                },
                16,
            ),
            2
        );
        assert!(matches!(
            rx1.try_recv().unwrap().unwrap().0,
            Message::SubmitSharesSuccess(ok) if ok.last_sequence_number == 0
        ));
        assert!(matches!(
            rx2.try_recv().unwrap().unwrap().0,
            Message::SubmitSharesSuccess(ok) if ok.last_sequence_number == 0
        ));
        assert!(rx3_new.try_recv().is_err());
        assert_eq!(ch.pending.len(), 1);
    }

    #[test]
    fn pending_limit_and_closed_receiver_eviction() {
        let mut state = PendingState::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut receivers = Vec::with_capacity(MAX_PENDING_REQUESTS);

        for i in 0..MAX_PENDING_REQUESTS {
            let (cmd, rx) = ext_submit_cmd(i as u32);
            receivers.push(rx);
            assert!(state.register(cmd, deadline).is_some());
        }

        let (cmd, mut rx) = ext_submit_cmd(0);
        assert!(state.register(cmd, deadline).is_none());
        assert!(matches!(
            rx.try_recv().unwrap(),
            Err(ClientError::TooManyPendingRequests)
        ));

        drop(receivers.remove(0));
        state.evict_expired(Instant::now());
        let (cmd, _rx) = ext_submit_cmd(0);
        assert!(state.register(cmd, deadline).is_some());
    }
}
