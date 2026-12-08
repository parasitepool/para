use super::*;

#[derive(Debug, Snafu)]
#[snafu(visibility(pub))]
pub enum ClientError {
    #[snafu(display("connection timeout: {source}"))]
    Timeout { source: tokio::time::error::Elapsed },

    #[snafu(display("Noise handshake timeout for {upstream_address}: {source}"))]
    HandshakeTimeout {
        upstream_address: SocketAddr,
        tcp_connect: Duration,
        source: tokio::time::error::Elapsed,
    },

    #[snafu(display("Noise handshake failed for {upstream_address}: {source}"))]
    Handshake {
        upstream_address: SocketAddr,
        tcp_connect: Duration,
        source: Error,
    },

    #[snafu(display("IO error: {source}"))]
    Io { source: std::io::Error },

    #[snafu(display("protocol error: {source}"))]
    Protocol { source: Error },

    #[snafu(display("invalid endpoint address: {address}"))]
    InvalidAddress { address: String },

    #[snafu(display("client disconnected"))]
    Disconnected,

    #[snafu(display("setup connection already in flight"))]
    SetupAlreadyPending,

    #[snafu(display("setup connection rejected (flags=0x{flags:08x}): {error_code}"))]
    SetupRejected { flags: u32, error_code: String },

    #[snafu(display("unsupported protocol version: {version}"))]
    UnsupportedVersion { version: u16 },

    #[snafu(display("open mining channel rejected: {error_code}"))]
    OpenChannelRejected { error_code: String },

    #[snafu(display(
        "invalid extranonce size {extranonce_size} (min={min_extranonce_size}, prefix_len={prefix_len}, max_total={max_total})"
    ))]
    InvalidExtranonceSize {
        extranonce_size: u16,
        min_extranonce_size: u16,
        prefix_len: usize,
        max_total: usize,
    },

    #[snafu(display(
        "submit shares rejected (channel={channel_id}, seq={sequence_number}): {error_code}"
    ))]
    SubmitRejected {
        channel_id: u32,
        sequence_number: u32,
        error_code: String,
    },

    #[snafu(display("unhandled response for {method}"))]
    UnhandledResponse { method: &'static str },

    #[snafu(display("request expired without response"))]
    RequestExpired,

    #[snafu(display("too many pending requests"))]
    TooManyPendingRequests,
}
