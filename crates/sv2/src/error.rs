use super::*;

pub type Result<T = (), E = Error> = std::result::Result<T, E>;

#[derive(Debug, Snafu)]
pub enum Error {
    #[snafu(display("unexpected EOF: need {needed} bytes, have {remaining}"))]
    UnexpectedEof { needed: usize, remaining: usize },

    #[snafu(display("trailing {remaining} bytes in payload"))]
    TrailingBytes { remaining: usize },

    #[snafu(display("invalid u24 value: {value}"))]
    InvalidU24 { value: u32 },

    #[snafu(display("invalid f32 value: {value}"))]
    InvalidF32 { value: f32 },

    #[snafu(display("invalid option tag: {tag}"))]
    InvalidOptionTag { tag: u8 },

    #[snafu(display("string too long: {len} > {max}"))]
    StringTooLong { len: usize, max: usize },

    #[snafu(display("non-printable ASCII byte 0x{byte:02x} in SV2 string"))]
    InvalidAscii { byte: u8 },

    #[snafu(display("byte slice too long: {len} > {max}"))]
    BytesTooLong { len: usize, max: usize },

    #[snafu(display("sequence too long: {len} > {max}"))]
    SequenceTooLong { len: usize, max: usize },

    #[snafu(display("payload length {len} exceeds maximum {max}"))]
    PayloadTooLarge { len: usize, max: usize },

    #[snafu(display("header length {header} does not match payload length {payload}"))]
    PayloadLengthMismatch { header: usize, payload: usize },

    #[snafu(display("unknown protocol discriminant: {value}"))]
    UnknownProtocol { value: u8 },

    #[snafu(display("unknown message type 0x{msg_type:02x} for extension 0x{extension_type:04x}"))]
    UnknownMessage { extension_type: u16, msg_type: u8 },

    #[snafu(display("invalid channel_msg flag for message type 0x{msg_type:02x}"))]
    InvalidChannelFlag { msg_type: u8 },

    #[snafu(display("invalid authority public key encoding"))]
    InvalidAuthorityKey,

    #[snafu(display("invalid certificate: {reason}"))]
    InvalidCertificate { reason: &'static str },

    #[snafu(display("AEAD encryption or decryption failed"))]
    Aead,

    #[snafu(display("Noise transport nonce exhausted"))]
    NonceExhausted,

    #[snafu(display("Noise transport poisoned after fatal error"))]
    TransportPoisoned,

    #[snafu(display("I/O error: {source}"))]
    Io { source: std::io::Error },
}

impl From<std::io::Error> for Error {
    fn from(source: std::io::Error) -> Self {
        Self::Io { source }
    }
}
