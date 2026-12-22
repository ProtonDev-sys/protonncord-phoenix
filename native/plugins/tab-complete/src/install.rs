//! Downloads a language server and puts it in the plugin's own folder,
//! where the host finds it to run (`programs\<name>`): a release's file, in
//! parts, unpacked as it is read when it is a ZIP or tar archive, so that a
//! large one takes no more memory than a small one. The copy a server had is
//! kept beside the new one until that is whole, and is back if it fails.

use miniz_oxide::{
    DataFormat, MZError, MZFlush, MZStatus,
    inflate::stream::{InflateState, inflate},
};
use protoncord_phoenix_api::{DENIED, Host, Request, Status, TIMEOUT};
use protonncord_plugin_kit::zip::Crc32;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

/// Roblox's type definitions and their documentation, for luau-lsp, in the
/// plugin's folder.
pub const ROBLOX_TYPES: &str = "globalTypes.d.luau";
pub const ROBLOX_DOCS: &str = "api-docs.json";
const ROBLOX_TYPES_URL: &str = "https://luau-lsp.pages.dev/type-definitions/globalTypes.None.d.luau";
const ROBLOX_DOCS_URL: &str = "https://luau-lsp.pages.dev/api-docs/en-us.json";

/// What is asked for at a time of a file downloaded: well under what the
/// host hands over in one answer.
const PART: u64 = 16 << 20;
/// The most a host's answer holds.
const ANSWER: usize = 64 << 20;
/// The largest file downloaded.
const LARGEST: u64 = 1 << 30;
/// How long a stopped server is given to let go of its files.
const LET_GO: Duration = Duration::from_secs(10);

/// The host of a URL, as the user is told of it.
fn site(url: &str) -> &str {
    url.strip_prefix("https://").and_then(|rest| rest.split('/').next()).unwrap_or(url)
}

/// Why `url` could not be had, for a status of the host's.
fn unreachable(url: &str, status: Status) -> String {
    match status {
        TIMEOUT => format!("{} took too long to answer", site(url)),
        DENIED => format!("connecting to {} is not allowed", site(url)),
        _ => format!("{} could not be reached", site(url)),
    }
}

/// Why `url` could not be had, for what its server answered.
fn answered(url: &str, code: u32) -> String {
    match code {
        404 | 410 => format!("{} no longer has it (HTTP {code})", site(url)),
        403 | 429 => format!("{} is turning requests away just now (HTTP {code})", site(url)),
        _ => format!("{} answered HTTP {code}", site(url)),
    }
}

/// What `url` holds, when it is small.
pub fn get(host: Host, url: &str) -> Result<Vec<u8>, String> {
    let headers = [("Accept", "application/vnd.github+json, */*")];
    let request = Request { headers: &headers, timeout: Duration::from_secs(120), max_response: ANSWER, ..Request::get(url) };
    match host.net().and_then(|net| net.request(&request)) {
        Ok((200, bytes)) => Ok(bytes),
        Ok((code, _)) => Err(answered(url, code)),
        Err(status) => Err(unreachable(url, status)),
    }
}

/// Downloads `url` to `file`, a part at a time. `told` hears how much of it
/// there is so far.
pub fn download(host: Host, url: &str, file: &Path, told: &dyn Fn(u64)) -> Result<(), String> {
    let net = host.net().map_err(|status| unreachable(url, status))?;
    let mut out = File::create(file).map_err(|error| format!("It could not be written: {error}"))?;
    let mut at = 0;
    loop {
        let range = format!("bytes={at}-{}", at + PART - 1);
        let headers = [("Accept", "*/*"), ("Range", range.as_str())];
        let request = Request { headers: &headers, timeout: Duration::from_secs(120), max_response: ANSWER, ..Request::get(url) };
        let (code, bytes) = net.request(&request).map_err(|status| unreachable(url, status))?;
        // A server may know nothing of parts and give the whole file; and
        // asked for what is past its end, it has all been given.
        let whole = match code {
            206 => (bytes.len() as u64) < PART,
            200 if at == 0 => true,
            416 if at > 0 => return Ok(()),
            code => return Err(answered(url, code)),
        };
        out.write_all(&bytes).map_err(|error| format!("It could not be written: {error}"))?;
        at += bytes.len() as u64;
        told(at);
        if whole {
            return Ok(());
        }
        if at >= LARGEST {
            return Err("It is larger than 1 GB".into());
        }
    }
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "The download is damaged")
}

/// `error`, as the user is told of it: a file ending too soon is one that
/// did not arrive whole.
fn said(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => "The download is damaged".into(),
        io::ErrorKind::Other => error.to_string(),
        _ => format!("Its files could not be written: {error}"),
    }
}

/// What a deflated stream holds, inflated as it is read.
struct Inflating<R> {
    from: R,
    state: Box<InflateState>,
    /// What was read of the stream and is not inflated yet.
    input: Vec<u8>,
    at: usize,
    have: usize,
    done: bool,
}

impl<R: Read> Inflating<R> {
    fn new(from: R) -> Self {
        Self { from, state: InflateState::new_boxed(DataFormat::Raw), input: vec![0; 64 << 10], at: 0, have: 0, done: false }
    }

    /// Fills `out` with what follows the stream.
    fn after(&mut self, out: &mut [u8]) -> io::Result<()> {
        let left = &self.input[self.at..self.have];
        let some = left.len().min(out.len());
        out[..some].copy_from_slice(&left[..some]);
        self.at += some;
        self.from.read_exact(&mut out[some..])
    }
}

impl<R: Read> Read for Inflating<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while !self.done {
            if self.at == self.have {
                self.have = self.from.read(&mut self.input)?;
                self.at = 0;
            }
            let ended = self.have == 0;
            let step = inflate(&mut self.state, &self.input[self.at..self.have], out, MZFlush::None);
            self.at += step.bytes_consumed;
            match step.status {
                Ok(MZStatus::StreamEnd) => self.done = true,
                Ok(_) | Err(MZError::Buf) if !ended || step.bytes_written > 0 => {}
                _ => return Err(damaged()),
            }
            if step.bytes_written > 0 {
                return Ok(step.bytes_written);
            }
        }
        Ok(0)
    }
}

/// A file's bytes, summed up as they are read.
struct Summed<R> {
    from: R,
    sum: Crc32,
    count: u64,
}

impl<R: Read> Read for Summed<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let some = self.from.read(out)?;
        self.sum.add(&out[..some]);
        self.count += some as u64;
        Ok(some)
    }
}

/// What a gzip file holds, checked against its sum at the end.
struct Gunzip<R> {
    from: Summed<Inflating<R>>,
    checked: bool,
}

impl<R: Read> Gunzip<R> {
    fn new(mut from: R) -> io::Result<Self> {
        let mut head = [0; 10];
        from.read_exact(&mut head)?;
        if head[..3] != [0x1f, 0x8b, 8] {
            return Err(damaged());
        }
        let flags = head[3];
        if flags & 4 != 0 {
            let mut length = [0; 2];
            from.read_exact(&mut length)?;
            from.read_exact(&mut vec![0; usize::from(u16::from_le_bytes(length))])?;
        }
        // Its name and a comment, each ended by a zero.
        for flag in [8, 16] {
            let mut byte = [u8::from(flags & flag != 0)];
            while byte[0] != 0 {
                from.read_exact(&mut byte)?;
            }
        }
        if flags & 2 != 0 {
            from.read_exact(&mut [0; 2])?;
        }
        Ok(Self { from: Summed { from: Inflating::new(from), sum: Crc32::new(), count: 0 }, checked: false })
    }
}

impl<R: Read> Read for Gunzip<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let some = self.from.read(out)?;
        if some == 0 && !out.is_empty() && !self.checked {
            self.checked = true;
            let mut tail = [0; 8];
            self.from.from.after(&mut tail)?;
            // The size is kept modulo 4 GiB.
            if word(&tail, 0)? != self.from.sum.sum() || word(&tail, 4)? != self.from.count as u32 {
                return Err(damaged());
            }
        }
        Ok(some)
    }
}

fn short(bytes: &[u8], at: usize) -> io::Result<usize> {
    let two = bytes.get(at..at + 2).ok_or_else(damaged)?;
    Ok(usize::from(u16::from_le_bytes([two[0], two[1]])))
}

fn word(bytes: &[u8], at: usize) -> io::Result<u32> {
    let four = bytes.get(at..at + 4).ok_or_else(damaged)?;
    Ok(u32::from_le_bytes([four[0], four[1], four[2], four[3]]))
}

/// What is done with each file of an archive: its name and what it holds,
/// which may be left unread.
type Each<'a> = &'a mut dyn FnMut(&str, &mut dyn Read) -> io::Result<()>;

/// Goes through the files a ZIP archive holds, each checked if it is read.
pub fn unzip(from: &mut (impl Read + Seek), each: Each) -> io::Result<()> {
    let length = from.seek(SeekFrom::End(0))?;
    let mut tail = vec![0; length.min(22 + 0xffff) as usize];
    from.seek(SeekFrom::Start(length - tail.len() as u64))?;
    from.read_exact(&mut tail)?;
    let end = (0..tail.len().saturating_sub(21)).rev().find(|&at| tail[at..].starts_with(b"PK\x05\x06")).ok_or_else(damaged)?;
    let (count, size, start) = (short(&tail, end + 10)?, word(&tail, end + 12)?, word(&tail, end + 16)?);
    if count == 0xffff || start == u32::MAX {
        return Err(io::Error::other("The archive is of a kind this cannot read"));
    }
    if u64::from(start) + u64::from(size) > length {
        return Err(damaged());
    }
    let mut list = vec![0; size as usize];
    from.seek(SeekFrom::Start(u64::from(start)))?;
    from.read_exact(&mut list)?;
    let mut at = 0;
    for _ in 0..count {
        if word(&list, at)? != 0x0201_4b50 {
            return Err(damaged());
        }
        let (method, sum) = (short(&list, at + 10)?, word(&list, at + 16)?);
        let (packed, size) = (u64::from(word(&list, at + 20)?), u64::from(word(&list, at + 24)?));
        let (name_length, extra, comment) = (short(&list, at + 28)?, short(&list, at + 30)?, short(&list, at + 32)?);
        let local = u64::from(word(&list, at + 42)?);
        let name = String::from_utf8_lossy(list.get(at + 46..at + 46 + name_length).ok_or_else(damaged)?).replace('\\', "/");
        at += 46 + name_length + extra + comment;
        if name.ends_with('/') {
            continue;
        }
        let mut head = [0; 30];
        from.seek(SeekFrom::Start(local))?;
        from.read_exact(&mut head)?;
        if word(&head, 0)? != 0x0403_4b50 {
            return Err(damaged());
        }
        from.seek(SeekFrom::Current((short(&head, 26)? + short(&head, 28)?) as i64))?;
        let stored = (&mut *from).take(packed);
        let content: Box<dyn Read + '_> = match method {
            0 => Box::new(stored),
            8 => Box::new(Inflating::new(stored)),
            _ => return Err(io::Error::other(format!("{name} is packed in a way this cannot read"))),
        };
        // One byte more than it says it holds is already too many.
        let mut content = Summed { from: content.take(size + 1), sum: Crc32::new(), count: 0 };
        each(&name, &mut content)?;
        if content.count != 0 && (content.count != size || content.sum.sum() != sum) {
            return Err(damaged());
        }
    }
    Ok(())
}

/// An octal number of a tar header.
fn octal(field: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(field).ok()?.trim_matches(|c: char| c == '\0' || c == ' ');
    if text.is_empty() { Some(0) } else { u64::from_str_radix(text, 8).ok() }
}

/// Goes through the files a tar archive holds.
fn untar(from: &mut dyn Read, each: Each) -> io::Result<()> {
    /// The most a long name's entry holds.
    const LONGEST: u64 = 64 << 10;
    let text = |field: &[u8]| String::from_utf8_lossy(field.split(|&byte| byte == 0).next().unwrap_or(&[])).into_owned();
    let mut long_name: Option<String> = None;
    loop {
        // It ends in empty blocks; one that ends without them, or between
        // two files, has no more either.
        let mut header = [0; 512];
        if (&mut *from).take(1).read(&mut header)? == 0 {
            return Ok(());
        }
        from.read_exact(&mut header[1..])?;
        if header.iter().all(|&byte| byte == 0) {
            // To the end of what it is in, whose sum is checked there.
            io::copy(from, &mut io::sink())?;
            return Ok(());
        }
        let size = octal(&header[124..136]).ok_or_else(damaged)?;
        let mut content = (&mut *from).take(size);
        let mut name = text(&header[0..100]);
        if &header[257..262] == b"ustar" {
            let prefix = text(&header[345..500]);
            if !prefix.is_empty() {
                name = format!("{prefix}/{name}");
            }
        }
        match header[156] {
            // A GNU long name, for the entry after it, or a pax header: its
            // path is the next entry's name.
            kind @ (b'L' | b'x') => {
                let mut data = Vec::new();
                (&mut content).take(LONGEST).read_to_end(&mut data)?;
                long_name = if kind == b'L' {
                    Some(text(&data))
                } else {
                    String::from_utf8_lossy(&data)
                        .lines()
                        .find_map(|line| line.split_once(' ')?.1.strip_prefix("path=").map(str::to_owned))
                        .or(long_name)
                };
            }
            b'0' | 0 | b'7' => {
                let name = long_name.take().unwrap_or(name);
                each(name.trim_start_matches("./"), &mut content)?;
            }
            _ => long_name = None,
        }
        // What was left unread of it, and what fills its last block.
        let left = content.limit() + (512 - size % 512) % 512;
        if io::copy(&mut (&mut *from).take(left), &mut io::sink())? != left {
            return Err(damaged());
        }
    }
}

/// Unpacks what was downloaded to `from` as `file` into `home`: a ZIP or tar
/// archive, a gzipped file, or a file kept as it is. Only what is in
/// `strip`, when it names a folder of the archive, is unpacked, as the top
/// of `home`.
pub fn unpack(home: &Path, file: &str, from: &Path, strip: &str) -> Result<(), String> {
    let lower = file.to_ascii_lowercase();
    let top = Some(strip.trim_matches('/')).filter(|top| !top.is_empty());
    let mut placed = 0;
    let mut put = |name: &str, content: &mut dyn Read| -> io::Result<()> {
        let Some(path) = place(home, name, top) else { return Ok(()) };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        io::copy(content, &mut File::create(&path)?)?;
        placed += 1;
        Ok(())
    };
    let unpacked = File::open(from).and_then(|mut from| {
        if lower.ends_with(".zip") || lower.ends_with(".vsix") {
            unzip(&mut from, &mut put)
        } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            untar(&mut Gunzip::new(from)?, &mut put)
        } else if lower.ends_with(".gz") {
            put(&file[..file.len() - 3], &mut Gunzip::new(from)?)
        } else {
            put(file, &mut from)
        }
    });
    unpacked.map_err(|error| said(&error))?;
    if placed == 0 {
        return Err(format!("{file} holds nothing of the server's"));
    }
    Ok(())
}

/// Where a file of the archive goes under `home`: its path without `top`
/// when that is given, and never outside.
fn place(home: &Path, name: &str, top: Option<&str>) -> Option<PathBuf> {
    let name = match top {
        Some(top) => name.strip_prefix(top)?.strip_prefix('/')?,
        None => name,
    };
    let relative = Path::new(name);
    if name.is_empty() || name.contains(':') || !relative.components().all(|part| matches!(part, Component::Normal(_))) {
        return None;
    }
    Some(home.join(relative))
}

/// Does `work` until it is done, for as long as a server just stopped may
/// still hold its files.
fn patiently(work: impl Fn() -> io::Result<()>) -> Result<(), String> {
    let deadline = Instant::now() + LET_GO;
    loop {
        match work() {
            Ok(()) => return Ok(()),
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(250)),
            Err(error) => return Err(format!("Its files are in use: {error}")),
        }
    }
}

/// Deletes a server's folder. The server must have been stopped.
pub fn delete(home: &Path) -> Result<(), String> {
    patiently(|| if home.exists() { std::fs::remove_dir_all(home) } else { Ok(()) })
}

/// A folder beside `home`: where its old copy waits, or what is left of one
/// is deleted.
fn beside(home: &Path, what: &str) -> PathBuf {
    let mut name = home.as_os_str().to_owned();
    name.push(what);
    PathBuf::from(name)
}

const OLD: &str = ".old";
const GONE: &str = ".gone";

/// A server's folder made anew: empty, with the copy it had waiting beside
/// it. Dropped before [`Anew::keep`], that copy is back in its place.
pub struct Anew {
    home: PathBuf,
    kept: bool,
}

impl Anew {
    /// The server must have been stopped.
    pub fn make(home: &Path) -> Result<Self, String> {
        recover(home);
        if home.exists() {
            patiently(|| std::fs::rename(home, beside(home, OLD)))?;
        }
        let anew = Self { home: home.to_owned(), kept: false };
        std::fs::create_dir_all(home).map_err(|error| format!("Its folder could not be made: {error}"))?;
        Ok(anew)
    }

    /// The new copy is whole: the old one goes.
    pub fn keep(mut self) {
        self.kept = true;
        let (old, gone) = (beside(&self.home, OLD), beside(&self.home, GONE));
        // Under another name first, so that a copy half deleted is never
        // taken for one to put back.
        if old.exists() && std::fs::rename(&old, &gone).is_ok() {
            let _ = std::fs::remove_dir_all(&gone);
        }
    }
}

impl Drop for Anew {
    fn drop(&mut self) {
        if !self.kept && delete(&self.home).is_ok() {
            let old = beside(&self.home, OLD);
            if old.exists() {
                let _ = std::fs::rename(old, &self.home);
            }
        }
    }
}

/// Puts right what an install that never ended left of `home`: its old copy
/// is back.
fn recover(home: &Path) {
    let _ = std::fs::remove_dir_all(beside(home, GONE));
    let old = beside(home, OLD);
    if old.exists() && (!home.exists() || std::fs::remove_dir_all(home).is_ok()) {
        let _ = std::fs::rename(old, home);
    }
}

/// Puts right every server in the plugin's folder an install that never
/// ended left behind, as the plugin starts.
pub fn recover_all(folder: &Path) {
    let homes: Vec<PathBuf> = std::fs::read_dir(folder.join("programs"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.to_str()?;
            name.strip_suffix(OLD).or_else(|| name.strip_suffix(GONE)).map(PathBuf::from)
        })
        .collect();
    homes.iter().for_each(|home| recover(home));
}

/// Fetches Roblox's type definitions and documentation for luau-lsp.
pub fn roblox_types(host: Host, folder: &Path) -> Result<(), String> {
    for (name, url) in [(ROBLOX_TYPES, ROBLOX_TYPES_URL), (ROBLOX_DOCS, ROBLOX_DOCS_URL)] {
        std::fs::write(folder.join(name), get(host, url)?).map_err(|error| format!("{name} could not be written: {error}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A folder of the test's own, empty.
    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("tab-complete-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    type Files = Vec<(String, Vec<u8>)>;

    fn all_of(go: impl FnOnce(Each) -> io::Result<()>) -> io::Result<Files> {
        let mut files = Vec::new();
        go(&mut |name, content| {
            let mut bytes = Vec::new();
            content.read_to_end(&mut bytes)?;
            files.push((name.to_owned(), bytes));
            Ok(())
        })?;
        Ok(files)
    }

    fn unzipped(archive: &[u8]) -> io::Result<Files> {
        all_of(|each| unzip(&mut Cursor::new(archive), each))
    }

    /// `content` as the one file of a ZIP archive, deflated.
    fn deflated(name: &str, content: &[u8]) -> Vec<u8> {
        let packed = miniz_oxide::deflate::compress_to_vec(content, 6);
        let stored = protonncord_plugin_kit::zip::stored(&[(name, content)]).unwrap();
        // The stored archive's one file rewritten: its method, size, data.
        let local_end = 30 + name.len();
        let mut out = stored[..local_end].to_vec();
        out[8] = 8;
        out[18..22].copy_from_slice(&(packed.len() as u32).to_le_bytes());
        out.extend_from_slice(&packed);
        let central = out.len() as u32;
        let mut directory = stored[local_end + content.len()..].to_vec();
        directory[10] = 8;
        directory[20..24].copy_from_slice(&(packed.len() as u32).to_le_bytes());
        let end = directory.len() - 22;
        directory[end + 16..end + 20].copy_from_slice(&central.to_le_bytes());
        out.extend_from_slice(&directory);
        out
    }

    /// Bytes that hardly repeat, more of them than are read at a time.
    fn long() -> Vec<u8> {
        let mut seed = 1u32;
        (0..300_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8 & 0x3f
            })
            .collect()
    }

    #[test]
    fn archives_are_unpacked_and_checked() {
        let files = vec![("tool/bin/tool.exe".to_owned(), b"MZ program".to_vec()), ("tool/lib/a.h".to_owned(), vec![7; 100])];
        let archive = protonncord_plugin_kit::zip::stored(&files).unwrap();
        assert_eq!(unzipped(&archive).unwrap(), files);
        let mut broken = archive.clone();
        // A byte of the first file's data, after its 30-byte header and name.
        broken[30 + 17 + 2] ^= 1;
        assert!(unzipped(&broken).is_err());
        assert!(unzipped(&archive[..archive.len() - 30]).is_err(), "cut short");
        assert!(unzipped(b"").is_err());
        // A file that is not wanted is passed over.
        let mut names = 0;
        unzip(&mut Cursor::new(&archive), &mut |_, _| {
            names += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(names, 2);
        // A deflated file, longer than what is read of it at a time.
        let content = long();
        let archive = deflated("x.txt", &content);
        assert!(archive.len() < content.len());
        let mut broken = archive.clone();
        broken[5_000] ^= 0x10;
        assert!(unzipped(&broken).is_err());
        assert_eq!(unzipped(&archive).unwrap(), [("x.txt".to_owned(), content)]);
    }

    /// A gzip file of `content`, as gzip writes one with a name.
    fn gzipped(content: &[u8]) -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 8, 8, 0, 0, 0, 0, 0, 0];
        out.extend_from_slice(b"name.tar\0");
        out.extend(miniz_oxide::deflate::compress_to_vec(content, 6));
        out.extend_from_slice(&protonncord_plugin_kit::zip::crc32(content).to_le_bytes());
        out.extend_from_slice(&(content.len() as u32).to_le_bytes());
        out
    }

    fn gunzipped(bytes: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        Gunzip::new(bytes)?.read_to_end(&mut out)?;
        Ok(out)
    }

    fn tar_entry(name: &str, kind: u8, content: &[u8]) -> Vec<u8> {
        let mut header = vec![0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[124..135].copy_from_slice(format!("{:011o}", content.len()).as_bytes());
        header[156] = kind;
        header[257..262].copy_from_slice(b"ustar");
        let mut out = header;
        out.extend_from_slice(content);
        out.resize(out.len().div_ceil(512) * 512, 0);
        out
    }

    #[test]
    fn tar_and_gzip_are_unpacked() {
        let content = long();
        let mut tar = tar_entry("./srv/", b'5', b"");
        tar.extend(tar_entry("./srv/bin/srv.exe", b'0', &content));
        tar.extend(tar_entry("././@LongLink", b'L', b"srv/lib/a-very-long-name.lua\0"));
        tar.extend(tar_entry("srv/lib/a-very-lo", b'0', &[9; 700]));
        tar.extend(tar_entry("PaxHeader", b'x', b"24 path=srv/lib/pax.lua\n"));
        tar.extend(tar_entry("srv/lib/p", b'0', b"pax"));
        let files = [
            ("srv/bin/srv.exe".to_owned(), content.clone()),
            ("srv/lib/a-very-long-name.lua".to_owned(), vec![9; 700]),
            ("srv/lib/pax.lua".to_owned(), b"pax".to_vec()),
        ];
        assert_eq!(all_of(|each| untar(&mut tar.as_slice(), each)).unwrap(), files, "without its empty blocks");
        tar.extend([0; 1024]);
        assert_eq!(all_of(|each| untar(&mut tar.as_slice(), each)).unwrap(), files);
        assert!(all_of(|each| untar(&mut &tar[..4096], each)).is_err(), "cut short");
        assert_eq!(gunzipped(&gzipped(&tar)).unwrap(), tar);
        let whole = gzipped(&tar);
        let mut broken = whole.clone();
        let sum = broken.len() - 5;
        broken[sum] ^= 1;
        assert!(gunzipped(&broken).is_err());
        assert!(all_of(|each| untar(&mut Gunzip::new(broken.as_slice())?, each)).is_err(), "its sum is checked");
        assert!(gunzipped(&whole[..whole.len() - 9]).is_err(), "cut short");
        assert!(gunzipped(b"PK").is_err());

        let folder = scratch("unpack");
        let (home, from) = (folder.join("home"), folder.join("download"));
        let given = |bytes: &[u8]| std::fs::write(&from, bytes).unwrap();
        given(&whole);
        unpack(&home, "srv-1.0-windows.tar.gz", &from, "srv").unwrap();
        assert_eq!(std::fs::read(home.join("bin").join("srv.exe")).unwrap(), content);
        assert!(home.join("lib").join("a-very-long-name.lua").is_file());
        assert_eq!(unpack(&home, "srv.tar.gz", &from, "other").unwrap_err(), "srv.tar.gz holds nothing of the server's");
        given(&gzipped(b"MZ tool"));
        unpack(&home, "tool.exe.gz", &from, "").unwrap();
        assert_eq!(std::fs::read(home.join("tool.exe")).unwrap(), b"MZ tool");
        // What is neither is kept as it is.
        given(b"PK jar");
        unpack(&home, "server.jar", &from, "").unwrap();
        assert_eq!(std::fs::read(home.join("server.jar")).unwrap(), b"PK jar");
        given(&deflated("a/b.txt", b"b b b b b b b b"));
        unpack(&home, "x.VSIX", &from, "a").unwrap();
        assert_eq!(std::fs::read(home.join("b.txt")).unwrap(), b"b b b b b b b b");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn files_stay_in_their_folder() {
        let home = Path::new(r"C:\data\programs\clangd");
        assert_eq!(place(home, "clangd_23/bin/clangd.exe", Some("clangd_23")), Some(home.join("bin").join("clangd.exe")));
        assert_eq!(place(home, "../evil.exe", None), None);
        assert_eq!(place(home, "a/../../evil.exe", None), None);
        assert_eq!(place(home, "C:/evil.exe", None), None);
        assert_eq!(place(home, "a.txt:hidden", None), None);
        assert_eq!(place(home, "other/x", Some("clangd_23")), None);
    }

    #[test]
    fn the_old_copy_is_back_when_a_new_one_fails() {
        let folder = scratch("anew");
        let home = folder.join("programs").join("zls");
        let version = home.join("version.txt");
        let write = |text: &str| std::fs::write(&version, text).unwrap();
        // The first time there is no copy to put back.
        drop(Anew::make(&home).unwrap());
        assert!(!home.exists());
        let anew = Anew::make(&home).unwrap();
        write("1");
        anew.keep();
        let anew = Anew::make(&home).unwrap();
        assert!(home.exists() && !version.exists(), "it starts empty");
        write("half of 2");
        drop(anew);
        assert_eq!(std::fs::read_to_string(&version).unwrap(), "1");
        let anew = Anew::make(&home).unwrap();
        write("2");
        anew.keep();
        assert_eq!(std::fs::read_to_string(&version).unwrap(), "2");
        assert_eq!(std::fs::read_dir(folder.join("programs")).unwrap().count(), 1, "nothing left beside it");
        // Discord ended in the middle of one.
        let anew = Anew::make(&home).unwrap();
        write("half of 3");
        std::mem::forget(anew);
        std::fs::create_dir_all(folder.join("programs").join("other.gone")).unwrap();
        recover_all(&folder);
        assert_eq!(std::fs::read_to_string(&version).unwrap(), "2");
        assert_eq!(std::fs::read_dir(folder.join("programs")).unwrap().count(), 1);
        delete(&home).unwrap();
        assert!(!home.exists());
        delete(&home).unwrap();
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn what_went_wrong_is_said_plainly() {
        let url = "https://github.com/a/b/releases/download/1/c.zip";
        assert_eq!(answered(url, 404), "github.com no longer has it (HTTP 404)");
        assert_eq!(unreachable(url, TIMEOUT), "github.com took too long to answer");
        assert_eq!(said(&damaged()), "The download is damaged");
    }
}
