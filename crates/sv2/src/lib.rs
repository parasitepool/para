use {
    bitcoin::{
        BlockHash, Target, TxMerkleNode,
        hashes::{Hash, HashEngine, sha256d},
    },
    bitflags::bitflags,
    derive_more::From,
    snafu::Snafu,
    std::{fmt, ops::Range, str::FromStr, sync::LazyLock},
    wire::{Reader, Wire, WireField, Writer},
};

pub use {
    common::{
        ChannelEndpointChanged, Protocol, Reconnect, SetupConnection, SetupConnectionError,
        SetupConnectionSuccess,
    },
    error::{Error, Result},
    frame::{
        CHANNEL_MSG_BIT, DEFAULT_MAX_MINING_PAYLOAD, EXTENSION_MASK, FRAME_HEADER_LEN, Frame,
        FrameHeader, MAX_PAYLOAD_LEN, pt_len_to_ct_len,
    },
    message::Message,
    mining::{
        BIP323_VERSION_MASK, ClientFlags, CloseChannel, NewExtendedMiningJob, NewMiningJob,
        OpenExtendedMiningChannel, OpenExtendedMiningChannelSuccess, OpenMiningChannelError,
        OpenStandardMiningChannel, OpenStandardMiningChannelSuccess, ServerFlags,
        SetExtranoncePrefix, SetGroupChannel, SetNewPrevHash, SetTarget, SubmitSharesError,
        SubmitSharesExtended, SubmitSharesStandard, SubmitSharesSuccess, UpdateChannel,
        UpdateChannelError, merkle_root,
    },
    noise::{
        ACT1_LEN, ACT2_LEN, AuthorityPublicKey, Certificate, DecryptStatus, ENCRYPTED_HEADER_LEN,
        Initiator, NoiseDecryptor, NoiseEncryptor, NoiseTransport, Responder, generate_keypair,
    },
    wire::{Decode, Encode, U256},
};

#[cfg(feature = "tokio")]
pub use transport::{PlaintextCodec, handshake_initiator, handshake_responder};

#[cfg(feature = "client")]
pub mod client;

mod common;
mod error;
mod frame;
mod message;
mod mining;
mod noise;
mod wire;

#[cfg(feature = "tokio")]
mod transport;
