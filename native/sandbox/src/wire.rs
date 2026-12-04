//! How values cross between the host and a plugin's process: little-endian
//! numbers, and byte runs behind their length. Whatever the other side
//! sends is read as untrusted: a short or oversized message is an error,
//! never a panic.

/// A message could not be read as what it was supposed to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

/// The room a frame's length and kind take at the start of its buffer.
pub(crate) const HEADER: usize = 5;

/// A message being written. Its buffer starts with room for the frame
/// header, so sending it takes one write.
pub struct Writer(pub(crate) Vec<u8>);

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

impl Writer {
    pub fn new() -> Self {
        Self(vec![0; HEADER])
    }

    pub fn u8(&mut self, value: u8) -> &mut Self {
        self.0.push(value);
        self
    }

    pub fn u16(&mut self, value: u16) -> &mut Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn u32(&mut self, value: u32) -> &mut Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn i32(&mut self, value: i32) -> &mut Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn u64(&mut self, value: u64) -> &mut Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn bytes(&mut self, value: &[u8]) -> &mut Self {
        self.u32(value.len() as u32);
        self.0.extend_from_slice(value);
        self
    }

    pub fn str(&mut self, value: &str) -> &mut Self {
        self.bytes(value.as_bytes())
    }

    /// What has been written, without the header.
    pub fn payload(&self) -> &[u8] {
        &self.0[HEADER..]
    }
}

/// A received message being read.
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], Malformed> {
        if self.bytes.len() < count {
            return Err(Malformed);
        }
        let (taken, rest) = self.bytes.split_at(count);
        self.bytes = rest;
        Ok(taken)
    }

    pub fn u8(&mut self) -> Result<u8, Malformed> {
        Ok(self.take(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16, Malformed> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().map_err(|_| Malformed)?))
    }

    pub fn u32(&mut self) -> Result<u32, Malformed> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| Malformed)?))
    }

    pub fn i32(&mut self) -> Result<i32, Malformed> {
        Ok(self.u32()? as i32)
    }

    pub fn u64(&mut self) -> Result<u64, Malformed> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().map_err(|_| Malformed)?))
    }

    pub fn bytes(&mut self) -> Result<&'a [u8], Malformed> {
        let length = self.u32()? as usize;
        self.take(length)
    }

    pub fn str(&mut self) -> Result<&'a str, Malformed> {
        std::str::from_utf8(self.bytes()?).map_err(|_| Malformed)
    }

    /// A count of items still to be read, each at least `smallest` bytes: a
    /// count the rest of the message cannot hold is refused before anything
    /// is allocated for it.
    pub fn count(&mut self, smallest: usize) -> Result<usize, Malformed> {
        let count = self.u32()? as usize;
        if count.saturating_mul(smallest.max(1)) > self.bytes.len() {
            return Err(Malformed);
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_come_back_as_written() {
        let mut writer = Writer::new();
        writer.u8(7).u16(515).u32(70_000).i32(-9).u64(u64::MAX).bytes(&[1, 2, 3]).str("héllo");
        let mut reader = Reader::new(writer.payload());
        assert_eq!(reader.u8(), Ok(7));
        assert_eq!(reader.u16(), Ok(515));
        assert_eq!(reader.u32(), Ok(70_000));
        assert_eq!(reader.i32(), Ok(-9));
        assert_eq!(reader.u64(), Ok(u64::MAX));
        assert_eq!(reader.bytes(), Ok(&[1u8, 2, 3][..]));
        assert_eq!(reader.str(), Ok("héllo"));
        assert_eq!(reader.u8(), Err(Malformed));
    }

    #[test]
    fn lengths_past_the_end_are_refused() {
        let mut writer = Writer::new();
        writer.u32(1_000_000).u8(1);
        assert_eq!(Reader::new(writer.payload()).bytes(), Err(Malformed));
        assert_eq!(Reader::new(writer.payload()).count(8), Err(Malformed));
        let mut text = Writer::new();
        text.bytes(&[0xff, 0xfe]);
        assert_eq!(Reader::new(text.payload()).str(), Err(Malformed));
    }
}
