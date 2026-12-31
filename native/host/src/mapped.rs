//! Phoenix's own functions, run from an image that is mapped and never
//! started, so that a test can see what they make of what the host hands
//! them without a Discord running.
//!
//! `Image::map` leaves out what such a function may need: what the image
//! imports, the storage each of its threads has, and the C runtime linked
//! into it, whose locks Rust's standard library takes too.

use crate::code;
use iced_x86::Mnemonic;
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
pub(crate) fn map(path: &Path) -> &'static Image {
    let image: &'static Image = Box::leak(Box::new(Image::map(path).unwrap()));
    let end = image.sections().iter().map(|section| section.address + section.len).max().unwrap();
    if MAPPED.set((image.base(), end)).is_ok() {
        // SAFETY: the handler reads what it is given and the stack.
        unsafe { AddVectoredExceptionHandler(1, Some(report)) };
    }
    image
}

/// How a panic or a C++ exception is raised, which someone may catch.
const THROWN: u32 = 0xe06d_7363;

/// Prints an exception's kind, where it was and what of the image is on the
/// stack. Phoenix would try again and again after most.
unsafe extern "system" fn report(exception: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system gives both, and the stack runs up from `Rsp`.
    unsafe {
        let (record, context) = (&*(*exception).ExceptionRecord, &*(*exception).ContextRecord);
        let &(base, end) = MAPPED.get().unwrap();
        let own = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize;
        let place = |address: usize| match address {
            at if (base..end).contains(&at) => format!("Phoenix+{:x}", at - base),
            at if (own..own + 0x1000_0000).contains(&at) => format!("test+{:x}", at - own),
            at => format!("{at:x}"),
        };
        let kind = record.ExceptionCode as u32;
        if kind >= 0xc000_0000 {
            eprintln!("exception {kind:x} at {}, address {}, Phoenix is at {base:x}", place(context.Rip as usize), place(record.ExceptionInformation[1]));
            let top: usize;
            asm!("mov {}, gs:[8]", out(reg) top, options(nostack, preserves_flags, readonly));
            let on_stack = (context.Rsp as usize..top).step_by(8).map(|at| (at as *const usize).read());
            let shown: Vec<String> = on_stack.map(place).filter(|place| place.contains('+')).take(60).collect();
            eprintln!("on the stack: {}", shown.join(" "));
            eprintln!("{}", std::backtrace::Backtrace::force_capture());
            if kind != THROWN {
                std::process::abort();
            }
        }
    }
    0
}

const IMPORTS: usize = 1;
const THREAD_STORAGE: usize = 9;

/// What the field at `offset` of a mapped image's optional header points at.
fn header(image: &Image, offset: usize) -> usize {
    // SAFETY: a mapped image has its headers, and `Image` checked these.
    let field = |at: usize| unsafe { ((image.base() + at) as *const u32).read_unaligned() } as usize;
    image.base() + field(field(0x3c) + 0x18 + offset)
}

/// A PE32+ data directory.
fn directory(image: &Image, index: usize) -> usize {
    header(image, 112 + index * 8)
}

/// Runs `what` on a thread of its own, on which the functions of `image` can
/// run. The thread is left waiting: what Phoenix would do as one ends needs
/// more of Phoenix than there is.
///
/// # Safety
/// Nothing else runs or reads the image, and `what` calls no more of it than
/// functions it hands what they take. Once in a process.
pub(crate) unsafe fn run(image: &'static Image, what: impl FnOnce() + Send + 'static) {
    // SAFETY: the caller's promise.
    unsafe { resolve(image) };
    let (done, waits) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: as above; the storage is this thread's.
        unsafe {
            give_storage(image);
            start_runtime(image);
        }
        done.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(what))).unwrap();
        loop {
            std::thread::park();
        }
    });
    if let Err(panic) = waits.recv().unwrap() {
        std::panic::resume_unwind(panic);
    }
}

/// Starts the C runtime of `image`, as its entry point does first:
/// `__scrt_initialize_crt(exe)`, then `_initterm_e` with the runtime's own
/// table. The one after that, with what Phoenix sets up, is left out.
unsafe fn start_runtime(image: &Image) {
    const ENTRY_POINT: usize = 16;
    // `call __security_init_cookie`, then a jump to that function.
    let entry = code::function(image, header(image, ENTRY_POINT)).unwrap();
    let main = entry.iter().find(|instruction| instruction.mnemonic() == Mnemonic::Jmp).unwrap().near_branch64();
    let calls = code::calls(&code::function(image, main as usize).unwrap());
    assert_eq!(calls[0].args[0], code::Value::Immediate(1), "the entry point does not start the C runtime first");
    let (first, last, table) = calls
        .iter()
        .find_map(|call| match call.args {
            [code::Value::Static(first), code::Value::Static(last), ..] => Some((first, last, call.target)),
            _ => None,
        })
        .unwrap();
    // SAFETY: the runtime's own functions, as it calls them.
    unsafe {
        assert!(std::mem::transmute::<usize, unsafe extern "C" fn(i32) -> bool>(calls[0].target)(1));
        assert_eq!(std::mem::transmute::<usize, unsafe extern "C" fn(usize, usize) -> i32>(table)(first, last), 0);
    }
}

/// Fills in what `image` imports of [`MODULES`].
unsafe fn resolve(image: &Image) {
    // SAFETY: the import tables of a mapped image, which end with a zero.
    let text = |at: usize| unsafe { std::ffi::CStr::from_ptr(at as *const _) };
    let mut module = directory(image, IMPORTS);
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

/// Gives this thread its storage of `image`: in a copy of the list of the
/// storage each module has on it, which takes the system's place.
///
/// # Safety
/// As for [`run`], and the thread never ends.
unsafe fn give_storage(image: &Image) {
    // The storage's place in the list, past any the system gave.
    const PLACE: usize = 63;
    let at = directory(image, THREAD_STORAGE);
    let word = |index: usize| image.read_usize(at + index * 8).unwrap();
    let (start, end, index) = (word(0), word(1), word(2));
    let zeros = image.read_u32(at + 32).unwrap() as usize;
    let block = Box::leak(vec![0u128; (end - start + zeros).div_ceil(16)].into_boxed_slice());
    let list = Box::leak(Box::new([0usize; PLACE + 1]));
    // SAFETY: the template lies in the image and fits the block. The list
    // this thread has is preceded by its length and a link, as `TLS_VECTOR`
    // has it, and holds that many entries.
    unsafe {
        std::ptr::copy_nonoverlapping(start as *const u8, block.as_mut_ptr().cast(), end - start);
        let before: *const usize;
        asm!("mov {}, gs:[0x58]", out(reg) before, options(nostack, preserves_flags, readonly));
        let length = before.sub(2).cast::<u32>().read() as usize;
        assert!((1..PLACE).contains(&length), "{length} modules have storage on this thread");
        std::ptr::copy_nonoverlapping(before, list.as_mut_ptr(), length);
        list[PLACE] = block.as_ptr() as usize;
        image.patch(index, &(PLACE as u32).to_le_bytes()).unwrap();
        asm!("mov gs:[0x58], {}", in(reg) list.as_ptr(), options(nostack, preserves_flags));
    }
}
