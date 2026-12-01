use super::*;

pub const FRAME_HEADER_LEN: usize = 6;
pub const CHANNEL_MSG_BIT: u16 = 0x8000;
pub const EXTENSION_MASK: u16 = 0x7FFF;
pub const MAX_PAYLOAD_LEN: usize = wire::MAX_U24 as usize;
pub const DEFAULT_MAX_MINING_PAYLOAD: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    extension_type: u16,
    msg_type: u8,
    msg_length: u32,
}

impl FrameHeader {
    pub fn new(extension_type: u16, msg_type: u8, msg_length: u32) -> Result<Self> {
        if msg_length > wire::MAX_U24 {
            return Err(Error::InvalidU24 { value: msg_length });
        }
        Ok(Self {
            extension_type,
            msg_type,
            msg_length,
        })
    }

    pub const fn extension_type(&self) -> u16 {
        self.extension_type
    }

    pub const fn msg_type(&self) -> u8 {
        self.msg_type
    }

    pub const fn msg_length(&self) -> u32 {
        self.msg_length
    }

    pub const fn is_channel_msg(&self) -> bool {
        (self.extension_type & CHANNEL_MSG_BIT) != 0
    }

    pub const fn extension_id(&self) -> u16 {
        self.extension_type & EXTENSION_MASK
    }

    pub const fn encrypted_payload_len(&self) -> usize {
        pt_len_to_ct_len(self.msg_length)
    }

    pub fn to_bytes(&self) -> [u8; FRAME_HEADER_LEN] {
        let ext = self.extension_type.to_le_bytes();
        let len = self.msg_length.to_le_bytes();
        [ext[0], ext[1], self.msg_type, len[0], len[1], len[2]]
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self> {
        if buf.len() < FRAME_HEADER_LEN {
            return Err(Error::UnexpectedEof {
                needed: FRAME_HEADER_LEN,
                remaining: buf.len(),
            });
        }
        let extension_type = u16::from_le_bytes([buf[0], buf[1]]);
        let msg_type = buf[2];
        let msg_length = u32::from_le_bytes([buf[3], buf[4], buf[5], 0]);
        Ok(Self {
            extension_type,
            msg_type,
            msg_length,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    header: FrameHeader,
    payload: Vec<u8>,
}

impl Frame {
    pub fn new(extension_type: u16, msg_type: u8, payload: Vec<u8>) -> Result<Self> {
        if payload.len() > MAX_PAYLOAD_LEN {
            return Err(Error::PayloadTooLarge {
                len: payload.len(),
                max: MAX_PAYLOAD_LEN,
            });
        }
        let header = FrameHeader::new(extension_type, msg_type, payload.len() as u32)?;
        Self::from_parts(header, payload)
    }

    pub fn from_parts(header: FrameHeader, payload: Vec<u8>) -> Result<Self> {
        let expected = header.msg_length() as usize;
        if expected != payload.len() {
            return Err(Error::PayloadLengthMismatch {
                header: expected,
                payload: payload.len(),
            });
        }
        if header.is_channel_msg() && payload.len() < 4 {
            return Err(Error::UnexpectedEof {
                needed: 4,
                remaining: payload.len(),
            });
        }
        Ok(Self { header, payload })
    }

    pub const fn header(&self) -> FrameHeader {
        self.header
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    pub fn channel_id(&self) -> Option<u32> {
        if self.header.is_channel_msg() {
            Some(u32::from_le_bytes(self.payload[..4].try_into().unwrap()))
        } else {
            None
        }
    }

    pub fn into_parts(self) -> (FrameHeader, Vec<u8>) {
        (self.header, self.payload)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(FRAME_HEADER_LEN + self.payload.len());
        out.extend_from_slice(&self.header.to_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self> {
        let header = FrameHeader::from_bytes(buf)?;
        let len = header.msg_length as usize;
        let rest = &buf[FRAME_HEADER_LEN..];
        if rest.len() < len {
            return Err(Error::UnexpectedEof {
                needed: len,
                remaining: rest.len(),
            });
        }
        if rest.len() > len {
            return Err(Error::TrailingBytes {
                remaining: rest.len() - len,
            });
        }
        Self::from_parts(header, rest.to_vec())
    }
}

pub const fn pt_len_to_ct_len(pt_len: u32) -> usize {
    let pt = pt_len as u64;
    let max_pt = noise::MAX_PT_CHUNK as u64;
    let full = pt / max_pt;
    let rem = pt % max_pt;
    let rem_ct = if rem > 0 {
        rem + noise::AEAD_MAC_LEN as u64
    } else {
        0
    };
    let total = full * noise::MAX_CT_CHUNK as u64 + rem_ct;
    assert!(total <= usize::MAX as u64);
    total as usize
}

#[cfg(test)]
mod tests {
    use {super::*, pretty_assertions::assert_eq};

    #[test]
    fn frame_header_and_pt_ct_len_vectors() {
        let hdr = FrameHeader::new(CHANNEL_MSG_BIT | 0x0001, 0x15, 0x12345).unwrap();
        let bytes = hdr.to_bytes();
        assert_eq!(bytes, [0x01, 0x80, 0x15, 0x45, 0x23, 0x01]);
        let decoded = FrameHeader::from_bytes(&bytes).unwrap();
        assert_eq!(decoded, hdr);
        assert!(decoded.is_channel_msg());
        assert_eq!(decoded.extension_id(), 0x0001);

        assert!(matches!(
            FrameHeader::from_bytes(&bytes[..5]),
            Err(Error::UnexpectedEof {
                needed: 6,
                remaining: 5
            })
        ));

        assert_eq!(pt_len_to_ct_len(0), 0);
        assert_eq!(pt_len_to_ct_len(1), 17);
        assert_eq!(
            pt_len_to_ct_len(noise::MAX_PT_CHUNK as u32),
            noise::MAX_CT_CHUNK
        );
        assert_eq!(
            pt_len_to_ct_len(noise::MAX_PT_CHUNK as u32 + 1),
            noise::MAX_CT_CHUNK + 17
        );
        assert_eq!(
            pt_len_to_ct_len((noise::MAX_PT_CHUNK * 2) as u32),
            noise::MAX_CT_CHUNK * 2
        );
    }

    #[test]
    fn payload_policy_caps_and_u24_bounds() {
        const {
            assert!(DEFAULT_MAX_MINING_PAYLOAD >= 64 * 1024);
            assert!(DEFAULT_MAX_MINING_PAYLOAD < MAX_PAYLOAD_LEN);
            assert!(MAX_PAYLOAD_LEN == 0x00FF_FFFF);
        }

        let max_hdr = FrameHeader::new(0, 0x10, 0x00FF_FFFF).unwrap();
        assert_eq!(
            FrameHeader::from_bytes(&max_hdr.to_bytes()).unwrap(),
            max_hdr
        );
        assert!(matches!(
            FrameHeader::new(0, 0x10, 0x0100_0000),
            Err(Error::InvalidU24 { value: 0x0100_0000 })
        ));
    }

    #[test]
    fn frame_validation_errors() {
        assert!(matches!(
            Frame::new(0, 0x01, vec![0u8; MAX_PAYLOAD_LEN + 1]),
            Err(Error::PayloadTooLarge {
                len,
                max: MAX_PAYLOAD_LEN,
            }) if len == MAX_PAYLOAD_LEN + 1
        ));

        let hdr = FrameHeader::new(0, 0x01, 4).unwrap();
        assert!(matches!(
            Frame::from_parts(hdr, vec![1, 2]),
            Err(Error::PayloadLengthMismatch {
                header: 4,
                payload: 2
            })
        ));

        let frame = Frame::new(0, 0x01, vec![1, 2, 3, 4]).unwrap();
        let mut wire = frame.to_bytes();
        assert!(matches!(
            Frame::from_bytes(&wire[..wire.len() - 1]),
            Err(Error::UnexpectedEof {
                needed: 4,
                remaining: 3
            })
        ));
        wire.push(0x99);
        assert!(matches!(
            Frame::from_bytes(&wire),
            Err(Error::TrailingBytes { remaining: 1 })
        ));

        assert!(matches!(
            Frame::new(CHANNEL_MSG_BIT | 0x0001, 0x05, vec![1, 2, 3]),
            Err(Error::UnexpectedEof {
                needed: 4,
                remaining: 3,
            })
        ));
        let short_chan_hdr = FrameHeader::new(CHANNEL_MSG_BIT | 0x0001, 0x05, 3).unwrap();
        assert!(matches!(
            Frame::from_parts(short_chan_hdr, vec![1, 2, 3]),
            Err(Error::UnexpectedEof {
                needed: 4,
                remaining: 3,
            })
        ));
        let mut short_chan_wire = short_chan_hdr.to_bytes().to_vec();
        short_chan_wire.extend_from_slice(&[1, 2, 3]);
        assert!(matches!(
            Frame::from_bytes(&short_chan_wire),
            Err(Error::UnexpectedEof {
                needed: 4,
                remaining: 3,
            })
        ));

        let chan_frame =
            Frame::new(CHANNEL_MSG_BIT | 0x0001, 0x05, vec![42, 0, 0, 0, 0xAA]).unwrap();
        assert_eq!(chan_frame.channel_id(), Some(42));
        assert_eq!(frame.channel_id(), None);
    }
}
