use {
    anyhow::{Context, Error, anyhow, bail, ensure},
    arguments::Arguments,
    async_trait::async_trait,
    axum::{
        Extension, Json,
        extract::{DefaultBodyLimit, FromRequestParts},
        http::{
            self, HeaderValue, StatusCode,
            header::{CONTENT_DISPOSITION, CONTENT_TYPE},
        },
        response::{IntoResponse, Response},
        routing::{get, post, put},
    },
    axum_server::Handle,
    base64::{Engine, engine::general_purpose},
    bip322::verify_simple_encoded,
    bitcoin::{
        Address, Amount, Block, BlockHash, CompactTarget, FeeRate, Network, OutPoint, Psbt,
        ScriptBuf, Sequence, Target, Transaction, TxIn, TxOut, Txid, VarInt, Witness,
        address::NetworkUnchecked,
        block::{self, Header},
        blockdata::constants::{COINBASE_MATURITY, DIFFCHANGE_INTERVAL, TARGET_BLOCK_SPACING},
        consensus::{self, Decodable, encode},
        hashes::Hash,
        locktime::absolute::LockTime,
        script::write_scriptint,
        secp256k1::Secp256k1,
        sign_message::MessageSignature,
    },
    bitcoind_async_client::{
        traits::Reader,
        {Auth, Client as BitcoindClient},
    },
    block_template::BlockTemplate,
    boilerplate::{Boilerplate, Trusted},
    chain::Chain,
    clap::{Args, Parser},
    coinbase_builder::CoinbaseBuilder,
    connections::{Connections, DisconnectReason, DownstreamConnection, DownstreamConnects},
    dashmap::DashMap,
    decay::{DecayingAverage, calculate_time_bias},
    enonce_allocator::EnonceAllocator,
    extranonces::{Extranonces, PoolExtranonces, ProxyExtranonces},
    futures::{
        sink::SinkExt,
        stream::{FuturesUnordered, StreamExt},
    },
    generator::spawn_generator,
    hash::{HashDays, HashPrice, HashRate, HashValue, HashWork},
    job::Job,
    jobs::Jobs,
    logs::logs_enabled,
    metatron::{
        Metatron,
        session::{Session, SessionConfig, SessionId},
        stats::Stats,
        user::User,
        worker::Worker,
    },
    parking_lot::{Mutex, RwLock},
    reqwest::Url,
    retry::{Backoff, BackoffEnd, retry_with_backoff},
    rolling::RollingCounter,
    router::{
        Router,
        order::{
            Bucket, Order, OrderKind, OrderStatus, OrderTerms, Review, SinkTerms, TerminateOutcome,
            Terms,
        },
        referrer::Referrer,
        tap::{Tap, TapKind, TapStatus},
    },
    rust_embed::RustEmbed,
    rustls_acme::{
        AcmeConfig,
        acme::{LETS_ENCRYPT_PRODUCTION_DIRECTORY, LETS_ENCRYPT_STAGING_DIRECTORY},
        axum::AxumAcceptor,
        caches::DirCache,
    },
    serde::{
        Deserialize, Serialize,
        de::{self, Deserializer},
    },
    serde_json::json,
    serde_with::{DeserializeFromStr, SerializeDisplay},
    settings::{BitcoinOptions, PoolOptions, ProxyOptions, RouterOptions, Settings},
    snafu::Snafu,
    sqlx::{Pool, Postgres, postgres::PgPoolOptions},
    std::{
        cmp::Reverse,
        collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
        env,
        fmt::{self, Display, Formatter},
        fs,
        io::{self, Write},
        iter::Sum,
        net::{IpAddr, SocketAddr, ToSocketAddrs},
        ops::{Add, AddAssign, Div, Mul, Sub, SubAssign},
        path::{Path, PathBuf},
        process,
        str::FromStr,
        sync::{
            Arc, LazyLock, OnceLock,
            atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        },
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    },
    store::{Store, entry},
    stratifier::Stratifier,
    stratum::{
        Authorize, Configure, Difficulty, Extranonce, Id, JobId, MAX_ENONCE_SIZE, MAX_MESSAGE_SIZE,
        MIN_ENONCE_SIZE, MerkleNode, Message, Method, Nbits, Nonce, Notify, Ntime, PETA, PrevHash,
        Reconnect, SetDifficulty, StratumError, Submit, Subscribe, SubscribeResponse, Username,
        Version, format_si, format_si_ceil, format_si_spaced, merkle_root, parse_si,
    },
    subcommand::server::account::Account,
    sv2::AuthorityPublicKey,
    sysinfo::{Disks, System},
    throbber::{StatusLine, spawn_throbber},
    tokio::{
        net::{
            TcpListener,
            tcp::{OwnedReadHalf, OwnedWriteHalf},
        },
        runtime::Runtime,
        sync::{broadcast, mpsc, watch},
        task::{self, JoinHandle},
        time::{Interval, MissedTickBehavior, interval, sleep, timeout},
    },
    tokio_util::{
        codec::{FramedRead, FramedWrite, LinesCodec},
        sync::CancellationToken,
        task::TaskTracker,
    },
    tracing::{Subscriber, debug, error, info, warn},
    tracing_appender::non_blocking,
    tracing_subscriber::{EnvFilter, Layer, layer::SubscriberExt, util::SubscriberInitExt},
    upstream::{NOTIFY_TIMEOUT, Upstream},
    upstream_target::UpstreamTarget,
    utoipa::{OpenApi, ToSchema},
    vardiff::Vardiff,
    wallet::Wallet,
    workbase::Workbase,
    zeromq::{Endpoint, Socket, SocketEvent, SocketRecv, SubSocket},
    zmq::Zmq,
};

pub mod api;
mod arguments;
mod block_template;
mod chain;
pub mod ckpool;
mod coinbase_builder;
mod connections;
mod decay;
mod enonce_allocator;
mod epoch;
mod event_sink;
mod extranonces;
mod generator;
pub mod hash;
mod http_server;
mod job;
mod jobs;
mod logs;
mod metatron;
mod proxy;
mod retry;
mod rolling;
pub mod router;
pub mod settings;
mod signal;
mod store;
mod stratifier;
pub mod subcommand;
mod throbber;
mod upstream;
mod upstream_target;
mod vardiff;
mod wallet;
mod workbase;
mod zmq;

pub const COIN_VALUE: u64 = 100_000_000;
pub const USER_AGENT: &str = concat!("para/", env!("CARGO_PKG_VERSION"));
pub const ENONCE1_SIZE: usize = 4;
pub const ENONCE1_EXTENSION_SIZE: usize = 2;
pub const SHARE_CHANNEL_CAPACITY: usize = 100_000;
pub const SUBSCRIPTION_ID: &str = "deadbeef";
pub const SESSION_TTL: Duration = Duration::from_secs(600);
/// Max ntime forward roll in seconds. Conservative margin under Bitcoin's 2-hour limit.
pub const MAX_NTIME_OFFSET: u32 = 7000;

type Result<T = (), E = Error> = std::result::Result<T, E>;

fn target_as_block_hash(target: bitcoin::Target) -> BlockHash {
    BlockHash::from_raw_hash(Hash::from_byte_array(target.to_le_bytes()))
}

fn ensure_port(stratum_endpoint: &str) -> String {
    if stratum_endpoint.parse::<SocketAddr>().is_ok() {
        return stratum_endpoint.to_string();
    }

    if stratum_endpoint.starts_with('[') && stratum_endpoint.ends_with(']') {
        return format!("{stratum_endpoint}:42069");
    }

    if let Ok(addr) = stratum_endpoint.parse::<std::net::IpAddr>() {
        return if addr.is_ipv6() {
            format!("[{stratum_endpoint}]:42069")
        } else {
            format!("{stratum_endpoint}:42069")
        };
    }

    if stratum_endpoint.contains(':') {
        stratum_endpoint.to_string()
    } else {
        format!("{stratum_endpoint}:42069")
    }
}

fn sv2_setup_config() -> sv2::client::SetupConfig {
    sv2::client::SetupConfig {
        vendor: "para".into(),
        hardware_version: String::new(),
        firmware: env!("CARGO_PKG_VERSION").into(),
        device_id: String::new(),
    }
}

fn integration_test() -> bool {
    std::env::var_os("PARA_INTEGRATION_TEST").is_some()
}

fn ticker(period: Duration) -> Interval {
    let mut ticker = interval(period);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticker
}

pub fn main() {
    let (logs, _guard) = logs::init();

    let args = Arguments::parse();

    Runtime::new()
        .expect("Failed to create tokio runtime")
        .block_on(async {
            let cancel_token = signal::setup_signal_handler();

            match args.run(cancel_token, logs).await {
                Err(err) => {
                    eprintln!("error: {err}");

                    for (i, cause) in err.chain().skip(1).enumerate() {
                        if i == 0 {
                            eprintln!();
                            eprintln!("because:");
                        }
                        eprintln!("- {cause}");
                    }

                    if env::var_os("RUST_BACKTRACE")
                        .map(|val| val == "1")
                        .unwrap_or_default()
                    {
                        eprintln!();
                        eprintln!("{}", err.backtrace());
                    }
                    process::exit(1);
                }
                Ok(_) => {
                    process::exit(0);
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_port_cases() {
        #[track_caller]
        fn case(input: &str, expected: &str) {
            assert_eq!(ensure_port(input), expected);
        }

        case("foo", "foo:42069");
        case("foo:3333", "foo:3333");
        case("192.168.1.1", "192.168.1.1:42069");
        case("192.168.1.1:3333", "192.168.1.1:3333");
        case("::1", "[::1]:42069");
        case("[::1]", "[::1]:42069");
        case("[::1]:3333", "[::1]:3333");
    }
}
