//! OneKey Classic's CipherKeyValue exchange, over the WinUSB function the
//! host opens: a plugin has no device of its own.

use protoncord_phoenix_api::{
    CANCELLED, CONFLICT, DENIED, Devices, NOT_FOUND, TIMEOUT, Usb, UsbDevice, UsbError,
};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const INTERFACE: u128 = 0x0263b512_88cb_4136_9613_5c8e109d8ef5;
const VENDOR: u16 = 0x1209;
/// The product IDs a OneKey Classic reports.
const PRODUCTS: [u16; 2] = [0x53c1, 0x4f4b];
const IN: u8 = 0x81;
const OUT: u8 = 0x01;
const PACKET: usize = 64;
const LIMIT: usize = 4096;
const INVALID: &str = "OneKey returned an invalid response";
const UNSUPPORTED: &str = "This OneKey interface or firmware is unsupported";
const BUSY: &str = "Quit OneKey Desktop first";
type Result<T> = std::result::Result<T, &'static str>;

fn failed(error: UsbError) -> &'static str {
    match error.status {
        CONFLICT => BUSY,
        NOT_FOUND => "Connect your OneKey",
        TIMEOUT => "OneKey timed out",
        CANCELLED => "OneKey was cancelled",
        DENIED => "Secure Messaging is not allowed to use this OneKey",
        _ => INVALID,
    }
}

struct Interface(Usb);

pub fn cipher(devices: Devices, profile: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
    let mut busy = false;
    for product in PRODUCTS {
        let device = UsbDevice { vendor: VENDOR, product, interface_guid: INTERFACE, interface: 0 };
        match devices.usb(&device) {
            Ok(usb) => {
                let interface = Interface(usb);
                interface.configure()?;
                return interface.exchange(profile);
            }
            Err(error) if error.status == DENIED => return Err(failed(error)),
            Err(error) => busy |= error.status == CONFLICT,
        }
    }
    Err(if busy { BUSY } else { "OneKey is unavailable" })
}

impl Interface {
    fn configure(&self) -> Result<()> {
        let described = self.0.describe().map_err(failed)?;
        let endpoints = &described.endpoints[..usize::from(described.endpoint_count).min(described.endpoints.len())];
        let has = |address| {
            endpoints.iter().any(|endpoint| endpoint.address == address && endpoint.max_packet == PACKET as u16)
        };
        if described.class != 0xff || endpoints.len() < 2 || !has(IN) || !has(OUT) {
            return Err(UNSUPPORTED);
        }
        // What an interrupted exchange left behind is not this one's answer.
        let _ = self.0.reset(IN);
        let _ = self.0.reset(OUT);
        Ok(())
    }

    fn exchange(&self, profile: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
        let deadline = Instant::now() + Duration::from_secs(150);
        self.send(0, &[])?;
        let (kind, features) = self.receive(deadline)?;
        match kind {
            3 => return Err(failure(&features)?),
            17 => validate_features(&features)?,
            _ => return Err(UNSUPPORTED),
        }
        let request = cipher_request(profile);
        self.send(23, &request)?;
        for _ in 0..12 {
            let (kind, response) = self.receive(deadline)?;
            match kind {
                3 => return Err(failure(&response)?),
                18 => self.send(10_000, &[])?,
                26 => self.send(27, &[])?,
                41 => self.send(42, &[0x18, 0x01])?,
                48 => return read_cipher(&response),
                _ => return Err(UNSUPPORTED),
            }
        }
        Err(INVALID)
    }

    fn send(&self, kind: u16, mut payload: &[u8]) -> Result<()> {
        let mut packet = Zeroizing::new([0; PACKET]);
        packet[..3].copy_from_slice(b"?##");
        packet[3..5].copy_from_slice(&kind.to_be_bytes());
        packet[5..9].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        let mut offset = 9;
        loop {
            let count = payload.len().min(PACKET - offset);
            packet[offset..offset + count].copy_from_slice(&payload[..count]);
            if self.0.write(OUT, &packet[..], Duration::from_secs(10)).map_err(failed)? != PACKET {
                return Err(INVALID);
            }
            payload = &payload[count..];
            if payload.is_empty() {
                return Ok(());
            }
            packet[1..].fill(0);
            offset = 1;
        }
    }

    fn packet(&self, deadline: Instant) -> Result<Zeroizing<[u8; PACKET]>> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("OneKey timed out");
        }
        let mut packet = Zeroizing::new([0; PACKET]);
        let wait = remaining.min(Duration::from_secs(120));
        if self.0.read(IN, &mut packet[..], wait).map_err(failed)? != PACKET {
            return Err(INVALID);
        }
        Ok(packet)
    }

    fn receive(&self, deadline: Instant) -> Result<(u16, Zeroizing<Vec<u8>>)> {
        let first = self.packet(deadline)?;
        if &first[..3] != b"?##" {
            return Err(UNSUPPORTED);
        }
        let kind = u16::from_be_bytes(first[3..5].try_into().unwrap());
        let length = u32::from_be_bytes(first[5..9].try_into().unwrap()) as usize;
        if length > LIMIT {
            return Err(UNSUPPORTED);
        }
        let mut payload = Zeroizing::new(Vec::with_capacity(length));
        payload.extend(&first[9..9 + length.min(55)]);
        while payload.len() < length {
            let next = self.packet(deadline)?;
            if next[0] != b'?' {
                return Err(UNSUPPORTED);
            }
            let count = (length - payload.len()).min(63);
            payload.extend(&next[1..1 + count]);
        }
        Ok((kind, payload))
    }
}

fn varint(bytes: &mut &[u8]) -> Result<u32> {
    let mut result = 0;
    for shift in [0, 7, 14, 21, 28] {
        let (&byte, rest) = bytes.split_first().ok_or(UNSUPPORTED)?;
        *bytes = rest;
        if shift == 28 && byte >= 16 {
            return Err(UNSUPPORTED);
        }
        result |= u32::from(byte & 127) << shift;
        if byte < 128 {
            return Ok(result);
        }
    }
    Err(UNSUPPORTED)
}

#[derive(Clone, Copy)]
enum Field<'a> {
    Number(u32),
    Bytes(&'a [u8]),
}

fn fields(mut bytes: &[u8]) -> Result<Vec<(u32, Field<'_>)>> {
    let mut fields = Vec::new();
    while !bytes.is_empty() {
        let tag = varint(&mut bytes)?;
        let number = tag >> 3;
        let field = match tag & 7 {
            0 if number != 0 => Field::Number(varint(&mut bytes)?),
            2 if number != 0 => {
                let size = varint(&mut bytes)? as usize;
                let (value, rest) = bytes.split_at_checked(size).ok_or(UNSUPPORTED)?;
                bytes = rest;
                Field::Bytes(value)
            }
            _ => return Err(UNSUPPORTED),
        };
        fields.push((number, field));
    }
    Ok(fields)
}

fn number(fields: &[(u32, Field<'_>)], id: u32) -> Option<u32> {
    fields.iter().find_map(|&(tag, field)| match field {
        Field::Number(value) if tag == id => Some(value),
        _ => None,
    })
}

fn validate_features(payload: &[u8]) -> Result<()> {
    let fields = fields(payload)?;
    if number(&fields, 5) == Some(1)
        || number(&fields, 7) != Some(1)
        || number(&fields, 12) != Some(1)
        || number(&fields, 600) != Some(1)
    {
        return Err(UNSUPPORTED);
    }
    for (_, field) in fields.into_iter().filter(|(tag, _)| *tag == 30) {
        match field {
            Field::Number(5) => return Ok(()),
            Field::Bytes(mut bytes) => {
                while !bytes.is_empty() {
                    if varint(&mut bytes)? == 5 {
                        return Ok(());
                    }
                }
            }
            _ => {}
        }
    }
    Err(UNSUPPORTED)
}

fn failure(payload: &[u8]) -> Result<&'static str> {
    Ok(match number(&fields(payload)?, 1) {
        Some(4 | 6) => "OneKey was cancelled",
        _ => INVALID,
    })
}

fn read_cipher(payload: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
    let fields = fields(payload)?;
    let mut result = fields.iter().filter_map(|&(tag, field)| match field {
        Field::Bytes(bytes) if tag == 1 => Some(bytes),
        _ => None,
    });
    let secret: &[u8; 32] = result
        .next()
        .ok_or(INVALID)?
        .try_into()
        .map_err(|_| INVALID)?;
    if result.next().is_some() || secret.iter().all(|&byte| byte == 0) {
        return Err(INVALID);
    }
    Ok(Zeroizing::new(*secret))
}

fn cipher_request(profile: &[u8; 32]) -> Zeroizing<Vec<u8>> {
    let key = b"ProtonnCord Secure Messaging";
    // Repeated field 1 is the two-component path m/10016'/0.
    let mut request = Zeroizing::new(vec![
        8,
        0xa0,
        0xce,
        0x80,
        0x80,
        0x08,
        8,
        0,
        18,
        key.len() as u8,
    ]);
    request.extend(key);
    request.extend([26, 32]);
    request.extend(profile);
    request.extend([32, 1, 40, 1, 48, 1]);
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cipher_request_matches_the_old_client_fields() {
        let input = [11; 32];
        let request = cipher_request(&input);
        let fields = fields(&request).unwrap();
        assert_eq!(fields.len(), 7);
        assert_eq!(number(&fields, 1), Some(0x80002720));
        assert!(matches!(fields[1], (1, Field::Number(0))));
        assert!(matches!(
            fields[2],
            (2, Field::Bytes(b"ProtonnCord Secure Messaging"))
        ));
        assert!(matches!(fields[3], (3, Field::Bytes(bytes)) if bytes == input));
        assert!([4, 5, 6].iter().all(|&id| number(&fields, id) == Some(1)));
    }
}
