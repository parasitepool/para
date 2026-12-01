use super::*;

#[derive(Debug, Clone, PartialEq, From)]
pub enum Message {
    SetupConnection(SetupConnection),
    SetupConnectionSuccess(SetupConnectionSuccess),
    SetupConnectionError(SetupConnectionError),
    ChannelEndpointChanged(ChannelEndpointChanged),
    Reconnect(Reconnect),

    OpenStandardMiningChannel(OpenStandardMiningChannel),
    OpenStandardMiningChannelSuccess(OpenStandardMiningChannelSuccess),
    OpenMiningChannelError(OpenMiningChannelError),
    OpenExtendedMiningChannel(OpenExtendedMiningChannel),
    OpenExtendedMiningChannelSuccess(OpenExtendedMiningChannelSuccess),
    NewMiningJob(NewMiningJob),
    UpdateChannel(UpdateChannel),
    UpdateChannelError(UpdateChannelError),
    CloseChannel(CloseChannel),
    SetExtranoncePrefix(SetExtranoncePrefix),
    SubmitSharesStandard(SubmitSharesStandard),
    SubmitSharesExtended(SubmitSharesExtended),
    SubmitSharesSuccess(SubmitSharesSuccess),
    SubmitSharesError(SubmitSharesError),
    NewExtendedMiningJob(NewExtendedMiningJob),
    SetNewPrevHash(SetNewPrevHash),
    SetTarget(SetTarget),
    SetGroupChannel(SetGroupChannel),
    Unknown(Frame),
}

impl Message {
    pub const fn msg_type(&self) -> u8 {
        match self {
            Self::SetupConnection(_) => 0x00,
            Self::SetupConnectionSuccess(_) => 0x01,
            Self::SetupConnectionError(_) => 0x02,
            Self::ChannelEndpointChanged(_) => 0x03,
            Self::Reconnect(_) => 0x04,
            Self::OpenStandardMiningChannel(_) => 0x10,
            Self::OpenStandardMiningChannelSuccess(_) => 0x11,
            Self::OpenMiningChannelError(_) => 0x12,
            Self::OpenExtendedMiningChannel(_) => 0x13,
            Self::OpenExtendedMiningChannelSuccess(_) => 0x14,
            Self::NewMiningJob(_) => 0x15,
            Self::UpdateChannel(_) => 0x16,
            Self::UpdateChannelError(_) => 0x17,
            Self::CloseChannel(_) => 0x18,
            Self::SetExtranoncePrefix(_) => 0x19,
            Self::SubmitSharesStandard(_) => 0x1A,
            Self::SubmitSharesExtended(_) => 0x1B,
            Self::SubmitSharesSuccess(_) => 0x1C,
            Self::SubmitSharesError(_) => 0x1D,
            Self::NewExtendedMiningJob(_) => 0x1F,
            Self::SetNewPrevHash(_) => 0x20,
            Self::SetTarget(_) => 0x21,
            Self::SetGroupChannel(_) => 0x25,
            Self::Unknown(frame) => frame.header().msg_type(),
        }
    }

    pub const fn name(&self) -> &'static str {
        match self {
            Self::SetupConnection(_) => "SetupConnection",
            Self::SetupConnectionSuccess(_) => "SetupConnection.Success",
            Self::SetupConnectionError(_) => "SetupConnection.Error",
            Self::ChannelEndpointChanged(_) => "ChannelEndpointChanged",
            Self::Reconnect(_) => "Reconnect",
            Self::OpenStandardMiningChannel(_) => "OpenStandardMiningChannel",
            Self::OpenStandardMiningChannelSuccess(_) => "OpenStandardMiningChannel.Success",
            Self::OpenMiningChannelError(_) => "OpenMiningChannel.Error",
            Self::OpenExtendedMiningChannel(_) => "OpenExtendedMiningChannel",
            Self::OpenExtendedMiningChannelSuccess(_) => "OpenExtendedMiningChannel.Success",
            Self::NewMiningJob(_) => "NewMiningJob",
            Self::UpdateChannel(_) => "UpdateChannel",
            Self::UpdateChannelError(_) => "UpdateChannel.Error",
            Self::CloseChannel(_) => "CloseChannel",
            Self::SetExtranoncePrefix(_) => "SetExtranoncePrefix",
            Self::SubmitSharesStandard(_) => "SubmitSharesStandard",
            Self::SubmitSharesExtended(_) => "SubmitSharesExtended",
            Self::SubmitSharesSuccess(_) => "SubmitShares.Success",
            Self::SubmitSharesError(_) => "SubmitShares.Error",
            Self::NewExtendedMiningJob(_) => "NewExtendedMiningJob",
            Self::SetNewPrevHash(_) => "SetNewPrevHash",
            Self::SetTarget(_) => "SetTarget",
            Self::SetGroupChannel(_) => "SetGroupChannel",
            Self::Unknown(_) => "Unknown",
        }
    }

    pub fn is_channel_msg(&self) -> bool {
        match self {
            Self::Unknown(frame) => frame.header().is_channel_msg(),
            _ => self.channel_id().is_some(),
        }
    }

    pub fn channel_id(&self) -> Option<u32> {
        match self {
            Self::ChannelEndpointChanged(m) => Some(m.channel_id),
            Self::NewMiningJob(m) => Some(m.channel_id),
            Self::UpdateChannel(m) => Some(m.channel_id),
            Self::UpdateChannelError(m) => Some(m.channel_id),
            Self::CloseChannel(m) => Some(m.channel_id),
            Self::SetExtranoncePrefix(m) => Some(m.channel_id),
            Self::SubmitSharesStandard(m) => Some(m.channel_id),
            Self::SubmitSharesExtended(m) => Some(m.channel_id),
            Self::SubmitSharesSuccess(m) => Some(m.channel_id),
            Self::SubmitSharesError(m) => Some(m.channel_id),
            Self::NewExtendedMiningJob(m) => Some(m.channel_id),
            Self::SetNewPrevHash(m) => Some(m.channel_id),
            Self::SetTarget(m) => Some(m.channel_id),
            Self::Unknown(frame) => frame.channel_id(),
            Self::SetupConnection(_)
            | Self::SetupConnectionSuccess(_)
            | Self::SetupConnectionError(_)
            | Self::Reconnect(_)
            | Self::OpenStandardMiningChannel(_)
            | Self::OpenStandardMiningChannelSuccess(_)
            | Self::OpenMiningChannelError(_)
            | Self::OpenExtendedMiningChannel(_)
            | Self::OpenExtendedMiningChannelSuccess(_)
            | Self::SetGroupChannel(_) => None,
        }
    }

    pub fn encode_payload(&self) -> Result<Vec<u8>> {
        match self {
            Self::SetupConnection(m) => m.to_bytes(),
            Self::SetupConnectionSuccess(m) => m.to_bytes(),
            Self::SetupConnectionError(m) => m.to_bytes(),
            Self::ChannelEndpointChanged(m) => m.to_bytes(),
            Self::Reconnect(m) => m.to_bytes(),
            Self::OpenStandardMiningChannel(m) => m.to_bytes(),
            Self::OpenStandardMiningChannelSuccess(m) => m.to_bytes(),
            Self::OpenMiningChannelError(m) => m.to_bytes(),
            Self::OpenExtendedMiningChannel(m) => m.to_bytes(),
            Self::OpenExtendedMiningChannelSuccess(m) => m.to_bytes(),
            Self::NewMiningJob(m) => m.to_bytes(),
            Self::UpdateChannel(m) => m.to_bytes(),
            Self::UpdateChannelError(m) => m.to_bytes(),
            Self::CloseChannel(m) => m.to_bytes(),
            Self::SetExtranoncePrefix(m) => m.to_bytes(),
            Self::SubmitSharesStandard(m) => m.to_bytes(),
            Self::SubmitSharesExtended(m) => m.to_bytes(),
            Self::SubmitSharesSuccess(m) => m.to_bytes(),
            Self::SubmitSharesError(m) => m.to_bytes(),
            Self::NewExtendedMiningJob(m) => m.to_bytes(),
            Self::SetNewPrevHash(m) => m.to_bytes(),
            Self::SetTarget(m) => m.to_bytes(),
            Self::SetGroupChannel(m) => m.to_bytes(),
            Self::Unknown(frame) => Ok(frame.payload().to_vec()),
        }
    }

    pub fn to_frame(&self) -> Result<Frame> {
        if let Self::Unknown(frame) = self {
            return Ok(frame.clone());
        }
        let extension_type = if self.is_channel_msg() {
            CHANNEL_MSG_BIT
        } else {
            0
        };
        Frame::new(extension_type, self.msg_type(), self.encode_payload()?)
    }

    pub fn from_frame(header: FrameHeader, payload: &[u8]) -> Result<Self> {
        let expected_len = header.msg_length() as usize;
        if expected_len != payload.len() {
            return Err(Error::PayloadLengthMismatch {
                header: expected_len,
                payload: payload.len(),
            });
        }

        if header.extension_id() != 0 {
            return Ok(Self::Unknown(Frame::from_parts(header, payload.to_vec())?));
        }

        match header.msg_type() {
            0x00 => decode(header, payload, false).map(Self::SetupConnection),
            0x01 => decode(header, payload, false).map(Self::SetupConnectionSuccess),
            0x02 => decode(header, payload, false).map(Self::SetupConnectionError),
            0x03 => decode(header, payload, true).map(Self::ChannelEndpointChanged),
            0x04 => decode(header, payload, false).map(Self::Reconnect),
            0x10 => decode(header, payload, false).map(Self::OpenStandardMiningChannel),
            0x11 => decode(header, payload, false).map(Self::OpenStandardMiningChannelSuccess),
            0x12 => decode(header, payload, false).map(Self::OpenMiningChannelError),
            0x13 => decode(header, payload, false).map(Self::OpenExtendedMiningChannel),
            0x14 => decode(header, payload, false).map(Self::OpenExtendedMiningChannelSuccess),
            0x15 => decode(header, payload, true).map(Self::NewMiningJob),
            0x16 => decode(header, payload, true).map(Self::UpdateChannel),
            0x17 => decode(header, payload, true).map(Self::UpdateChannelError),
            0x18 => decode(header, payload, true).map(Self::CloseChannel),
            0x19 => decode(header, payload, true).map(Self::SetExtranoncePrefix),
            0x1A => decode(header, payload, true).map(Self::SubmitSharesStandard),
            0x1B => decode(header, payload, true).map(Self::SubmitSharesExtended),
            0x1C => decode(header, payload, true).map(Self::SubmitSharesSuccess),
            0x1D => decode(header, payload, true).map(Self::SubmitSharesError),
            0x1F => decode(header, payload, true).map(Self::NewExtendedMiningJob),
            0x20 => decode(header, payload, true).map(Self::SetNewPrevHash),
            0x21 => decode(header, payload, true).map(Self::SetTarget),
            0x25 => decode(header, payload, false).map(Self::SetGroupChannel),
            _ => Err(Error::UnknownMessage {
                extension_type: header.extension_type(),
                msg_type: header.msg_type(),
            }),
        }
    }
}

fn decode<T: Decode>(header: FrameHeader, payload: &[u8], channel: bool) -> Result<T> {
    if header.is_channel_msg() != channel {
        return Err(Error::InvalidChannelFlag {
            msg_type: header.msg_type(),
        });
    }
    T::from_bytes(payload)
}

#[cfg(test)]
mod tests {
    use {super::*, pretty_assertions::assert_eq};

    #[test]
    fn all_common_and_mining_messages_roundtrip() {
        let messages: Vec<Message> = vec![
            SetupConnection {
                protocol: Protocol::Mining,
                min_version: 2,
                max_version: 2,
                flags: (ClientFlags::REQUIRES_STANDARD_JOBS
                    | ClientFlags::REQUIRES_VERSION_ROLLING)
                    .bits(),
                endpoint_host: "foo".into(),
                endpoint_port: 34254,
                vendor: "bar".into(),
                hardware_version: "baz".into(),
                firmware: "qux".into(),
                device_id: "".into(),
            }
            .into(),
            SetupConnectionSuccess {
                used_version: 2,
                flags: ServerFlags::REQUIRES_EXTENDED_CHANNELS.bits(),
            }
            .into(),
            SetupConnectionError {
                flags: ClientFlags::REQUIRES_WORK_SELECTION.bits(),
                error_code: "foo".into(),
            }
            .into(),
            ChannelEndpointChanged { channel_id: 9 }.into(),
            Reconnect {
                new_host: "bar".into(),
                new_port: 34255,
            }
            .into(),
            OpenStandardMiningChannel {
                request_id: 1,
                user_identity: "foo".into(),
                nominal_hash_rate: 100e12,
                max_target: U256::MAX,
            }
            .into(),
            OpenStandardMiningChannelSuccess {
                request_id: 1,
                channel_id: 2,
                target: U256([0x11; 32]),
                extranonce_prefix: vec![0xDE, 0xAD, 0xBE, 0xEF],
                group_channel_id: 0,
            }
            .into(),
            OpenMiningChannelError {
                request_id: 1,
                error_code: "foo".into(),
            }
            .into(),
            OpenExtendedMiningChannel {
                request_id: 2,
                user_identity: "bar".into(),
                nominal_hash_rate: 5e15,
                max_target: U256([0x22; 32]),
                min_extranonce_size: 4,
            }
            .into(),
            OpenExtendedMiningChannelSuccess {
                request_id: 2,
                channel_id: 3,
                target: U256([0x10; 32]),
                extranonce_size: 8,
                extranonce_prefix: vec![0x01, 0x02, 0x03, 0x04],
                group_channel_id: 1,
            }
            .into(),
            NewMiningJob {
                channel_id: 2,
                job_id: 10,
                ntime_start: None,
                version: 0x2000_0000,
                merkle_root: U256([0x33; 32]),
            }
            .into(),
            NewMiningJob {
                channel_id: 2,
                job_id: 11,
                ntime_start: Some(1_700_000_000),
                version: 0x2000_0004,
                merkle_root: U256([0x44; 32]),
            }
            .into(),
            UpdateChannel {
                channel_id: 3,
                nominal_hash_rate: 8e15,
                max_target: U256([0x0F; 32]),
            }
            .into(),
            UpdateChannelError {
                channel_id: 3,
                error_code: "max-target-out-of-range".into(),
            }
            .into(),
            CloseChannel {
                channel_id: 3,
                reason_code: "shutdown".into(),
            }
            .into(),
            SetExtranoncePrefix {
                channel_id: 3,
                extranonce_prefix: vec![0xAA, 0xBB, 0xCC, 0xDD],
            }
            .into(),
            SubmitSharesStandard {
                channel_id: 2,
                sequence_number: 1,
                job_id: 11,
                nonce: 0xCAFE_BABE,
                ntime: 1_700_000_005,
                version: 0x2000_4000,
            }
            .into(),
            SubmitSharesExtended {
                channel_id: 3,
                sequence_number: 7,
                job_id: 20,
                nonce: 0x1234_5678,
                ntime: 1_700_000_010,
                version: 0x2000_8000,
                extranonce: vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08],
            }
            .into(),
            SubmitSharesSuccess {
                channel_id: 3,
                last_sequence_number: 7,
                new_submits_accepted_count: 5,
                new_shares_sum: 512_000,
            }
            .into(),
            SubmitSharesError {
                channel_id: 3,
                sequence_number: 8,
                error_code: "stale-share".into(),
            }
            .into(),
            NewExtendedMiningJob {
                channel_id: 3,
                job_id: 20,
                ntime_start: Some(1_700_000_000),
                version: 0x2000_0000,
                version_rolling_allowed: true,
                merkle_path: vec![U256([0x55; 32]), U256([0x66; 32])],
                coinbase_tx_prefix: vec![0x01, 0x00, 0x00, 0x00, 0x01],
                coinbase_tx_suffix: vec![0xFF, 0xFF, 0xFF, 0xFF, 0x00],
            }
            .into(),
            SetNewPrevHash {
                channel_id: 2,
                job_id: 10,
                prev_hash: U256([0x77; 32]),
                ntime_start: 1_700_000_000,
                nbits: 0x1703_4219,
            }
            .into(),
            SetTarget {
                channel_id: 2,
                target: U256([0x08; 32]),
            }
            .into(),
            SetGroupChannel {
                group_channel_id: 1,
                channel_ids: vec![2, 3, 4, 5],
            }
            .into(),
        ];

        for msg in messages {
            assert!(!msg.name().is_empty());
            let frame = msg.to_frame().unwrap();
            assert_eq!(frame.header().is_channel_msg(), msg.is_channel_msg());
            assert_eq!(frame.header().msg_type(), msg.msg_type());
            let wire = frame.to_bytes();
            let parsed_frame = Frame::from_bytes(&wire).unwrap();
            let decoded =
                Message::from_frame(parsed_frame.header(), parsed_frame.payload()).unwrap();
            assert_eq!(decoded, msg);

            let flipped = FrameHeader::new(
                frame.header().extension_type() ^ CHANNEL_MSG_BIT,
                frame.header().msg_type(),
                frame.header().msg_length(),
            )
            .unwrap();
            assert!(matches!(
                Message::from_frame(flipped, frame.payload()),
                Err(Error::InvalidChannelFlag { msg_type }) if msg_type == msg.msg_type()
            ));
        }
    }

    #[test]
    fn frame_length_mismatch_unknown_core_and_extensions() {
        let msg = Message::from(SetupConnectionSuccess {
            used_version: 2,
            flags: 0,
        });
        assert_eq!(msg.name(), "SetupConnection.Success");
        let frame = msg.to_frame().unwrap();

        let bad_len = FrameHeader::new(0, 0x01, 4).unwrap();
        assert!(matches!(
            Message::from_frame(bad_len, frame.payload()),
            Err(Error::PayloadLengthMismatch {
                header: 4,
                payload: 6
            })
        ));

        let bad_core = FrameHeader::new(0, 0xFE, 6).unwrap();
        assert!(matches!(
            Message::from_frame(bad_core, frame.payload()),
            Err(Error::UnknownMessage {
                extension_type: 0,
                msg_type: 0xFE
            })
        ));

        let ext_local = FrameHeader::new(0x0001, 0x00, 3).unwrap();
        let decoded_local = Message::from_frame(ext_local, &[1, 2, 3]).unwrap();
        assert_eq!(
            decoded_local,
            Message::Unknown(Frame::from_parts(ext_local, vec![1, 2, 3]).unwrap())
        );
        assert_eq!(decoded_local.name(), "Unknown");
        assert!(!decoded_local.is_channel_msg());
        assert_eq!(decoded_local.channel_id(), None);
        assert_eq!(decoded_local.to_frame().unwrap().header(), ext_local);

        let ext_chan = FrameHeader::new(CHANNEL_MSG_BIT | 0x4001, 0x05, 6).unwrap();
        let chan_payload = [42u8, 0, 0, 0, 0xAA, 0xBB];
        let decoded_chan = Message::from_frame(ext_chan, &chan_payload).unwrap();
        assert!(decoded_chan.is_channel_msg());
        assert_eq!(decoded_chan.channel_id(), Some(42));
        assert_eq!(decoded_chan.to_frame().unwrap().payload(), chan_payload);

        let short_ext_chan = FrameHeader::new(CHANNEL_MSG_BIT | 0x4001, 0x05, 3).unwrap();
        assert!(matches!(
            Message::from_frame(short_ext_chan, &[1, 2, 3]),
            Err(Error::UnexpectedEof {
                needed: 4,
                remaining: 3
            })
        ));
    }
}
