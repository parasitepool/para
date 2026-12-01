use {
    super::*,
    bitcoin::{
        base58,
        hashes::{hmac, sha256},
        secp256k1::{
            self, All, Keypair, PublicKey, Secp256k1, SecretKey, XOnlyPublicKey,
            ellswift::{ElligatorSwift, ElligatorSwiftParty},
            schnorr::Signature,
        },
    },
    chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce, Tag, aead::AeadInPlace},
    rand::RngCore,
    std::time::{SystemTime, UNIX_EPOCH},
    zeroize::Zeroize,
};

const PROTOCOL_NAME: &str = "Noise_NX_Secp256k1+EllSwift_ChaChaPoly_SHA256";
pub(crate) const AEAD_MAC_LEN: usize = 16;
pub(crate) const MAX_CT_CHUNK: usize = 65_535;
pub(crate) const MAX_PT_CHUNK: usize = MAX_CT_CHUNK - AEAD_MAC_LEN;
pub const ENCRYPTED_HEADER_LEN: usize = FRAME_HEADER_LEN + AEAD_MAC_LEN;
const ELLSWIFT_LEN: usize = 64;
pub const ACT1_LEN: usize = ELLSWIFT_LEN;
const CERT_LEN: usize = 74;
pub const ACT2_LEN: usize =
    ELLSWIFT_LEN + (ELLSWIFT_LEN + AEAD_MAC_LEN) + (CERT_LEN + AEAD_MAC_LEN);
const CERT_VERSION: u16 = 0;
const CERT_TIME_LEEWAY: u32 = 10;
const AUTHORITY_KEY_VERSION: u16 = 1;
const MAX_AUTHORITY_B58_LEN: usize = 64;
const NONCE_WATERMARK: u64 = u64::MAX - (1 << 20);

static SECP: LazyLock<Secp256k1<All>> = LazyLock::new(|| {
    let mut secp = Secp256k1::new();
    let mut seed = [0u8; 32];
    rand::rng().fill_bytes(&mut seed);
    secp.seeded_randomize(&seed);
    seed.zeroize();
    secp
});

pub fn generate_keypair() -> Keypair {
    let mut sk_bytes = [0u8; 32];
    loop {
        rand::rng().fill_bytes(&mut sk_bytes);
        if let Ok(mut sk) = SecretKey::from_slice(&sk_bytes) {
            sk_bytes.zeroize();
            let kp = Keypair::from_secret_key(&SECP, &sk);
            sk.non_secure_erase();
            return kp;
        }
    }
}

fn generate_ellswift(kp: &Keypair) -> ElligatorSwift {
    let mut sk = kp.secret_key();
    let mut aux = [0u8; 32];
    rand::rng().fill_bytes(&mut aux);
    let es = ElligatorSwift::from_seckey(&SECP, sk, Some(aux));
    sk.non_secure_erase();
    aux.zeroize();
    es
}

fn unix_now() -> Result<u32> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::InvalidCertificate {
            reason: "system clock before unix epoch",
        })?
        .as_secs();
    u32::try_from(secs).map_err(|_| Error::InvalidCertificate {
        reason: "system clock overflow",
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AuthorityPublicKey(XOnlyPublicKey);

impl AuthorityPublicKey {
    pub fn from_xonly(pk: XOnlyPublicKey) -> Self {
        Self(pk)
    }

    pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self> {
        XOnlyPublicKey::from_slice(bytes)
            .map(Self)
            .map_err(|_| Error::InvalidAuthorityKey)
    }

    pub fn from_keypair(kp: &Keypair) -> Self {
        Self(kp.x_only_public_key().0)
    }

    pub fn as_xonly(&self) -> &XOnlyPublicKey {
        &self.0
    }

    pub fn to_bytes(&self) -> [u8; 32] {
        self.0.serialize()
    }

    pub fn to_base58check(&self) -> String {
        let mut raw = [0u8; 34];
        raw[..2].copy_from_slice(&AUTHORITY_KEY_VERSION.to_le_bytes());
        raw[2..].copy_from_slice(&self.0.serialize());
        base58::encode_check(&raw)
    }

    pub fn from_base58check(s: &str) -> Result<Self> {
        if s.is_empty() || s.len() > MAX_AUTHORITY_B58_LEN {
            return Err(Error::InvalidAuthorityKey);
        }
        let decoded = base58::decode_check(s).map_err(|_| Error::InvalidAuthorityKey)?;
        if decoded.len() != 34 {
            return Err(Error::InvalidAuthorityKey);
        }
        let version = u16::from_le_bytes([decoded[0], decoded[1]]);
        if version != AUTHORITY_KEY_VERSION {
            return Err(Error::InvalidAuthorityKey);
        }
        let pk_bytes: [u8; 32] = decoded[2..34].try_into().unwrap();
        Self::from_bytes(&pk_bytes)
    }
}

impl fmt::Display for AuthorityPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base58check())
    }
}

impl FromStr for AuthorityPublicKey {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::from_base58check(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Certificate {
    pub version: u16,
    pub valid_from: u32,
    pub not_valid_after: u32,
    pub signature: [u8; 64],
}

impl Certificate {
    pub fn sign(
        valid_from: u32,
        not_valid_after: u32,
        static_pk: &XOnlyPublicKey,
        authority: &Keypair,
    ) -> Self {
        let mut aux = [0u8; 32];
        rand::rng().fill_bytes(&mut aux);
        let msg = cert_message(CERT_VERSION, valid_from, not_valid_after, static_pk);
        let sig = SECP.sign_schnorr_with_aux_rand(&msg, authority, &aux);
        aux.zeroize();
        Self {
            version: CERT_VERSION,
            valid_from,
            not_valid_after,
            signature: sig.serialize(),
        }
    }

    pub fn verify(
        &self,
        static_pk: &XOnlyPublicKey,
        authority: &AuthorityPublicKey,
        now: u32,
    ) -> Result {
        if self.version != CERT_VERSION {
            return Err(Error::InvalidCertificate {
                reason: "unsupported version",
            });
        }
        let sig = Signature::from_slice(&self.signature).expect("64-byte array");
        let msg = cert_message(
            self.version,
            self.valid_from,
            self.not_valid_after,
            static_pk,
        );
        SECP.verify_schnorr(&sig, &msg, authority.as_xonly())
            .map_err(|_| Error::InvalidCertificate {
                reason: "signature verification failed",
            })?;
        if self.valid_from > self.not_valid_after
            || now < self.valid_from.saturating_sub(CERT_TIME_LEEWAY)
            || now > self.not_valid_after.saturating_add(CERT_TIME_LEEWAY)
        {
            return Err(Error::InvalidCertificate {
                reason: "outside validity window",
            });
        }
        Ok(())
    }

    pub fn to_bytes(&self) -> [u8; CERT_LEN] {
        let mut out = [0u8; CERT_LEN];
        out[0..2].copy_from_slice(&self.version.to_le_bytes());
        out[2..6].copy_from_slice(&self.valid_from.to_le_bytes());
        out[6..10].copy_from_slice(&self.not_valid_after.to_le_bytes());
        out[10..74].copy_from_slice(&self.signature);
        out
    }

    pub fn from_bytes(bytes: [u8; CERT_LEN]) -> Self {
        Self {
            version: u16::from_le_bytes([bytes[0], bytes[1]]),
            valid_from: u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]),
            not_valid_after: u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]),
            signature: bytes[10..74].try_into().unwrap(),
        }
    }
}

fn cert_message(
    version: u16,
    valid_from: u32,
    not_valid_after: u32,
    static_pk: &XOnlyPublicKey,
) -> secp256k1::Message {
    let mut signed = [0u8; 42];
    signed[0..2].copy_from_slice(&version.to_le_bytes());
    signed[2..6].copy_from_slice(&valid_from.to_le_bytes());
    signed[6..10].copy_from_slice(&not_valid_after.to_le_bytes());
    signed[10..42].copy_from_slice(&static_pk.serialize());
    secp256k1::Message::from_digest(sha256::Hash::hash(&signed).to_byte_array())
}

struct TransportCipher {
    cipher: ChaCha20Poly1305,
    nonce: u64,
}

impl TransportCipher {
    fn from_key(mut key_bytes: [u8; 32]) -> Self {
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&key_bytes));
        key_bytes.zeroize();
        Self { cipher, nonce: 0 }
    }

    fn has_budget(&self, chunks: u64) -> bool {
        self.nonce < NONCE_WATERMARK && chunks <= NONCE_WATERMARK - self.nonce
    }

    fn noise_nonce(n: u64) -> Nonce {
        let mut bytes = [0u8; 12];
        bytes[4..12].copy_from_slice(&n.to_le_bytes());
        *Nonce::from_slice(&bytes)
    }

    fn encrypt_detached(&mut self, ad: &[u8], data: &mut [u8]) -> Result<[u8; AEAD_MAC_LEN]> {
        if self.nonce >= NONCE_WATERMARK {
            return Err(Error::NonceExhausted);
        }
        let nonce = Self::noise_nonce(self.nonce);
        let tag = self
            .cipher
            .encrypt_in_place_detached(&nonce, ad, data)
            .map_err(|_| Error::Aead)?;
        self.nonce += 1;
        Ok(tag.into())
    }

    fn decrypt_detached(&mut self, ad: &[u8], data: &mut [u8], tag: &[u8; AEAD_MAC_LEN]) -> Result {
        if self.nonce >= NONCE_WATERMARK {
            return Err(Error::NonceExhausted);
        }
        let nonce = Self::noise_nonce(self.nonce);
        self.cipher
            .decrypt_in_place_detached(&nonce, ad, data, Tag::from_slice(tag))
            .map_err(|_| Error::Aead)?;
        self.nonce += 1;
        Ok(())
    }
}

struct HandshakeState {
    h: [u8; 32],
    ck: [u8; 32],
    cs: Option<TransportCipher>,
}

impl HandshakeState {
    fn new() -> Self {
        let protocol_hash = noise_protocol_hash();
        let h = sha256::Hash::hash(&protocol_hash).to_byte_array();
        Self {
            h,
            ck: protocol_hash,
            cs: None,
        }
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut engine = sha256::Hash::engine();
        engine.input(&self.h);
        engine.input(data);
        self.h = sha256::Hash::from_engine(engine).to_byte_array();
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (ck, temp_k) = hkdf_2(&self.ck, ikm);
        self.ck = ck;
        self.cs = Some(TransportCipher::from_key(temp_k));
    }

    fn encrypt_and_hash<const N: usize>(&mut self, plaintext: &[u8; N], out: &mut [u8]) -> Result {
        debug_assert_eq!(out.len(), N + AEAD_MAC_LEN);
        out[..N].copy_from_slice(plaintext);
        let cs = self.cs.as_mut().expect("cipher initialized by mix_key");
        let tag = cs.encrypt_detached(&self.h, &mut out[..N])?;
        out[N..].copy_from_slice(&tag);
        self.mix_hash(out);
        Ok(())
    }

    fn decrypt_and_hash<const N: usize>(&mut self, ciphertext: &[u8]) -> Result<[u8; N]> {
        if ciphertext.len() != N + AEAD_MAC_LEN {
            return Err(Error::Aead);
        }
        let mut pt: [u8; N] = ciphertext[..N].try_into().unwrap();
        let tag: [u8; AEAD_MAC_LEN] = ciphertext[N..].try_into().unwrap();
        let cs = self.cs.as_mut().expect("cipher initialized by mix_key");
        cs.decrypt_detached(&self.h, &mut pt, &tag)?;
        self.mix_hash(ciphertext);
        Ok(pt)
    }

    fn split(&self) -> (TransportCipher, TransportCipher) {
        let (k1, k2) = hkdf_2(&self.ck, &[]);
        (TransportCipher::from_key(k1), TransportCipher::from_key(k2))
    }
}

impl Drop for HandshakeState {
    fn drop(&mut self) {
        self.h.zeroize();
        self.ck.zeroize();
    }
}

fn hmac_sha256(key: &[u8; 32], data: &[u8]) -> [u8; 32] {
    let mut engine = hmac::HmacEngine::<sha256::Hash>::new(key);
    engine.input(data);
    hmac::Hmac::<sha256::Hash>::from_engine(engine).to_byte_array()
}

fn hkdf_2(chaining_key: &[u8; 32], ikm: &[u8]) -> ([u8; 32], [u8; 32]) {
    let mut temp_key = hmac_sha256(chaining_key, ikm);
    let out1 = hmac_sha256(&temp_key, &[0x01]);
    let mut in2 = [0u8; 33];
    in2[..32].copy_from_slice(&out1);
    in2[32] = 0x02;
    let out2 = hmac_sha256(&temp_key, &in2);
    temp_key.zeroize();
    in2.zeroize();
    (out1, out2)
}

fn ellswift_ecdh(
    our_kp: &Keypair,
    our_ell: ElligatorSwift,
    their_ell: ElligatorSwift,
    party: ElligatorSwiftParty,
) -> [u8; 32] {
    let mut sk = our_kp.secret_key();
    let (ell_a, ell_b) = match party {
        ElligatorSwiftParty::A => (our_ell, their_ell),
        ElligatorSwiftParty::B => (their_ell, our_ell),
    };
    let shared = ElligatorSwift::shared_secret(ell_a, ell_b, sk, party, None).to_secret_bytes();
    sk.non_secure_erase();
    shared
}

pub struct Initiator {
    hs: HandshakeState,
    e: Keypair,
    e_ellswift: ElligatorSwift,
    authority: AuthorityPublicKey,
}

impl Initiator {
    pub fn new(authority: AuthorityPublicKey) -> (Self, [u8; ACT1_LEN]) {
        let e = generate_keypair();
        let e_ellswift = generate_ellswift(&e);
        Self::start_with(authority, e, e_ellswift)
    }

    fn start_with(
        authority: AuthorityPublicKey,
        e: Keypair,
        e_ellswift: ElligatorSwift,
    ) -> (Self, [u8; ACT1_LEN]) {
        let mut hs = HandshakeState::new();
        let act1 = e_ellswift.to_array();
        hs.mix_hash(&act1);
        hs.mix_hash(&[]);
        (
            Self {
                hs,
                e,
                e_ellswift,
                authority,
            },
            act1,
        )
    }

    #[cfg(test)]
    fn with_ephemeral(
        authority: AuthorityPublicKey,
        e: Keypair,
        e_ellswift: ElligatorSwift,
    ) -> (Self, [u8; ACT1_LEN]) {
        assert_eq!(
            PublicKey::from_ellswift(e_ellswift).x_only_public_key().0,
            e.x_only_public_key().0
        );
        Self::start_with(authority, e, e_ellswift)
    }

    pub fn finish(self, act2: &[u8; ACT2_LEN]) -> Result<NoiseTransport> {
        self.finish_with_now(act2, unix_now()?)
    }

    pub fn finish_with_now(mut self, act2: &[u8; ACT2_LEN], now: u32) -> Result<NoiseTransport> {
        let re_bytes: [u8; ELLSWIFT_LEN] = act2[0..ELLSWIFT_LEN].try_into().unwrap();
        let re_ellswift = ElligatorSwift::from_array(re_bytes);
        self.hs.mix_hash(&re_bytes);

        let mut ee = ellswift_ecdh(
            &self.e,
            self.e_ellswift,
            re_ellswift,
            ElligatorSwiftParty::A,
        );
        self.hs.mix_key(&ee);
        ee.zeroize();

        let enc_s_end = ELLSWIFT_LEN + ELLSWIFT_LEN + AEAD_MAC_LEN;
        let rs_bytes = self
            .hs
            .decrypt_and_hash::<ELLSWIFT_LEN>(&act2[ELLSWIFT_LEN..enc_s_end])?;
        let rs_ellswift = ElligatorSwift::from_array(rs_bytes);

        let mut es = ellswift_ecdh(
            &self.e,
            self.e_ellswift,
            rs_ellswift,
            ElligatorSwiftParty::A,
        );
        self.hs.mix_key(&es);
        es.zeroize();

        let cert_bytes = self
            .hs
            .decrypt_and_hash::<CERT_LEN>(&act2[enc_s_end..ACT2_LEN])?;
        let cert = Certificate::from_bytes(cert_bytes);

        let rs_xonly = PublicKey::from_ellswift(rs_ellswift).x_only_public_key().0;
        cert.verify(&rs_xonly, &self.authority, now)?;

        let (c1, c2) = self.hs.split();
        Ok(NoiseTransport::new(c1, c2))
    }
}

impl Drop for Initiator {
    fn drop(&mut self) {
        self.e.non_secure_erase();
    }
}

pub struct Responder {
    hs: HandshakeState,
    e: Keypair,
    e_ellswift: ElligatorSwift,
    s: Keypair,
    s_ellswift: ElligatorSwift,
    certificate: Certificate,
}

impl Responder {
    pub fn from_certificate(static_key: Keypair, certificate: Certificate) -> Self {
        let e = generate_keypair();
        let e_ellswift = generate_ellswift(&e);
        let s_ellswift = generate_ellswift(&static_key);
        Self {
            hs: HandshakeState::new(),
            e,
            e_ellswift,
            s: static_key,
            s_ellswift,
            certificate,
        }
    }

    pub fn from_authority(
        authority: &Keypair,
        static_key: Keypair,
        valid_from: u32,
        not_valid_after: u32,
    ) -> Self {
        let static_xonly = static_key.x_only_public_key().0;
        let cert = Certificate::sign(valid_from, not_valid_after, &static_xonly, authority);
        Self::from_certificate(static_key, cert)
    }

    #[cfg(test)]
    fn with_ephemeral(
        static_key: Keypair,
        s_ellswift: ElligatorSwift,
        certificate: Certificate,
        e: Keypair,
        e_ellswift: ElligatorSwift,
    ) -> Self {
        assert_eq!(
            PublicKey::from_ellswift(s_ellswift).x_only_public_key().0,
            static_key.x_only_public_key().0
        );
        assert_eq!(
            PublicKey::from_ellswift(e_ellswift).x_only_public_key().0,
            e.x_only_public_key().0
        );
        Self {
            hs: HandshakeState::new(),
            e,
            e_ellswift,
            s: static_key,
            s_ellswift,
            certificate,
        }
    }

    pub fn respond(mut self, act1: &[u8; ACT1_LEN]) -> Result<([u8; ACT2_LEN], NoiseTransport)> {
        let re_ellswift = ElligatorSwift::from_array(*act1);
        self.hs.mix_hash(act1);
        self.hs.mix_hash(&[]);

        let mut out = [0u8; ACT2_LEN];
        let e_bytes = self.e_ellswift.to_array();
        out[0..ELLSWIFT_LEN].copy_from_slice(&e_bytes);
        self.hs.mix_hash(&e_bytes);

        let mut ee = ellswift_ecdh(
            &self.e,
            self.e_ellswift,
            re_ellswift,
            ElligatorSwiftParty::B,
        );
        self.hs.mix_key(&ee);
        ee.zeroize();

        let enc_s_end = ELLSWIFT_LEN + ELLSWIFT_LEN + AEAD_MAC_LEN;
        self.hs.encrypt_and_hash(
            &self.s_ellswift.to_array(),
            &mut out[ELLSWIFT_LEN..enc_s_end],
        )?;

        let mut es = ellswift_ecdh(
            &self.s,
            self.s_ellswift,
            re_ellswift,
            ElligatorSwiftParty::B,
        );
        self.hs.mix_key(&es);
        es.zeroize();

        self.hs
            .encrypt_and_hash(&self.certificate.to_bytes(), &mut out[enc_s_end..ACT2_LEN])?;

        let (c1, c2) = self.hs.split();
        Ok((out, NoiseTransport::new(c2, c1)))
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.e.non_secure_erase();
        self.s.non_secure_erase();
    }
}

fn frame_chunk_count(pt_payload_len: usize) -> u64 {
    let payload_chunks = if pt_payload_len == 0 {
        0
    } else {
        pt_payload_len.div_ceil(MAX_PT_CHUNK) as u64
    };
    1 + payload_chunks
}

pub struct NoiseTransport {
    encryptor: NoiseEncryptor,
    decryptor: NoiseDecryptor,
}

impl NoiseTransport {
    fn new(send: TransportCipher, recv: TransportCipher) -> Self {
        Self {
            encryptor: NoiseEncryptor { cs: send },
            decryptor: NoiseDecryptor {
                cs: recv,
                max_payload_len: DEFAULT_MAX_MINING_PAYLOAD,
                pending_header: None,
                poisoned: false,
            },
        }
    }

    pub fn with_max_payload_len(mut self, max_payload_len: usize) -> Self {
        self.decryptor.max_payload_len = max_payload_len;
        self
    }

    pub fn into_split(self) -> (NoiseEncryptor, NoiseDecryptor) {
        (self.encryptor, self.decryptor)
    }

    pub fn encryptor_mut(&mut self) -> &mut NoiseEncryptor {
        &mut self.encryptor
    }

    pub fn decryptor_mut(&mut self) -> &mut NoiseDecryptor {
        &mut self.decryptor
    }
}

pub struct NoiseEncryptor {
    cs: TransportCipher,
}

impl NoiseEncryptor {
    pub fn encrypt_frame(&mut self, header: FrameHeader, payload: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.encrypt_frame_into(header, payload, &mut out)?;
        Ok(out)
    }

    pub fn encrypt_frame_into(
        &mut self,
        header: FrameHeader,
        payload: &[u8],
        out: &mut Vec<u8>,
    ) -> Result {
        let total = self.encrypt_frame_len(header, payload)?;
        let start = out.len();
        out.resize(start + total, 0);
        if let Err(err) = self.encrypt_frame_unchecked(header, payload, &mut out[start..]) {
            out.truncate(start);
            return Err(err);
        }
        Ok(())
    }

    pub fn encrypt_message(&mut self, msg: &Message) -> Result<Vec<u8>> {
        let frame = msg.to_frame()?;
        self.encrypt_frame(frame.header(), frame.payload())
    }

    pub(crate) fn encrypt_frame_len(&self, header: FrameHeader, payload: &[u8]) -> Result<usize> {
        let msg_len = header.msg_length() as usize;
        if msg_len != payload.len() {
            return Err(Error::PayloadLengthMismatch {
                header: msg_len,
                payload: payload.len(),
            });
        }
        if !self.cs.has_budget(frame_chunk_count(payload.len())) {
            return Err(Error::NonceExhausted);
        }
        Ok(ENCRYPTED_HEADER_LEN + header.encrypted_payload_len())
    }

    pub(crate) fn encrypt_frame_unchecked(
        &mut self,
        header: FrameHeader,
        payload: &[u8],
        dst: &mut [u8],
    ) -> Result {
        let mut pos = 0;
        let hdr = header.to_bytes();
        dst[pos..pos + FRAME_HEADER_LEN].copy_from_slice(&hdr);
        let tag = self
            .cs
            .encrypt_detached(&[], &mut dst[pos..pos + FRAME_HEADER_LEN])?;
        pos += FRAME_HEADER_LEN;
        dst[pos..pos + AEAD_MAC_LEN].copy_from_slice(&tag);
        pos += AEAD_MAC_LEN;

        for chunk in payload.chunks(MAX_PT_CHUNK) {
            dst[pos..pos + chunk.len()].copy_from_slice(chunk);
            let tag = self
                .cs
                .encrypt_detached(&[], &mut dst[pos..pos + chunk.len()])?;
            pos += chunk.len();
            dst[pos..pos + AEAD_MAC_LEN].copy_from_slice(&tag);
            pos += AEAD_MAC_LEN;
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecryptStatus {
    NeedMore { consumed: usize, needed: usize },
    Frame { consumed: usize, frame: Frame },
}

pub(crate) enum DecryptInPlace {
    NeedMore {
        consumed: usize,
        needed: usize,
    },
    Frame {
        consumed: usize,
        header: FrameHeader,
        pt_range: Range<usize>,
    },
}

pub struct NoiseDecryptor {
    cs: TransportCipher,
    max_payload_len: usize,
    pending_header: Option<(FrameHeader, usize)>,
    poisoned: bool,
}

impl NoiseDecryptor {
    pub fn set_max_payload_len(&mut self, max_payload_len: usize) {
        self.max_payload_len = max_payload_len;
    }

    pub fn max_payload_len(&self) -> usize {
        self.max_payload_len
    }

    #[cfg(any(feature = "tokio", test))]
    pub(crate) fn pending_header(&self) -> Option<(FrameHeader, usize)> {
        self.pending_header
    }

    fn poison(&mut self) {
        self.poisoned = true;
        self.pending_header = None;
    }

    fn decrypt_header(&mut self, ct: &[u8; ENCRYPTED_HEADER_LEN]) -> Result<FrameHeader> {
        let mut buf: [u8; FRAME_HEADER_LEN] = ct[..FRAME_HEADER_LEN].try_into().unwrap();
        let tag: [u8; AEAD_MAC_LEN] = ct[FRAME_HEADER_LEN..].try_into().unwrap();
        if let Err(err) = self.cs.decrypt_detached(&[], &mut buf, &tag) {
            self.poison();
            return Err(err);
        }
        let header = FrameHeader::from_bytes(&buf)?;
        let msg_len = header.msg_length() as usize;
        if msg_len > self.max_payload_len {
            self.poison();
            return Err(Error::PayloadTooLarge {
                len: msg_len,
                max: self.max_payload_len,
            });
        }
        Ok(header)
    }

    fn decrypt_payload_in_place(&mut self, buf: &mut [u8], header: FrameHeader) -> Result {
        let pt_len = header.msg_length() as usize;
        if pt_len == 0 {
            return Ok(());
        }

        let chunks = pt_len.div_ceil(MAX_PT_CHUNK) as u64;
        if !self.cs.has_budget(chunks) {
            self.poison();
            return Err(Error::NonceExhausted);
        }

        let mut ct_offset = 0;
        let mut pt_offset = 0;
        let mut remaining_pt = pt_len;
        while remaining_pt > 0 {
            let chunk_pt = remaining_pt.min(MAX_PT_CHUNK);
            let tag: [u8; AEAD_MAC_LEN] = buf
                [ct_offset + chunk_pt..ct_offset + chunk_pt + AEAD_MAC_LEN]
                .try_into()
                .unwrap();
            if let Err(err) =
                self.cs
                    .decrypt_detached(&[], &mut buf[ct_offset..ct_offset + chunk_pt], &tag)
            {
                buf[..pt_offset].zeroize();
                self.poison();
                return Err(err);
            }
            if pt_offset != ct_offset {
                buf.copy_within(ct_offset..ct_offset + chunk_pt, pt_offset);
            }
            ct_offset += chunk_pt + AEAD_MAC_LEN;
            pt_offset += chunk_pt;
            remaining_pt -= chunk_pt;
        }
        Ok(())
    }

    pub(crate) fn decrypt_next_in_place(&mut self, buf: &mut [u8]) -> Result<DecryptInPlace> {
        if self.poisoned {
            return Err(Error::TransportPoisoned);
        }

        let (header, ct_len, hdr_consumed) = match self.pending_header {
            Some((header, ct_len)) => (header, ct_len, 0),
            None => {
                if buf.len() < ENCRYPTED_HEADER_LEN {
                    return Ok(DecryptInPlace::NeedMore {
                        consumed: 0,
                        needed: ENCRYPTED_HEADER_LEN - buf.len(),
                    });
                }
                let hdr_ct: &[u8; ENCRYPTED_HEADER_LEN] =
                    buf[..ENCRYPTED_HEADER_LEN].try_into().unwrap();
                let header = self.decrypt_header(hdr_ct)?;
                let ct_len = header.encrypted_payload_len();
                let payload_avail = buf.len() - ENCRYPTED_HEADER_LEN;
                if payload_avail < ct_len {
                    self.pending_header = Some((header, ct_len));
                    return Ok(DecryptInPlace::NeedMore {
                        consumed: ENCRYPTED_HEADER_LEN,
                        needed: ct_len - payload_avail,
                    });
                }
                (header, ct_len, ENCRYPTED_HEADER_LEN)
            }
        };

        let payload_avail = buf.len() - hdr_consumed;
        if payload_avail < ct_len {
            return Ok(DecryptInPlace::NeedMore {
                consumed: 0,
                needed: ct_len - payload_avail,
            });
        }

        self.pending_header = None;
        let payload_end = hdr_consumed + ct_len;
        self.decrypt_payload_in_place(&mut buf[hdr_consumed..payload_end], header)?;
        let pt_len = header.msg_length() as usize;
        Ok(DecryptInPlace::Frame {
            consumed: payload_end,
            header,
            pt_range: hdr_consumed..hdr_consumed + pt_len,
        })
    }

    pub fn decrypt_next(&mut self, buf: &mut [u8]) -> Result<DecryptStatus> {
        match self.decrypt_next_in_place(buf)? {
            DecryptInPlace::NeedMore { consumed, needed } => {
                Ok(DecryptStatus::NeedMore { consumed, needed })
            }
            DecryptInPlace::Frame {
                consumed,
                header,
                pt_range,
            } => {
                let frame = Frame::from_parts(header, buf[pt_range].to_vec())?;
                Ok(DecryptStatus::Frame { consumed, frame })
            }
        }
    }
}

fn noise_protocol_hash() -> [u8; 32] {
    sha256::Hash::hash(PROTOCOL_NAME.as_bytes()).to_byte_array()
}

#[cfg(test)]
mod tests {
    use {super::*, pretty_assertions::assert_eq};

    fn handshake_pair() -> (NoiseTransport, NoiseTransport) {
        let authority = generate_keypair();
        let static_kp = generate_keypair();
        let now = 1_750_000_000u32;

        let (init, act1) = Initiator::new(AuthorityPublicKey::from_keypair(&authority));
        let resp = Responder::from_authority(&authority, static_kp, now - 60, now + 60);
        let (act2, resp_t) = resp.respond(&act1).unwrap();
        let init_t = init.finish_with_now(&act2, now).unwrap();
        (init_t, resp_t)
    }

    #[test]
    fn nonce_watermark_enforced_on_encrypt_and_decrypt() {
        let (init_t, resp_t) = handshake_pair();
        let (mut enc, _) = init_t.into_split();
        let (_, mut dec) = resp_t.into_split();

        let empty_hdr = FrameHeader::new(0, 0x01, 0).unwrap();
        let one_byte_hdr = FrameHeader::new(0, 0x01, 1).unwrap();
        let valid_ct = enc.encrypt_frame(empty_hdr, &[]).unwrap();

        enc.cs.nonce = NONCE_WATERMARK - 1;
        assert!(matches!(
            enc.encrypt_frame(one_byte_hdr, &[0xAA]),
            Err(Error::NonceExhausted)
        ));
        assert_eq!(enc.cs.nonce, NONCE_WATERMARK - 1);
        assert!(enc.encrypt_frame(empty_hdr, &[]).is_ok());
        assert_eq!(enc.cs.nonce, NONCE_WATERMARK);
        assert!(matches!(
            enc.encrypt_frame(empty_hdr, &[]),
            Err(Error::NonceExhausted)
        ));

        dec.cs.nonce = NONCE_WATERMARK;
        let mut buf = valid_ct.clone();
        assert!(matches!(
            dec.decrypt_next(&mut buf),
            Err(Error::NonceExhausted)
        ));
        let mut buf = valid_ct;
        assert!(matches!(
            dec.decrypt_next(&mut buf),
            Err(Error::TransportPoisoned)
        ));
    }

    #[test]
    fn nonce_watermark_enforced_during_multichunk_payload_decrypt() {
        let (init_t, resp_t) = handshake_pair();
        let (mut enc, _) = init_t.into_split();
        let (_, mut dec) = resp_t.into_split();

        let payload = vec![0x42u8; MAX_PT_CHUNK + 16];
        let hdr = FrameHeader::new(0, 0x7F, payload.len() as u32).unwrap();
        enc.cs.nonce = NONCE_WATERMARK - 3;
        let ct = enc.encrypt_frame(hdr, &payload).unwrap();

        dec.cs.nonce = NONCE_WATERMARK - 3;
        let mut hdr_buf = ct[..ENCRYPTED_HEADER_LEN].to_vec();
        assert!(matches!(
            dec.decrypt_next(&mut hdr_buf),
            Ok(DecryptStatus::NeedMore {
                consumed: ENCRYPTED_HEADER_LEN,
                ..
            })
        ));

        dec.cs.nonce = NONCE_WATERMARK - 1;
        let mut payload_buf = ct[ENCRYPTED_HEADER_LEN..].to_vec();
        assert!(matches!(
            dec.decrypt_next(&mut payload_buf),
            Err(Error::NonceExhausted)
        ));
        assert!(matches!(
            dec.decrypt_next(&mut payload_buf),
            Err(Error::TransportPoisoned)
        ));
    }

    #[test]
    fn encrypt_frame_length_mismatch_leaves_state_unchanged() {
        let (init_t, _) = handshake_pair();
        let (mut enc, _) = init_t.into_split();

        let hdr = FrameHeader::new(0, 0x01, 4).unwrap();
        let mut out = vec![0xFF];
        assert!(matches!(
            enc.encrypt_frame_into(hdr, &[1, 2], &mut out),
            Err(Error::PayloadLengthMismatch {
                header: 4,
                payload: 2
            })
        ));
        assert!(matches!(
            enc.encrypt_frame_into(hdr, &[1, 2, 3, 4, 5], &mut out),
            Err(Error::PayloadLengthMismatch {
                header: 4,
                payload: 5
            })
        ));
        assert_eq!(out, vec![0xFF]);
        assert_eq!(enc.cs.nonce, 0);
    }

    #[test]
    fn hmac_and_hkdf_match_reference_computation() {
        let k = [0u8; 32];
        let data = [0u8; 90];
        let got = hmac_sha256(&k, &data);

        let mut inner = vec![0x36u8; 64];
        inner.extend_from_slice(&data);
        let tmp = sha256::Hash::hash(&inner).to_byte_array();
        let mut outer = vec![0x5cu8; 64];
        outer.extend_from_slice(&tmp);
        let expected = sha256::Hash::hash(&outer).to_byte_array();
        assert_eq!(got, expected);

        let (out1, out2) = hkdf_2(&[0u8; 32], &[0u8; 32]);
        let prk = hmac_sha256(&[0u8; 32], &[0u8; 32]);
        let exp1 = hmac_sha256(&prk, &[0x01]);
        let mut in2 = [0u8; 33];
        in2[..32].copy_from_slice(&exp1);
        in2[32] = 0x02;
        let exp2 = hmac_sha256(&prk, &in2);
        assert_eq!(out1, exp1);
        assert_eq!(out2, exp2);
    }

    #[test]
    fn decrypt_failure_does_not_advance_nonce() {
        let mut enc = TransportCipher::from_key([0x42; 32]);
        let mut dec = TransportCipher::from_key([0x42; 32]);

        let mut ct = *b"foo";
        let tag = enc.encrypt_detached(b"bar", &mut ct).unwrap();

        let mut bad = ct;
        bad[0] ^= 0xFF;
        assert!(matches!(
            dec.decrypt_detached(b"bar", &mut bad, &tag),
            Err(Error::Aead)
        ));
        assert_eq!(dec.nonce, 0);

        let mut ok = ct;
        dec.decrypt_detached(b"bar", &mut ok, &tag).unwrap();
        assert_eq!(&ok, b"foo");
        assert_eq!(dec.nonce, 1);
    }

    #[test]
    fn ellswift_ecdh_is_role_asymmetric() {
        let a = generate_keypair();
        let b = generate_keypair();
        let a_ell = generate_ellswift(&a);
        let b_ell = generate_ellswift(&b);

        let s_init = ellswift_ecdh(&a, a_ell, b_ell, ElligatorSwiftParty::A);
        let s_resp = ellswift_ecdh(&b, b_ell, a_ell, ElligatorSwiftParty::B);
        assert_eq!(s_init, s_resp);

        let s_swapped = ellswift_ecdh(&a, a_ell, b_ell, ElligatorSwiftParty::B);
        assert_ne!(s_init, s_swapped);
    }

    #[test]
    fn spec_authority_pubkey_base58check_vector() {
        let raw: [u8; 32] = [
            118, 99, 112, 0, 151, 156, 28, 17, 175, 12, 48, 11, 205, 140, 127, 228, 134, 16, 252,
            233, 185, 193, 30, 61, 174, 227, 90, 224, 176, 138, 116, 85,
        ];
        let expected = "9bXiEd8boQVhq7WddEcERUL5tyyJVFYdU8th3HfbNXK3Yw6GRXh";

        let key = AuthorityPublicKey::from_bytes(&raw).unwrap();
        assert_eq!(key.to_base58check(), expected);
        assert_eq!(key.to_string(), expected);

        let parsed = AuthorityPublicKey::from_str(expected).unwrap();
        assert_eq!(parsed, key);
        assert_eq!(parsed.to_bytes(), raw);
    }

    #[test]
    fn authority_pubkey_rejects_invalid_inputs() {
        #[track_caller]
        fn case(input: &str) {
            assert!(matches!(
                AuthorityPublicKey::from_base58check(input),
                Err(Error::InvalidAuthorityKey)
            ));
        }

        case("");
        case("not-base58");
        case(&"1".repeat(MAX_AUTHORITY_B58_LEN + 1));

        let mut bad_ver = [0u8; 34];
        bad_ver[0] = 2;
        bad_ver[2..].copy_from_slice(&[1u8; 32]);
        case(&base58::encode_check(&bad_ver));

        case(&base58::encode_check(&[1, 0, 1, 2, 3]));

        let mut bad_x = [0xFFu8; 34];
        bad_x[0] = 1;
        bad_x[1] = 0;
        case(&base58::encode_check(&bad_x));
        assert!(matches!(
            AuthorityPublicKey::from_bytes(&[0xFF; 32]),
            Err(Error::InvalidAuthorityKey)
        ));
    }

    #[test]
    fn sri_noise_protocol_name_hash_vector() {
        let expected: [u8; 32] = [
            46, 180, 120, 129, 32, 142, 158, 238, 31, 102, 159, 103, 198, 110, 231, 14, 169, 234,
            136, 9, 13, 80, 63, 232, 48, 220, 75, 200, 62, 41, 191, 16,
        ];
        assert_eq!(noise_protocol_hash(), expected);
    }

    #[test]
    fn handshake_deterministic_and_partial_reads() {
        let authority =
            Keypair::from_secret_key(&SECP, &SecretKey::from_slice(&[0x11; 32]).unwrap());
        let static_kp =
            Keypair::from_secret_key(&SECP, &SecretKey::from_slice(&[0x22; 32]).unwrap());
        let init_e = Keypair::from_secret_key(&SECP, &SecretKey::from_slice(&[0x33; 32]).unwrap());
        let resp_e = Keypair::from_secret_key(&SECP, &SecretKey::from_slice(&[0x44; 32]).unwrap());

        let init_e_ell = ElligatorSwift::from_pubkey(init_e.public_key());
        let resp_e_ell = ElligatorSwift::from_pubkey(resp_e.public_key());
        let resp_s_ell = ElligatorSwift::from_pubkey(static_kp.public_key());
        let authority_pk = AuthorityPublicKey::from_keypair(&authority);
        let static_xonly = PublicKey::from_ellswift(resp_s_ell).x_only_public_key().0;
        assert_eq!(static_xonly, static_kp.x_only_public_key().0);

        let now = 1_750_000_000u32;
        let cert_msg = cert_message(CERT_VERSION, now - 60, now + 3600, &static_xonly);
        let cert = Certificate {
            version: CERT_VERSION,
            valid_from: now - 60,
            not_valid_after: now + 3600,
            signature: SECP
                .sign_schnorr_with_aux_rand(&cert_msg, &authority, &[0u8; 32])
                .serialize(),
        };

        let (initiator, act1) = Initiator::with_ephemeral(authority_pk, init_e, init_e_ell);
        let responder = Responder::with_ephemeral(static_kp, resp_s_ell, cert, resp_e, resp_e_ell);
        assert_eq!(act1, init_e_ell.to_array());

        let (act2, resp_transport) = responder.respond(&act1).unwrap();
        let init_transport = initiator.finish_with_now(&act2, now).unwrap();

        let (mut init_enc, mut init_dec) = init_transport.into_split();
        let (mut resp_enc, mut resp_dec) = resp_transport.into_split();

        let msg = Message::from(SetupConnectionSuccess {
            used_version: 2,
            flags: 0,
        });
        let ct = init_enc.encrypt_message(&msg).unwrap();
        assert_eq!(ct.len(), ENCRYPTED_HEADER_LEN + 6 + AEAD_MAC_LEN);

        let mut partial = ct[..10].to_vec();
        assert_eq!(
            resp_dec.decrypt_next(&mut partial).unwrap(),
            DecryptStatus::NeedMore {
                consumed: 0,
                needed: ENCRYPTED_HEADER_LEN - 10,
            }
        );
        assert!(resp_dec.pending_header().is_none());

        let mut hdr_only = ct[..ENCRYPTED_HEADER_LEN].to_vec();
        assert_eq!(
            resp_dec.decrypt_next(&mut hdr_only).unwrap(),
            DecryptStatus::NeedMore {
                consumed: ENCRYPTED_HEADER_LEN,
                needed: 6 + AEAD_MAC_LEN,
            }
        );
        assert!(resp_dec.pending_header().is_some());

        let mut one_payload_byte = ct[ENCRYPTED_HEADER_LEN..ENCRYPTED_HEADER_LEN + 1].to_vec();
        assert_eq!(
            resp_dec.decrypt_next(&mut one_payload_byte).unwrap(),
            DecryptStatus::NeedMore {
                consumed: 0,
                needed: 6 + AEAD_MAC_LEN - 1,
            }
        );

        let mut payload_ct = ct[ENCRYPTED_HEADER_LEN..].to_vec();
        let DecryptStatus::Frame { consumed, frame } =
            resp_dec.decrypt_next(&mut payload_ct).unwrap()
        else {
            panic!("expected decrypted frame");
        };
        assert_eq!(consumed, payload_ct.len());
        assert!(resp_dec.pending_header().is_none());
        assert_eq!(
            Message::from_frame(frame.header(), frame.payload()).unwrap(),
            msg
        );

        let msg2 = Message::from(SetTarget {
            channel_id: 2,
            target: U256([0x44; 32]),
        });
        let ct2 = resp_enc.encrypt_message(&msg2).unwrap();
        let mut ct2_buf = ct2.clone();
        let DecryptStatus::Frame {
            consumed: consumed2,
            frame: frame2,
        } = init_dec.decrypt_next(&mut ct2_buf).unwrap()
        else {
            panic!("expected decrypted frame");
        };
        assert_eq!(consumed2, ct2.len());
        assert_eq!(
            Message::from_frame(frame2.header(), frame2.payload()).unwrap(),
            msg2
        );

        let mut transcript = sha256::Hash::engine();
        transcript.input(&act1);
        transcript.input(&act2);
        transcript.input(&ct);
        transcript.input(&ct2);
        assert_eq!(
            sha256::Hash::from_engine(transcript).to_string(),
            "61895764c94d21073c014ffb17e4a6d16d34bc884e01d50d32f433e1a81ea4a9"
        );
    }

    #[test]
    fn certificate_failure_modes() {
        let authority = generate_keypair();
        let other_authority = generate_keypair();
        let static_kp = generate_keypair();
        let other_static = generate_keypair();
        let authority_pk = AuthorityPublicKey::from_keypair(&authority);
        let now = 1_750_000_000u32;

        {
            let (init, act1) = Initiator::new(AuthorityPublicKey::from_keypair(&other_authority));
            let resp = Responder::from_authority(&authority, static_kp, now - 60, now + 60);
            let (act2, _) = resp.respond(&act1).unwrap();
            assert!(matches!(
                init.finish_with_now(&act2, now),
                Err(Error::InvalidCertificate {
                    reason: "signature verification failed"
                })
            ));
        }

        {
            let (init, act1) = Initiator::new(AuthorityPublicKey::from_keypair(&other_authority));
            let resp = Responder::from_authority(&authority, static_kp, now - 120, now - 60);
            let (act2, _) = resp.respond(&act1).unwrap();
            assert!(matches!(
                init.finish_with_now(&act2, now),
                Err(Error::InvalidCertificate {
                    reason: "signature verification failed"
                })
            ));
        }

        {
            let (init, act1) = Initiator::new(authority_pk);
            let resp = Responder::from_authority(&authority, static_kp, now - 120, now - 60);
            let (act2, _) = resp.respond(&act1).unwrap();
            assert!(matches!(
                init.finish_with_now(&act2, now),
                Err(Error::InvalidCertificate {
                    reason: "outside validity window"
                })
            ));
        }

        {
            let (init, act1) = Initiator::new(authority_pk);
            let resp = Responder::from_authority(&authority, static_kp, now + 5, now + 60);
            let (act2, _) = resp.respond(&act1).unwrap();
            assert!(init.finish_with_now(&act2, now).is_ok());
        }

        {
            let cert_other = Certificate::sign(
                now - 60,
                now + 60,
                &other_static.x_only_public_key().0,
                &authority,
            );
            let (init, act1) = Initiator::new(authority_pk);
            let resp = Responder::from_certificate(static_kp, cert_other);
            let (act2, _) = resp.respond(&act1).unwrap();
            assert!(matches!(
                init.finish_with_now(&act2, now),
                Err(Error::InvalidCertificate {
                    reason: "signature verification failed"
                })
            ));
        }

        for bad_ver in [1u16, 0x0100, 0xFFFF] {
            let mut cert = Certificate::sign(
                now - 60,
                now + 60,
                &static_kp.x_only_public_key().0,
                &authority,
            );
            cert.version = bad_ver;
            let (init, act1) = Initiator::new(authority_pk);
            let resp = Responder::from_certificate(static_kp, cert);
            let (act2, _) = resp.respond(&act1).unwrap();
            assert!(matches!(
                init.finish_with_now(&act2, now),
                Err(Error::InvalidCertificate {
                    reason: "unsupported version"
                })
            ));
        }

        let static_xonly = static_kp.x_only_public_key().0;
        let inverted = Certificate::sign(now + 60, now - 60, &static_xonly, &authority);
        assert!(matches!(
            inverted.verify(&static_xonly, &authority_pk, now),
            Err(Error::InvalidCertificate {
                reason: "outside validity window"
            })
        ));

        let window = Certificate::sign(1000, 2000, &static_xonly, &authority);
        assert!(window.verify(&static_xonly, &authority_pk, 990).is_ok());
        assert!(window.verify(&static_xonly, &authority_pk, 989).is_err());
        assert!(window.verify(&static_xonly, &authority_pk, 2010).is_ok());
        assert!(window.verify(&static_xonly, &authority_pk, 2011).is_err());

        let zero_start = Certificate::sign(0, 100, &static_xonly, &authority);
        assert!(zero_start.verify(&static_xonly, &authority_pk, 0).is_ok());
        let max_end = Certificate::sign(u32::MAX - 100, u32::MAX, &static_xonly, &authority);
        assert!(
            max_end
                .verify(&static_xonly, &authority_pk, u32::MAX)
                .is_ok()
        );
    }

    #[test]
    fn act2_tampering_rejected_across_all_segments() {
        let authority = generate_keypair();
        let static_kp = generate_keypair();
        let authority_pk = AuthorityPublicKey::from_keypair(&authority);
        let now = 1_750_000_000u32;

        #[track_caller]
        fn case(
            authority: &Keypair,
            static_kp: Keypair,
            authority_pk: AuthorityPublicKey,
            now: u32,
            offset: usize,
        ) {
            let (init, act1) = Initiator::new(authority_pk);
            let resp = Responder::from_authority(authority, static_kp, now - 60, now + 60);
            let (mut act2, _) = resp.respond(&act1).unwrap();
            act2[offset] ^= 0x01;
            assert!(matches!(init.finish_with_now(&act2, now), Err(Error::Aead)));
        }

        case(&authority, static_kp, authority_pk, now, 0);
        case(&authority, static_kp, authority_pk, now, 100);
        case(&authority, static_kp, authority_pk, now, 200);
    }

    #[test]
    fn multichunk_empty_payload_and_caps() {
        let (init_t, resp_t) = handshake_pair();
        let resp_t = resp_t.with_max_payload_len(200_000);
        let (mut enc, mut dec) = (init_t.into_split().0, resp_t.into_split().1);
        assert_eq!(dec.max_payload_len(), 200_000);

        for len in [0usize, MAX_PT_CHUNK, MAX_PT_CHUNK + 1, 140_000] {
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let hdr = FrameHeader::new(0, 0x7F, len as u32).unwrap();
            let mut ct = enc.encrypt_frame(hdr, &payload).unwrap();
            assert_eq!(
                ct.len(),
                ENCRYPTED_HEADER_LEN + pt_len_to_ct_len(len as u32)
            );

            let DecryptStatus::Frame { consumed, frame } = dec.decrypt_next(&mut ct).unwrap()
            else {
                panic!("expected frame");
            };
            assert_eq!(consumed, ct.len());
            assert_eq!(frame.header(), hdr);
            assert_eq!(frame.payload(), payload.as_slice());
        }

        dec.set_max_payload_len(128);
        assert_eq!(dec.max_payload_len(), 128);
        let big_hdr = FrameHeader::new(0, 0x7F, 256).unwrap();
        let mut big_ct = enc.encrypt_frame(big_hdr, &[0xAB; 256]).unwrap();
        assert!(matches!(
            dec.decrypt_next(&mut big_ct),
            Err(Error::PayloadTooLarge { len: 256, max: 128 })
        ));
        assert!(matches!(
            dec.decrypt_next(&mut big_ct),
            Err(Error::TransportPoisoned)
        ));
    }

    #[test]
    fn lowering_cap_with_pending_header_completes_inflight_and_caps_next() {
        let (init_t, resp_t) = handshake_pair();
        let (mut enc, mut dec) = (init_t.into_split().0, resp_t.into_split().1);

        let hdr = FrameHeader::new(0, 0x7F, 32).unwrap();
        let ct1 = enc.encrypt_frame(hdr, &[0xAA; 32]).unwrap();
        let mut ct2 = enc.encrypt_frame(hdr, &[0xBB; 32]).unwrap();

        let mut hdr_buf = ct1[..ENCRYPTED_HEADER_LEN].to_vec();
        assert_eq!(
            dec.decrypt_next(&mut hdr_buf).unwrap(),
            DecryptStatus::NeedMore {
                consumed: ENCRYPTED_HEADER_LEN,
                needed: 32 + AEAD_MAC_LEN,
            }
        );

        dec.set_max_payload_len(16);

        let mut payload_buf = ct1[ENCRYPTED_HEADER_LEN..].to_vec();
        let DecryptStatus::Frame { consumed, frame } = dec.decrypt_next(&mut payload_buf).unwrap()
        else {
            panic!("expected inflight frame to complete");
        };
        assert_eq!(consumed, payload_buf.len());
        assert_eq!(frame.payload(), &[0xAA; 32]);

        assert!(matches!(
            dec.decrypt_next(&mut ct2),
            Err(Error::PayloadTooLarge { len: 32, max: 16 })
        ));
        assert!(matches!(
            dec.decrypt_next(&mut ct2),
            Err(Error::TransportPoisoned)
        ));
    }

    #[test]
    fn decrypt_back_to_back_frames_from_single_buffer() {
        let (init_t, resp_t) = handshake_pair();
        let (mut enc, mut dec) = (init_t.into_split().0, resp_t.into_split().1);

        let m1 = Message::from(SetupConnectionSuccess {
            used_version: 2,
            flags: 0,
        });
        let m2 = Message::from(SetTarget {
            channel_id: 5,
            target: U256([0x33; 32]),
        });
        let mut buf = enc.encrypt_message(&m1).unwrap();
        buf.extend_from_slice(&enc.encrypt_message(&m2).unwrap());

        let DecryptStatus::Frame { consumed, frame } = dec.decrypt_next(&mut buf).unwrap() else {
            panic!("expected first frame");
        };
        assert_eq!(
            Message::from_frame(frame.header(), frame.payload()).unwrap(),
            m1
        );

        let DecryptStatus::Frame {
            consumed: consumed2,
            frame: frame2,
        } = dec.decrypt_next(&mut buf[consumed..]).unwrap()
        else {
            panic!("expected second frame");
        };
        assert_eq!(consumed + consumed2, buf.len());
        assert_eq!(
            Message::from_frame(frame2.header(), frame2.payload()).unwrap(),
            m2
        );
    }

    #[test]
    fn tampered_transport_header_and_multichunk_payload_poison_and_zeroize() {
        let (init_t, resp_t) = handshake_pair();
        let (mut enc, mut dec) = (init_t.into_split().0, resp_t.into_split().1);
        let hdr = FrameHeader::new(0, 0x01, 4).unwrap();
        let mut ct = enc.encrypt_frame(hdr, &[1, 2, 3, 4]).unwrap();
        ct[0] ^= 0x01;
        assert!(matches!(dec.decrypt_next(&mut ct), Err(Error::Aead)));
        assert!(matches!(
            dec.decrypt_next(&mut ct),
            Err(Error::TransportPoisoned)
        ));

        let (init_t, resp_t) = handshake_pair();
        let (mut enc, mut dec) = (init_t.into_split().0, resp_t.into_split().1);
        let payload = vec![0x55u8; MAX_PT_CHUNK + 32];
        let hdr = FrameHeader::new(0, 0x7F, payload.len() as u32).unwrap();
        let mut ct = enc.encrypt_frame(hdr, &payload).unwrap();
        let last = ct.len() - 1;
        ct[last] ^= 0x01;
        assert!(matches!(dec.decrypt_next(&mut ct), Err(Error::Aead)));
        assert!(
            ct[ENCRYPTED_HEADER_LEN..ENCRYPTED_HEADER_LEN + MAX_PT_CHUNK]
                .iter()
                .all(|&b| b == 0)
        );
        assert!(dec.pending_header().is_none());
        assert!(matches!(
            dec.decrypt_next(&mut ct),
            Err(Error::TransportPoisoned)
        ));
    }
}
