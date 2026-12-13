//! Read only the tables needed to locate the crashed thread and a bounded
//! portion of its stack. Full process dumps can be several GB. No offset
//! or size from a dump should drive an unbounded allocation or a panic.

use std::io::{Read, Seek, SeekFrom};

const SIGNATURE: u32 = 0x504d_444d; // "MDMP"
const THREAD_LIST: u32 = 3;
const MEMORY_LIST: u32 = 5;
const EXCEPTION: u32 = 6;
const MEMORY64_LIST: u32 = 9;
const CONTEXT_RSP: usize = 0x98;
const MAX_TABLE: usize = 4 << 20;

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..)?.get(..4)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..)?.get(..8)?.try_into().ok()?))
}

fn read(file: &mut (impl Read + Seek), offset: u64, len: usize) -> Option<Vec<u8>> {
    if len > MAX_TABLE {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut block = vec![0; len];
    file.read_exact(&mut block).ok()?;
    Some(block)
}

fn stream(directory: &[u8], kind: u32) -> Option<(u64, usize)> {
    let entry = directory
        .as_chunks::<12>()
        .0
        .iter()
        .find(|entry| u32_at(*entry, 0) == Some(kind))?;
    Some((u32_at(entry, 8)?.into(), u32_at(entry, 4)? as usize))
}

/// The file range of the stack at RSP. Never trust that a range ending
/// beyond the address space or file wraps back into the dump.
fn stack_range(rsp: u64, start: u64, size: u64, offset: u64) -> Option<(u64, usize)> {
    start.checked_add(size)?;
    let delta = rsp.checked_sub(start)?;
    if offset == 0 || delta >= size {
        return None;
    }
    let from = delta & !7;
    let length = (size - from).min(super::STACK_READ as u64) as usize;
    Some((offset.checked_add(from)?, length))
}

fn range32(bytes: &[u8], rsp: u64) -> Option<(u64, usize)> {
    stack_range(
        rsp,
        u64_at(bytes, 0)?,
        u32_at(bytes, 8)?.into(),
        u32_at(bytes, 12)?.into(),
    )
}

fn locate(file: &mut (impl Read + Seek), directory: &[u8], thread: u32, rsp: u64) -> Option<(u64, usize)> {
    if let Some((offset, size)) = stream(directory, THREAD_LIST) {
        let table = read(file, offset, size)?;
        let count = u32_at(&table, 0)? as usize;
        for entry in table[4..].as_chunks::<48>().0.iter().take(count) {
            if u32_at(entry, 0)? == thread
                && let Some(range) = range32(&entry[24..], rsp)
            {
                return Some(range);
            }
        }
    }
    if let Some((offset, size)) = stream(directory, MEMORY_LIST) {
        let table = read(file, offset, size)?;
        let count = u32_at(&table, 0)? as usize;
        for entry in table[4..].as_chunks::<16>().0.iter().take(count) {
            if let Some(range) = range32(entry, rsp) {
                return Some(range);
            }
        }
    }
    let (offset, size) = stream(directory, MEMORY64_LIST)?;
    let table = read(file, offset, size)?;
    let count = usize::try_from(u64_at(&table, 0)?).ok()?;
    let mut data = u64_at(&table, 8)?;
    for entry in table[16..].as_chunks::<16>().0.iter().take(count) {
        let size = u64_at(entry, 8)?;
        if let Some(range) = stack_range(rsp, u64_at(entry, 0)?, size, data) {
            return Some(range);
        }
        data = data.checked_add(size)?;
    }
    None
}

pub(super) fn crashed_stack(mut file: impl Read + Seek) -> Option<Vec<u64>> {
    let header = read(&mut file, 0, 32)?;
    if u32_at(&header, 0)? != SIGNATURE {
        return None;
    }
    let count = u32_at(&header, 8)? as usize;
    let directory = read(&mut file, u32_at(&header, 12)?.into(), count.min(4096) * 12)?;
    let (exception, size) = stream(&directory, EXCEPTION)?;
    // ThreadId, alignment, a 152-byte MINIDUMP_EXCEPTION and context location.
    let entry = read(&mut file, exception, size.min(168))?;
    let thread = u32_at(&entry, 0)?;
    let context = u64::from(u32_at(&entry, 164)?);
    let rsp = u64_at(&read(&mut file, context + CONTEXT_RSP as u64, 8)?, 0)?;
    let (offset, size) = locate(&mut file, &directory, thread, rsp)?;
    let stack = read(&mut file, offset, size)?;
    Some(
        stack
            .as_chunks::<8>()
            .0
            .iter()
            .copied()
            .map(u64::from_le_bytes)
            .collect(),
    )
}
