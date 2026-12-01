use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Protocol {
    Mining = 0,
    JobDeclaration = 1,
    TemplateDistribution = 2,
}

impl TryFrom<u8> for Protocol {
    type Error = Error;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Mining),
            1 => Ok(Self::JobDeclaration),
            2 => Ok(Self::TemplateDistribution),
            _ => Err(Error::UnknownProtocol { value }),
        }
    }
}

impl WireField for Protocol {
    fn write_to(&self, w: &mut Writer) -> Result {
        w.write_u8(*self as u8);
        Ok(())
    }

    fn read_from(r: &mut Reader<'_>) -> Result<Self> {
        Self::try_from(r.read_u8()?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupConnection {
    pub protocol: Protocol,
    pub min_version: u16,
    pub max_version: u16,
    pub flags: u32,
    pub endpoint_host: String,
    pub endpoint_port: u16,
    pub vendor: String,
    pub hardware_version: String,
    pub firmware: String,
    pub device_id: String,
}

impl Wire for SetupConnection {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.protocol)?;
        w.write(&self.min_version)?;
        w.write(&self.max_version)?;
        w.write(&self.flags)?;
        w.write(&self.endpoint_host)?;
        w.write(&self.endpoint_port)?;
        w.write(&self.vendor)?;
        w.write(&self.hardware_version)?;
        w.write(&self.firmware)?;
        w.write(&self.device_id)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            protocol: r.read()?,
            min_version: r.read()?,
            max_version: r.read()?,
            flags: r.read()?,
            endpoint_host: r.read()?,
            endpoint_port: r.read()?,
            vendor: r.read()?,
            hardware_version: r.read()?,
            firmware: r.read()?,
            device_id: r.read()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupConnectionSuccess {
    pub used_version: u16,
    pub flags: u32,
}

impl Wire for SetupConnectionSuccess {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.used_version)?;
        w.write(&self.flags)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            used_version: r.read()?,
            flags: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupConnectionError {
    pub flags: u32,
    pub error_code: String,
}

impl Wire for SetupConnectionError {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.flags)?;
        w.write(&self.error_code)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            flags: r.read()?,
            error_code: r.read()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelEndpointChanged {
    pub channel_id: u32,
}

impl Wire for ChannelEndpointChanged {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.channel_id)
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            channel_id: r.read()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconnect {
    pub new_host: String,
    pub new_port: u16,
}

impl Wire for Reconnect {
    fn encode(&self, w: &mut Writer) -> Result {
        w.write(&self.new_host)?;
        w.write(&self.new_port)?;
        Ok(())
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            new_host: r.read()?,
            new_port: r.read()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use {super::*, pretty_assertions::assert_eq};

    #[test]
    fn setup_connection_wire_vector() {
        let sc = SetupConnection {
            protocol: Protocol::Mining,
            min_version: 2,
            max_version: 2,
            flags: ClientFlags::REQUIRES_STANDARD_JOBS.bits(),
            endpoint_host: "solo.ckpool.org".into(),
            endpoint_port: 3336,
            vendor: "TestVendor".into(),
            hardware_version: "hw1".into(),
            firmware: "fw1".into(),
            device_id: "dev1".into(),
        };
        let encoded = sc.to_bytes().unwrap();
        let mut expected = Vec::new();
        expected.push(0);
        expected.extend_from_slice(&2u16.to_le_bytes());
        expected.extend_from_slice(&2u16.to_le_bytes());
        expected.extend_from_slice(&1u32.to_le_bytes());
        expected.push(15);
        expected.extend_from_slice(b"solo.ckpool.org");
        expected.extend_from_slice(&3336u16.to_le_bytes());
        expected.push(10);
        expected.extend_from_slice(b"TestVendor");
        expected.push(3);
        expected.extend_from_slice(b"hw1");
        expected.push(3);
        expected.extend_from_slice(b"fw1");
        expected.push(4);
        expected.extend_from_slice(b"dev1");
        assert_eq!(encoded, expected);
        assert_eq!(SetupConnection::from_bytes(&encoded).unwrap(), sc);
        assert!(SetupConnection::from_bytes(&encoded[..3]).is_err());
    }

    #[test]
    fn protocol_try_from() {
        #[track_caller]
        fn case(byte: u8, expected: Option<Protocol>) {
            match expected {
                Some(p) => assert_eq!(Protocol::try_from(byte).unwrap(), p),
                None => assert!(matches!(
                    Protocol::try_from(byte),
                    Err(Error::UnknownProtocol { value }) if value == byte
                )),
            }
        }

        case(0, Some(Protocol::Mining));
        case(1, Some(Protocol::JobDeclaration));
        case(2, Some(Protocol::TemplateDistribution));
        case(3, None);
        case(0xFF, None);
    }
}
