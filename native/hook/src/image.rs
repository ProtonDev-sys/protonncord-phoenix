//! The mapped PE32+ image of a loaded module.
//!
//! Sections are recorded as address ranges, and every read borrows from the
//! `Image`, so no long-lived reference covers memory that [`Image::patch`]
//! later changes. Searches only read code and read-only data, which nothing
//! but [`Image::patch`] writes.

use crate::pattern::Pattern;
use memchr::memmem;
use std::{
    ffi::c_void,
    slice,
    sync::{Mutex, PoisonError},
};
use windows_sys::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    LibraryLoader::GetModuleHandleW,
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

/// One mapped, readable section of the image.
#[derive(Clone, Copy)]
pub struct Section {
    pub address: usize,
    pub len: usize,
    pub executable: bool,
    pub writable: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RuntimeFunction {
    begin: u32,
    end: u32,
    unwind: u32,
}

/// A module mapped for the life of the process, such as Discord.exe.
pub struct Image {
    base: usize,
    /// The linker timestamp, checksum and image size, which identify a build.
    build: (u32, u32, u32),
    sections: Vec<Section>,
    /// The exception directory: sorted, non-overlapping function ranges.
    functions: (usize, usize),
    /// Built by [`Image::index_calls`] for a search that asks for the callers
    /// of many functions.
    calls: Mutex<Option<CallIndex>>,
}

/// Every `call rel32` in the image's code whose target lies inside the
/// image, grouped by the 4 KiB page of its target.
struct CallIndex {
    /// `sites[starts[page]..starts[page + 1]]` call into `page`.
    starts: Vec<u32>,
    /// RVAs of the call instructions.
    sites: Vec<u32>,
}

/// Keeps the call index of an [`Image`] until dropped.
pub struct IndexedCalls<'a>(&'a Image);

impl Drop for IndexedCalls<'_> {
    fn drop(&mut self) {
        *self.0.calls.lock().unwrap_or_else(PoisonError::into_inner) = None;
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
    /// The process's executable.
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
                let rva = field::<u32>(headers, entry + 12)? as usize;
                let len = field::<u32>(headers, entry + 8)? as usize;
                let flags = field::<u32>(headers, entry + 36)?;
                if rva.checked_add(len).is_none_or(|end| end > image_size) {
                    return Err("a section lies outside the image".to_owned());
                }
                Ok(Section {
                    address: base + rva,
                    len,
                    executable: flags & IMAGE_SCN_MEM_EXECUTE != 0,
                    writable: flags & IMAGE_SCN_MEM_WRITE != 0,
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
            base,
            build,
            sections,
            functions: (0, 0),
            calls: Mutex::new(None),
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
        image.functions = (entries, count);
        Ok(image)
    }

    pub fn base(&self) -> usize {
        self.base
    }

    /// The PE timestamp, checksum and image size.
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
        // SAFETY: the loader maps each readable section's virtual size for
        // the life of the module.
        unsafe { slice::from_raw_parts(section.address as *const u8, section.len) }
    }

    fn runtime_functions(&self) -> &[RuntimeFunction] {
        // SAFETY: `at` checked that the directory is aligned and mapped.
        unsafe {
            slice::from_raw_parts(self.functions.0 as *const RuntimeFunction, self.functions.1)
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

    pub fn is_code(&self, address: usize) -> bool {
        self.section(address)
            .is_some_and(|section| section.executable)
    }

    /// The start and end of the unwind range containing `address`.
    pub fn function(&self, address: usize) -> Option<(usize, usize)> {
        let rva = u32::try_from(address.checked_sub(self.base)?).ok()?;
        let functions = self.runtime_functions();
        let function = functions.get(functions.partition_point(|function| function.end <= rva))?;
        (function.begin <= rva).then(|| {
            (
                self.base + function.begin as usize,
                self.base + function.end as usize,
            )
        })
    }

    /// The code of the function starting at `address`.
    pub fn function_code(&self, address: usize) -> Option<&[u8]> {
        let (start, end) = self.function(address)?;
        (start == address).then(|| self.read(start, end.checked_sub(start)?))?
    }

    fn code_sections(&self) -> impl Iterator<Item = &Section> {
        self.sections.iter().filter(|section| section.executable)
    }

    /// Every match of `pattern` in executable sections.
    pub fn scan(&self, pattern: Pattern) -> Vec<usize> {
        let find = pattern.finder();
        self.code_sections()
            .flat_map(|section| {
                find(self.bytes(section))
                    .into_iter()
                    .map(move |at| section.address + at)
            })
            .collect()
    }

    /// Every occurrence of `needle` in read-only data sections, where string
    /// literals live.
    pub fn find_data(&self, needle: &[u8]) -> Vec<usize> {
        let finder = memmem::Finder::new(needle);
        self.sections
            .iter()
            .filter(|section| !section.executable && !section.writable)
            .flat_map(|section| {
                finder
                    .find_iter(self.bytes(section))
                    .map(move |at| section.address + at)
            })
            .collect()
    }

    /// What [`Image::find_data`] returns for each of `needles`, from one pass
    /// over the data instead of one for each.
    pub fn find_data_all(&self, needles: &[&[u8]]) -> Vec<Vec<usize>> {
        let Ok(searcher) = aho_corasick::AhoCorasick::builder()
            .match_kind(aho_corasick::MatchKind::LeftmostFirst)
            .build(needles)
        else {
            return needles.iter().map(|needle| self.find_data(needle)).collect();
        };
        let mut found = vec![Vec::new(); needles.len()];
        // Where each needle's next occurrence may start: one needle's
        // occurrences do not overlap, as in `find_data`.
        let mut free = vec![0usize; needles.len()];
        for section in self.sections.iter().filter(|section| !section.executable && !section.writable) {
            let bytes = self.bytes(section);
            free.fill(0);
            let mut from = 0;
            while let Some(first) = searcher.find(aho_corasick::Input::new(bytes).range(from..)) {
                let at = first.start();
                // The search reports one needle here; others may start here too.
                for (index, needle) in needles.iter().enumerate() {
                    if at >= free[index] && bytes[at..].starts_with(needle) {
                        found[index].push(section.address + at);
                        free[index] = at + needle.len();
                    }
                }
                from = at + 1;
            }
        }
        found
    }

    /// Every `lea r64, [rip + disp32]` in code that loads one of `targets`,
    /// as `(target, instruction address)` sorted by target.
    pub fn lea_references(&self, targets: &[usize]) -> Vec<(usize, usize)> {
        let mut sorted = targets.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let (Some(&low), Some(&high)) = (sorted.first(), sorted.last()) else {
            return Vec::new();
        };
        let mut found = Vec::new();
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
        let finder = memmem::Finder::new(&[0xe8]);
        for section in self.code_sections() {
            let bytes = self.bytes(section);
            for at in finder.find_iter(bytes) {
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

    /// Indexes every call in the image by its target, in two passes over the
    /// code, so that each [`Image::call_references`] until the result is
    /// dropped reads one page of the index instead of all the code. Worth it
    /// from the third lookup on. The index describes the code as it is now:
    /// build it before anything is patched.
    pub fn index_calls(&self) -> IndexedCalls<'_> {
        let pages = (self.build.2 as usize >> 12) + 1;
        let mut starts = vec![0u32; pages + 1];
        self.each_call(|target, _| {
            if let Some(page) = self.call_page(target) {
                starts[page + 1] += 1;
            }
        });
        for page in 0..pages {
            starts[page + 1] += starts[page];
        }
        let mut next = starts.clone();
        let mut sites = vec![0u32; starts[pages] as usize];
        self.each_call(|target, site| {
            if let Some(page) = self.call_page(target) {
                sites[next[page] as usize] = (site - self.base) as u32;
                next[page] += 1;
            }
        });
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) = Some(CallIndex { starts, sites });
        IndexedCalls(self)
    }

    /// Every `call rel32` (`E8`) in executable sections that calls one of
    /// `targets`, as `(target, instruction address)` sorted by target.
    pub fn call_references(&self, targets: &[usize]) -> Vec<(usize, usize)> {
        let mut sorted = targets.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let (Some(&low), Some(&high)) = (sorted.first(), sorted.last()) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let index = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        match index.as_ref() {
            // The index holds only calls into the image.
            Some(index) if self.call_page(low).is_some() && self.call_page(high).is_some() => {
                for &target in &sorted {
                    let page = (target - self.base) >> 12;
                    let sites = &index.sites[index.starts[page] as usize..index.starts[page + 1] as usize];
                    for &rva in sites {
                        let site = self.base + rva as usize;
                        if self.rel32(site + 1) == Some(target) {
                            found.push((target, site));
                        }
                    }
                }
            }
            _ => self.each_call(|target, site| {
                if (low..=high).contains(&target) && sorted.binary_search(&target).is_ok() {
                    found.push((target, site));
                }
            }),
        }
        found.sort_unstable();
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
    /// cache.
    ///
    /// # Safety
    /// No thread may execute or read the patched range during the write, and
    /// the new bytes must keep the program valid.
    pub unsafe fn patch(&self, address: usize, bytes: &[u8]) -> Result<(), String> {
        let section = *self
            .read(address, bytes.len())
            .and_then(|_| self.section(address))
            .ok_or("patch target is outside the image")?;
        let writable = if section.executable {
            PAGE_EXECUTE_READWRITE
        } else {
            PAGE_READWRITE
        };
        let mut previous: PAGE_PROTECTION_FLAGS = 0;
        // SAFETY: the range is mapped within one section of this image, and
        // the write goes through a raw pointer, not a shared reference.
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
            if section.executable {
                FlushInstructionCache(GetCurrentProcess(), address as *const c_void, bytes.len());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Image;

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
}
