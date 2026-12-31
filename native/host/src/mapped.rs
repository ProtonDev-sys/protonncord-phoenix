//! Phoenix's own functions, run from an image that is mapped and never
//! started, so that a test can see what they make of what the host hands
//! them without a Discord running.
//!
//! `Image::map` leaves two things out that such a function may need: what
//! the image imports, and the storage each of its threads has.

use protoncord_hook::Image;
use std::{arch::asm, path::Path, sync::OnceLock};
use windows_sys::Win32::System::{
    Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS},
    LibraryLoader::{GetProcAddress, LoadLibraryA},
};

/// The modules whose functions a builder reaches: the heap, locks and
/// random numbers. Anything else stays unresolved.
const MODULES: [&str; 5] =
    ["kernel32.dll", "ntdll.dll", "advapi32.dll", "bcryptprimitives.dll", "api-ms-win-core-synch-l1-2-0.dll"];

/// Where the image is mapped and ends, for [`report`].
static MAPPED: OnceLock<(usize, usize)> = OnceLock::new();

/// `Image::map`, after which a crash says where in Phoenix it was.
pub(crate) fn map(path: &Path) -> Image {
    let image = Image::map(path).unwrap();
    let end = image.sections().iter().map(|section| section.address + section.len).max().unwrap();
    if MAPPED.set((image.base(), end)).is_ok() {
        // SAFETY: the handler reads what it is given and the stack.
        unsafe { AddVectoredExceptionHandler(1, Some(report)) };
    }
    image
}

/// Prints an exception's kind, where it was and what of the image is on the
/// stack, and leaves it to others.
unsafe extern "system" fn report(exception: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system gives both, and the stack runs up from `Rsp`.
    unsafe {
        let (record, context) = (&*(*exception).ExceptionRecord, &*(*exception).ContextRecord);
        let &(base, end) = MAPPED.get().unwrap();
        let place = |address: usize| if (base..end).contains(&address) { format!("Phoenix+{:x}", address - base) } else { format!("{address:x}") };
        let kind = record.ExceptionCode as u32;
        if kind >= 0xc000_0000 {
            eprintln!("exception {kind:x} at {} {:x?}", place(context.Rip as usize), &record.ExceptionInformation[..2]);
            let top: usize;
            asm!("mov {}, gs:[8]", out(reg) top, options(nostack, preserves_flags, readonly));
            let on_stack = (context.Rsp as usize..top).step_by(8).map(|at| (at as *const usize).read());
            let shown: Vec<String> = on_stack.filter(|address| (base..end).contains(address)).take(40).map(place).collect();
            eprintln!("on the stack: {}", shown.join(" "));
        }
    }
    0
}

const IMPORTS: usize = 1;
const THREAD_STORAGE: usize = 9;

/// The address and size of a PE32+ data directory.
fn directory(image: &Image, index: usize) -> (usize, usize) {
    let nt = image.base() + image.read_u32(image.base() + 0x3c).unwrap_or(0) as usize;
    // SAFETY: a mapped image has its headers, and `Image` checked these.
    let field = |at: usize| unsafe { ((nt + 0x18 + 112 + index * 8 + at) as *const u32).read_unaligned() } as usize;
    (image.base() + field(0), field(4))
}

/// Runs `what` on a thread of its own, on which the functions of `image` can
/// run.
///
/// # Safety
/// Nothing else runs or reads the image, and `what` calls no more of it than
/// functions it hands what they take.
pub(crate) unsafe fn run(image: &Image, what: impl FnOnce() + Send) {
    // SAFETY: the caller's promise.
    unsafe { resolve(image) };
    std::thread::scope(|scope| {
        let done = scope.spawn(|| {
            // SAFETY: as above; the thread is this one.
            let given = unsafe { Storage::give(image) };
            what();
            drop(given);
        });
        done.join().unwrap();
    });
}

/// Fills in what `image` imports of [`MODULES`].
unsafe fn resolve(image: &Image) {
    // SAFETY: the import tables of a mapped image, which end with a zero.
    let text = |at: usize| unsafe { std::ffi::CStr::from_ptr(at as *const _) };
    let (mut module, _) = directory(image, IMPORTS);
    loop {
        let field = |at: usize| image.read_u32(module + at).unwrap() as usize;
        let (names, name, slots) = (field(0), field(12), field(16));
        if name == 0 {
            return;
        }
        module += 20;
        let name = text(image.base() + name);
        if !MODULES.iter().any(|wanted| name.to_string_lossy().eq_ignore_ascii_case(wanted)) {
            continue;
        }
        let names = image.base() + if names == 0 { slots } else { names };
        // SAFETY: modules of the system, and names that end with a zero.
        unsafe {
            let library = LoadLibraryA(name.as_ptr().cast());
            assert!(!library.is_null(), "{name:?}");
            let mut found = Vec::new();
            while let Some(entry) = image.read_usize(names + found.len()).filter(|&entry| entry != 0) {
                let wanted = if entry >> 63 != 0 { (entry & 0xffff) as *const u8 } else { (image.base() + entry + 2) as *const u8 };
                let address = GetProcAddress(library, wanted).map_or(entry, |function| function as usize);
                found.extend(address.to_le_bytes());
            }
            image.patch(image.base() + slots, &found).unwrap();
        }
    }
}

/// This thread's storage of the image, in a list of the storage of every
/// module that takes the system's place. It is put back in the end: the
/// system frees it with the thread.
struct Storage {
    before: *const usize,
    _list: Vec<usize>,
    _block: Vec<u128>,
}

impl Storage {
    /// The place of the image's storage in the list, past any the system
    /// gave.
    const PLACE: usize = 63;

    /// # Safety
    /// As for [`run`].
    unsafe fn give(image: &Image) -> Self {
        let (at, _) = directory(image, THREAD_STORAGE);
        let word = |index: usize| image.read_usize(at + index * 8).unwrap();
        let (start, end, index) = (word(0), word(1), word(2));
        let zeros = image.read_u32(at + 32).unwrap() as usize;
        let mut block = vec![0u128; (end - start + zeros).div_ceil(16)];
        let mut list = vec![0usize; Self::PLACE + 1];
        let before: *const usize;
        // SAFETY: the template lies in the image and fits the block. The
        // list this thread has is preceded by its length and a link, as
        // `TLS_VECTOR` has it, and holds that many entries.
        unsafe {
            std::ptr::copy_nonoverlapping(start as *const u8, block.as_mut_ptr().cast(), end - start);
            asm!("mov {}, gs:[0x58]", out(reg) before, options(nostack, preserves_flags, readonly));
            let length = before.sub(2).cast::<u32>().read() as usize;
            assert!((1..Self::PLACE).contains(&length), "{length} modules have storage on this thread");
            std::ptr::copy_nonoverlapping(before, list.as_mut_ptr(), length);
            list[Self::PLACE] = block.as_ptr() as usize;
            image.patch(index, &(Self::PLACE as u32).to_le_bytes()).unwrap();
            asm!("mov gs:[0x58], {}", in(reg) list.as_ptr(), options(nostack, preserves_flags));
        }
        Self { before, _list: list, _block: block }
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        // SAFETY: what this thread had, which is still there.
        unsafe { asm!("mov gs:[0x58], {}", in(reg) self.before, options(nostack, preserves_flags)) };
    }
}
