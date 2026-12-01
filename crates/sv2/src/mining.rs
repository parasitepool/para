use super::*;

pub const BIP323_VERSION_MASK: u32 = 0x1FFF_FFE0;

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct ClientFlags: u32 {
        const REQUIRES_STANDARD_JOBS = 1 << 0;
        const REQUIRES_WORK_SELECTION = 1 << 1;
        const REQUIRES_VERSION_ROLLING = 1 << 2;
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct ServerFlags: u32 {
        const REQUIRES_FIXED_VERSION = 1 << 0;
        const REQUIRES_EXTENDED_CHANNELS = 1 << 1;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenStandardMiningChannel {
    pub request_id: u32,
    pub user_identity: String,
    pub nominal_hash_rate: f32,
    pub max_target: U256,
}

impl Wire for OpenStandardMiningChannel {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.request_id)?;
        w.write(&self.user_identity)?;
        w.write(&self.nominal_hash_rate)?;
        w.write(&self.max_target)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            request_id: r.read()?,
            user_identity: r.read()?,
            nominal_hash_rate: r.read()?,
            max_target: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenStandardMiningChannelSuccess {
    pub request_id: u32,
    pub channel_id: u32,
    pub target: U256,
    pub extranonce_prefix: Vec<u8>,
    pub group_channel_id: u32,
}

impl Wire for OpenStandardMiningChannelSuccess {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.request_id)?;
        w.write(&self.channel_id)?;
        w.write(&self.target)?;
        w.write_b0_32(&self.extranonce_prefix)?;
        w.write(&self.group_channel_id)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            request_id: r.read()?,
            channel_id: r.read()?,
            target: r.read()?,
            extranonce_prefix: r.read_b0_32()?,
            group_channel_id: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenExtendedMiningChannel {
    pub request_id: u32,
    pub user_identity: String,
    pub nominal_hash_rate: f32,
    pub max_target: U256,
    pub min_extranonce_size: u16,
}

impl Wire for OpenExtendedMiningChannel {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.request_id)?;
        w.write(&self.user_identity)?;
        w.write(&self.nominal_hash_rate)?;
        w.write(&self.max_target)?;
        w.write(&self.min_extranonce_size)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            request_id: r.read()?,
            user_identity: r.read()?,
            nominal_hash_rate: r.read()?,
            max_target: r.read()?,
            min_extranonce_size: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenExtendedMiningChannelSuccess {
    pub request_id: u32,
    pub channel_id: u32,
    pub target: U256,
    pub extranonce_size: u16,
    pub extranonce_prefix: Vec<u8>,
    pub group_channel_id: u32,
}

impl Wire for OpenExtendedMiningChannelSuccess {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.request_id)?;
        w.write(&self.channel_id)?;
        w.write(&self.target)?;
        w.write(&self.extranonce_size)?;
        w.write_b0_32(&self.extranonce_prefix)?;
        w.write(&self.group_channel_id)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            request_id: r.read()?,
            channel_id: r.read()?,
            target: r.read()?,
            extranonce_size: r.read()?,
            extranonce_prefix: r.read_b0_32()?,
            group_channel_id: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMiningChannelError {
    pub request_id: u32,
    pub error_code: String,
}

impl Wire for OpenMiningChannelError {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.request_id)?;
        w.write(&self.error_code)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            request_id: r.read()?,
            error_code: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpdateChannel {
    pub channel_id: u32,
    pub nominal_hash_rate: f32,
    pub max_target: U256,
}

impl Wire for UpdateChannel {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.nominal_hash_rate)?;
        w.write(&self.max_target)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            nominal_hash_rate: r.read()?,
            max_target: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateChannelError {
    pub channel_id: u32,
    pub error_code: String,
}

impl Wire for UpdateChannelError {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.error_code)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            error_code: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseChannel {
    pub channel_id: u32,
    pub reason_code: String,
}

impl Wire for CloseChannel {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.reason_code)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            reason_code: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetExtranoncePrefix {
    pub channel_id: u32,
    pub extranonce_prefix: Vec<u8>,
}

impl Wire for SetExtranoncePrefix {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write_b0_32(&self.extranonce_prefix)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            extranonce_prefix: r.read_b0_32()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmitSharesStandard {
    pub channel_id: u32,
    pub sequence_number: u32,
    pub job_id: u32,
    pub nonce: u32,
    pub ntime: u32,
    pub version: u32,
}

impl Wire for SubmitSharesStandard {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.sequence_number)?;
        w.write(&self.job_id)?;
        w.write(&self.nonce)?;
        w.write(&self.ntime)?;
        w.write(&self.version)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            sequence_number: r.read()?,
            job_id: r.read()?,
            nonce: r.read()?,
            ntime: r.read()?,
            version: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitSharesExtended {
    pub channel_id: u32,
    pub sequence_number: u32,
    pub job_id: u32,
    pub nonce: u32,
    pub ntime: u32,
    pub version: u32,
    pub extranonce: Vec<u8>,
}

impl Wire for SubmitSharesExtended {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.sequence_number)?;
        w.write(&self.job_id)?;
        w.write(&self.nonce)?;
        w.write(&self.ntime)?;
        w.write(&self.version)?;
        w.write_b0_32(&self.extranonce)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            sequence_number: r.read()?,
            job_id: r.read()?,
            nonce: r.read()?,
            ntime: r.read()?,
            version: r.read()?,
            extranonce: r.read_b0_32()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmitSharesSuccess {
    pub channel_id: u32,
    pub last_sequence_number: u32,
    pub new_submits_accepted_count: u32,
    pub new_shares_sum: u64,
}

impl Wire for SubmitSharesSuccess {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.last_sequence_number)?;
        w.write(&self.new_submits_accepted_count)?;
        w.write(&self.new_shares_sum)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            last_sequence_number: r.read()?,
            new_submits_accepted_count: r.read()?,
            new_shares_sum: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitSharesError {
    pub channel_id: u32,
    pub sequence_number: u32,
    pub error_code: String,
}

impl Wire for SubmitSharesError {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.sequence_number)?;
        w.write(&self.error_code)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            sequence_number: r.read()?,
            error_code: r.read()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewMiningJob {
    pub channel_id: u32,
    pub job_id: u32,
    pub ntime_start: Option<u32>,
    pub version: u32,
    pub merkle_root: U256,
}

impl Wire for NewMiningJob {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.job_id)?;
        w.write(&self.ntime_start)?;
        w.write(&self.version)?;
        w.write(&self.merkle_root)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            job_id: r.read()?,
            ntime_start: r.read()?,
            version: r.read()?,
            merkle_root: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewExtendedMiningJob {
    pub channel_id: u32,
    pub job_id: u32,
    pub ntime_start: Option<u32>,
    pub version: u32,
    pub version_rolling_allowed: bool,
    pub merkle_path: Vec<U256>,
    pub coinbase_tx_prefix: Vec<u8>,
    pub coinbase_tx_suffix: Vec<u8>,
}

impl Wire for NewExtendedMiningJob {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.job_id)?;
        w.write(&self.ntime_start)?;
        w.write(&self.version)?;
        w.write(&self.version_rolling_allowed)?;
        w.write(&self.merkle_path)?;
        w.write_b0_64k(&self.coinbase_tx_prefix)?;
        w.write_b0_64k(&self.coinbase_tx_suffix)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            job_id: r.read()?,
            ntime_start: r.read()?,
            version: r.read()?,
            version_rolling_allowed: r.read()?,
            merkle_path: r.read()?,
            coinbase_tx_prefix: r.read_b0_64k()?,
            coinbase_tx_suffix: r.read_b0_64k()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetNewPrevHash {
    pub channel_id: u32,
    pub job_id: u32,
    pub prev_hash: U256,
    pub ntime_start: u32,
    pub nbits: u32,
}

impl Wire for SetNewPrevHash {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.job_id)?;
        w.write(&self.prev_hash)?;
        w.write(&self.ntime_start)?;
        w.write(&self.nbits)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            job_id: r.read()?,
            prev_hash: r.read()?,
            ntime_start: r.read()?,
            nbits: r.read()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetTarget {
    pub channel_id: u32,
    pub target: U256,
}

impl Wire for SetTarget {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)?;
        w.write(&self.target)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
            target: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetGroupChannel {
    pub group_channel_id: u32,
    pub channel_ids: Vec<u32>,
}

impl Wire for SetGroupChannel {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.group_channel_id)?;
        w.write(&self.channel_ids)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            group_channel_id: r.read()?,
            channel_ids: r.read()?,
        })
    }
}

pub fn merkle_root(
    coinbase_tx_prefix: &[u8],
    extranonce_prefix: &[u8],
    extranonce: &[u8],
    coinbase_tx_suffix: &[u8],
    merkle_path: &[U256],
) -> U256 {
    let mut engine = sha256d::Hash::engine();
    engine.input(coinbase_tx_prefix);
    engine.input(extranonce_prefix);
    engine.input(extranonce);
    engine.input(coinbase_tx_suffix);
    let mut hash = sha256d::Hash::from_engine(engine).to_byte_array();

    for branch in merkle_path {
        let mut pair = [0u8; 64];
        pair[..32].copy_from_slice(&hash);
        pair[32..].copy_from_slice(&branch.0);
        hash = sha256d::Hash::hash(&pair).to_byte_array();
    }

    U256(hash)
}

#[cfg(test)]
mod tests {
    use {super::*, pretty_assertions::assert_eq};

    #[test]
    fn mining_wire_vectors() {
        let ok = OpenStandardMiningChannelSuccess {
            request_id: 42,
            channel_id: 7,
            target: U256([0xAA; 32]),
            extranonce_prefix: vec![1, 2, 3, 4],
            group_channel_id: 0,
        };
        let ok_bytes = ok.to_bytes().unwrap();
        assert_eq!(ok_bytes.len(), 4 + 4 + 32 + 1 + 4 + 4);
        assert_eq!(
            OpenStandardMiningChannelSuccess::from_bytes(&ok_bytes).unwrap(),
            ok
        );

        let mut sub_wire = Vec::new();
        sub_wire.extend_from_slice(&1u32.to_le_bytes());
        sub_wire.extend_from_slice(&2u32.to_le_bytes());
        sub_wire.extend_from_slice(&3u32.to_le_bytes());
        sub_wire.extend_from_slice(&0xdead_beef_u32.to_le_bytes());
        sub_wire.extend_from_slice(&0x1234_5678_u32.to_le_bytes());
        sub_wire.extend_from_slice(&0x2000_0000_u32.to_le_bytes());
        let sub = SubmitSharesStandard::from_bytes(&sub_wire).unwrap();
        assert_eq!(
            sub,
            SubmitSharesStandard {
                channel_id: 1,
                sequence_number: 2,
                job_id: 3,
                nonce: 0xdead_beef,
                ntime: 0x1234_5678,
                version: 0x2000_0000,
            }
        );
        assert_eq!(sub.to_bytes().unwrap(), sub_wire);

        let ext_job = NewExtendedMiningJob {
            channel_id: 3,
            job_id: 9,
            ntime_start: None,
            version: 0x2000_0000,
            version_rolling_allowed: true,
            merkle_path: vec![U256([0x55; 32])],
            coinbase_tx_prefix: vec![0xAA, 0xBB],
            coinbase_tx_suffix: vec![0xCC],
        };
        let mut ext_job_wire = Vec::new();
        ext_job_wire.extend_from_slice(&3u32.to_le_bytes());
        ext_job_wire.extend_from_slice(&9u32.to_le_bytes());
        ext_job_wire.push(0);
        ext_job_wire.extend_from_slice(&0x2000_0000u32.to_le_bytes());
        ext_job_wire.push(1);
        ext_job_wire.push(1);
        ext_job_wire.extend_from_slice(&[0x55; 32]);
        ext_job_wire.extend_from_slice(&2u16.to_le_bytes());
        ext_job_wire.extend_from_slice(&[0xAA, 0xBB]);
        ext_job_wire.extend_from_slice(&1u16.to_le_bytes());
        ext_job_wire.push(0xCC);
        assert_eq!(ext_job.to_bytes().unwrap(), ext_job_wire);
        assert_eq!(
            NewExtendedMiningJob::from_bytes(&ext_job_wire).unwrap(),
            ext_job
        );

        let open_ext_ok = OpenExtendedMiningChannelSuccess {
            request_id: 1,
            channel_id: 2,
            target: U256([0x10; 32]),
            extranonce_size: 8,
            extranonce_prefix: vec![1, 2],
            group_channel_id: 4,
        };
        let mut open_ext_wire = Vec::new();
        open_ext_wire.extend_from_slice(&1u32.to_le_bytes());
        open_ext_wire.extend_from_slice(&2u32.to_le_bytes());
        open_ext_wire.extend_from_slice(&[0x10; 32]);
        open_ext_wire.extend_from_slice(&8u16.to_le_bytes());
        open_ext_wire.push(2);
        open_ext_wire.extend_from_slice(&[1, 2]);
        open_ext_wire.extend_from_slice(&4u32.to_le_bytes());
        assert_eq!(open_ext_ok.to_bytes().unwrap(), open_ext_wire);
        assert_eq!(
            OpenExtendedMiningChannelSuccess::from_bytes(&open_ext_wire).unwrap(),
            open_ext_ok
        );
    }

    #[test]
    fn truncated_mining_messages_rejected() {
        assert!(SetNewPrevHash::from_bytes(&[0u8; 5]).is_err());
        assert!(NewExtendedMiningJob::from_bytes(&[0u8; 3]).is_err());
        assert!(NewMiningJob::from_bytes(&[0u8; 10]).is_err());
        assert!(OpenExtendedMiningChannel::from_bytes(&[0u8; 10]).is_err());
        assert!(OpenExtendedMiningChannelSuccess::from_bytes(&[0u8; 10]).is_err());
        assert!(SubmitSharesExtended::from_bytes(&[0u8; 24]).is_err());
        assert!(SetGroupChannel::from_bytes(&[0u8; 5]).is_err());
    }

    #[test]
    fn merkle_root_standard_and_extended() {
        let prefix = b"coinbase-prefix";
        let en1 = b"\x01\x02\x03\x04";
        let en2 = b"\x05\x06\x07\x08";
        let suffix = b"coinbase-suffix";
        let branch1 = U256([0x11; 32]);
        let branch2 = U256([0x22; 32]);

        let got = merkle_root(prefix, en1, en2, suffix, &[branch1, branch2]);

        let mut cb = Vec::new();
        cb.extend_from_slice(prefix);
        cb.extend_from_slice(en1);
        cb.extend_from_slice(en2);
        cb.extend_from_slice(suffix);
        let mut h = sha256d::Hash::hash(&cb).to_byte_array();
        h = sha256d::Hash::hash(&[h, branch1.0].concat()).to_byte_array();
        h = sha256d::Hash::hash(&[h, branch2.0].concat()).to_byte_array();
        assert_eq!(got, U256(h));

        let std_got = merkle_root(prefix, en1, &[], suffix, &[]);
        let mut std_cb = Vec::new();
        std_cb.extend_from_slice(prefix);
        std_cb.extend_from_slice(en1);
        std_cb.extend_from_slice(suffix);
        assert_eq!(std_got, U256(sha256d::Hash::hash(&std_cb).to_byte_array()));
    }
}
