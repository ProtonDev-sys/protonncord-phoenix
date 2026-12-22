//! ZIP archives: writing files into one without compressing them, and
//! listing what one holds from its central directory.

/// What each byte does to a CRC-32.
const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 0 { crc >> 1 } else { (crc >> 1) ^ 0xedb8_8320 };
            bit += 1;
        }
        table[byte] = crc;
        byte += 1;
    }
    table
};

/// The CRC-32 ZIP and gzip use (IEEE, reflected), of bytes that come a few
/// at a time.
#[derive(Clone, Copy, Debug)]
pub struct Crc32(u32);

impl Crc32 {
    pub fn new() -> Self {
        Self(!0)
    }

    pub fn add(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 >> 8) ^ CRC_TABLE[usize::from(self.0 as u8 ^ byte)];
        }
    }

    /// The sum of the bytes so far.
    pub fn sum(self) -> u32 {
        !self.0
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

/// The CRC-32 of `bytes`.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.add(bytes);
    crc.sum()
}

/// The files, by name, stored uncompressed in one ZIP archive. `None` if
/// it would need ZIP64: more than 65535 files, or 4 GB.
pub fn stored<Name: AsRef<str>, Bytes: AsRef<[u8]>>(files: &[(Name, Bytes)]) -> Option<Vec<u8>> {
    if files.len() > usize::from(u16::MAX) {
        return None;
    }
    let mut archive = Vec::new();
    let mut directory = Vec::new();
    for (name, bytes) in files {
        let (name, bytes) = (name.as_ref(), bytes.as_ref());
        let offset = u32::try_from(archive.len()).ok()?;
        let size = u32::try_from(bytes.len()).ok()?;
        let name_length = u16::try_from(name.len()).ok()?;
        let crc = crc32(bytes);
        // Bit 11: the name is UTF-8.
        let common = |out: &mut Vec<u8>| {
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&(1u16 << 11).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // stored
            out.extend_from_slice(&0u16.to_le_bytes()); // time
            out.extend_from_slice(&0x21u16.to_le_bytes()); // 1980-01-01
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&name_length.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra
        };
        archive.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        common(&mut archive);
        archive.extend_from_slice(name.as_bytes());
        archive.extend_from_slice(bytes);
        directory.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        directory.extend_from_slice(&20u16.to_le_bytes()); // made by
        common(&mut directory);
        directory.extend_from_slice(&[0; 6]); // comment, disk, internal attributes
        directory.extend_from_slice(&0u32.to_le_bytes()); // external attributes
        directory.extend_from_slice(&offset.to_le_bytes());
        directory.extend_from_slice(name.as_bytes());
    }
    let start = u32::try_from(archive.len()).ok()?;
    let length = u32::try_from(directory.len()).ok()?;
    archive.extend_from_slice(&directory);
    archive.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    archive.extend_from_slice(&[0; 4]); // disks
    let count = (files.len() as u16).to_le_bytes();
    archive.extend_from_slice(&count);
    archive.extend_from_slice(&count);
    archive.extend_from_slice(&length.to_le_bytes());
    archive.extend_from_slice(&start.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes()); // comment
    Some(archive)
}

/// One file or folder a ZIP archive holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// Its size once taken out.
    pub size: u64,
}

impl Entry {
    pub fn is_folder(&self) -> bool {
        self.name.ends_with('/')
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// What a ZIP archive holds, in its order, from its central directory.
/// `None` if `bytes` is not a whole archive this can read (ZIP64 sizes
/// are read as they are given).
pub fn list(bytes: &[u8]) -> Option<Vec<Entry>> {
    // The end record is the last 22 bytes, before a comment of up to 64 KB.
    let lowest = bytes.len().saturating_sub(22 + usize::from(u16::MAX));
    let end = (lowest..=bytes.len().checked_sub(22)?).rev().find(|&at| u32_at(bytes, at) == Some(0x0605_4b50))?;
    let count = usize::from(u16_at(bytes, end + 10)?);
    let mut at = u32_at(bytes, end + 16)? as usize;
    let mut entries = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        if u32_at(bytes, at)? != 0x0201_4b50 {
            return None;
        }
        let size = u64::from(u32_at(bytes, at + 24)?);
        let name_length = usize::from(u16_at(bytes, at + 28)?);
        let extra = usize::from(u16_at(bytes, at + 30)?);
        let comment = usize::from(u16_at(bytes, at + 32)?);
        let name = bytes.get(at + 46..at + 46 + name_length)?;
        entries.push(Entry { name: String::from_utf8_lossy(name).into_owned(), size });
        at += 46 + name_length + extra + comment;
    }
    Some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crc_is_zips() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
        let mut parts = Crc32::new();
        parts.add(b"1234");
        parts.add(b"56789");
        assert_eq!(parts.sum(), 0xcbf4_3926);
    }

    #[test]
    fn a_stored_archive_lists_what_went_in() {
        let files = vec![("a.txt".to_owned(), b"hello".to_vec()), ("folder/é.bin".to_owned(), vec![0; 300])];
        let archive = stored(&files).unwrap();
        let listed = list(&archive).unwrap();
        assert_eq!(
            listed,
            [Entry { name: "a.txt".into(), size: 5 }, Entry { name: "folder/é.bin".into(), size: 300 }]
        );
        // The data follows its name, as unzip tools read it.
        assert_eq!(&archive[30 + 5..30 + 10], b"hello");
        assert!(list(b"not a zip").is_none());
        assert!(list(&archive[..archive.len() - 30]).is_none());
        assert_eq!(list(&stored::<&str, &[u8]>(&[]).unwrap()).unwrap(), []);
    }
}
