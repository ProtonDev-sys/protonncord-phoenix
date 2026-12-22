//! The mapped PE32+ image of a loaded module.
//!
//! Sections are recorded as address ranges, and every read borrows from the
//! `Image`, so no long-lived reference covers memory that [`Image::patch`]
//! later changes. Searches only read code and read-only data, which nothing
//! but [`Image::patch`] writes.

use crate::answers::{Answers, Kind};
use crate::formats::{self, Arch, Format, FunctionTable};
use crate::pattern::{Parsed, Pattern};
use memchr::memmem;
use std::{
    collections::HashMap,
    path::Path,
    slice,
    sync::{
        PoisonError, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use windows_sys::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, GetModuleHandleW, LoadLibraryExW},
    Memory::{PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect},
    Threading::GetCurrentProcess,
};

const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;
const IMPORT_DIRECTORY: usize = 1;
const EXCEPTION_DIRECTORY: usize = 3;
/// Offsets in the PE32+ optional header.
const OPTIONAL_SIZE_OF_IMAGE: usize = 0x38;
const OPTIONAL_CHECKSUM: usize = 0x40;
const OPTIONAL_DIRECTORY_COUNT: usize = 0x6c;
const OPTIONAL_DIRECTORIES: usize = 0x70;

/// Whether `Image` search operations may spawn worker threads. Disabled only
/// when called under the Windows loader lock (`DllMain`).
static PARALLEL_ENABLED: AtomicBool = AtomicBool::new(true);

/// Enables or disables multithreaded image scanning.
pub fn set_parallel(enabled: bool) {
    PARALLEL_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Whether multithreaded image work is currently enabled.
pub fn parallel_enabled() -> bool {
    PARALLEL_ENABLED.load(Ordering::Relaxed)
}

fn worker_count() -> usize {
    if !PARALLEL_ENABLED.load(Ordering::Relaxed) {
        return 1;
    }
    std::thread::available_parallelism()
        .map(|n| n.get().min(16))
        .unwrap_or(1)
}

/// Whether a read-only non-executable section holds program constants and
/// string literals rather than unwind, relocation or resource metadata.
fn is_data_searchable(name: &str, executable: bool, writable: bool) -> bool {
    if executable || writable {
        return false;
    }
    !matches!(
        name,
        ".pdata"
            | ".xdata"
            | ".reloc"
            | ".rsrc"
            | ".eh_fram"
            | ".eh_frame"
            | ".eh_frame_hdr"
            | ".gcc_except_table"
            | ".didat"
            | "__TEXT,__unwind_info"
            | "__TEXT,__eh_frame"
    ) && !name.starts_with(".rela.")
        && !name.starts_with(".relr.")
        && !name.starts_with(".debug")
}

/// One mapped, readable section of the image.
#[derive(Clone, Copy)]
pub struct Section {
    pub address: usize,
    pub len: usize,
    pub executable: bool,
    pub writable: bool,
    pub data_searchable: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RuntimeFunction {
    begin: u32,
    end: u32,
    unwind: u32,
}

/// A loaded module or an owned offline copy. Addresses into an offline
/// copy are valid only while the Image is alive.
pub struct Image {
    // Offline sections point into this allocation. Moving the Vec keeps
    // the allocation stable. Live modules are owned by the OS loader.
    _offline: Option<Vec<u8>>,
    base: usize,
    /// The linker timestamp, checksum and image size, which identify a build.
    build: (u32, u32, u32),
    sections: Vec<Section>,
    arch: Arch,
    format: Format,
    /// Sorted, non-overlapping function ranges.
    functions: Functions,
    /// Built by [`Image::index_calls`] / [`Image::index_search`] for a search
    /// that queries calls, LEAs, pointers, patterns and data strings.
    search: RwLock<Option<SearchIndex>>,
    /// What searches answered, once [`Image::remember`] asks for it.
    answers: RwLock<Option<Answers>>,
    /// How many searches went over the image itself.
    searches: AtomicUsize,
}

enum Functions {
    /// A PE32+ x64 exception directory, mapped: its address and entry count.
    Pdata(usize, usize),
    /// `[begin, end)` RVAs.
    Ranges(Vec<(u32, u32)>),
}

/// `(target_rva, site_rva)` entries grouped by the 4 KiB page of `target_rva`.
struct PageIndex {
    /// `entries[starts[page]..starts[page + 1]]` target `page`.
    starts: Vec<u32>,
    entries: Vec<(u32, u32)>,
}

impl PageIndex {
    fn build(pages: usize, shards: Vec<Vec<(u32, u32)>>) -> Self {
        let mut starts = vec![0u32; pages + 1];
        for shard in &shards {
            for &(target_rva, _) in shard {
                let page = (target_rva as usize) >> 12;
                if page < pages {
                    starts[page + 1] += 1;
                }
            }
        }
        for page in 0..pages {
            starts[page + 1] += starts[page];
        }
        let mut next = starts.clone();
        let mut entries = vec![(0u32, 0u32); starts[pages] as usize];
        for shard in shards {
            for (target_rva, site_rva) in shard {
                let page = (target_rva as usize) >> 12;
                if page < pages {
                    let slot = next[page] as usize;
                    entries[slot] = (target_rva, site_rva);
                    next[page] += 1;
                }
            }
        }
        Self { starts, entries }
    }

    fn lookup(&self, base: usize, target: usize, out: &mut Vec<(usize, usize)>) {
        let Some(rva) = target.checked_sub(base) else {
            return;
        };
        let page = rva >> 12;
        if page + 1 >= self.starts.len() {
            return;
        }
        let target_rva = rva as u32;
        let bucket = &self.entries[self.starts[page] as usize..self.starts[page + 1] as usize];
        for &(entry_target, site_rva) in bucket {
            if entry_target == target_rva {
                out.push((target, base + site_rva as usize));
            }
        }
    }

    fn lookup_sites(&self, base: usize, target: usize, out: &mut Vec<usize>) {
        let Some(rva) = target.checked_sub(base) else {
            return;
        };
        let page = rva >> 12;
        if page + 1 >= self.starts.len() {
            return;
        }
        let target_rva = rva as u32;
        let bucket = &self.entries[self.starts[page] as usize..self.starts[page + 1] as usize];
        for &(entry_target, site_rva) in bucket {
            if entry_target == target_rva {
                out.push(base + site_rva as usize);
            }
        }
    }
}

/// Pre-built indexes for a single-pass search of an [`Image`].
struct SearchIndex {
    calls: PageIndex,
    leas: PageIndex,
    pointers: PageIndex,
    patterns: HashMap<&'static str, Vec<usize>>,
    strings: HashMap<Vec<u8>, Vec<usize>>,
}

/// Keeps the search index of an [`Image`] until dropped.
pub struct IndexedCalls<'a>(&'a Image);

impl Drop for IndexedCalls<'_> {
    fn drop(&mut self) {
        *self.0.search.write().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

fn field<T: Copy>(bytes: &[u8], at: usize) -> Result<T, String> {
    at.checked_add(size_of::<T>())
        .and_then(|end| bytes.get(at..end))
        // SAFETY: the range is in bounds and T is a plain integer.
        .map(|bytes| unsafe { bytes.as_ptr().cast::<T>().read_unaligned() })
        .ok_or_else(|| "truncated PE header".to_owned())
}

impl Image {
    /// Reads the executable at `path` into memory laid out as the loader
    /// would map it, without running or relocating any of it, for searching
    /// a build of any platform offline. Dropping the image frees its copy.
    /// `arch` picks a slice of a universal Mach-O binary.
    pub fn open(path: &Path, arch: Option<Arch>) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let (layout, slice) = formats::parse(&bytes, arch)?;
        let bytes = &bytes[slice..];
        let mut memory = vec![0u8; layout.size.max(1)];
        let mut sections = Vec::new();
        for section in &layout.sections {
            if let Some(offset) = section.file {
                let available = bytes.len().saturating_sub(offset).min(section.len);
                memory[section.rva..section.rva + available]
                    .copy_from_slice(&bytes[offset..offset + available]);
            }
        }
        let base = memory.as_ptr() as usize;
        for &(site, target) in &layout.relocations {
            if let Some(word) = memory.get_mut(site as usize..site as usize + 8) {
                word.copy_from_slice(&(base as u64).wrapping_add(target).to_le_bytes());
            }
        }
        for section in layout.sections.iter().filter(|section| section.read) {
            sections.push(Section {
                address: base + section.rva,
                len: section.len,
                executable: section.executable,
                writable: section.writable,
                data_searchable: is_data_searchable(&section.name, section.executable, section.writable),
            });
        }
        let functions = match layout.functions {
            FunctionTable::Pdata { rva, count } => Functions::Pdata(base + rva, count),
            FunctionTable::Ranges(ranges) => Functions::Ranges(ranges),
        };
        Ok(Self {
            _offline: Some(memory),
            base,
            build: layout.identity,
            arch: layout.arch,
            format: layout.format,
            sections,
            functions,
            search: RwLock::new(None),
            answers: RwLock::new(None),
            searches: AtomicUsize::new(0),
        })
    }

    /// The process's executable.
    #[cfg(windows)]
    pub fn main_module() -> Result<Self, String> {
        // SAFETY: a null name returns the executable's base, which stays
        // mapped for the life of the process.
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        if base == 0 {
            return Err("the executable module is not mapped".into());
        }
        // SAFETY: the loader mapped a valid image at this base.
        unsafe { Self::at(base) }
    }

    /// The executable at `path`, mapped as the loader maps one but never
    /// run, for looking at a build other than this process's. It stays
    /// mapped for the rest of the process.
    #[cfg(windows)]
    pub fn map(path: &Path) -> Result<Self, String> {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the path ends with a zero. With this flag nothing of the
        // module is run and nothing it imports is loaded.
        let base = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE_DLL_REFERENCES) } as usize;
        if base == 0 {
            return Err(format!("cannot map {}: {}", path.display(), std::io::Error::last_os_error()));
        }
        // SAFETY: the loader mapped the image there, and nothing unloads it.
        unsafe { Self::at(base) }
    }

    /// # Safety
    /// `base` must be the base of a loaded PE32+ module that stays mapped for
    /// the rest of the process.
    pub unsafe fn at(base: usize) -> Result<Self, String> {
        // SAFETY: a loaded image maps at least its first page of headers.
        let headers = unsafe { slice::from_raw_parts(base as *const u8, 0x1000) };
        if headers.get(..2) != Some(b"MZ") {
            return Err("missing DOS header".into());
        }
        let nt = field::<u32>(headers, 0x3c)? as usize;
        if headers.get(nt..nt + 4) != Some(b"PE\0\0") {
            return Err("missing NT header".into());
        }
        let optional = nt + 0x18;
        let optional_size = field::<u16>(headers, nt + 0x14)? as usize;
        if field::<u16>(headers, optional)? != 0x20b || optional_size < OPTIONAL_DIRECTORIES {
            return Err("not a PE32+ image".into());
        }
        if field::<u16>(headers, nt + 4)? != 0x8664 {
            return Err("only x64 images can be read in place".into());
        }
        let image_size = field::<u32>(headers, optional + OPTIONAL_SIZE_OF_IMAGE)? as usize;
        let directories = field::<u32>(headers, optional + OPTIONAL_DIRECTORY_COUNT)? as usize;
        let pdata = if directories > EXCEPTION_DIRECTORY
            && optional_size >= OPTIONAL_DIRECTORIES + (EXCEPTION_DIRECTORY + 1) * 8
        {
            let entry = optional + OPTIONAL_DIRECTORIES + EXCEPTION_DIRECTORY * 8;
            (
                field::<u32>(headers, entry)? as usize,
                field::<u32>(headers, entry + 4)? as usize,
            )
        } else {
            (0, 0)
        };
        let table = optional + optional_size;
        let count = field::<u16>(headers, nt + 6)? as usize;
        let sections = (0..count)
            .map(|index| {
                let entry = table + index * 40;
                let raw_name = headers
                    .get(entry..entry + 8)
                    .ok_or_else(|| "truncated PE header".to_owned())?;
                let name_len = raw_name.iter().position(|&b| b == 0).unwrap_or(raw_name.len());
                let name = std::str::from_utf8(&raw_name[..name_len]).unwrap_or("");
                let rva = field::<u32>(headers, entry + 12)? as usize;
                let len = field::<u32>(headers, entry + 8)? as usize;
                let flags = field::<u32>(headers, entry + 36)?;
                if rva.checked_add(len).is_none_or(|end| end > image_size) {
                    return Err("a section lies outside the image".to_owned());
                }
                let executable = flags & IMAGE_SCN_MEM_EXECUTE != 0;
                let writable = flags & IMAGE_SCN_MEM_WRITE != 0;
                Ok(Section {
                    address: base + rva,
                    len,
                    executable,
                    writable,
                    data_searchable: is_data_searchable(name, executable, writable),
                })
                .map(|section| (flags & IMAGE_SCN_MEM_READ != 0).then_some(section))
            })
            .filter_map(Result::transpose)
            .collect::<Result<Vec<_>, String>>()?;
        let build = (
            field::<u32>(headers, nt + 8)?,
            field::<u32>(headers, optional + OPTIONAL_CHECKSUM)?,
            image_size as u32,
        );
        let mut image = Self {
            _offline: None,
            base,
            build,
            arch: Arch::X86_64,
            format: Format::Pe,
            sections,
            functions: Functions::Pdata(0, 0),
            search: RwLock::new(None),
            answers: RwLock::new(None),
            searches: AtomicUsize::new(0),
        };
        let entries = base + pdata.0;
        let count = pdata.1 / size_of::<RuntimeFunction>();
        if count > 0
            && (!entries.is_multiple_of(align_of::<RuntimeFunction>())
                || image
                    .read(entries, count * size_of::<RuntimeFunction>())
                    .is_none())
        {
            return Err("the exception directory is malformed".into());
        }
        image.functions = Functions::Pdata(entries, count);
        Ok(image)
    }

    pub fn arch(&self) -> Arch {
        self.arch
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn base(&self) -> usize {
        self.base
    }

    /// Identifies the build: the PE timestamp, checksum and image size, or
    /// the start of an ELF build ID or Mach-O UUID and the image size.
    pub fn build(&self) -> (u32, u32, u32) {
        self.build
    }

    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    fn section(&self, address: usize) -> Option<&Section> {
        self.sections
            .iter()
            .find(|section| address.wrapping_sub(section.address) < section.len)
    }

    fn bytes(&self, section: &Section) -> &[u8] {
        // SAFETY: the loader or self._offline keeps each section mapped
        // for at least the lifetime of this borrow.
        unsafe { slice::from_raw_parts(section.address as *const u8, section.len) }
    }

    fn runtime_functions(&self) -> &[RuntimeFunction] {
        match self.functions {
            // SAFETY: `at` and `open` checked that the directory is aligned
            // and mapped.
            Functions::Pdata(entries, count) if count > 0 => unsafe {
                slice::from_raw_parts(entries as *const RuntimeFunction, count)
            },
            _ => &[],
        }
    }

    /// `len` mapped bytes at `address`, within a single section.
    pub fn read(&self, address: usize, len: usize) -> Option<&[u8]> {
        let section = self.section(address)?;
        let start = address - section.address;
        self.bytes(section).get(start..start.checked_add(len)?)
    }

    pub fn read_u32(&self, address: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.read(address, 4)?.try_into().ok()?))
    }

    pub fn read_usize(&self, address: usize) -> Option<usize> {
        Some(usize::from_le_bytes(
            self.read(address, 8)?.try_into().ok()?,
        ))
    }

    /// The target of the rel32 displacement at `address`, relative to the
    /// end of that displacement.
    pub fn rel32(&self, address: usize) -> Option<usize> {
        let delta = self.read_u32(address)? as i32;
        address.checked_add(4)?.checked_add_signed(delta as isize)
    }

    /// Where the direct call at `site` goes: `E8 rel32` on x64, `BL` on arm64.
    pub fn call_target(&self, site: usize) -> Option<usize> {
        match self.arch {
            Arch::X86_64 => (self.read(site, 1)? == [0xe8]).then(|| self.rel32(site + 1))?,
            Arch::Aarch64 => {
                let word = self.read_u32(site)?;
                (word & 0xfc00_0000 == 0x9400_0000)
                    .then(|| site.checked_add_signed(((word as i32) << 6 >> 6) as isize * 4))?
            }
        }
    }

    pub fn is_code(&self, address: usize) -> bool {
        self.section(address)
            .is_some_and(|section| section.executable)
    }

    /// The start and end of the unwind range containing `address`.
    pub fn function(&self, address: usize) -> Option<(usize, usize)> {
        let rva = u32::try_from(address.checked_sub(self.base)?).ok()?;
        let (begin, end) = match &self.functions {
            Functions::Pdata(..) => {
                let functions = self.runtime_functions();
                let function =
                    functions.get(functions.partition_point(|function| function.end <= rva))?;
                (function.begin, function.end)
            }
            Functions::Ranges(ranges) => *ranges.get(ranges.partition_point(|range| range.1 <= rva))?,
        };
        (begin <= rva).then(|| (self.base + begin as usize, self.base + end as usize))
    }

    /// Where the unwind data of the function starting at `address` is, in
    /// an image with a PE32+ x64 exception directory.
    pub fn unwind(&self, address: usize) -> Option<usize> {
        let rva = u32::try_from(address.checked_sub(self.base)?).ok()?;
        let functions = self.runtime_functions();
        let function = functions.get(functions.partition_point(|function| function.end <= rva))?;
        // An odd value points at another entry, not at unwind data.
        (function.begin == rva && function.unwind & 1 == 0).then(|| self.base + function.unwind as usize)
    }

    /// The code of the function starting at `address`.
    pub fn function_code(&self, address: usize) -> Option<&[u8]> {
        let (start, end) = self.function(address)?;
        (start == address).then(|| self.read(start, end.checked_sub(start)?))?
    }

    fn code_sections(&self) -> impl Iterator<Item = &Section> {
        self.sections.iter().filter(|section| section.executable)
    }

    fn data_sections(&self) -> impl Iterator<Item = &Section> {
        self.sections.iter().filter(|section| section.data_searchable)
    }

    /// Answers searches from `known` where the image still shows what was
    /// searched for, and keeps the answer of every search from here on.
    pub fn remember(&self, known: Answers) {
        *self.answers.write().unwrap_or_else(PoisonError::into_inner) = Some(known);
    }

    /// Answers every search from the image again, keeping nothing.
    pub fn forget(&self) {
        *self.answers.write().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// What searches have answered since [`Image::remember`].
    pub fn answers(&self) -> Answers {
        self.answers.read().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default()
    }

    /// Whether searches are answered from an index now.
    pub fn is_indexed(&self) -> bool {
        self.search.read().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// How many searches have gone over the image itself: neither answered
    /// from memory nor from an index.
    pub fn searches(&self) -> usize {
        self.searches.load(Ordering::Relaxed)
    }

    fn searched(&self) {
        self.searches.fetch_add(1, Ordering::Relaxed);
    }

    /// The remembered answer, if every place in it still `holds`.
    fn recall(&self, kind: Kind, key: &str, holds: impl Fn(usize) -> bool) -> Option<Vec<usize>> {
        let answers = self.answers.read().unwrap_or_else(PoisonError::into_inner);
        let offsets = answers.as_ref()?.get(kind, key)?;
        let sites: Vec<usize> = offsets.iter().map(|&offset| self.base + offset as usize).collect();
        sites.iter().all(|&site| holds(site)).then_some(sites)
    }

    fn note(&self, kind: Kind, key: impl FnOnce() -> String, sites: impl Iterator<Item = usize>) {
        let key = key();
        // Nothing was looked for.
        if key.is_empty() {
            return;
        }
        if let Some(answers) = self.answers.write().unwrap_or_else(PoisonError::into_inner).as_mut() {
            answers.insert(kind, key, sites.map(|site| (site - self.base) as u32).collect());
        }
    }

    fn remembers(&self) -> bool {
        self.answers.read().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// `kind`'s answer for `key`, remembered or from `search`.
    fn answer(&self, kind: Kind, key: impl Fn() -> String, holds: impl Fn(usize) -> bool, search: impl FnOnce() -> Vec<usize>) -> Vec<usize> {
        if !self.remembers() {
            return search();
        }
        let key = key();
        self.recall(kind, &key, holds).unwrap_or_else(|| {
            let found = search();
            self.note(kind, || key, found.iter().copied());
            found
        })
    }

    /// `kind`'s answers for each of `targets`, sorted and without repeats,
    /// as `(target, site)`: all remembered, or all from `search`.
    fn answer_each(
        &self,
        kind: Kind,
        targets: &[usize],
        holds: impl Fn(usize, usize) -> bool,
        search: impl FnOnce() -> Vec<(usize, usize)>,
    ) -> Vec<(usize, usize)> {
        if !self.remembers() {
            return search();
        }
        // Outside the image a target has no name that lasts.
        let key = |target: usize| self.call_page(target).map(|_| format!("{:x}", target - self.base));
        let known = targets.iter().try_fold(Vec::new(), |mut found, &target| {
            let sites = self.recall(kind, &key(target)?, |site| holds(target, site))?;
            found.extend(sites.into_iter().map(|site| (target, site)));
            Some(found)
        });
        known.unwrap_or_else(|| {
            let found = search();
            for &target in targets {
                if let Some(key) = key(target) {
                    let from = found.partition_point(|&(of, _)| of < target);
                    let own = found[from..].iter().take_while(|&&(of, _)| of == target);
                    self.note(kind, || key, own.map(|&(_, site)| site));
                }
            }
            found
        })
    }

    /// A name for `needle` that lasts: in hexadecimal, but an address of
    /// the image it starts with as its offset.
    fn needle_key(&self, needle: &[u8]) -> String {
        use std::fmt::Write as _;
        let pointer = needle
            .first_chunk()
            .map(|word| usize::from_le_bytes(*word))
            .filter(|&value| self.call_page(value).is_some());
        let mut key = String::with_capacity(needle.len() * 2);
        let rest = match pointer {
            Some(value) => {
                let _ = write!(key, "@{:x}:", value - self.base);
                &needle[8..]
            }
            None => needle,
        };
        for byte in rest {
            let _ = write!(key, "{byte:02x}");
        }
        key
    }

    fn lookup_pointer(&self, index: &SearchIndex, needle: &[u8]) -> Option<Vec<usize>> {
        if needle.len() == 8 {
            let value = usize::from_le_bytes(needle.try_into().ok()?);
            if self.call_page(value).is_some() {
                let mut out = Vec::new();
                index.pointers.lookup_sites(self.base, value, &mut out);
                out.sort_unstable();
                return Some(out);
            }
        } else if needle.len() == 16 {
            let value = usize::from_le_bytes(needle[..8].try_into().ok()?);
            if self.call_page(value).is_some() {
                let mut sites = Vec::new();
                index.pointers.lookup_sites(self.base, value, &mut sites);
                sites.retain(|&site| self.read(site + 8, 8) == Some(&needle[8..16]));
                sites.sort_unstable();
                return Some(sites);
            }
        }
        None
    }

    /// Every match of `pattern` in executable sections.
    pub fn scan(&self, pattern: Pattern) -> Vec<usize> {
        self.answer(
            Kind::Pattern,
            || pattern.as_str().replace(' ', ""),
            |site| self.is_code(site) && self.read(site, pattern.span()).is_some_and(|bytes| pattern.matches(bytes)),
            || self.scan_image(pattern),
        )
    }

    fn scan_image(&self, pattern: Pattern) -> Vec<usize> {
        if let Some(index) = self.search.read().unwrap_or_else(PoisonError::into_inner).as_ref()
            && let Some(hits) = index.patterns.get(pattern.as_str())
        {
            return hits.clone();
        }
        self.searched();
        let parsed = pattern.parse();
        let workers = worker_count();
        let mut found = Vec::new();
        for section in self.code_sections() {
            let bytes = self.bytes(section);
            if workers <= 1 || bytes.len() < (4 << 20) {
                found.extend(parsed.find_in(bytes).into_iter().map(|at| section.address + at));
            } else {
                let tile = (bytes.len() / workers).clamp(1 << 20, 8 << 20);
                let tiles: Vec<(usize, usize)> = (0..bytes.len())
                    .step_by(tile)
                    .map(|start| (start, (start + tile).min(bytes.len())))
                    .collect();
                let next = AtomicUsize::new(0);
                let mut per_tile: Vec<Vec<usize>> = vec![Vec::new(); tiles.len()];
                let per_tile_ptr = per_tile.as_mut_ptr() as usize;
                let parsed_ref = &parsed;
                std::thread::scope(|scope| {
                    for _ in 0..workers.min(tiles.len()) {
                        scope.spawn(|| {
                            loop {
                                let idx = next.fetch_add(1, Ordering::Relaxed);
                                if idx >= tiles.len() {
                                    break;
                                }
                                let (start, end) = tiles[idx];
                                let hits = parsed_ref.find_in_range(bytes, start, end);
                                // SAFETY: each `idx` is claimed by at most one thread.
                                unsafe {
                                    *(per_tile_ptr as *mut Vec<usize>).add(idx) = hits;
                                }
                            }
                        });
                    }
                });
                for hits in per_tile {
                    found.extend(hits.into_iter().map(|at| section.address + at));
                }
            }
        }
        found
    }

    fn find_data_uncached(&self, needle: &[u8]) -> Vec<usize> {
        if needle.is_empty() {
            return Vec::new();
        }
        self.searched();
        let finder = memmem::Finder::new(needle);
        let workers = worker_count();
        let mut found = Vec::new();
        for section in self.data_sections() {
            let bytes = self.bytes(section);
            if workers <= 1 || bytes.len() < (4 << 20) {
                found.extend(finder.find_iter(bytes).map(|at| section.address + at));
            } else {
                let tile = (bytes.len() / workers).clamp(1 << 20, 8 << 20);
                let overlap = needle.len().saturating_sub(1);
                let tiles: Vec<(usize, usize)> = (0..bytes.len())
                    .step_by(tile)
                    .map(|start| (start, (start + tile).min(bytes.len())))
                    .collect();
                let next = AtomicUsize::new(0);
                let mut per_tile: Vec<Vec<usize>> = vec![Vec::new(); tiles.len()];
                let per_tile_ptr = per_tile.as_mut_ptr() as usize;
                let finder_ref = &finder;
                std::thread::scope(|scope| {
                    for _ in 0..workers.min(tiles.len()) {
                        scope.spawn(|| {
                            loop {
                                let idx = next.fetch_add(1, Ordering::Relaxed);
                                if idx >= tiles.len() {
                                    break;
                                }
                                let (start, end) = tiles[idx];
                                let slice_end = (end + overlap).min(bytes.len());
                                let sub = &bytes[start..slice_end];
                                let mut hits = Vec::new();
                                let mut from = 0;
                                while let Some(hit) = sub.get(from..).and_then(|rest| finder_ref.find(rest)) {
                                    let at = start + from + hit;
                                    if at >= end {
                                        break;
                                    }
                                    hits.push(at);
                                    from += hit + 1;
                                }
                                // SAFETY: each `idx` is claimed by at most one thread.
                                unsafe {
                                    *(per_tile_ptr as *mut Vec<usize>).add(idx) = hits;
                                }
                            }
                        });
                    }
                });
                let mut free = 0usize;
                for hits in per_tile {
                    for at in hits {
                        if at >= free {
                            found.push(section.address + at);
                            free = at + needle.len();
                        }
                    }
                }
            }
        }
        found
    }

    /// Every occurrence of `needle` in read-only data sections, where string
    /// literals live.
    pub fn find_data(&self, needle: &[u8]) -> Vec<usize> {
        self.answer(Kind::Data, || self.needle_key(needle), |site| self.holds_data(site, needle), || self.find_data_image(needle))
    }

    fn holds_data(&self, site: usize, needle: &[u8]) -> bool {
        self.section(site).is_some_and(|section| section.data_searchable) && self.read(site, needle.len()) == Some(needle)
    }

    fn find_data_image(&self, needle: &[u8]) -> Vec<usize> {
        if let Some(index) = self.search.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
            if let Some(hits) = index.strings.get(needle) {
                return hits.clone();
            }
            if let Some(hits) = self.lookup_pointer(index, needle) {
                return hits;
            }
        }
        self.find_data_uncached(needle)
    }

    fn build_ac(needles: &[&[u8]]) -> Result<aho_corasick::AhoCorasick, aho_corasick::BuildError> {
        if needles.len() > 64
            && let Ok(dfa) = aho_corasick::AhoCorasick::builder()
                .kind(Some(aho_corasick::AhoCorasickKind::DFA))
                .match_kind(aho_corasick::MatchKind::LeftmostFirst)
                .build(needles)
        {
            return Ok(dfa);
        }
        aho_corasick::AhoCorasick::builder()
            .match_kind(aho_corasick::MatchKind::LeftmostFirst)
            .build(needles)
    }

    fn find_data_all_uncached(&self, needles: &[&[u8]]) -> Vec<Vec<usize>> {
        if needles.is_empty() {
            return Vec::new();
        }
        if needles.len() == 1 {
            return vec![self.find_data_uncached(needles[0])];
        }
        let Ok(searcher) = Self::build_ac(needles) else {
            return needles.iter().map(|needle| self.find_data_uncached(needle)).collect();
        };
        self.searched();
        let mut found = vec![Vec::new(); needles.len()];
        let max_len = needles.iter().map(|n| n.len()).max().unwrap_or(0);
        let overlap = max_len.saturating_sub(1);
        let workers = worker_count();
        let mut free = vec![0usize; needles.len()];
        for section in self.data_sections() {
            let bytes = self.bytes(section);
            free.fill(0);
            if workers <= 1 || bytes.len() < (4 << 20) {
                let mut from = 0;
                while let Some(first) = searcher.find(aho_corasick::Input::new(bytes).range(from..)) {
                    let at = first.start();
                    for (index, needle) in needles.iter().enumerate() {
                        if at >= free[index] && bytes[at..].starts_with(needle) {
                            found[index].push(section.address + at);
                            free[index] = at + needle.len();
                        }
                    }
                    from = at + 1;
                }
            } else {
                let tile = (bytes.len() / workers).clamp(1 << 20, 4 << 20);
                let tiles: Vec<(usize, usize)> = (0..bytes.len())
                    .step_by(tile)
                    .map(|start| (start, (start + tile).min(bytes.len())))
                    .collect();
                let next = AtomicUsize::new(0);
                let mut per_tile: Vec<Vec<(usize, usize)>> = vec![Vec::new(); tiles.len()];
                let per_tile_ptr = per_tile.as_mut_ptr() as usize;
                let searcher_ref = &searcher;
                std::thread::scope(|scope| {
                    for _ in 0..workers.min(tiles.len()) {
                        scope.spawn(|| {
                            loop {
                                let idx = next.fetch_add(1, Ordering::Relaxed);
                                if idx >= tiles.len() {
                                    break;
                                }
                                let (start, end) = tiles[idx];
                                let slice_end = (end + overlap).min(bytes.len());
                                let mut hits = Vec::new();
                                let mut from = start;
                                while let Some(first) =
                                    searcher_ref.find(aho_corasick::Input::new(bytes).range(from..slice_end))
                                {
                                    let at = first.start();
                                    if at >= end {
                                        break;
                                    }
                                    for (needle_idx, needle) in needles.iter().enumerate() {
                                        if bytes[at..].starts_with(needle) {
                                            hits.push((needle_idx, at));
                                        }
                                    }
                                    from = at + 1;
                                }
                                // SAFETY: each `idx` is claimed by at most one thread.
                                unsafe {
                                    *(per_tile_ptr as *mut Vec<(usize, usize)>).add(idx) = hits;
                                }
                            }
                        });
                    }
                });
                for hits in per_tile {
                    for (needle_idx, at) in hits {
                        if at >= free[needle_idx] {
                            found[needle_idx].push(section.address + at);
                            free[needle_idx] = at + needles[needle_idx].len();
                        }
                    }
                }
            }
        }
        found
    }

    /// What [`Image::find_data`] returns for each of `needles`, from one pass
    /// over the data instead of one for each.
    pub fn find_data_all(&self, needles: &[&[u8]]) -> Vec<Vec<usize>> {
        if needles.is_empty() {
            return Vec::new();
        }
        if !self.remembers() {
            return self.find_data_all_image(needles);
        }
        let keys: Vec<String> = needles.iter().map(|needle| self.needle_key(needle)).collect();
        let known = needles.iter().zip(&keys).map(|(needle, key)| self.recall(Kind::Data, key, |site| self.holds_data(site, needle)));
        if let Some(known) = known.collect() {
            return known;
        }
        let found = self.find_data_all_image(needles);
        for (key, sites) in keys.into_iter().zip(&found) {
            self.note(Kind::Data, || key, sites.iter().copied());
        }
        found
    }

    fn find_data_all_image(&self, needles: &[&[u8]]) -> Vec<Vec<usize>> {
        if let Some(index) = self.search.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
            let mut results: Vec<Option<Vec<usize>>> = Vec::with_capacity(needles.len());
            let mut missing_indices = Vec::new();
            let mut missing_needles = Vec::new();
            for (i, &needle) in needles.iter().enumerate() {
                if let Some(hits) = index.strings.get(needle) {
                    results.push(Some(hits.clone()));
                } else if let Some(hits) = self.lookup_pointer(index, needle) {
                    results.push(Some(hits));
                } else {
                    results.push(None);
                    missing_indices.push(i);
                    missing_needles.push(needle);
                }
            }
            if missing_needles.is_empty() {
                return results.into_iter().map(Option::unwrap).collect();
            }
            let computed = self.find_data_all_uncached(&missing_needles);
            for (slot, hits) in missing_indices.into_iter().zip(computed) {
                results[slot] = Some(hits);
            }
            return results.into_iter().map(Option::unwrap).collect();
        }
        self.find_data_all_uncached(needles)
    }

    /// Visits `(target, ADRP address)` of every `adrp xN, page` followed
    /// within four instructions by `add xM, xN, #offset`: how arm64 code
    /// forms the address of a nearby constant.
    pub(crate) fn each_page_reference(&self, mut visit: impl FnMut(usize, usize)) {
        for section in self.code_sections() {
            let bytes = self.bytes(section);
            let words = bytes.len() / 4;
            let word = |index: usize| u32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap());
            for index in 0..words {
                let adrp = word(index);
                if adrp & 0x9f00_0000 != 0x9000_0000 {
                    continue;
                }
                let register = adrp & 31;
                let immediate = (((adrp >> 5) & 0x7_ffff) << 2) | ((adrp >> 29) & 3);
                let delta = ((immediate as i64) << 43 >> 43) << 12;
                let site = section.address + index * 4;
                let Some(page) = (site & !0xfff).checked_add_signed(delta as isize) else {
                    continue;
                };
                for next in index + 1..(index + 5).min(words) {
                    let add = word(next);
                    // ADD (immediate), 64-bit, shift 0, from the ADRP's register.
                    if add & 0xffc0_0000 == 0x9100_0000 && (add >> 5) & 31 == register {
                        visit(page + ((add >> 10) & 0xfff) as usize, site);
                        break;
                    }
                }
            }
        }
    }

    /// Every `lea r64, [rip + disp32]` in code that loads one of `targets`,
    /// as `(target, instruction address)` sorted by target.
    pub fn lea_references(&self, targets: &[usize]) -> Vec<(usize, usize)> {
        let mut sorted = targets.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let holds = |target: usize, site: usize| match self.arch {
            Arch::X86_64 => {
                self.is_code(site)
                    && self.read(site, 3).is_some_and(|head| matches!(head[0], 0x48 | 0x4c) && head[1] == 0x8d && head[2] & 0xc7 == 0x05)
                    && self.rel32(site + 3) == Some(target)
            }
            // Only Windows on x64 starts from a cache.
            Arch::Aarch64 => false,
        };
        self.answer_each(Kind::Loads, &sorted, holds, || self.lea_references_image(&sorted))
    }

    /// [`Image::lea_references`], for `sorted` targets without repeats.
    fn lea_references_image(&self, sorted: &[usize]) -> Vec<(usize, usize)> {
        let (Some(&low), Some(&high)) = (sorted.first(), sorted.last()) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        if let Some(index) = self.search.read().unwrap_or_else(PoisonError::into_inner).as_ref()
            && self.call_page(low).is_some()
            && self.call_page(high).is_some()
        {
            for &target in sorted {
                index.leas.lookup(self.base, target, &mut found);
            }
            found.sort_unstable();
            return found;
        }
        self.searched();
        if self.arch == Arch::Aarch64 {
            self.each_page_reference(|target, site| {
                if (low..=high).contains(&target) && sorted.binary_search(&target).is_ok() {
                    found.push((target, site));
                }
            });
            found.sort_unstable();
            return found;
        }
        // REX.W (48) or REX.WR (4C), LEA, then ModRM mod=00 rm=101.
        for section in self.code_sections() {
            let bytes = self.bytes(section);
            for opcode in memchr::memchr_iter(0x8d, bytes) {
                let Some(at) = opcode.checked_sub(1) else {
                    continue;
                };
                let Some(instruction) = bytes.get(at..at + 7) else {
                    continue;
                };
                if !matches!(instruction[0], 0x48 | 0x4c) || instruction[2] & 0xc7 != 0x05 {
                    continue;
                }
                let delta = i32::from_le_bytes(instruction[3..7].try_into().unwrap()) as isize;
                let site = section.address + at;
                if let Some(target) = (site + 7).checked_add_signed(delta)
                    && (low..=high).contains(&target)
                    && sorted.binary_search(&target).is_ok()
                {
                    found.push((target, site));
                }
            }
        }
        found.sort_unstable();
        found
    }

    /// Visits `(target, instruction address)` of every `E8 rel32` in
    /// executable sections.
    fn each_call(&self, mut visit: impl FnMut(usize, usize)) {
        if self.arch == Arch::Aarch64 {
            for section in self.code_sections() {
                let bytes = self.bytes(section);
                for (index, chunk) in bytes.chunks_exact(4).enumerate() {
                    let word = u32::from_le_bytes(chunk.try_into().unwrap());
                    // BL imm26.
                    if word & 0xfc00_0000 == 0x9400_0000 {
                        let delta = ((word as i32) << 6 >> 6) as isize * 4;
                        let site = section.address + index * 4;
                        if let Some(target) = site.checked_add_signed(delta) {
                            visit(target, site);
                        }
                    }
                }
            }
            return;
        }
        for section in self.code_sections() {
            let bytes = self.bytes(section);
            for at in memchr::memchr_iter(0xe8, bytes) {
                let Some(instruction) = bytes.get(at..at + 5) else {
                    continue;
                };
                let delta = i32::from_le_bytes(instruction[1..5].try_into().unwrap()) as isize;
                let site = section.address + at;
                if let Some(target) = (site + 5).checked_add_signed(delta) {
                    visit(target, site);
                }
            }
        }
    }

    /// The page of the call index that `target` falls in, if it is inside
    /// the image.
    fn call_page(&self, target: usize) -> Option<usize> {
        let rva = target.checked_sub(self.base)?;
        (rva < self.build.2 as usize).then_some(rva >> 12)
    }

    /// Indexes every call, RIP-relative LEA, and read-only pointer in the image
    /// in a single parallel pass over code and data.
    pub fn index_calls(&self) -> IndexedCalls<'_> {
        self.index_search(&[], &[])
    }

    /// Indexes every call, RIP-relative LEA, and read-only pointer in the image,
    /// while also pre-scanning `patterns` in code and `needles` in read-only data
    /// in the same L2-tiled parallel passes.
    pub fn index_search(&self, patterns: &[Pattern], needles: &[&[u8]]) -> IndexedCalls<'_> {
        let image_size = self.build.2 as usize;
        let pages = (image_size >> 12) + 1;
        let base = self.base;
        let workers = worker_count();

        // Deduplicate patterns and needles while preserving order.
        let mut unique_patterns: Vec<Pattern> = Vec::with_capacity(patterns.len());
        for &pattern in patterns {
            if !unique_patterns.iter().any(|p| p.as_str() == pattern.as_str()) {
                unique_patterns.push(pattern);
            }
        }
        let parsed_patterns: Vec<Parsed> = unique_patterns.iter().map(|p| p.parse()).collect();

        let mut unique_needles: Vec<&[u8]> = Vec::with_capacity(needles.len());
        for &needle in needles {
            if !needle.is_empty() && !unique_needles.contains(&needle) {
                unique_needles.push(needle);
            }
        }
        let ac = (!unique_needles.is_empty()).then(|| Self::build_ac(&unique_needles).ok()).flatten();
        let max_needle_len = unique_needles.iter().map(|n| n.len()).max().unwrap_or(0);
        let needle_overlap = max_needle_len.saturating_sub(1);

        // Compute code RVA bounds so false-positive `E8` bytes targeting data are dropped.
        let (code_min_rva, code_max_rva) = self.code_sections().fold(
            (usize::MAX, 0usize),
            |(lo, hi), section| {
                let rva = section.address.saturating_sub(base);
                (lo.min(rva), hi.max(rva.saturating_add(section.len)))
            },
        );

        // Build 2 MiB tile queues for code and searchable read-only data.
        const TILE: usize = 2 << 20;
        let mut code_tiles: Vec<(usize, &[u8], usize, usize)> = Vec::new();
        for section in self.code_sections() {
            let bytes = self.bytes(section);
            let mut start = 0;
            while start < bytes.len() {
                let end = (start + TILE).min(bytes.len());
                code_tiles.push((section.address, bytes, start, end));
                start = end;
            }
        }
        let mut data_tiles: Vec<(usize, usize, &[u8], usize, usize)> = Vec::new();
        for (sec_idx, section) in self.data_sections().enumerate() {
            let bytes = self.bytes(section);
            let mut start = 0;
            while start < bytes.len() {
                let end = (start + TILE).min(bytes.len());
                data_tiles.push((sec_idx, section.address, bytes, start, end));
                start = end;
            }
        }

        let active_workers = workers.min((code_tiles.len() + data_tiles.len()).max(1));
        let next_code = AtomicUsize::new(0);
        let next_data = AtomicUsize::new(0);

        let mut call_shards: Vec<Vec<(u32, u32)>> = vec![Vec::new(); active_workers];
        let mut lea_shards: Vec<Vec<(u32, u32)>> = vec![Vec::new(); active_workers];
        let mut ptr_shards: Vec<Vec<(u32, u32)>> = vec![Vec::new(); active_workers];
        let mut pat_shards: Vec<Vec<Vec<usize>>> =
            (0..active_workers).map(|_| vec![Vec::new(); parsed_patterns.len()]).collect();
        let mut str_tile_hits: Vec<Vec<(usize, usize)>> = vec![Vec::new(); data_tiles.len()];

        let call_ptr = call_shards.as_mut_ptr() as usize;
        let lea_ptr = lea_shards.as_mut_ptr() as usize;
        let ptr_ptr = ptr_shards.as_mut_ptr() as usize;
        let pat_ptr = pat_shards.as_mut_ptr() as usize;
        let str_ptr = str_tile_hits.as_mut_ptr() as usize;

        let arch = self.arch;
        let parsed_ref = &parsed_patterns;
        let needles_ref = &unique_needles;
        let ac_ref = &ac;
        let code_tiles_ref = &code_tiles;
        let data_tiles_ref = &data_tiles;

        let (next_code, next_data) = (&next_code, &next_data);
        let work = move |worker_id: usize| {
            let mut calls = Vec::new();
            let mut leas = Vec::new();
            let mut ptrs = Vec::new();
            let mut pats: Vec<Vec<usize>> = vec![Vec::new(); parsed_ref.len()];

            // 1. Scan code tiles (calls + LEAs + byte patterns on hot L2 tile).
            loop {
                let idx = next_code.fetch_add(1, Ordering::Relaxed);
                if idx >= code_tiles_ref.len() {
                    break;
                }
                let (sec_addr, bytes, start, end) = code_tiles_ref[idx];
                match arch {
                    Arch::X86_64 => {
                        let tile = &bytes[start..end];
                        for rel in memchr::memchr2_iter(0xe8, 0x8d, tile) {
                            let at = start + rel;
                            let byte = bytes[at];
                            if byte == 0xe8 {
                                if at + 5 <= bytes.len() {
                                    let delta = i32::from_le_bytes(
                                        bytes[at + 1..at + 5].try_into().unwrap(),
                                    ) as isize;
                                    let site = sec_addr + at;
                                    if let Some(target) = (site + 5).checked_add_signed(delta)
                                        && let Some(target_rva) = target.checked_sub(base)
                                        && target_rva >= code_min_rva
                                        && target_rva < code_max_rva
                                    {
                                        calls.push((target_rva as u32, (site - base) as u32));
                                    }
                                }
                            } else if at >= 1
                                && at + 6 <= bytes.len()
                                && matches!(bytes[at - 1], 0x48 | 0x4c)
                                && bytes[at + 1] & 0xc7 == 0x05
                            {
                                let delta = i32::from_le_bytes(
                                    bytes[at + 2..at + 6].try_into().unwrap(),
                                ) as isize;
                                let site = sec_addr + (at - 1);
                                if let Some(target) = (site + 7).checked_add_signed(delta)
                                    && let Some(target_rva) = target.checked_sub(base)
                                    && target_rva < image_size
                                {
                                    leas.push((target_rva as u32, (site - base) as u32));
                                }
                            }
                        }
                    }
                    Arch::Aarch64 => {
                        let words = bytes.len() / 4;
                        let w_start = start.div_ceil(4);
                        let w_end = (end / 4).min(words);
                        let word = |index: usize| {
                            u32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap())
                        };
                        for index in w_start..w_end {
                            let w = word(index);
                            if w & 0xfc00_0000 == 0x9400_0000 {
                                let delta = ((w as i32) << 6 >> 6) as isize * 4;
                                let site = sec_addr + index * 4;
                                if let Some(target) = site.checked_add_signed(delta)
                                    && let Some(target_rva) = target.checked_sub(base)
                                    && target_rva >= code_min_rva
                                    && target_rva < code_max_rva
                                {
                                    calls.push((target_rva as u32, (site - base) as u32));
                                }
                            } else if w & 0x9f00_0000 == 0x9000_0000 {
                                let register = w & 31;
                                let immediate = (((w >> 5) & 0x7_ffff) << 2) | ((w >> 29) & 3);
                                let delta = ((immediate as i64) << 43 >> 43) << 12;
                                let site = sec_addr + index * 4;
                                if let Some(page) = (site & !0xfff).checked_add_signed(delta as isize) {
                                    for next in index + 1..(index + 5).min(words) {
                                        let add = word(next);
                                        if add & 0xffc0_0000 == 0x9100_0000
                                            && (add >> 5) & 31 == register
                                        {
                                            let target = page + ((add >> 10) & 0xfff) as usize;
                                            if let Some(target_rva) = target.checked_sub(base)
                                                && target_rva < image_size
                                            {
                                                leas.push((target_rva as u32, (site - base) as u32));
                                            }
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                for (p_idx, parsed) in parsed_ref.iter().enumerate() {
                    for at in parsed.find_in_range(bytes, start, end) {
                        pats[p_idx].push(sec_addr + at);
                    }
                }
            }

            // 2. Scan read-only data tiles (aligned pointers + string needles on hot L2 tile).
            loop {
                let idx = next_data.fetch_add(1, Ordering::Relaxed);
                if idx >= data_tiles_ref.len() {
                    break;
                }
                let (_sec_idx, sec_addr, bytes, start, end) = data_tiles_ref[idx];
                // Scan 8-byte aligned pointers within this tile.
                let aligned_start = (sec_addr + start + 7) & !7;
                let mut pos = aligned_start.saturating_sub(sec_addr);
                let ptr_limit = end.min(bytes.len().saturating_sub(7));
                while pos < ptr_limit {
                    let val = usize::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
                    if let Some(target_rva) = val.checked_sub(base)
                        && target_rva < image_size
                    {
                        ptrs.push((target_rva as u32, ((sec_addr + pos) - base) as u32));
                    }
                    pos += 8;
                }

                if let Some(searcher) = ac_ref.as_ref() {
                    let slice_end = (end + needle_overlap).min(bytes.len());
                    let mut hits = Vec::new();
                    let mut from = start;
                    while let Some(first) =
                        searcher.find(aho_corasick::Input::new(bytes).range(from..slice_end))
                    {
                        let at = first.start();
                        if at >= end {
                            break;
                        }
                        for (needle_idx, needle) in needles_ref.iter().enumerate() {
                            if bytes[at..].starts_with(needle) {
                                hits.push((needle_idx, at));
                            }
                        }
                        from = at + 1;
                    }
                    // SAFETY: each `idx` is claimed by at most one worker.
                    unsafe {
                        *(str_ptr as *mut Vec<(usize, usize)>).add(idx) = hits;
                    }
                }
            }

            // SAFETY: each `worker_id` is unique across spawned threads.
            unsafe {
                *(call_ptr as *mut Vec<(u32, u32)>).add(worker_id) = calls;
                *(lea_ptr as *mut Vec<(u32, u32)>).add(worker_id) = leas;
                *(ptr_ptr as *mut Vec<(u32, u32)>).add(worker_id) = ptrs;
                *(pat_ptr as *mut Vec<Vec<usize>>).add(worker_id) = pats;
            }
        };
        // This thread takes tiles too: under the loader lock, or if no
        // thread can be made, it takes all of them.
        std::thread::scope(|scope| {
            for worker_id in 1..active_workers {
                let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn_scoped(scope, move || work(worker_id));
            }
            work(0);
        });

        // Free the Aho-Corasick DFA and temporary scan structures before
        // allocating the CSR index tables so peak memory stays minimal.
        let had_ac = ac.is_some();
        drop(ac);
        drop(parsed_patterns);
        drop(code_tiles);

        let mut patterns_map = HashMap::with_capacity(unique_patterns.len());
        for (p_idx, pattern) in unique_patterns.iter().enumerate() {
            let mut merged = Vec::new();
            for shard in &pat_shards {
                merged.extend_from_slice(&shard[p_idx]);
            }
            merged.sort_unstable();
            patterns_map.insert(pattern.as_str(), merged);
        }
        drop(pat_shards);

        let mut strings_map = HashMap::with_capacity(unique_needles.len());
        if had_ac {
            let mut merged: Vec<Vec<usize>> = vec![Vec::new(); unique_needles.len()];
            let mut free = vec![0usize; unique_needles.len()];
            let mut current_sec = usize::MAX;
            for (tile_idx, &(sec_idx, sec_addr, _, _, _)) in data_tiles.iter().enumerate() {
                if sec_idx != current_sec {
                    free.fill(0);
                    current_sec = sec_idx;
                }
                for &(needle_idx, at) in &str_tile_hits[tile_idx] {
                    if at >= free[needle_idx] {
                        merged[needle_idx].push(sec_addr + at);
                        free[needle_idx] = at + unique_needles[needle_idx].len();
                    }
                }
            }
                        for (needle, hits) in unique_needles.into_iter().zip(merged) {
                strings_map.insert(needle.to_vec(), hits);
            }
        }
        drop(str_tile_hits);
        drop(data_tiles);

        // Build the three CSR page indexes while consuming and freeing each
        // shard immediately; restrict `calls` to code pages.
        let call_pages = if code_max_rva > 0 {
            ((code_max_rva >> 12) + 1).min(pages)
        } else {
            pages
        };
        let (calls, leas, pointers) = if active_workers >= 3 {
            std::thread::scope(|scope| {
                let c = std::thread::Builder::new()
                    .stack_size(256 * 1024)
                    .spawn_scoped(scope, move || PageIndex::build(call_pages, call_shards))
                    .unwrap();
                let l = std::thread::Builder::new()
                    .stack_size(256 * 1024)
                    .spawn_scoped(scope, move || PageIndex::build(pages, lea_shards))
                    .unwrap();
                let p = PageIndex::build(pages, ptr_shards);
                (c.join().unwrap(), l.join().unwrap(), p)
            })
        } else {
            (
                PageIndex::build(call_pages, call_shards),
                PageIndex::build(pages, lea_shards),
                PageIndex::build(pages, ptr_shards),
            )
        };

        *self.search.write().unwrap_or_else(PoisonError::into_inner) = Some(SearchIndex {
            calls,
            leas,
            pointers,
            patterns: patterns_map,
            strings: strings_map,
        });
        IndexedCalls(self)
    }

    /// Every `call rel32` (`E8`) in executable sections that calls one of
    /// `targets`, as `(target, instruction address)` sorted by target.
    pub fn call_references(&self, targets: &[usize]) -> Vec<(usize, usize)> {
        let mut sorted = targets.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let holds = |target: usize, site: usize| self.is_code(site) && self.call_target(site) == Some(target);
        self.answer_each(Kind::Calls, &sorted, holds, || self.call_references_image(&sorted))
    }

    /// [`Image::call_references`], for `sorted` targets without repeats.
    fn call_references_image(&self, sorted: &[usize]) -> Vec<(usize, usize)> {
        let (Some(&low), Some(&high)) = (sorted.first(), sorted.last()) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let index = self.search.read().unwrap_or_else(PoisonError::into_inner);
        match index.as_ref() {
            // The index holds only calls into the image.
            Some(index) if self.call_page(low).is_some() && self.call_page(high).is_some() => {
                for &target in sorted {
                    index.calls.lookup(self.base, target, &mut found);
                }
            }
            _ => {
                self.searched();
                self.each_call(|target, site| {
                    if (low..=high).contains(&target) && sorted.binary_search(&target).is_ok() {
                        found.push((target, site));
                    }
                });
            }
        }
        found.sort_unstable();
        found
    }

    /// Every `call qword ptr [rip + disp32]` (`FF 15`) in executable sections
    /// that loads `target` (such as an IAT slot).
    pub fn indirect_call_references(&self, target: usize) -> Vec<usize> {
        let holds = |_: usize, site: usize| {
            self.is_code(site) && self.read(site, 2) == Some(&[0xff, 0x15]) && self.rel32(site + 2) == Some(target)
        };
        let search = || self.indirect_call_references_image(target).into_iter().map(|site| (target, site)).collect();
        self.answer_each(Kind::Indirect, &[target], holds, search).into_iter().map(|(_, site)| site).collect()
    }

    fn indirect_call_references_image(&self, target: usize) -> Vec<usize> {
        self.searched();
        let finder = memmem::Finder::new(&[0xff, 0x15]);
        let workers = worker_count();
        let mut found = Vec::new();
        for section in self.code_sections() {
            let bytes = self.bytes(section);
            let scan_range = |start: usize, end: usize| {
                let mut hits = Vec::new();
                let slice_end = (end + 1).min(bytes.len());
                let sub = &bytes[start..slice_end];
                let mut from = 0;
                while let Some(hit) = sub.get(from..).and_then(|rest| finder.find(rest)) {
                    let at = start + from + hit;
                    if at >= end {
                        break;
                    }
                    if at + 6 <= bytes.len() {
                        let delta =
                            i32::from_le_bytes(bytes[at + 2..at + 6].try_into().unwrap()) as isize;
                        let site = section.address + at;
                        if (site + 6).checked_add_signed(delta) == Some(target) {
                            hits.push(site);
                        }
                    }
                    from += hit + 1;
                }
                hits
            };
            if workers <= 1 || bytes.len() < (4 << 20) {
                found.extend(scan_range(0, bytes.len()));
            } else {
                let tile = (bytes.len() / workers).clamp(1 << 20, 8 << 20);
                let tiles: Vec<(usize, usize)> = (0..bytes.len())
                    .step_by(tile)
                    .map(|start| (start, (start + tile).min(bytes.len())))
                    .collect();
                let next = AtomicUsize::new(0);
                let mut per_tile: Vec<Vec<usize>> = vec![Vec::new(); tiles.len()];
                let per_tile_ptr = per_tile.as_mut_ptr() as usize;
                std::thread::scope(|scope| {
                    for _ in 0..workers.min(tiles.len()) {
                        scope.spawn(|| {
                            loop {
                                let idx = next.fetch_add(1, Ordering::Relaxed);
                                if idx >= tiles.len() {
                                    break;
                                }
                                let (start, end) = tiles[idx];
                                let hits = scan_range(start, end);
                                // SAFETY: each `idx` is claimed by at most one thread.
                                unsafe {
                                    *(per_tile_ptr as *mut Vec<usize>).add(idx) = hits;
                                }
                            }
                        });
                    }
                });
                for hits in per_tile {
                    found.extend(hits);
                }
            }
        }
        found
    }

    /// Every occurrence of literal `needle` in executable sections.
    pub fn find_code_bytes(&self, needle: &[u8]) -> Vec<usize> {
        self.answer(
            Kind::Code,
            || self.needle_key(needle),
            |site| self.is_code(site) && self.read(site, needle.len()) == Some(needle),
            || self.find_code_bytes_image(needle),
        )
    }

    fn find_code_bytes_image(&self, needle: &[u8]) -> Vec<usize> {
        if needle.is_empty() {
            return Vec::new();
        }
        self.searched();
        let finder = memmem::Finder::new(needle);
        let workers = worker_count();
        let overlap = needle.len().saturating_sub(1);
        let mut found = Vec::new();
        for section in self.code_sections() {
            let bytes = self.bytes(section);
            if workers <= 1 || bytes.len() < (4 << 20) {
                found.extend(finder.find_iter(bytes).map(|at| section.address + at));
            } else {
                let tile = (bytes.len() / workers).clamp(1 << 20, 8 << 20);
                let tiles: Vec<(usize, usize)> = (0..bytes.len())
                    .step_by(tile)
                    .map(|start| (start, (start + tile).min(bytes.len())))
                    .collect();
                let next = AtomicUsize::new(0);
                let mut per_tile: Vec<Vec<usize>> = vec![Vec::new(); tiles.len()];
                let per_tile_ptr = per_tile.as_mut_ptr() as usize;
                let finder_ref = &finder;
                std::thread::scope(|scope| {
                    for _ in 0..workers.min(tiles.len()) {
                        scope.spawn(|| {
                            loop {
                                let idx = next.fetch_add(1, Ordering::Relaxed);
                                if idx >= tiles.len() {
                                    break;
                                }
                                let (start, end) = tiles[idx];
                                let slice_end = (end + overlap).min(bytes.len());
                                let sub = &bytes[start..slice_end];
                                let mut hits = Vec::new();
                                let mut from = 0;
                                while let Some(hit) = sub.get(from..).and_then(|rest| finder_ref.find(rest)) {
                                    let at = start + from + hit;
                                    if at >= end {
                                        break;
                                    }
                                    hits.push(at);
                                    from += hit + 1;
                                }
                                // SAFETY: each `idx` is claimed by at most one thread.
                                unsafe {
                                    *(per_tile_ptr as *mut Vec<usize>).add(idx) = hits;
                                }
                            }
                        });
                    }
                });
                let mut free = 0usize;
                for hits in per_tile {
                    for at in hits {
                        if at >= free {
                            found.push(section.address + at);
                            free = at + needle.len();
                        }
                    }
                }
            }
        }
        found
    }

    /// Finds the IAT slot address for `(dll_name, proc_name)` in this image's
    /// PE import directory. Case-insensitive on `dll_name`, exact on `proc_name`.
    pub fn find_import(&self, dll_name: &str, proc_name: &str) -> Option<usize> {
        let headers = unsafe { slice::from_raw_parts(self.base as *const u8, 0x1000) };
        let nt = field::<u32>(headers, 0x3c).ok()? as usize;
        let optional = nt + 0x18;
        let optional_size = field::<u16>(headers, nt + 0x14).ok()? as usize;
        let directories = field::<u32>(headers, optional + OPTIONAL_DIRECTORY_COUNT).ok()? as usize;
        if directories <= IMPORT_DIRECTORY
            || optional_size < OPTIONAL_DIRECTORIES + (IMPORT_DIRECTORY + 1) * 8
        {
            return None;
        }
        let dir = optional + OPTIONAL_DIRECTORIES + IMPORT_DIRECTORY * 8;
        let import_rva = field::<u32>(headers, dir).ok()? as usize;
        let import_size = field::<u32>(headers, dir + 4).ok()? as usize;
        if import_rva == 0 || import_size < 20 {
            return None;
        }
        let mut desc = self.base + import_rva;
        let end = desc + import_size;
        while desc + 20 <= end {
            let orig_first_thunk = self.read_u32(desc)? as usize;
            let name_rva = self.read_u32(desc + 12)? as usize;
            let first_thunk = self.read_u32(desc + 16)? as usize;
            if orig_first_thunk == 0 && name_rva == 0 && first_thunk == 0 {
                break;
            }
            if name_rva != 0 && first_thunk != 0 {
                let dll_bytes = self.read_cstr(self.base + name_rva, 260)?;
                if dll_bytes.eq_ignore_ascii_case(dll_name.as_bytes()) {
                    let lookup_base = self.base + if orig_first_thunk != 0 { orig_first_thunk } else { first_thunk };
                    let iat_base = self.base + first_thunk;
                    let mut idx = 0usize;
                    while idx < 16_384 {
                        let thunk = self.read_usize(lookup_base + idx * 8)?;
                        if thunk == 0 {
                            break;
                        }
                        // Skip imports by ordinal (high bit set on PE32+).
                        if thunk & (1usize << 63) == 0 {
                            let hint_name = self.base + thunk;
                            if let Some(name) = self.read_cstr(hint_name + 2, 260)
                                && name == proc_name.as_bytes()
                            {
                                return Some(iat_base + idx * 8);
                            }
                        }
                        idx += 1;
                    }
                }
            }
            desc += 20;
        }
        None
    }

    fn read_cstr(&self, address: usize, max: usize) -> Option<&[u8]> {
        let section = self.section(address)?;
        let start = address - section.address;
        let tail = self.bytes(section).get(start..)?;
        let len = tail.iter().take(max).position(|&b| b == 0)?;
        Some(&tail[..len])
    }

    /// Writes `bytes` over mapped code or data, then flushes the instruction
    /// cache. Inside a [`crate::hook::transaction`], what was there is kept,
    /// to be put back if the install fails.
    ///
    /// # Safety
    /// No thread may execute or read the patched range during the write, and
    /// the new bytes must keep the program valid.
    #[cfg(windows)]
    pub unsafe fn patch(&self, address: usize, bytes: &[u8]) -> Result<(), String> {
        let section = *self
            .read(address, bytes.len())
            .and_then(|_| self.section(address))
            .ok_or("patch target is outside the image")?;
        // SAFETY: the range is mapped and readable, within one section of
        // this image.
        let original = unsafe { slice::from_raw_parts(address as *const u8, bytes.len()) }.to_vec();
        // SAFETY: the caller's guarantee, passed on.
        unsafe { write_over(address, bytes, section.executable)? };
        crate::hook::record_write(address, original, bytes, section.executable);
        Ok(())
    }
}

/// Writes `bytes` over mapped code (`executable`) or data, then flushes the
/// instruction cache.
///
/// # Safety
/// The range must be mapped, no thread may execute or read it during the
/// write, and the new bytes must keep the program valid.
#[cfg(windows)]
pub(crate) unsafe fn write_over(address: usize, bytes: &[u8], executable: bool) -> Result<(), String> {
    let writable = if executable {
        PAGE_EXECUTE_READWRITE
    } else {
        PAGE_READWRITE
    };
    let mut previous: PAGE_PROTECTION_FLAGS = 0;
    // SAFETY: the caller guarantees the range is mapped, and the write goes
    // through a raw pointer, not a shared reference.
    unsafe {
        if VirtualProtect(
            address as *const c_void,
            bytes.len(),
            writable,
            &mut previous,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), address as *mut u8, bytes.len());
        let mut ignored = 0;
        VirtualProtect(
            address as *const c_void,
            bytes.len(),
            previous,
            &mut ignored,
        );
        if executable {
            FlushInstructionCache(GetCurrentProcess(), address as *const c_void, bytes.len());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Image;
    use crate::Arch;

    /// Needles that begin alike, lie inside one another and overlap
    /// themselves are each found as a search for that one alone finds them.
    #[test]
    fn one_pass_finds_what_a_pass_for_each_needle_does() {
        static TEXT: &[u8] = b"protoncord-needle-aaaaa protoncord-needle-b aaaa";
        std::hint::black_box(TEXT);
        let image = Image::main_module().unwrap();
        let needles: [&[u8]; 6] = [
            b"protoncord-needle",
            b"protoncord-needle-aaaa",
            b"needle-a",
            b"aaa",
            b"protoncord-needle",
            b"-needle-aaaaa p",
        ];
        let each: Vec<Vec<usize>> = needles.iter().map(|needle| image.find_data(needle)).collect();
        assert!(each[0].len() >= 2 && each[3].len() >= 2 && each[0] == each[4]);
        assert_eq!(image.find_data_all(&needles), each);
    }

    /// Every build in `PROTONCORD_PHOENIX_BUILDS` (default
    /// `~/.protonncord/phoenix-builds/<version>/<target>/<executable>`),
    /// read offline: the request builder's header-name string is found, and
    /// code (x64) or a relocated pointer table (arm64) refers to it.
    #[test]
    fn reads_every_target_build() {
        for (target, path) in crate::builds::all() {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let anchor = image.find_data(b"x-discord-mfa-authorization");
            assert!(!anchor.is_empty(), "{target}: the string is missing");
            match image.arch() {
                Arch::X86_64 => {
                    let _calls = image.index_calls();
                    let (_, site) = *image.lea_references(&anchor).first().expect(&target);
                    let (start, _) = image.function(site).expect(&target);
                    assert!(!image.call_references(&[start]).is_empty(), "{target}: no callers");
                }
                Arch::Aarch64 => {
                    let pointed = image.sections().iter().filter(|section| !section.executable).any(|section| {
                        image.read(section.address, section.len).unwrap().chunks_exact(8).any(|word| {
                            anchor.contains(&usize::from_le_bytes(word.try_into().unwrap()))
                        })
                    });
                    assert!(pointed, "{target}: no relocated pointer to the string");
                }
            }
            eprintln!("{target}: {:?} {:?}, {} sections", image.format(), image.arch(), image.sections().len());
        }
    }
}
