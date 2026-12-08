<h1 align=center><code>sv2</code></h1>

<div align=center>
  <a href=https://github.com/parasitepool/para/actions/workflows/ci.yaml>
    <img src=https://github.com/parasitepool/para/actions/workflows/ci.yaml/badge.svg alt="build status">
  </a>
</div>
<br>

`sv2` is a Rust library for the [Stratum V2](https://github.com/stratum-mining/sv2-spec)
mining protocol. It provides binary framing, `Noise_NX_Secp256k1+EllSwift_ChaChaPoly_SHA256`
authenticated encryption, Common and Mining (Standard & Extended) protocol
messages, and async Tokio codecs. This is experimental software with no
warranty. See [LICENSE](LICENSE) for more details.

Protocol Messages
-----------------

### Common Protocol

Messages defined in [03-Protocol-Overview](https://github.com/stratum-mining/sv2-spec/blob/main/03-Protocol-Overview.md).

| Message                   | Type   | Channel | Implemented |
|---------------------------|--------|---------|-------------|
| `SetupConnection`         | `0x00` | No      | ✅          |
| `SetupConnection.Success` | `0x01` | No      | ✅          |
| `SetupConnection.Error`   | `0x02` | No      | ✅          |
| `ChannelEndpointChanged`  | `0x03` | Yes     | ✅          |
| `Reconnect`               | `0x04` | No      | ✅          |

### Mining Protocol

Messages defined in [05-Mining-Protocol](https://github.com/stratum-mining/sv2-spec/blob/main/05-Mining-Protocol.md).

| Message                            | Type   | Channel | Implemented |
|------------------------------------|--------|---------|-------------|
| `OpenStandardMiningChannel`        | `0x10` | No      | ✅          |
| `OpenStandardMiningChannel.Success`| `0x11` | No      | ✅          |
| `OpenMiningChannel.Error`          | `0x12` | No      | ✅          |
| `OpenExtendedMiningChannel`        | `0x13` | No      | ✅          |
| `OpenExtendedMiningChannel.Success`| `0x14` | No      | ✅          |
| `NewMiningJob`                     | `0x15` | Yes     | ✅          |
| `UpdateChannel`                    | `0x16` | Yes     | ✅          |
| `UpdateChannel.Error`              | `0x17` | Yes     | ✅          |
| `CloseChannel`                     | `0x18` | Yes     | ✅          |
| `SetExtranoncePrefix`              | `0x19` | Yes     | ✅          |
| `SubmitSharesStandard`             | `0x1a` | Yes     | ✅          |
| `SubmitSharesExtended`             | `0x1b` | Yes     | ✅          |
| `SubmitShares.Success`             | `0x1c` | Yes     | ✅          |
| `SubmitShares.Error`               | `0x1d` | Yes     | ✅          |
| `NewExtendedMiningJob`             | `0x1f` | Yes     | ✅          |
| `SetNewPrevHash`                   | `0x20` | Yes     | ✅          |
| `SetTarget`                        | `0x21` | Yes     | ✅          |
| `SetCustomMiningJob`               | `0x22` | Yes     | ❌          |
| `SetCustomMiningJob.Success`       | `0x23` | Yes     | ❌          |
| `SetCustomMiningJob.Error`         | `0x24` | Yes     | ❌          |
| `SetGroupChannel`                  | `0x25` | No      | ✅          |

### Subprotocols

| Subprotocol                     | Implemented |
|---------------------------------|-------------|
| Mining Protocol (Standard + Ext)| ✅          |
| Job Declaration Protocol        | ❌          |
| Template Distribution Protocol  | ❌          |

Types
-----

| Type                 | Description                                                        |
|----------------------|--------------------------------------------------------------------|
| `U256`               | 256-bit little-endian integer with `bitcoin` hash/target conversions |
| `FrameHeader`        | Validated 6-byte SV2 frame header (`extension_type`, `msg_type`, `U24` length) |
| `Frame`              | Raw framed message (`header` + `payload`)                          |
| `Message`            | All Common + Mining messages plus `Unknown(Frame)` for extensions  |
| `AuthorityPublicKey` | BIP340 x-only authority key with Base58Check encoding              |
| `Certificate`        | `SIGNATURE_NOISE_MESSAGE` signing and verification (±10s clock-skew leeway) |
| `Initiator`          | Client-side Noise NX handshake state machine                       |
| `Responder`          | Server-side Noise NX handshake state machine                       |
| `NoiseTransport`     | Authenticated ChaCha20-Poly1305 transport & Tokio codec, splittable into halves |
| `DecryptStatus`      | Result of incremental in-place frame decryption (`NeedMore` / `Frame`) |
| `PlaintextCodec`     | `tokio_util::codec` unencrypted frame codec                        |

### Notes

- Extension `0x0001` (Extensions Negotiation) and trailing TLV fields on core messages are not yet implemented; trailing bytes on core messages are rejected per spec §3.4.2 while extensions are unnegotiated.
- `Certificate::verify` allows ±10 seconds of clock skew around `[valid_from, not_valid_after]`.

Helpers
-------

| Function              | Description                                                      |
|-----------------------|------------------------------------------------------------------|
| `merkle_root`         | Compute merkle root from coinbase parts, extranonce, and path    |
| `pt_len_to_ct_len`    | Convert plaintext payload length to chunked AEAD ciphertext size |
| `generate_keypair`    | Generate a fresh secp256k1 keypair                               |
| `handshake_initiator` | Run async client-side Noise NX handshake over a Tokio stream     |
| `handshake_responder` | Run async server-side Noise NX handshake over a Tokio stream     |

Feature Flags
-------------

| Flag     | Description                                                    | Default |
|----------|----------------------------------------------------------------|---------|
| `tokio`  | Async Noise handshake helpers and `tokio_util` codecs          | On      |
| `client` | Async SV2 Mining client (`sv2::client`) for extended channels  | Off     |

Client
------

Enabling the `client` feature adds `sv2::client`, a Tokio-based SV2 mining client:

- `Client::connect` / `Client::connect_with_cancel` establish a Noise NX (or plaintext) TCP connection and spawn independent reader and batched writer tasks that shut down automatically when the `Client` is dropped or cancelled.
- `ChannelTracker` tracks `NewExtendedMiningJob`, `SetNewPrevHash`, `SetTarget`, `SetExtranoncePrefix`, and `SetGroupChannel` transitions for an opened extended channel.
- The client supports **extended mining channels only** (`OpenExtendedMiningChannel` / `SubmitSharesExtended`). Standard channel wire types remain in the top-level crate for server implementations.

Examples
--------

### Encoding and Decoding Frames

```rust
use sv2::{ClientFlags, Frame, Message, Protocol, SetupConnection};

let msg = Message::SetupConnection(SetupConnection {
    protocol: Protocol::Mining,
    min_version: 2,
    max_version: 2,
    flags: ClientFlags::REQUIRES_VERSION_ROLLING.bits(),
    endpoint_host: "pool.example.com".into(),
    endpoint_port: 34254,
    vendor: "para".into(),
    hardware_version: "cpu".into(),
    firmware: "0.1.0".into(),
    device_id: "".into(),
});

let wire = msg.to_frame()?.to_bytes();
let frame = Frame::from_bytes(&wire)?;
let decoded = Message::from_frame(frame.header(), frame.payload())?;
assert_eq!(decoded, msg);
```

### Async Noise Handshake and Framed Transport

```rust
use futures::{SinkExt, StreamExt};
use sv2::{
    AuthorityPublicKey, ClientFlags, Message, Protocol, SetupConnection, handshake_initiator,
};
use tokio::net::TcpStream;
use tokio_util::codec::{FramedRead, FramedWrite};

#[tokio::main]
async fn main() -> sv2::Result {
    let authority: AuthorityPublicKey =
        "9bXiEd8boQVhq7WddEcERUL5tyyJVFYdU8th3HfbNXK3Yw6GRXh".parse()?;
    let stream = TcpStream::connect("127.0.0.1:34254").await?;

    let (stream, transport) = handshake_initiator(stream, authority).await?;
    let (read_half, write_half) = stream.into_split();
    let (enc, dec) = transport.into_split();

    let mut tx = FramedWrite::new(write_half, enc);
    let mut rx = FramedRead::new(read_half, dec);

    tx.send(Message::from(SetupConnection {
        protocol: Protocol::Mining,
        min_version: 2,
        max_version: 2,
        flags: ClientFlags::REQUIRES_STANDARD_JOBS.bits(),
        endpoint_host: "127.0.0.1".into(),
        endpoint_port: 34254,
        vendor: "para".into(),
        hardware_version: "cpu".into(),
        firmware: "0.1.0".into(),
        device_id: "".into(),
    }))
    .await?;

    if let Some(reply) = rx.next().await {
        println!("received: {:?}", reply?);
    }

    Ok(())
}
```
