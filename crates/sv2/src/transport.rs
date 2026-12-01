use {
    super::*,
    bytes::{Buf, BytesMut},
    noise::DecryptInPlace,
    tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    tokio_util::codec::{Decoder, Encoder},
};

const MAX_RESERVE_STEP: usize = 64 * 1024;

pub async fn handshake_initiator<S>(
    mut stream: S,
    authority: AuthorityPublicKey,
) -> Result<(S, NoiseTransport)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (initiator, act1) = Initiator::new(authority);

    stream.write_all(&act1).await?;
    stream.flush().await?;

    let mut act2 = [0u8; ACT2_LEN];

    stream.read_exact(&mut act2).await?;

    let transport = initiator.finish(&act2)?;

    Ok((stream, transport))
}

pub async fn handshake_responder<S>(
    mut stream: S,
    responder: Responder,
) -> Result<(S, NoiseTransport)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut act1 = [0u8; ACT1_LEN];

    stream.read_exact(&mut act1).await?;

    let (act2, transport) = responder.respond(&act1)?;

    stream.write_all(&act2).await?;
    stream.flush().await?;

    Ok((stream, transport))
}

pub struct PlaintextCodec {
    max_payload_len: usize,
}

impl PlaintextCodec {
    pub fn new(max_payload_len: usize) -> Self {
        Self { max_payload_len }
    }
}

impl Default for PlaintextCodec {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_MINING_PAYLOAD)
    }
}

impl Decoder for PlaintextCodec {
    type Item = Message;
    type Error = Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>> {
        if src.len() < FRAME_HEADER_LEN {
            return Ok(None);
        }
        let header = FrameHeader::from_bytes(&src[..FRAME_HEADER_LEN])?;
        let payload_len = header.msg_length() as usize;
        if payload_len > self.max_payload_len {
            return Err(Error::PayloadTooLarge {
                len: payload_len,
                max: self.max_payload_len,
            });
        }
        let total = FRAME_HEADER_LEN + payload_len;
        if src.len() < total {
            src.reserve((total - src.len()).min(MAX_RESERVE_STEP));
            return Ok(None);
        }
        src.advance(FRAME_HEADER_LEN);
        let payload = src.split_to(payload_len);
        Ok(Some(Message::from_frame(header, &payload)?))
    }

    fn decode_eof(&mut self, buf: &mut BytesMut) -> Result<Option<Self::Item>> {
        match self.decode(buf)? {
            Some(msg) => Ok(Some(msg)),
            None => {
                if buf.is_empty() {
                    Ok(None)
                } else if buf.len() < FRAME_HEADER_LEN {
                    Err(Error::UnexpectedEof {
                        needed: FRAME_HEADER_LEN,
                        remaining: buf.len(),
                    })
                } else {
                    let header = FrameHeader::from_bytes(&buf[..FRAME_HEADER_LEN])?;
                    Err(Error::UnexpectedEof {
                        needed: header.msg_length() as usize,
                        remaining: buf.len() - FRAME_HEADER_LEN,
                    })
                }
            }
        }
    }
}

impl Encoder<&Message> for PlaintextCodec {
    type Error = Error;

    fn encode(&mut self, item: &Message, dst: &mut BytesMut) -> Result {
        let frame = item.to_frame()?;
        dst.reserve(FRAME_HEADER_LEN + frame.payload().len());
        dst.extend_from_slice(&frame.header().to_bytes());
        dst.extend_from_slice(frame.payload());
        Ok(())
    }
}

impl Encoder<Message> for PlaintextCodec {
    type Error = Error;

    fn encode(&mut self, item: Message, dst: &mut BytesMut) -> Result {
        self.encode(&item, dst)
    }
}

impl Encoder<&Message> for NoiseEncryptor {
    type Error = Error;

    fn encode(&mut self, item: &Message, dst: &mut BytesMut) -> Result {
        let frame = item.to_frame()?;
        let total = self.encrypt_frame_len(frame.header(), frame.payload())?;
        let start = dst.len();
        dst.resize(start + total, 0);
        if let Err(err) =
            self.encrypt_frame_unchecked(frame.header(), frame.payload(), &mut dst[start..])
        {
            dst.truncate(start);
            return Err(err);
        }
        Ok(())
    }
}

impl Encoder<Message> for NoiseEncryptor {
    type Error = Error;

    fn encode(&mut self, item: Message, dst: &mut BytesMut) -> Result {
        self.encode(&item, dst)
    }
}

impl Decoder for NoiseDecryptor {
    type Item = Message;
    type Error = Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>> {
        match self.decrypt_next_in_place(src)? {
            DecryptInPlace::Frame {
                consumed,
                header,
                pt_range,
            } => {
                let msg = Message::from_frame(header, &src[pt_range]);
                src.advance(consumed);
                Ok(Some(msg?))
            }
            DecryptInPlace::NeedMore { consumed, needed } => {
                src.advance(consumed);
                src.reserve(needed.min(MAX_RESERVE_STEP));
                Ok(None)
            }
        }
    }

    fn decode_eof(&mut self, buf: &mut BytesMut) -> Result<Option<Self::Item>> {
        match self.decode(buf)? {
            Some(msg) => Ok(Some(msg)),
            None => {
                if let Some((_, ct_len)) = self.pending_header() {
                    Err(Error::UnexpectedEof {
                        needed: ct_len,
                        remaining: buf.len(),
                    })
                } else if !buf.is_empty() {
                    Err(Error::UnexpectedEof {
                        needed: ENCRYPTED_HEADER_LEN,
                        remaining: buf.len(),
                    })
                } else {
                    Ok(None)
                }
            }
        }
    }
}

impl Decoder for NoiseTransport {
    type Item = Message;
    type Error = Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>> {
        self.decryptor_mut().decode(src)
    }

    fn decode_eof(&mut self, buf: &mut BytesMut) -> Result<Option<Self::Item>> {
        self.decryptor_mut().decode_eof(buf)
    }
}

impl Encoder<&Message> for NoiseTransport {
    type Error = Error;

    fn encode(&mut self, item: &Message, dst: &mut BytesMut) -> Result {
        self.encryptor_mut().encode(item, dst)
    }
}

impl Encoder<Message> for NoiseTransport {
    type Error = Error;

    fn encode(&mut self, item: Message, dst: &mut BytesMut) -> Result {
        self.encryptor_mut().encode(&item, dst)
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        futures::{SinkExt, StreamExt},
        pretty_assertions::assert_eq,
        tokio_util::codec::{Framed, FramedRead, FramedWrite},
    };

    fn unix_now() -> u32 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as u32
    }

    fn handshake_pair() -> (NoiseTransport, NoiseTransport) {
        let authority = generate_keypair();
        let static_kp = generate_keypair();
        let authority_pk = AuthorityPublicKey::from_keypair(&authority);
        let now = unix_now();

        let (init, act1) = Initiator::new(authority_pk);
        let resp = Responder::from_authority(&authority, static_kp, now - 60, now + 3600);
        let (act2, resp_t) = resp.respond(&act1).unwrap();
        let init_t = init.finish(&act2).unwrap();
        (init_t, resp_t)
    }

    #[tokio::test]
    async fn noise_handshake_and_split_framed_session() {
        let authority = generate_keypair();
        let static_kp = generate_keypair();
        let authority_pk = AuthorityPublicKey::from_keypair(&authority);
        let now = unix_now();

        let (client_io, server_io) = tokio::io::duplex(4096);
        let responder = Responder::from_authority(&authority, static_kp, now - 60, now + 3600);

        let ((client_io, client_transport), (server_io, server_transport)) = tokio::try_join!(
            handshake_initiator(client_io, authority_pk),
            handshake_responder(server_io, responder),
        )
        .unwrap();

        let (c_read, c_write) = tokio::io::split(client_io);
        let (s_read, s_write) = tokio::io::split(server_io);

        let (c_enc, c_dec) = client_transport.into_split();
        let (s_enc, s_dec) = server_transport.into_split();

        let mut client_tx = FramedWrite::new(c_write, c_enc);
        let mut client_rx = FramedRead::new(c_read, c_dec);
        let mut server_tx = FramedWrite::new(s_write, s_enc);
        let mut server_rx = FramedRead::new(s_read, s_dec);

        let setup = Message::from(SetupConnection {
            protocol: Protocol::Mining,
            min_version: 2,
            max_version: 2,
            flags: ClientFlags::REQUIRES_VERSION_ROLLING.bits(),
            endpoint_host: "foo".into(),
            endpoint_port: 34254,
            vendor: "bar".into(),
            hardware_version: "baz".into(),
            firmware: "qux".into(),
            device_id: "".into(),
        });
        let setup_ok = Message::from(SetupConnectionSuccess {
            used_version: 2,
            flags: 0,
        });
        let large_ext_job = Message::from(NewExtendedMiningJob {
            channel_id: 2,
            job_id: 1,
            ntime_start: None,
            version: 0x2000_0000,
            version_rolling_allowed: true,
            merkle_path: vec![U256([0x12; 32]); 12],
            coinbase_tx_prefix: vec![0xAA; 40_000],
            coinbase_tx_suffix: vec![0xBB; 40_000],
        });
        let submit = Message::from(SubmitSharesExtended {
            channel_id: 2,
            sequence_number: 1,
            job_id: 1,
            nonce: 42,
            ntime: now,
            version: 0x2000_0000,
            extranonce: vec![1, 2, 3, 4],
        });

        let expected_setup = setup.clone();
        let expected_submit = submit.clone();
        let server_task = tokio::spawn(async move {
            assert_eq!(server_rx.next().await.unwrap().unwrap(), expected_setup);
            server_tx.send(setup_ok).await.unwrap();
            server_tx.send(large_ext_job).await.unwrap();
            assert_eq!(server_rx.next().await.unwrap().unwrap(), expected_submit);
        });

        client_tx.send(setup).await.unwrap();

        assert_eq!(
            client_rx.next().await.unwrap().unwrap(),
            Message::from(SetupConnectionSuccess {
                used_version: 2,
                flags: 0,
            })
        );

        let got_job = client_rx.next().await.unwrap().unwrap();
        match got_job {
            Message::NewExtendedMiningJob(j) => {
                assert_eq!(j.coinbase_tx_prefix.len(), 40_000);
                assert_eq!(j.coinbase_tx_suffix.len(), 40_000);
                assert_eq!(j.merkle_path.len(), 12);
            }
            other => panic!("unexpected message: {other:?}"),
        }

        client_tx.send(submit).await.unwrap();

        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn noise_transport_framed_encoder_and_decoder_roundtrip() {
        let (init_t, resp_t) = handshake_pair();
        let (client_io, server_io) = tokio::io::duplex(1024);
        let mut client = Framed::new(client_io, init_t);
        let mut server = Framed::new(server_io, resp_t);

        let m1 = Message::from(SetupConnectionSuccess {
            used_version: 2,
            flags: 0,
        });
        let m2 = Message::from(SetTarget {
            channel_id: 1,
            target: U256([0x11; 32]),
        });

        client.send(&m1).await.unwrap();
        client.send(m2.clone()).await.unwrap();

        assert_eq!(server.next().await.unwrap().unwrap(), m1);
        assert_eq!(server.next().await.unwrap().unwrap(), m2);
    }

    #[tokio::test]
    async fn noise_transport_handles_trickle_reads() {
        let (init_t, resp_t) = handshake_pair();
        let (mut c_enc, _) = init_t.into_split();
        let msg = Message::from(OpenStandardMiningChannel {
            request_id: 7,
            user_identity: "foo".into(),
            nominal_hash_rate: 50e12,
            max_target: U256([0xFF; 32]),
        });
        let ct = c_enc.encrypt_message(&msg).unwrap();

        let (mut writer, reader) = tokio::io::duplex(64);
        let mut framed = Framed::new(reader, resp_t);

        let drip = tokio::spawn(async move {
            for chunk in ct.chunks(7) {
                writer.write_all(chunk).await.unwrap();
                writer.flush().await.unwrap();
                tokio::task::yield_now().await;
            }
        });

        let decoded = framed.next().await.unwrap().unwrap();
        assert_eq!(decoded, msg);
        drip.await.unwrap();
    }

    #[tokio::test]
    async fn plaintext_codec_roundtrip() {
        let (a, b) = tokio::io::duplex(1024);
        let mut tx = Framed::new(a, PlaintextCodec::default());
        let mut rx = Framed::new(b, PlaintextCodec::default());

        let msg = Message::from(SetNewPrevHash {
            channel_id: 0,
            job_id: 42,
            prev_hash: U256([0xEE; 32]),
            ntime_start: 1_750_000_000,
            nbits: 0x1D00_FFFF,
        });
        tx.send(&msg).await.unwrap();
        assert_eq!(rx.next().await.unwrap().unwrap(), msg);
    }

    #[test]
    fn codecs_decode_back_to_back_and_recover_from_message_errors() {
        let m1 = Message::from(SetupConnectionSuccess {
            used_version: 2,
            flags: 0,
        });
        let m2 = Message::from(SetTarget {
            channel_id: 3,
            target: U256([0x22; 32]),
        });
        let bad_hdr = FrameHeader::new(0, 0xFE, 2).unwrap();

        let mut plain_buf = BytesMut::new();
        let mut plain = PlaintextCodec::default();
        plain.encode(&m1, &mut plain_buf).unwrap();
        plain_buf.extend_from_slice(&bad_hdr.to_bytes());
        plain_buf.extend_from_slice(&[0xAA, 0xBB]);
        plain.encode(&m2, &mut plain_buf).unwrap();

        assert_eq!(plain.decode(&mut plain_buf).unwrap(), Some(m1.clone()));
        assert!(matches!(
            plain.decode(&mut plain_buf),
            Err(Error::UnknownMessage {
                extension_type: 0,
                msg_type: 0xFE
            })
        ));
        assert_eq!(plain.decode(&mut plain_buf).unwrap(), Some(m2.clone()));
        assert!(plain_buf.is_empty());

        let (init_t, resp_t) = handshake_pair();
        let (mut enc, mut dec) = (init_t.into_split().0, resp_t.into_split().1);
        let mut noise_buf = BytesMut::new();
        enc.encode(&m1, &mut noise_buf).unwrap();
        noise_buf.extend_from_slice(&enc.encrypt_frame(bad_hdr, &[0xAA, 0xBB]).unwrap());
        enc.encode(&m2, &mut noise_buf).unwrap();

        assert_eq!(dec.decode(&mut noise_buf).unwrap(), Some(m1));
        assert!(matches!(
            dec.decode(&mut noise_buf),
            Err(Error::UnknownMessage {
                extension_type: 0,
                msg_type: 0xFE
            })
        ));
        assert_eq!(dec.decode(&mut noise_buf).unwrap(), Some(m2));
        assert!(noise_buf.is_empty());
    }

    #[tokio::test]
    async fn noise_decryptor_rejects_eof_after_encrypted_header() {
        let (init_t, resp_t) = handshake_pair();
        let (mut c_enc, _) = init_t.into_split();
        let msg = Message::from(SetupConnectionSuccess {
            used_version: 2,
            flags: 0,
        });
        let ct = c_enc.encrypt_message(&msg).unwrap();

        let (mut writer, reader) = tokio::io::duplex(64);
        let mut framed = Framed::new(reader, resp_t);

        writer.write_all(&ct[..ENCRYPTED_HEADER_LEN]).await.unwrap();
        drop(writer);

        let err = framed.next().await.unwrap().unwrap_err();
        assert!(matches!(
            err,
            Error::UnexpectedEof {
                needed: 22,
                remaining: 0
            }
        ));
    }

    #[tokio::test]
    async fn handshake_cancellation_drops_stream() {
        let authority = generate_keypair();
        let authority_pk = AuthorityPublicKey::from_keypair(&authority);
        let (client_io, mut server_io) = tokio::io::duplex(64);

        let mut fut = Box::pin(handshake_initiator(client_io, authority_pk));
        tokio::select! {
            _ = &mut fut => panic!("handshake should not complete without responder"),
            res = async {
                let mut act1 = [0u8; ACT1_LEN];
                server_io.read_exact(&mut act1).await.unwrap();
            } => {
                res
            }
        }
        drop(fut);

        let mut buf = [0u8; 1];
        assert_eq!(server_io.read(&mut buf).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn plaintext_codec_trickle_cap_and_eof_errors() {
        let msg = Message::from(SetupConnectionSuccess {
            used_version: 2,
            flags: 0,
        });
        let wire = msg.to_frame().unwrap().to_bytes();

        let (mut writer, reader) = tokio::io::duplex(64);
        let mut framed = Framed::new(reader, PlaintextCodec::default());
        let drip = tokio::spawn(async move {
            for chunk in wire.chunks(2) {
                writer.write_all(chunk).await.unwrap();
                writer.flush().await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        assert_eq!(framed.next().await.unwrap().unwrap(), msg);
        assert!(framed.next().await.is_none());
        drip.await.unwrap();

        let (mut writer, reader) = tokio::io::duplex(64);
        let mut framed = Framed::new(reader, PlaintextCodec::new(4));
        writer
            .write_all(&msg.to_frame().unwrap().to_bytes())
            .await
            .unwrap();
        drop(writer);
        assert!(matches!(
            framed.next().await.unwrap(),
            Err(Error::PayloadTooLarge { len: 6, max: 4 })
        ));

        let (mut writer, reader) = tokio::io::duplex(64);
        let mut framed = Framed::new(reader, PlaintextCodec::default());
        writer.write_all(&[0, 0, 0]).await.unwrap();
        drop(writer);
        assert!(matches!(
            framed.next().await.unwrap(),
            Err(Error::UnexpectedEof {
                needed: FRAME_HEADER_LEN,
                remaining: 3
            })
        ));

        let (mut writer, reader) = tokio::io::duplex(64);
        let mut framed = Framed::new(reader, PlaintextCodec::default());
        let full = msg.to_frame().unwrap().to_bytes();
        writer
            .write_all(&full[..FRAME_HEADER_LEN + 2])
            .await
            .unwrap();
        drop(writer);
        assert!(matches!(
            framed.next().await.unwrap(),
            Err(Error::UnexpectedEof {
                needed: 6,
                remaining: 2
            })
        ));
    }

    #[tokio::test]
    async fn noise_decryptor_empty_payload_partial_header_eof_and_poisoning() {
        let (init_t, resp_t) = handshake_pair();
        let (c_enc, _) = init_t.into_split();
        let (_, s_dec) = resp_t.into_split();

        let (client_io, server_io) = tokio::io::duplex(128);
        let mut tx = FramedWrite::new(client_io, c_enc);
        let mut rx = FramedRead::new(server_io, s_dec);

        let empty_ext = Message::Unknown(Frame::new(0x4001, 0x01, Vec::new()).unwrap());
        tx.send(&empty_ext).await.unwrap();
        drop(tx);

        assert_eq!(rx.next().await.unwrap().unwrap(), empty_ext);
        assert!(rx.next().await.is_none());

        let (_, resp_t) = handshake_pair();
        let (mut writer, reader) = tokio::io::duplex(64);
        let mut framed = Framed::new(reader, resp_t);
        writer.write_all(&[0xAA; 10]).await.unwrap();
        drop(writer);
        assert!(matches!(
            framed.next().await.unwrap(),
            Err(Error::UnexpectedEof {
                needed: ENCRYPTED_HEADER_LEN,
                remaining: 10
            })
        ));

        let (_, mut resp_t) = handshake_pair();
        let mut buf = BytesMut::from(&[0xEE; 64][..]);
        assert!(matches!(resp_t.decode(&mut buf), Err(Error::Aead)));
        assert!(matches!(
            resp_t.decode(&mut buf),
            Err(Error::TransportPoisoned)
        ));
    }

    #[tokio::test]
    async fn handshake_error_paths() {
        let authority = generate_keypair();
        let wrong_authority = generate_keypair();
        let static_kp = generate_keypair();
        let now = unix_now();

        let (client_io, server_io) = tokio::io::duplex(512);
        let responder = Responder::from_authority(&authority, static_kp, now - 60, now + 3600);
        let (client_res, server_res) = tokio::join!(
            handshake_initiator(
                client_io,
                AuthorityPublicKey::from_keypair(&wrong_authority)
            ),
            handshake_responder(server_io, responder),
        );
        assert!(matches!(
            client_res,
            Err(Error::InvalidCertificate {
                reason: "signature verification failed"
            })
        ));
        assert!(server_res.is_ok());

        let (client_io, server_io) = tokio::io::duplex(64);
        drop(server_io);
        assert!(matches!(
            handshake_initiator(client_io, AuthorityPublicKey::from_keypair(&authority)).await,
            Err(Error::Io { .. })
        ));

        let (client_io, server_io) = tokio::io::duplex(64);
        drop(client_io);
        let responder = Responder::from_authority(&authority, static_kp, now - 60, now + 3600);
        assert!(matches!(
            handshake_responder(server_io, responder).await,
            Err(Error::Io { .. })
        ));
    }
}
