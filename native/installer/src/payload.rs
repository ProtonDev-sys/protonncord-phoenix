//! What a setup program installs, and how it is carried after the
//! program's own image: the files compressed as one block, then how long
//! that block is, how long the files are, a digest of them and a mark.

use std::{collections::BTreeMap, ptr::null_mut};
use windows_sys::Win32::Storage::Compression::{
    COMPRESS_ALGORITHM_LZMS, CloseCompressor, CloseDecompressor, Compress, CreateCompressor, CreateDecompressor,
    Decompress,
};

const MARK: &[u8; 8] = b"PCSETUP1";
/// Lengths of the block and of the files, their digest, the mark.
const FOOTER: usize = 8 + 8 + 8 + MARK.len();
/// More than a runtime and its plugins come to, many times over.
const LARGEST: u64 = 1 << 30;

/// The files a setup program installs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Payload {
    /// The version of ProtonnCord this is.
    pub version: String,
    /// Each file under its name: `runtime/<file>`, `plugins/<folder>/<file>`
    /// or `themes/<folder>/<file>`.
    pub files: Vec<(String, Vec<u8>)>,
}

impl Payload {
    /// The files of the runtime by name, in the order they were added.
    pub fn runtime(&self) -> Vec<(&str, &[u8])> {
        self.files
            .iter()
            .filter_map(|(name, bytes)| Some((name.strip_prefix("runtime/")?, bytes.as_slice())))
            .collect()
    }

    /// The folders under `kind` (`plugins` or `themes`), each with its
    /// files by name.
    pub fn folders(&self, kind: &str) -> BTreeMap<&str, BTreeMap<&str, &[u8]>> {
        let mut folders: BTreeMap<&str, BTreeMap<&str, &[u8]>> = BTreeMap::new();
        for (name, bytes) in &self.files {
            if let Some((folder, file)) =
                name.strip_prefix(kind).and_then(|rest| rest.strip_prefix('/')).and_then(|rest| rest.split_once('/'))
            {
                folders.entry(folder).or_default().insert(file, bytes);
            }
        }
        folders
    }

    /// The payload as it follows a setup program's image.
    pub fn pack(&self) -> Result<Vec<u8>, String> {
        let mut plain = Vec::new();
        let short = |text: &str| u16::try_from(text.len()).map_err(|_| format!("{text:?} is too long a name"));
        plain.extend(short(&self.version)?.to_le_bytes());
        plain.extend(self.version.as_bytes());
        for (name, bytes) in &self.files {
            if !valid_name(name) {
                return Err(format!("{name:?} is not a name a payload holds"));
            }
            plain.extend(short(name)?.to_le_bytes());
            plain.extend(name.as_bytes());
            plain.extend(u32::try_from(bytes.len()).map_err(|_| format!("{name} is too large"))?.to_le_bytes());
            plain.extend(bytes);
        }
        let mut packed = compress(&plain)?;
        packed.extend((packed.len() as u64).to_le_bytes());
        packed.extend((plain.len() as u64).to_le_bytes());
        packed.extend(digest(&plain).to_le_bytes());
        packed.extend(MARK);
        Ok(packed)
    }

    /// The payload at the end of `image`, a setup program's whole file.
    /// `Ok(None)` when it carries none: it was built but not packaged.
    pub fn unpack(image: &[u8]) -> Result<Option<Self>, String> {
        Self::decode(image)?.as_deref().map(Self::read_payload).transpose()
    }

    /// Unpacks an owned image, releasing it before copying files from the decoded payload.
    pub fn unpack_owned(image: Vec<u8>) -> Result<Option<Self>, String> {
        let plain = Self::decode(&image)?;
        drop(image);
        plain.as_deref().map(Self::read_payload).transpose()
    }

    /// Reads the version of a fully validated payload without copying its files.
    pub fn embedded_version(image: &[u8]) -> Result<Option<String>, String> {
        let Some(plain) = Self::decode(image)? else {
            return Ok(None);
        };
        Self::read(&plain, |_, _| {}).map(|version| Some(version.to_owned())).ok_or_else(damaged)
    }

    fn read_payload(plain: &[u8]) -> Result<Self, String> {
        let mut files = Vec::new();
        let version = Self::read(plain, |name, bytes| files.push((name.to_owned(), bytes.to_vec())))
            .ok_or_else(damaged)?;
        Ok(Self { version: version.to_owned(), files })
    }

    /// Verifies the packaged bytes without making a second owned copy of the files.
    pub fn matches_image(&self, image: &[u8]) -> Result<bool, String> {
        let Some(plain) = Self::decode(image)? else {
            return Ok(false);
        };
        let mut files = self.files.iter();
        let mut same_files = true;
        let version = Self::read(&plain, |name, bytes| {
            same_files &= files.next().is_some_and(|(expected_name, expected_bytes)| {
                expected_name.as_str() == name && expected_bytes.as_slice() == bytes
            });
        })
        .ok_or_else(damaged)?;
        Ok(version == self.version.as_str() && same_files && files.next().is_none())
    }

    fn decode(image: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let Some(footer) = image.len().checked_sub(FOOTER).map(|start| &image[start..]) else {
            return Ok(None);
        };
        if &footer[24..] != MARK {
            return Ok(None);
        }
        let number = |at: usize| u64::from_le_bytes(footer[at..at + 8].try_into().expect("eight bytes"));
        let (packed, length, expected) = (number(0), number(8), number(16));

        if length > LARGEST {
            return Err(damaged());
        }
        let start = usize::try_from(packed).ok().and_then(|packed| (image.len() - FOOTER).checked_sub(packed));
        let block = &image[start.ok_or_else(damaged)?..image.len() - FOOTER];
        let plain = decompress(block, length as usize).map_err(|_| damaged())?;
        if digest(&plain) != expected {
            return Err(damaged());
        }
        Ok(Some(plain))
    }

    fn read<'a>(mut plain: &'a [u8], mut file: impl FnMut(&'a str, &'a [u8])) -> Option<&'a str> {
        fn take<'a>(plain: &mut &'a [u8], length: usize) -> Option<&'a [u8]> {
            let (taken, rest) = plain.split_at_checked(length)?;
            *plain = rest;
            Some(taken)
        }
        fn text<'a>(plain: &mut &'a [u8]) -> Option<&'a str> {
            let length = u16::from_le_bytes(take(plain, 2)?.try_into().ok()?);
            std::str::from_utf8(take(plain, usize::from(length))?).ok()
        }
        let version = text(&mut plain)?;
        while !plain.is_empty() {
            let name = text(&mut plain)?;
            if !valid_name(name) {
                return None;
            }
            let length = u32::from_le_bytes(take(&mut plain, 4)?.try_into().ok()?);
            file(name, take(&mut plain, length as usize)?);
        }
        Some(version)
    }
}

fn damaged() -> String {
    "This setup program is damaged. Download it again.".to_owned()
}

/// `runtime/<file>`, or `plugins` or `themes`, a folder and a file, each a
/// plain name: nothing that could be written anywhere but where it belongs.
fn valid_name(name: &str) -> bool {
    let plain = |part: &str| {
        !part.is_empty()
            && part.len() <= 100
            && !part.starts_with('.')
            && !part.ends_with('.')
            && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    };
    let parts: Vec<&str> = name.split('/').collect();
    match parts.as_slice() {
        ["runtime", file] => plain(file),
        ["plugins" | "themes", folder, file] => plain(folder) && plain(file),
        _ => false,
    }
}

/// FNV-1a over all of `bytes`.
pub fn digest(bytes: &[u8]) -> u64 {
    digest_more(0xcbf2_9ce4_8422_2325, bytes)
}

/// Continue the same digest over another slice without concatenating it.
pub(crate) fn digest_more(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3))
}

fn failed(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

fn compress(plain: &[u8]) -> Result<Vec<u8>, String> {
    let mut compressor = null_mut();
    // SAFETY: the handle is written on success and closed below.
    if unsafe { CreateCompressor(COMPRESS_ALGORITHM_LZMS, null_mut(), &mut compressor) } == 0 {
        return Err(failed("cannot start compressing"));
    }
    // What cannot be made smaller comes out a little larger.
    let mut packed = vec![0u8; plain.len() + plain.len() / 8 + 4096];
    let mut length = 0usize;
    // SAFETY: both buffers are live for their stated lengths.
    let done = unsafe {
        Compress(compressor, plain.as_ptr().cast(), plain.len(), packed.as_mut_ptr().cast(), packed.len(), &mut length)
    };
    let error = (done == 0).then(|| failed("cannot compress the payload"));
    // SAFETY: the compressor is open and closed once.
    unsafe { CloseCompressor(compressor) };
    if let Some(error) = error {
        return Err(error);
    }
    packed.truncate(length);
    Ok(packed)
}

fn decompress(packed: &[u8], length: usize) -> Result<Vec<u8>, String> {
    let mut decompressor = null_mut();
    // SAFETY: the handle is written on success and closed below.
    if unsafe { CreateDecompressor(COMPRESS_ALGORITHM_LZMS, null_mut(), &mut decompressor) } == 0 {
        return Err(failed("cannot start decompressing"));
    }
    let mut plain = vec![0u8; length];
    let mut written = 0usize;
    // SAFETY: both buffers are live for their stated lengths.
    let done = unsafe {
        Decompress(decompressor, packed.as_ptr().cast(), packed.len(), plain.as_mut_ptr().cast(), plain.len(), &mut written)
    };
    let error = (done == 0 || written != length).then(|| failed("cannot decompress the payload"));
    // SAFETY: the decompressor is open and closed once.
    unsafe { CloseDecompressor(decompressor) };
    match error {
        Some(error) => Err(error),
        None => Ok(plain),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some() -> Payload {
        Payload {
            version: "1.2.3".into(),
            files: vec![
                ("runtime/protoncord.exe".into(), vec![7; 100_000]),
                ("runtime/protoncord_phoenix_host.dll".into(), (0..=255).cycle().take(70_001).collect()),
                ("plugins/translate/plugin.json".into(), b"{}".to_vec()),
                ("plugins/translate/translate.dll".into(), vec![]),
                ("themes/aurora/theme.json".into(), b"{\"name\":\"Aurora\"}".to_vec()),
            ],
        }
    }

    #[test]
    fn what_is_packed_after_a_program_comes_back_as_it_was() {
        let payload = some();
        let packed = payload.pack().unwrap();
        assert!(packed.len() < 20_000, "{}", packed.len());
        let mut image = b"MZ the program itself".to_vec();
        image.extend(&packed);
        assert_eq!(Payload::unpack(&image).unwrap(), Some(payload.clone()));
        assert!(payload.matches_image(&image).unwrap());
        let mut changed = payload.clone();
        changed.files.pop();
        assert!(!changed.matches_image(&image).unwrap());
        assert_eq!(payload.runtime().iter().map(|(name, _)| *name).collect::<Vec<_>>(), ["protoncord.exe", "protoncord_phoenix_host.dll"]);
        let plugins = payload.folders("plugins");
        assert_eq!(plugins.keys().collect::<Vec<_>>(), [&"translate"]);
        assert_eq!(plugins["translate"].keys().collect::<Vec<_>>(), [&"plugin.json", &"translate.dll"]);
        assert_eq!(payload.folders("themes")["aurora"]["theme.json"], b"{\"name\":\"Aurora\"}");
    }

    #[test]
    fn a_program_without_a_payload_has_none_and_a_damaged_one_is_refused() {
        assert_eq!(Payload::unpack(b"MZ"), Ok(None));
        assert_eq!(Payload::unpack(&vec![0; 4096]), Ok(None));
        let mut image = b"MZ".to_vec();
        image.extend(some().pack().unwrap());
        // Any one byte of the block, and each number after it.
        let end = image.len();
        for at in [2, 50, end - FOOTER - 1, end - FOOTER, end - FOOTER + 8, end - FOOTER + 16] {
            let mut damaged = image.clone();
            damaged[at] ^= 0x55;
            assert!(Payload::unpack(&damaged).is_err(), "{at}");
        }
        // Cut short, it no longer ends with the mark.
        assert_eq!(Payload::unpack(&image[..end - 1]), Ok(None));
    }

    #[test]
    fn a_payload_holds_nothing_that_could_land_outside_its_folders() {
        for bad in [
            "runtime/../x.exe",
            "runtime/a/b",
            "runtime/",
            "plugins/x.dll",
            "plugins/../x/y",
            "plugins/a/..",
            "plugins/a/b/c",
            "themes/a\\b/theme.json",
            "other/a/b",
            "/runtime/x",
            "runtime/x.",
            "runtime/C:x",
            "",
        ] {
            assert!(!valid_name(bad), "{bad}");
            let payload = Payload { version: "1".into(), files: vec![(bad.into(), vec![1])] };
            assert!(payload.pack().is_err(), "{bad}");
        }
        assert!(valid_name("runtime/protoncord-plugin.exe") && valid_name("plugins/no-blocked-messages/plugin.json"));
    }
}
