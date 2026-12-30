use super::*;

pub(crate) type RouterResult<T> = Result<T, RouterError>;

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub(crate) enum RouterError {
    #[snafu(display("router is shutting down"))]
    ShuttingDown,
    #[snafu(display("blocking task failed: {error}"))]
    BlockingTask { error: task::JoinError },
    #[snafu(display("router is halted"))]
    Halted,
    #[snafu(display("hash days must be positive"))]
    InvalidHashdays,
    #[snafu(display(
        "hash rate {hash_rate} must be between {} and {max}",
        min.display_ceil()
    ))]
    HashRateOutOfRange {
        hash_rate: HashRate,
        min: HashRate,
        max: HashRate,
    },
    #[snafu(display("price calculation overflow"))]
    HashPriceOverflow,
    #[snafu(display("hash price bid {bid} is below minimum {minimum}"))]
    HashPriceBelowMinimum { bid: HashPrice, minimum: HashPrice },
    #[snafu(display("order total {amount} is below dust limit {dust_limit}"))]
    BelowDustLimit { amount: Amount, dust_limit: Amount },
    #[snafu(display("wallet is still syncing, try again shortly"))]
    WalletSyncing,
    #[snafu(display("too many order creations (limit {limit} per minute)"))]
    OrderRateLimited { limit: usize },
    #[snafu(display("order id space exhausted"))]
    OrderIdExhausted,
    #[snafu(display("tap id space exhausted"))]
    TapIdExhausted,
    #[snafu(display("requested {requested} exceeds available capacity of {available}"))]
    InsufficientCapacity {
        requested: HashDays,
        available: HashDays,
    },
    #[snafu(display("wallet not configured, bucket orders unavailable"))]
    WalletRequired,
    #[snafu(display("wallet persistence failed: {error:#}"))]
    WalletPersistence { error: anyhow::Error },
    #[snafu(display("active order {id} is missing upstream"))]
    MissingActiveUpstream { id: u32 },
    #[snafu(display("order {id} not found"))]
    OrderNotFound { id: u32 },
    #[snafu(display("order {id} is not a bucket order"))]
    NotABucketOrder { id: u32 },
    #[snafu(display("order {id} has no confirmed unspent funds"))]
    NoUnspentFunds { id: u32 },
    #[snafu(display("order {id} default refund destination has the wrong network"))]
    InvalidRefundDestination { id: u32 },
    #[snafu(display("order {id} is not terminal"))]
    OrderNotTerminal { id: u32 },
    #[snafu(display("order {id} is already fulfilled"))]
    OrderFulfilled { id: u32 },
    #[snafu(display("order {id} is rolling over, try again shortly"))]
    OrderRollingOver { id: u32 },
    #[snafu(display("order {id} requires manual refund of {remaining_amount}"))]
    ManualRefundRequired { id: u32, remaining_amount: Amount },
    #[snafu(display("refund construction failed: {error:#}"))]
    RefundConstruction { error: anyhow::Error },
    #[snafu(display("referrer exceeds maximum length of {max} bytes"))]
    ReferrerTooLong { max: usize },
    #[snafu(display("referrer must contain only ASCII letters, digits, hyphens, and underscores"))]
    InvalidReferrer,
}
