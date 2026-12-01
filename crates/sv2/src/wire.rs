use super::*;

pub(crate) const MAX_U24: u32 = 0x00FF_FFFF;
const MAX_STR_LEN: usize = 255;
const MAX_B0_32_LEN: usize = 32;
const MAX_B0_64K_LEN: usize = 65_535;
const MAX_SEQ0_255_LEN: usize = 255;
const MAX_SEQ0_64K_LEN: usize = 65_535;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct U256(pub [u8; 32]);

impl U256 {
    pub const ZERO: Self = Self([0u8; 32]);
    pub const MAX: Self = Self([0xFF; 32]);

    pub const fn from_le_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn to_le_bytes(self) -> [u8; 32] {
        self.0
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_target(self) -> Target {
        Target::from_le_bytes(self.0)
    }

    pub fn to_block_hash(self) -> BlockHash {
        BlockHash::from_byte_array(self.0)
    }

    pub fn to_merkle_node(self) -> TxMerkleNode {
        TxMerkleNode::from_byte_array(self.0)
    }
}

impl Ord for U256 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }
}

impl PartialOrd for U256 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for U256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0.iter().rev() {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl From<[u8; 32]> for U256 {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl From<U256> for [u8; 32] {
    fn from(v: U256) -> Self {
        v.0
    }
}

impl From<Target> for U256 {
    fn from(t: Target) -> Self {
        Self(t.to_le_bytes())
    }
}

impl From<BlockHash> for U256 {
    fn from(h: BlockHash) -> Self {
        Self(h.to_byte_array())
    }
}

impl From<TxMerkleNode> for U256 {
    fn from(m: TxMerkleNode) -> Self {
        Self(m.to_byte_array())
    }
}

pub trait Encode {
    fn to_bytes(&self) -> Result<Vec<u8>>;
}

pub trait Decode: Sized {
    fn from_bytes(bytes: &[u8]) -> Result<Self>;
}

pub(crate) trait Wire: Sized {
    fn encode(&self, w: &mut Writer) -> Result;
    fn decode(r: &mut Reader<'_>) -> Result<Self>;
}

impl<T: Wire> Encode for T {
    fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut w = Writer::new();
        self.encode(&mut w)?;
        Ok(w.into_inner())
    }
}

impl<T: Wire> Decode for T {
    fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes);
        let value = Self::decode(&mut r)?;
        r.finish()?;
        Ok(value)
    }
}

pub(crate) trait WireField: Sized {
    fn write_to(&self, w: &mut Writer) -> Result;
    fn read_from(r: &mut Reader<'_>) -> Result<Self>;
}

impl WireField for bool {
    fn write_to(&self, w: &mut Writer) -> Result {
        w.write_u8(u8::from(*self));
        Ok(())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        Ok((r.read_u8()? & 1) != 0)
    }
}

impl WireField for u8 {
    fn write_to(&self, w: &mut Writer) -> Result {
        w.write_u8(*self);
        Ok(())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        r.read_u8()
    }
}

impl WireField for u16 {
    fn write_to(&self, w: &mut Writer) -> Result {
        w.buf.extend_from_slice(&self.to_le_bytes());
        Ok(())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        let b: [u8; 2] = r.take(2)?.try_into().unwrap();
        Ok(u16::from_le_bytes(b))
    }
}

impl WireField for u32 {
    fn write_to(&self, w: &mut Writer) -> Result {
        w.buf.extend_from_slice(&self.to_le_bytes());
        Ok(())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        let b: [u8; 4] = r.take(4)?.try_into().unwrap();
        Ok(u32::from_le_bytes(b))
    }
}

impl WireField for u64 {
    fn write_to(&self, w: &mut Writer) -> Result {
        w.buf.extend_from_slice(&self.to_le_bytes());
        Ok(())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        let b: [u8; 8] = r.take(8)?.try_into().unwrap();
        Ok(u64::from_le_bytes(b))
    }
}

impl WireField for f32 {
    fn write_to(&self, w: &mut Writer) -> Result {
        if !self.is_finite() || self.is_sign_negative() {
            return Err(Error::InvalidF32 { value: *self });
        }
        w.write(&self.to_bits())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        let val = f32::from_bits(r.read()?);
        if !val.is_finite() || val.is_sign_negative() {
            return Err(Error::InvalidF32 { value: val });
        }
        Ok(val)
    }
}

impl WireField for U256 {
    fn write_to(&self, w: &mut Writer) -> Result {
        w.buf.extend_from_slice(&self.0);
        Ok(())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        let b: [u8; 32] = r.take(32)?.try_into().unwrap();
        Ok(U256(b))
    }
}

impl WireField for String {
    fn write_to(&self, w: &mut Writer) -> Result {
        let bytes = self.as_bytes();
        if bytes.len() > MAX_STR_LEN {
            return Err(Error::StringTooLong {
                len: bytes.len(),
                max: MAX_STR_LEN,
            });
        }
        validate_ascii(bytes)?;
        w.write_u8(bytes.len() as u8);
        w.buf.extend_from_slice(bytes);
        Ok(())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        let len = usize::from(r.read_u8()?);
        let bytes = r.take(len)?;
        validate_ascii(bytes)?;
        Ok(String::from_utf8(bytes.to_vec()).expect("printable ASCII is valid UTF-8"))
    }
}

impl WireField for Option<u32> {
    fn write_to(&self, w: &mut Writer) -> Result {
        match self {
            None => {
                w.write_u8(0);
                Ok(())
            }
            Some(x) => {
                w.write_u8(1);
                w.write(x)
            }
        }
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        match r.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(r.read()?)),
            tag => Err(Error::InvalidOptionTag { tag }),
        }
    }
}

impl WireField for Vec<U256> {
    fn write_to(&self, w: &mut Writer) -> Result {
        if self.len() > MAX_SEQ0_255_LEN {
            return Err(Error::SequenceTooLong {
                len: self.len(),
                max: MAX_SEQ0_255_LEN,
            });
        }
        w.write_u8(self.len() as u8);
        for item in self {
            w.write(item)?;
        }
        Ok(())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        let count = usize::from(r.read_u8()?);
        let needed = count * 32;
        if r.remaining() < needed {
            return Err(Error::UnexpectedEof {
                needed,
                remaining: r.remaining(),
            });
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read()?);
        }
        Ok(out)
    }
}

impl WireField for Vec<u32> {
    fn write_to(&self, w: &mut Writer) -> Result {
        if self.len() > MAX_SEQ0_64K_LEN {
            return Err(Error::SequenceTooLong {
                len: self.len(),
                max: MAX_SEQ0_64K_LEN,
            });
        }
        w.write(&(self.len() as u16))?;
        for item in self {
            w.write(item)?;
        }
        Ok(())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        let count = usize::from(r.read::<u16>()?);
        let needed = count * 4;
        if r.remaining() < needed {
            return Err(Error::UnexpectedEof {
                needed,
                remaining: r.remaining(),
            });
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read()?);
        }
        Ok(out)
    }
}

pub(crate) struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    pub(crate) fn finish(self) -> Result {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err(Error::TrailingBytes {
                remaining: self.remaining(),
            })
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.remaining() < n {
            return Err(Error::UnexpectedEof {
                needed: n,
                remaining: self.remaining(),
            });
        }
        let slice = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    pub(crate) fn read<T: WireField>(&mut self) -> Result<T> {
        T::read_from(self)
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn read_b0_32(&mut self) -> Result<Vec<u8>> {
        let len = usize::from(self.read_u8()?);
        if len > MAX_B0_32_LEN {
            return Err(Error::BytesTooLong {
                len,
                max: MAX_B0_32_LEN,
            });
        }
        Ok(self.take(len)?.to_vec())
    }

    pub(crate) fn read_b0_64k(&mut self) -> Result<Vec<u8>> {
        let len = usize::from(self.read::<u16>()?);
        Ok(self.take(len)?.to_vec())
    }
}

#[derive(Default)]
pub(crate) struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub(crate) fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub(crate) fn into_inner(self) -> Vec<u8> {
        self.buf
    }

    #[cfg(test)]
    fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub(crate) fn write<T: WireField>(&mut self, v: &T) -> Result {
        v.write_to(self)
    }

    pub(crate) fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub(crate) fn write_b0_32(&mut self, bytes: &[u8]) -> Result {
        if bytes.len() > MAX_B0_32_LEN {
            return Err(Error::BytesTooLong {
                len: bytes.len(),
                max: MAX_B0_32_LEN,
            });
        }
        self.write_u8(bytes.len() as u8);
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    pub(crate) fn write_b0_64k(&mut self, bytes: &[u8]) -> Result {
        if bytes.len() > MAX_B0_64K_LEN {
            return Err(Error::BytesTooLong {
                len: bytes.len(),
                max: MAX_B0_64K_LEN,
            });
        }
        self.write(&(bytes.len() as u16))?;
        self.buf.extend_from_slice(bytes);
        Ok(())
    }
}

fn validate_ascii(bytes: &[u8]) -> Result {
    if let Some(&byte) = bytes.iter().find(|&&b| !(0x20..=0x7E).contains(&b)) {
        return Err(Error::InvalidAscii { byte });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use {super::*, pretty_assertions::assert_eq};

    #[test]
    fn wire_validation_edge_cases() {
        let mut r = Reader::new(&[0xFE, 0xFF, 0x00, 0x01]);
        assert!(!r.read::<bool>().unwrap());
        assert!(r.read::<bool>().unwrap());
        assert!(!r.read::<bool>().unwrap());
        assert!(r.read::<bool>().unwrap());

        for bad in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -0.0_f32,
            -1.5_f32,
        ] {
            let mut w = Writer::new();
            assert!(matches!(w.write(&bad), Err(Error::InvalidF32 { .. })));
            let bits = bad.to_bits().to_le_bytes();
            let mut r = Reader::new(&bits);
            assert!(matches!(r.read::<f32>(), Err(Error::InvalidF32 { .. })));
        }
        let mut w = Writer::new();
        w.write(&0.0_f32).unwrap();
        w.write(&1.25e14_f32).unwrap();
        let mut r = Reader::new(w.as_slice());
        assert_eq!(r.read::<f32>().unwrap(), 0.0);
        assert_eq!(r.read::<f32>().unwrap(), 1.25e14);

        for bad_byte in [0x00u8, 0x0A, 0x1F, 0x7F, 0x80, 0xFF] {
            let buf = [1u8, bad_byte];
            let mut r = Reader::new(&buf);
            assert!(matches!(
                r.read::<String>(),
                Err(Error::InvalidAscii { byte }) if byte == bad_byte
            ));
        }
        let mut w = Writer::new();
        w.write(&" ~!".to_string()).unwrap();
        assert_eq!(Reader::new(w.as_slice()).read::<String>().unwrap(), " ~!");

        let mut bad_b0_32 = vec![33u8];
        bad_b0_32.extend_from_slice(&[0u8; 33]);
        assert!(matches!(
            Reader::new(&bad_b0_32).read_b0_32(),
            Err(Error::BytesTooLong { len: 33, max: 32 })
        ));

        assert!(matches!(
            Reader::new(&[2, 0, 0, 0, 0]).read::<Option<u32>>(),
            Err(Error::InvalidOptionTag { tag: 2 })
        ));

        let ok = SetupConnectionSuccess {
            used_version: 2,
            flags: 0,
        };
        let mut bytes = ok.to_bytes().unwrap();
        bytes.push(0x99);
        assert!(matches!(
            SetupConnectionSuccess::from_bytes(&bytes),
            Err(Error::TrailingBytes { remaining: 1 })
        ));
    }

    #[test]
    fn u256_ordering_and_bitcoin_conversions() {
        let mut low = [0u8; 32];
        low[0] = 0xFF;
        let mut high = [0u8; 32];
        high[31] = 0x01;
        assert!(U256(low) < U256(high));
        assert_eq!(U256(low).cmp(&U256(low)), std::cmp::Ordering::Equal);

        let block_hash =
            BlockHash::from_str("000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f")
                .unwrap();
        let u_hash = U256::from(block_hash);
        assert_eq!(u_hash.to_block_hash(), block_hash);
        assert_eq!(u_hash.to_string(), block_hash.to_string());

        let target = Target::MAX;
        assert_eq!(U256::from(target).to_target(), target);

        let merkle = TxMerkleNode::from_byte_array([0xAB; 32]);
        assert_eq!(U256::from(merkle).to_merkle_node(), merkle);
    }

    #[test]
    fn wire_bytes_and_sequence_limits() {
        assert!(matches!(
            Writer::new().write(&"a".repeat(MAX_STR_LEN + 1)),
            Err(Error::StringTooLong {
                len: 256,
                max: MAX_STR_LEN
            })
        ));
        assert!(matches!(
            Writer::new().write(&"foo\n".to_string()),
            Err(Error::InvalidAscii { byte: b'\n' })
        ));
        assert!(matches!(
            Writer::new().write_b0_32(&[0u8; MAX_B0_32_LEN + 1]),
            Err(Error::BytesTooLong {
                len: 33,
                max: MAX_B0_32_LEN
            })
        ));
        assert!(matches!(
            Writer::new().write_b0_64k(&vec![0u8; MAX_B0_64K_LEN + 1]),
            Err(Error::BytesTooLong {
                len: 65_536,
                max: MAX_B0_64K_LEN
            })
        ));
        assert!(matches!(
            Writer::new().write(&vec![U256::ZERO; MAX_SEQ0_255_LEN + 1]),
            Err(Error::SequenceTooLong {
                len: 256,
                max: MAX_SEQ0_255_LEN
            })
        ));
        assert!(matches!(
            Writer::new().write(&vec![0u32; MAX_SEQ0_64K_LEN + 1]),
            Err(Error::SequenceTooLong {
                len: 65_536,
                max: MAX_SEQ0_64K_LEN
            })
        ));

        assert!(matches!(
            Reader::new(&[2u8, 0, 0]).read::<Vec<U256>>(),
            Err(Error::UnexpectedEof {
                needed: 64,
                remaining: 2
            })
        ));
        assert!(matches!(
            Reader::new(&[0xFF, 0xFF, 0, 0]).read::<Vec<u32>>(),
            Err(Error::UnexpectedEof {
                needed: 262_140,
                remaining: 2
            })
        ));
    }
}
