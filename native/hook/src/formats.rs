//! Parses PE32+, ELF64 and Mach-O 64 executables from their file bytes into
//! the layout they have once loaded: sections by offset from the image's
//! lowest loaded address (its RVA), and the function ranges its unwind data
//! or function-starts table describes.
//!
//! Nothing here touches the running process, so any build can be read on any
//! machine: the offline locator checks read every target's Phoenix from disk.

use std::collections::HashMap;

/// The instruction set of an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Aarch64,
}

/// The executable format of an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Pe,
    Elf,
    MachO,
}

/// One loaded section, by RVA.
#[derive(Clone, Debug)]
pub(crate) struct FileSection {
    pub(crate) name: String,
    pub(crate) rva: usize,
    pub(crate) len: usize,
    /// Where its bytes are in the file, or `None` for zero-filled memory.
    pub(crate) file: Option<usize>,
    pub(crate) read: bool,
    pub(crate) executable: bool,
    pub(crate) writable: bool,
}

/// Function ranges as the image records them.
#[derive(Clone, Debug)]
pub(crate) enum FunctionTable {
    /// A PE32+ x64 exception directory, read in place: its RVA and entry count.
    Pdata { rva: usize, count: usize },
    /// Sorted, non-overlapping `[begin, end)` RVA ranges.
    Ranges(Vec<(u32, u32)>),
}

#[derive(Clone, Debug)]
pub(crate) struct Layout {
    pub(crate) format: Format,
    pub(crate) arch: Arch,
    /// Bytes from RVA 0 to the end of the last section.
    pub(crate) size: usize,
    pub(crate) sections: Vec<FileSection>,
    pub(crate) functions: FunctionTable,
    /// Identifies the build: PE timestamp, checksum and size, or the first
    /// eight bytes of an ELF build ID or Mach-O UUID and the size.
    pub(crate) identity: (u32, u32, u32),
    /// Pointers the loader rebases: each site's RVA and the RVA it points at,
    /// so a copy at any address can be made to point within itself.
    pub(crate) relocations: Vec<(u32, u64)>,
}

fn get<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N], String> {
    at.checked_add(N)
        .and_then(|end| bytes.get(at..end))
        .map(|slice| slice.try_into().unwrap())
        .ok_or_else(|| format!("truncated image at {at:#x}"))
}

fn u16le(bytes: &[u8], at: usize) -> Result<u16, String> {
    get(bytes, at).map(u16::from_le_bytes)
}

fn u32le(bytes: &[u8], at: usize) -> Result<u32, String> {
    get(bytes, at).map(u32::from_le_bytes)
}

fn u64le(bytes: &[u8], at: usize) -> Result<u64, String> {
    get(bytes, at).map(u64::from_le_bytes)
}

fn u32be(bytes: &[u8], at: usize) -> Result<u32, String> {
    get(bytes, at).map(u32::from_be_bytes)
}

fn name(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Sorts ranges and trims each to end where the next begins.
fn normalize(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.retain(|&(begin, end)| end > begin);
    // Of ranges that begin together, keep the longest.
    ranges.sort_unstable_by_key(|&(begin, end)| (begin, std::cmp::Reverse(end)));
    ranges.dedup_by_key(|range| range.0);
    for index in 1..ranges.len() {
        let next = ranges[index].0;
        let previous = &mut ranges[index - 1];
        previous.1 = previous.1.min(next);
    }
    ranges
}

/// Parses any supported executable. `arch` picks a slice of a universal
/// Mach-O binary; other formats ignore it.
pub(crate) fn parse(bytes: &[u8], arch: Option<Arch>) -> Result<(Layout, usize), String> {
    match bytes.get(..4) {
        Some([b'M', b'Z', ..]) => pe(bytes).map(|layout| (layout, 0)),
        Some([0x7f, b'E', b'L', b'F']) => elf(bytes).map(|layout| (layout, 0)),
        Some([0xcf, 0xfa, 0xed, 0xfe]) => macho(bytes).map(|layout| (layout, 0)),
        Some([0xca, 0xfe, 0xba, 0xbe]) => {
            let count = u32be(bytes, 4)? as usize;
            let mut slices = Vec::new();
            for index in 0..count.min(16) {
                let entry = 8 + index * 20;
                let cpu = u32be(bytes, entry)?;
                let offset = u32be(bytes, entry + 8)? as usize;
                let len = u32be(bytes, entry + 12)? as usize;
                let slice = bytes
                    .get(offset..offset.checked_add(len).ok_or("bad fat slice")?)
                    .ok_or("truncated fat slice")?;
                slices.push((cpu, offset, slice));
            }
            let wanted = match arch {
                Some(Arch::X86_64) => Some(0x0100_0007),
                Some(Arch::Aarch64) => Some(0x0100_000c),
                None => None,
            };
            let (_, offset, slice) = slices
                .into_iter()
                .find(|&(cpu, ..)| wanted.is_none_or(|wanted| wanted == cpu))
                .ok_or("no slice for this architecture")?;
            macho(slice).map(|layout| (layout, offset))
        }
        _ => Err("not a PE, ELF or Mach-O image".into()),
    }
}

struct PeHeader {
    nt: usize,
    arch: Arch,
    count: usize,
    optional: usize,
    optional_size: usize,
}

fn pe_header(bytes: &[u8]) -> Result<PeHeader, String> {
    if !bytes.starts_with(b"MZ") {
        return Err("missing DOS header".into());
    }
    let nt = u32le(bytes, 0x3c)? as usize;
    if bytes.get(nt..nt + 4) != Some(b"PE\0\0") {
        return Err("missing NT header".into());
    }
    let arch = match u16le(bytes, nt + 4)? {
        0x8664 => Arch::X86_64,
        0xaa64 => Arch::Aarch64,
        machine => return Err(format!("unsupported PE machine {machine:#x}")),
    };
    let count = u16le(bytes, nt + 6)? as usize;
    let optional = nt + 0x18;
    let optional_size = u16le(bytes, nt + 0x14)? as usize;
    if u16le(bytes, optional)? != 0x20b {
        return Err("not a PE32+ image".into());
    }
    Ok(PeHeader { nt, arch, count, optional, optional_size })
}

/// A file with just an MZ header can be an update still being unpacked.
/// Check the file extent declared by the section and certificate tables
/// using only the headers. This is a truncation check, not authentication.
pub(crate) fn pe_file_extent(headers: &[u8]) -> Result<u64, String> {
    let PeHeader { count, optional, optional_size, .. } = pe_header(headers)?;
    let table = optional + optional_size;
    let mut end = (table + count * 40) as u64;
    let mut has_code = false;
    for index in 0..count {
        let entry = table + index * 40;
        let size = u64::from(u32le(headers, entry + 16)?);
        if size > 0 {
            let offset = u64::from(u32le(headers, entry + 20)?);
            end = end.max(offset + size);
            has_code |= u32le(headers, entry + 36)? & 0x2000_0000 != 0;
        }
    }
    if !has_code {
        return Err("image has no code on disk".into());
    }
    // The certificate directory is the only one expressed as a file offset.
    let certificate = optional + 0x70 + 4 * 8;
    if certificate + 8 <= table && u32le(headers, optional + 0x6c)? > 4 {
        let size = u64::from(u32le(headers, certificate + 4)?);
        if size > 0 {
            end = end.max(u64::from(u32le(headers, certificate)?) + size);
        }
    }
    Ok(end)
}

fn pe(bytes: &[u8]) -> Result<Layout, String> {
    let PeHeader { nt, arch, count, optional, optional_size } = pe_header(bytes)?;
    let size = u32le(bytes, optional + 0x38)? as usize;
    let directories = u32le(bytes, optional + 0x6c)? as usize;
    let (pdata_rva, pdata_len) = if directories > 3 && optional_size >= 0x70 + 4 * 8 {
        let entry = optional + 0x70 + 3 * 8;
        (u32le(bytes, entry)? as usize, u32le(bytes, entry + 4)? as usize)
    } else {
        (0, 0)
    };
    let table = optional + optional_size;
    let mut sections = Vec::new();
    for index in 0..count {
        let entry = table + index * 40;
        let flags = u32le(bytes, entry + 36)?;
        let virtual_len = u32le(bytes, entry + 8)? as usize;
        let raw_len = u32le(bytes, entry + 16)? as usize;
        let rva = u32le(bytes, entry + 12)? as usize;
        if rva.checked_add(virtual_len).is_none_or(|end| end > size) {
            return Err("a section lies outside the image".into());
        }
        sections.push(FileSection {
            name: name(&get::<8>(bytes, entry)?),
            rva,
            len: virtual_len,
            file: (raw_len > 0).then_some(u32le(bytes, entry + 20)? as usize),
            read: flags & 0x4000_0000 != 0,
            executable: flags & 0x2000_0000 != 0,
            writable: flags & 0x8000_0000 != 0,
        });
    }
    // Raw data shorter than the virtual size is zero-filled when loaded.
    let file_len = |section: &FileSection, index: usize| -> usize {
        let raw = u32le(bytes, table + index * 40 + 16).unwrap_or(0) as usize;
        raw.min(section.len)
    };
    let raw_lens: Vec<usize> = sections.iter().enumerate().map(|(i, s)| file_len(s, i)).collect();
    let reader = Reader { bytes, sections: &sections, file_lens: Some(&raw_lens) };
    let functions = match arch {
        Arch::X86_64 => FunctionTable::Pdata { rva: pdata_rva, count: pdata_len / 12 },
        Arch::Aarch64 => {
            let mut ranges = Vec::with_capacity(pdata_len / 8);
            for index in 0..pdata_len / 8 {
                let begin = reader.u32(pdata_rva + index * 8)?;
                let unwind = reader.u32(pdata_rva + index * 8 + 4)?;
                let len = if unwind & 3 != 0 {
                    ((unwind >> 2) & 0x7ff) * 4
                } else {
                    (reader.u32(unwind as usize)? & 0x3_ffff) * 4
                };
                ranges.push((begin, begin.saturating_add(len)));
            }
            FunctionTable::Ranges(normalize(ranges))
        }
    };
    let identity = (
        u32le(bytes, nt + 8)?,
        u32le(bytes, optional + 0x40)?,
        size as u32,
    );
    let preferred = u64le(bytes, optional + 0x18)?;
    let mut relocations = Vec::new();
    if directories > 5 && optional_size >= 0x70 + 6 * 8 {
        let entry = optional + 0x70 + 5 * 8;
        let (mut at, len) = (u32le(bytes, entry)? as usize, u32le(bytes, entry + 4)? as usize);
        let end = at + len;
        while at + 8 <= end {
            let page = reader.u32(at)? as usize;
            let block = reader.u32(at + 4)? as usize;
            if block < 8 {
                break;
            }
            let entries = reader.slice(at + 8, block - 8)?;
            for pair in entries.chunks_exact(2) {
                let entry = u16::from_le_bytes([pair[0], pair[1]]);
                // IMAGE_REL_BASED_DIR64.
                if entry >> 12 == 10 {
                    let site = page + (entry & 0xfff) as usize;
                    if let Ok(value) = reader.slice(site, 8).and_then(|b| u64le(b, 0)) {
                        relocations.push((site as u32, value.wrapping_sub(preferred)));
                    }
                }
            }
            at += block;
        }
    }
    let mut layout =
        Layout { format: Format::Pe, arch, size, sections, functions, identity, relocations };
    // Keep file lengths exact: copying reads `len` bytes, so cap it at the raw size.
    clamp_to_file(&mut layout, &raw_lens, bytes.len());
    // The loader maps the headers too, and `Image::find_import` reads them.
    let headers = (u32le(bytes, optional + 0x3c)? as usize).min(bytes.len()).min(size);
    layout.sections.insert(
        0,
        FileSection {
            name: String::new(),
            rva: 0,
            len: headers,
            file: Some(0),
            read: false,
            executable: false,
            writable: false,
        },
    );
    Ok(layout)
}

/// Sections whose raw data is shorter than their virtual size are split into
/// a file-backed part and a zero-filled part.
fn clamp_to_file(layout: &mut Layout, raw_lens: &[usize], file_size: usize) {
    let mut split = Vec::with_capacity(layout.sections.len());
    for (section, &raw) in layout.sections.iter().zip(raw_lens) {
        match section.file {
            Some(offset) if raw < section.len => {
                let raw = raw.min(file_size.saturating_sub(offset));
                split.push(FileSection { len: raw, ..section.clone() });
                split.push(FileSection {
                    rva: section.rva + raw,
                    len: section.len - raw,
                    file: None,
                    ..section.clone()
                });
            }
            _ => split.push(section.clone()),
        }
    }
    layout.sections = split;
}

/// Reads file bytes by RVA through a section table.
struct Reader<'a> {
    bytes: &'a [u8],
    sections: &'a [FileSection],
    file_lens: Option<&'a [usize]>,
}

impl Reader<'_> {
    fn slice(&self, rva: usize, len: usize) -> Result<&[u8], String> {
        for (index, section) in self.sections.iter().enumerate() {
            let Some(offset) = section.file else { continue };
            let file_len = self.file_lens.map_or(section.len, |lens| lens[index]);
            if rva >= section.rva && rva + len <= section.rva + file_len {
                let start = offset + (rva - section.rva);
                return self
                    .bytes
                    .get(start..start + len)
                    .ok_or_else(|| format!("RVA {rva:#x} is past the end of the file"));
            }
        }
        Err(format!("RVA {rva:#x} is not in a file-backed section"))
    }

    fn u32(&self, rva: usize) -> Result<u32, String> {
        u32le(self.slice(rva, 4)?, 0)
    }
}

const SHF_WRITE: u64 = 1;
const SHF_ALLOC: u64 = 2;
const SHF_EXECINSTR: u64 = 4;
const SHT_NOBITS: u32 = 8;

fn elf(bytes: &[u8]) -> Result<Layout, String> {
    if bytes.get(4) != Some(&2) || bytes.get(5) != Some(&1) {
        return Err("not a little-endian ELF64 image".into());
    }
    let arch = match u16le(bytes, 0x12)? {
        62 => Arch::X86_64,
        183 => Arch::Aarch64,
        machine => return Err(format!("unsupported ELF machine {machine}")),
    };
    let phoff = u64le(bytes, 0x20)? as usize;
    let shoff = u64le(bytes, 0x28)? as usize;
    let phsize = u16le(bytes, 0x36)? as usize;
    let phnum = u16le(bytes, 0x38)? as usize;
    let shsize = u16le(bytes, 0x3a)? as usize;
    let shnum = u16le(bytes, 0x3c)? as usize;
    let shstrndx = u16le(bytes, 0x3e)? as usize;
    let mut low = u64::MAX;
    for index in 0..phnum {
        let entry = phoff + index * phsize;
        if u32le(bytes, entry)? == 1 {
            low = low.min(u64le(bytes, entry + 0x10)?);
        }
    }
    if low == u64::MAX {
        return Err("no loadable segments".into());
    }
    let base = low & !0xfff;
    if shoff == 0 || shnum == 0 {
        return Err("the ELF image has no section headers".into());
    }
    let strings = shoff + shstrndx * shsize;
    let strings_offset = u64le(bytes, strings + 0x18)? as usize;
    let mut sections = Vec::new();
    let mut build_id = None;
    for index in 0..shnum {
        let entry = shoff + index * shsize;
        let flags = u64le(bytes, entry + 8)?;
        let address = u64le(bytes, entry + 0x10)?;
        let len = u64le(bytes, entry + 0x20)? as usize;
        if flags & SHF_ALLOC == 0 || len == 0 || address < base {
            continue;
        }
        let kind = u32le(bytes, entry + 4)?;
        let offset = u64le(bytes, entry + 0x18)? as usize;
        let name_at = strings_offset + u32le(bytes, entry)? as usize;
        let section_name = name(bytes.get(name_at..).unwrap_or_default());
        if section_name == ".note.gnu.build-id" {
            // namesz, descsz, type, "GNU\0", then the ID.
            build_id = bytes.get(offset + 16..offset + 24).map(<[u8]>::to_vec);
        }
        // Thread-local templates overlap the sections after them in memory.
        if flags & 0x400 != 0 && kind == SHT_NOBITS {
            continue;
        }
        sections.push(FileSection {
            name: section_name,
            rva: (address - base) as usize,
            len,
            file: (kind != SHT_NOBITS).then_some(offset),
            read: true,
            executable: flags & SHF_EXECINSTR != 0,
            writable: flags & SHF_WRITE != 0,
        });
    }
    sections.sort_by_key(|section| section.rva);
    let size = sections
        .iter()
        .map(|section| section.rva + section.len)
        .max()
        .unwrap_or(0);
    let reader = Reader { bytes, sections: &sections, file_lens: None };
    let functions = sections
        .iter()
        .find(|section| section.name == ".eh_frame_hdr")
        .map(|header| eh_frame_ranges(&reader, header.rva, base))
        .transpose()?
        .unwrap_or_default();
    let mut relocations = Vec::new();
    let relative = if arch == Arch::X86_64 { 8 } else { 1027 };
    for index in 0..shnum {
        let entry = shoff + index * shsize;
        let kind = u32le(bytes, entry + 4)?;
        let offset = u64le(bytes, entry + 0x18)? as usize;
        let len = u64le(bytes, entry + 0x20)? as usize;
        if !matches!(kind, 4 | 19) {
            continue;
        }
        let table = bytes.get(offset..offset + len).ok_or_else(|| {
            format!("relocation section {index} ({offset:#x}+{len:#x}) is past the file's end")
        })?;
        match kind {
            // SHT_RELA: offset, info, addend.
            4 => {
                for rela in table.chunks_exact(24) {
                    let info = u64le(rela, 8)?;
                    if info as u32 == relative {
                        let site = u64le(rela, 0)?.wrapping_sub(base);
                        let target = u64le(rela, 16)?.wrapping_sub(base);
                        relocations.push((site as u32, target));
                    }
                }
            }
            // SHT_RELR: an address, then bitmaps of the words after it.
            19 => {
                let mut next = 0u64;
                for word in table.chunks_exact(8) {
                    let word = u64le(word, 0)?;
                    if word & 1 == 0 {
                        relocations.push((word.wrapping_sub(base) as u32, u64::MAX));
                        next = word + 8;
                    } else {
                        for bit in 1..64 {
                            if word >> bit & 1 != 0 {
                                let site = next + (bit - 1) * 8;
                                relocations.push((site.wrapping_sub(base) as u32, u64::MAX));
                            }
                        }
                        next += 63 * 8;
                    }
                }
            }
            _ => {}
        }
    }
    // RELR sites hold their own addend: read it now.
    for relocation in &mut relocations {
        if relocation.1 == u64::MAX {
            relocation.1 = reader
                .slice(relocation.0 as usize, 8)
                .and_then(|b| u64le(b, 0))
                .map_or(0, |value| value.wrapping_sub(base));
        }
    }
    let id = build_id.unwrap_or_default();
    let word = |at: usize| id.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
    Ok(Layout {
        format: Format::Elf,
        arch,
        size,
        sections,
        functions: FunctionTable::Ranges(normalize(functions)),
        identity: (word(0), word(4), size as u32),
        relocations,
    })
}

/// A DWARF exception-header pointer encoding.
fn read_encoded(
    reader: &Reader,
    rva: usize,
    encoding: u8,
    base: u64,
    data: usize,
) -> Result<(u64, usize), String> {
    if encoding == 0xff {
        return Ok((0, 0));
    }
    let (value, len): (i64, usize) = match encoding & 0x0f {
        0x00 | 0x04 => (u64le(reader.slice(rva, 8)?, 0)? as i64, 8),
        0x02 => (u16le(reader.slice(rva, 2)?, 0)? as i64, 2),
        0x03 => (reader.u32(rva)? as i64, 4),
        0x0a => (u16le(reader.slice(rva, 2)?, 0)? as i16 as i64, 2),
        0x0b => (reader.u32(rva)? as i32 as i64, 4),
        0x0c => (u64le(reader.slice(rva, 8)?, 0)? as i64, 8),
        0x01 | 0x09 => {
            let (value, len) = leb128(reader, rva, encoding & 0x0f == 0x09)?;
            (value, len)
        }
        other => return Err(format!("unsupported pointer encoding {other:#x}")),
    };
    let relative = match encoding & 0x70 {
        0x00 => 0,
        0x10 => base as i64 + rva as i64,
        0x30 => base as i64 + data as i64,
        other => return Err(format!("unsupported pointer application {other:#x}")),
    };
    Ok((value.wrapping_add(relative) as u64, len))
}

fn leb128(reader: &Reader, rva: usize, signed: bool) -> Result<(i64, usize), String> {
    let mut value = 0i64;
    let mut shift = 0;
    let mut len = 0;
    loop {
        let byte = reader.slice(rva + len, 1)?[0];
        len += 1;
        if shift < 64 {
            value |= ((byte & 0x7f) as i64) << shift;
        }
        shift += 7;
        if byte & 0x80 == 0 {
            if signed && shift < 64 && byte & 0x40 != 0 {
                value |= -1i64 << shift;
            }
            return Ok((value, len));
        }
        if len > 10 {
            return Err("overlong LEB128".into());
        }
    }
}

/// Function ranges from `.eh_frame_hdr`'s search table and each FDE's range.
fn eh_frame_ranges(reader: &Reader, header: usize, base: u64) -> Result<Vec<(u32, u32)>, String> {
    let head = reader.slice(header, 4)?;
    let (frame_encoding, count_encoding, table_encoding) = (head[1], head[2], head[3]);
    let mut at = header + 4;
    let (_, len) = read_encoded(reader, at, frame_encoding, base, header)?;
    at += len;
    let (count, len) = read_encoded(reader, at, count_encoding, base, header)?;
    at += len;
    let mut ranges = Vec::with_capacity(count as usize);
    // The R augmentation of each CIE: how its FDEs encode addresses.
    let mut cies: HashMap<usize, u8> = HashMap::new();
    for _ in 0..count {
        let (begin, len) = read_encoded(reader, at, table_encoding, base, header)?;
        at += len;
        let (fde, len) = read_encoded(reader, at, table_encoding, base, header)?;
        at += len;
        let fde = fde.wrapping_sub(base) as usize;
        let length = reader.u32(fde)?;
        if length == 0xffff_ffff {
            continue;
        }
        let pointer_at = fde + 4;
        let cie = pointer_at.wrapping_sub(reader.u32(pointer_at)? as usize);
        let encoding = match cies.get(&cie) {
            Some(&encoding) => encoding,
            None => {
                let encoding = cie_address_encoding(reader, cie, base)?;
                cies.insert(cie, encoding);
                encoding
            }
        };
        let (_, begin_len) = read_encoded(reader, fde + 8, encoding, base, header)?;
        let (range, _) = read_encoded(reader, fde + 8 + begin_len, encoding & 0x0f, base, header)?;
        let begin = begin.wrapping_sub(base);
        if let (Ok(begin), Ok(end)) = (u32::try_from(begin), u32::try_from(begin + range)) {
            ranges.push((begin, end));
        }
    }
    Ok(ranges)
}

/// The FDE address encoding a CIE declares with its `R` augmentation.
fn cie_address_encoding(reader: &Reader, cie: usize, base: u64) -> Result<u8, String> {
    let version = reader.slice(cie + 8, 1)?[0];
    let mut at = cie + 9;
    let mut augmentation = Vec::new();
    loop {
        let byte = reader.slice(at, 1)?[0];
        at += 1;
        if byte == 0 {
            break;
        }
        augmentation.push(byte);
    }
    if augmentation.windows(2).any(|pair| pair == b"eh") {
        at += 8;
    }
    at += leb128(reader, at, false)?.1;
    at += leb128(reader, at, true)?.1;
    at += if version == 1 { 1 } else { leb128(reader, at, false)?.1 };
    if augmentation.first() != Some(&b'z') {
        return Ok(0);
    }
    at += leb128(reader, at, false)?.1;
    for &letter in &augmentation[1..] {
        match letter {
            b'R' => return Ok(reader.slice(at, 1)?[0]),
            b'L' => at += 1,
            b'P' => {
                let encoding = reader.slice(at, 1)?[0];
                at += 1;
                at += read_encoded(reader, at, encoding & 0x0f, base, 0)?.1;
            }
            _ => {}
        }
    }
    Ok(0)
}

const LC_SEGMENT_64: u32 = 0x19;
const LC_UUID: u32 = 0x1b;
const LC_FUNCTION_STARTS: u32 = 0x26;
const LC_DYLD_CHAINED_FIXUPS: u32 = 0x8000_0034;

fn macho(bytes: &[u8]) -> Result<Layout, String> {
    let arch = match u32le(bytes, 4)? {
        0x0100_0007 => Arch::X86_64,
        0x0100_000c => Arch::Aarch64,
        cpu => return Err(format!("unsupported Mach-O CPU {cpu:#x}")),
    };
    let commands = u32le(bytes, 16)? as usize;
    let mut at = 32;
    let mut text = None;
    let mut sections = Vec::new();
    let mut starts = None;
    let mut uuid = [0u8; 16];
    let mut text_end = 0;
    let mut fixups = None;
    // Each segment's VM address and file offset, for walking fixup chains.
    let mut segments: Vec<(u64, u64, u64)> = Vec::new();
    for _ in 0..commands {
        let command = u32le(bytes, at)?;
        let size = u32le(bytes, at + 4)? as usize;
        match command {
            LC_SEGMENT_64 => {
                let segment = name(&get::<16>(bytes, at + 8)?);
                let vmaddr = u64le(bytes, at + 24)?;
                let protection = u32le(bytes, at + 60)?;
                segments.push((vmaddr, u64le(bytes, at + 32)?, u64le(bytes, at + 40)?));
                if segment == "__TEXT" {
                    text = Some(vmaddr);
                }
                let count = u32le(bytes, at + 64)? as usize;
                for index in 0..count {
                    let entry = at + 72 + index * 80;
                    let flags = u32le(bytes, entry + 64)?;
                    let kind = flags & 0xff;
                    let zero_fill = matches!(kind, 0x01 | 0x0c | 0x12);
                    let section_name = name(&get::<16>(bytes, entry)?);
                    let address = u64le(bytes, entry + 32)?;
                    let len = u64le(bytes, entry + 40)? as usize;
                    let instructions = flags & 0x8000_0400 != 0;
                    if segment == "__TEXT" && section_name == "__text" {
                        text_end = address + len as u64;
                    }
                    sections.push((
                        address,
                        FileSection {
                            name: format!("{segment},{section_name}"),
                            rva: 0,
                            len,
                            file: (!zero_fill).then_some(u32le(bytes, entry + 48)? as usize),
                            read: protection & 1 != 0,
                            executable: protection & 4 != 0 && instructions,
                            // __DATA_CONST is read-only once bound.
                            writable: protection & 2 != 0 && segment != "__DATA_CONST",
                        },
                    ));
                }
            }
            LC_UUID => uuid = get::<16>(bytes, at + 8)?,
            LC_FUNCTION_STARTS => {
                starts = Some((u32le(bytes, at + 8)? as usize, u32le(bytes, at + 12)? as usize));
            }
            LC_DYLD_CHAINED_FIXUPS => {
                fixups = Some((u32le(bytes, at + 8)? as usize, u32le(bytes, at + 12)? as usize));
            }
            _ => {}
        }
        at += size.max(8);
    }
    let text = text.ok_or("no __TEXT segment")?;
    let sections: Vec<FileSection> = sections
        .into_iter()
        .filter(|(address, section)| *address >= text && section.len > 0)
        .map(|(address, section)| FileSection { rva: (address - text) as usize, ..section })
        .collect();
    let size = sections
        .iter()
        .map(|section| section.rva + section.len)
        .max()
        .unwrap_or(0);
    let mut functions = Vec::new();
    if let Some((offset, len)) = starts {
        let data = bytes.get(offset..offset + len).ok_or("truncated function starts")?;
        let mut address = text;
        let mut index = 0;
        let mut begins = Vec::new();
        while index < data.len() {
            let mut delta = 0u64;
            let mut shift = 0;
            loop {
                let byte = data[index];
                index += 1;
                delta |= u64::from(byte & 0x7f) << shift;
                shift += 7;
                if byte & 0x80 == 0 || index >= data.len() {
                    break;
                }
            }
            if delta == 0 {
                break;
            }
            address += delta;
            begins.push(address);
        }
        for (index, &begin) in begins.iter().enumerate() {
            let end = begins.get(index + 1).copied().unwrap_or(text_end.max(begin));
            functions.push(((begin - text) as u32, (end - text) as u32));
        }
    }
    let relocations = match fixups {
        Some((offset, len)) => chained_rebases(bytes, offset, len, text, &segments)?,
        None => Vec::new(),
    };
    let word = |at: usize| u32::from_le_bytes(uuid[at..at + 4].try_into().unwrap());
    Ok(Layout {
        format: Format::MachO,
        arch,
        size,
        sections,
        functions: FunctionTable::Ranges(normalize(functions)),
        identity: (word(0), word(4), size as u32),
        relocations,
    })
}

/// The rebases in `LC_DYLD_CHAINED_FIXUPS` for the 64-bit pointer formats.
/// Binds (pointers to other images) are left as they are.
fn chained_rebases(
    bytes: &[u8],
    offset: usize,
    len: usize,
    text: u64,
    segments: &[(u64, u64, u64)],
) -> Result<Vec<(u32, u64)>, String> {
    let data = bytes.get(offset..offset + len).ok_or("truncated chained fixups")?;
    let starts = u32le(data, 4)? as usize;
    let count = u32le(data, starts)? as usize;
    let mut found = Vec::new();
    for segment in 0..count {
        let info = u32le(data, starts + 4 + segment * 4)? as usize;
        if info == 0 {
            continue;
        }
        let info = starts + info;
        let page_size = u16le(data, info + 4)? as u64;
        let format = u16le(data, info + 6)?;
        let segment_offset = u64le(data, info + 8)?;
        let pages = u16le(data, info + 20)? as u64;
        // DYLD_CHAINED_PTR_64 holds VM addresses, _64_OFFSET offsets from __TEXT.
        let absolute = match format {
            2 => true,
            6 => false,
            other => return Err(format!("unsupported chained pointer format {other}")),
        };
        let file_of = |vm_offset: u64| {
            let address = text + vm_offset;
            segments
                .iter()
                .find(|&&(start, size, _)| address >= start && address < start + size)
                .map(|&(start, _, file)| (file + (address - start)) as usize)
        };
        for page in 0..pages {
            let start = u16le(data, info + 22 + page as usize * 2)?;
            if start == 0xffff {
                continue;
            }
            let mut at = segment_offset + page * page_size + start as u64;
            loop {
                let Some(file) = file_of(at) else { break };
                let value = u64le(bytes, file)?;
                let bind = value >> 63 != 0;
                if !bind {
                    let target = value & 0xf_ffff_ffff;
                    let target = if absolute { target.wrapping_sub(text) } else { target };
                    found.push((at as u32, target));
                }
                let next = (value >> 51) & 0xfff;
                if next == 0 {
                    break;
                }
                at += next * 4;
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_overlapping_ranges() {
        assert_eq!(
            normalize(vec![(10, 30), (0, 12), (20, 25), (40, 40), (10, 11)]),
            vec![(0, 10), (10, 20), (20, 25)]
        );
    }

    #[test]
    fn rejects_unknown_formats() {
        assert!(parse(b"hello world", None).is_err());
    }
}
