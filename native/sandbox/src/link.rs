//! A link joins one thread in the host to one thread in a plugin's process,
//! over a pair of pipes only the two of them hold.
//!
//! A call down a link is answered by the thread at its other end, and while
//! the caller waits it answers the calls that thread makes back. So a
//! callback the host makes on Phoenix's UI thread, and every host function
//! the plugin calls from inside it, run on that same UI thread, as they
//! would if the plugin were a DLL in the host, and a plugin's own threads
//! keep theirs.

use crate::wire::{HEADER, Malformed, Reader, Writer};
use std::{
    cell::Cell,
    io,
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
        HANDLE_FLAG_INHERIT, SetHandleInformation,
    },
    Storage::FileSystem::{ReadFile, WriteFile},
    System::{Pipes::CreatePipe, Threading::GetCurrentProcess},
};

const CALL: u8 = 0;
const RETURN: u8 = 1;
/// Larger than anything the plugin API carries (a 500 MiB encrypted
/// bundle and its framing), small enough that a plugin cannot make the
/// host allocate without bound.
const LARGEST_FRAME: usize = 516 << 20;
const PIPE_BUFFER: u32 = 16 << 10;
/// How much of a frame is made room for at a time: what the other side
/// has sent, not what it says it will.
const STEP: usize = 1 << 20;
/// How much of a frame is asked for before its length is known. Nearly
/// every one is shorter, and arrives whole in one read.
const FIRST: usize = 1 << 10;
/// How deep calls may be answered inside one another on one thread. A
/// plugin that answers every call with another call would otherwise walk
/// the host's thread off the end of its stack.
pub const DEEPEST: u32 = 8;

/// How many calls this thread is in the middle of answering.
pub fn depth() -> u32 {
    DEPTH.get()
}

/// How much one side may make the other hold at once, across every link
/// that shares it.
pub struct Budget {
    held: AtomicUsize,
    limit: usize,
}

impl Budget {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self { held: AtomicUsize::new(0), limit })
    }

    /// Room for `bytes` more, given back when the result is dropped.
    // Newer Rust calls it `try_update`; the workspace builds from 1.89 on.
    #[allow(deprecated)]
    pub fn reserve(self: &Arc<Self>, bytes: usize) -> Result<Reserved, Gone> {
        self.held
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |held| {
                held.checked_add(bytes).filter(|total| *total <= self.limit)
            })
            .map_err(|_| Gone)?;
        Ok(Reserved(Some((Arc::clone(self), bytes))))
    }
}

/// Room taken from a [`Budget`].
pub struct Reserved(Option<(Arc<Budget>, usize)>);

impl Drop for Reserved {
    fn drop(&mut self) {
        if let Some((budget, bytes)) = self.0.take() {
            budget.held.fetch_sub(bytes, Ordering::AcqRel);
        }
    }
}

/// The other side is gone, or sent something that is not the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gone;

impl From<Malformed> for Gone {
    fn from(_: Malformed) -> Self {
        Self
    }
}

/// Answers a call: reads its arguments and writes its result.
pub type Serve<'a> = &'a dyn Fn(u16, &mut Reader<'_>, &mut Writer) -> Result<(), Malformed>;

pub struct Link {
    read: HANDLE,
    write: HANDLE,
    /// What the frames received here are counted against, if anything.
    budget: Option<Arc<Budget>>,
}

// SAFETY: pipe handles may be used from any thread. A link is used by one
// thread at a time: the one that owns it, or the one serving it.
unsafe impl Send for Link {}
unsafe impl Sync for Link {}

thread_local! {
    /// The link this thread is answering a call on, and whose it is.
    static SERVING: Cell<(u64, *const Link)> = const { Cell::new((0, std::ptr::null())) };
    /// How many calls this thread is in the middle of answering.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// One more call being answered on this thread, until dropped.
struct Deeper;

impl Deeper {
    fn enter() -> Result<Self, Gone> {
        let depth = DEPTH.get();
        if depth >= DEEPEST {
            return Err(Gone);
        }
        DEPTH.set(depth + 1);
        Ok(Self)
    }
}

impl Drop for Deeper {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get().saturating_sub(1));
    }
}

/// Restores what the thread was serving before, on every way out.
struct Restore((u64, *const Link));

impl Drop for Restore {
    fn drop(&mut self) {
        SERVING.set(self.0);
    }
}

/// The far ends of a new link, as handles in this process.
pub struct FarEnds {
    pub read: HANDLE,
    pub write: HANDLE,
}

impl FarEnds {
    /// Lets a child process inherit both ends.
    pub fn inheritable(&self) -> io::Result<()> {
        for handle in [self.read, self.write] {
            // SAFETY: both handles are live and owned by this value.
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Moves both ends into `process`, returning what they are called there.
    // A handle is a number Windows looks up, whatever its type says.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn give(self, process: HANDLE) -> io::Result<(u64, u64)> {
        let mut given = [0u64; 2];
        let mut failed = None;
        for (slot, handle) in given.iter_mut().zip([self.read, self.write]) {
            let mut theirs: HANDLE = null_mut();
            // SAFETY: `handle` is owned here and closed by the call whether
            // or not it succeeds; `process` is a live process handle.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    handle,
                    process,
                    &mut theirs,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE,
                )
            };
            if ok == 0 {
                failed.get_or_insert_with(io::Error::last_os_error);
            }
            *slot = theirs as u64;
        }
        std::mem::forget(self);
        failed.map_or(Ok((given[0], given[1])), Err)
    }
}

impl Drop for FarEnds {
    fn drop(&mut self) {
        // SAFETY: both handles are owned by this value and closed once.
        unsafe {
            CloseHandle(self.read);
            CloseHandle(self.write);
        }
    }
}

impl Link {
    /// A new link: this end, and the ends for the other process.
    pub fn new() -> io::Result<(Self, FarEnds)> {
        let pipe = || {
            let (mut read, mut write) = (null_mut(), null_mut());
            // SAFETY: both slots are writable; the handles are not
            // inheritable and belong to whoever takes them below.
            if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), PIPE_BUFFER) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok((read, write))
        };
        let (near_read, far_write) = pipe()?;
        let far_write = FarEnds { read: null_mut(), write: far_write };
        let near_read = Self { read: near_read, write: null_mut(), budget: None };
        let (far_read, near_write) = pipe()?;
        let (near, far) = (
            Self { read: near_read.read, write: near_write, budget: None },
            FarEnds { read: far_read, write: far_write.write },
        );
        std::mem::forget((near_read, far_write));
        Ok((near, far))
    }

    /// # Safety
    /// Both must be pipe handles this process owns and uses nowhere else.
    pub unsafe fn from_handles(read: u64, write: u64) -> Self {
        Self { read: read as HANDLE, write: write as HANDLE, budget: None }
    }

    /// Counts what is received here against `budget`: a frame there is no
    /// room for ends the link.
    pub fn limited(mut self, budget: &Arc<Budget>) -> Self {
        self.budget = Some(Arc::clone(budget));
        self
    }

    fn send(&self, kind: u8, mut frame: Writer) -> Result<(), Gone> {
        let length = u32::try_from(frame.0.len() - HEADER).map_err(|_| Gone)?;
        frame.0[..4].copy_from_slice(&length.to_le_bytes());
        frame.0[4] = kind;
        let mut rest = &frame.0[..];
        while !rest.is_empty() {
            let mut written = 0;
            let chunk = rest.len().min(1 << 30) as u32;
            // SAFETY: the buffer is readable for `chunk` bytes.
            if unsafe { WriteFile(self.write, rest.as_ptr(), chunk, &mut written, null_mut()) } == 0
                || written == 0
            {
                return Err(Gone);
            }
            rest = &rest[written as usize..];
        }
        Ok(())
    }

    /// Reads what there is into `buffer`, waiting for the first of it, and
    /// says how much that was.
    fn some(&self, buffer: &mut [u8]) -> Result<usize, Gone> {
        let mut read = 0;
        let chunk = buffer.len().min(1 << 30) as u32;
        // SAFETY: the buffer is writable for `chunk` bytes.
        if unsafe { ReadFile(self.read, buffer.as_mut_ptr(), chunk, &mut read, null_mut()) } == 0 || read == 0 {
            return Err(Gone);
        }
        Ok(read as usize)
    }

    fn receive(&self) -> Result<(u8, Vec<u8>, Reserved), Gone> {
        let mut first = [0u8; FIRST];
        let mut arrived = 0;
        while arrived < HEADER {
            arrived += self.some(&mut first[arrived..])?;
        }
        let (header, start) = first[..arrived].split_at(HEADER);
        let length = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
        // Each side sends one frame and waits for the other's: there is
        // never a second behind the first.
        if length > LARGEST_FRAME || start.len() > length {
            return Err(Gone);
        }
        let reserved = match &self.budget {
            Some(budget) => budget.reserve(length)?,
            None => Reserved(None),
        };
        // Room is made as the bytes arrive: a header that promises more
        // than is ever sent costs nothing.
        let mut payload = start.to_vec();
        while payload.len() < length {
            let from = payload.len();
            payload.resize(from + (length - from).min(STEP), 0);
            let mut at = from;
            while at < payload.len() {
                at += self.some(&mut payload[at..])?;
            }
        }
        Ok((header[4], payload, reserved))
    }

    fn answer(&self, owner: u64, payload: &[u8], serve: Serve<'_>) -> Result<(), Gone> {
        let _deeper = Deeper::enter()?;
        let mut reader = Reader::new(payload);
        let method = reader.u16()?;
        let mut reply = Writer::new();
        {
            let _restore = Restore(SERVING.replace((owner, self)));
            serve(method, &mut reader, &mut reply)?;
        }
        self.send(RETURN, reply)
    }

    /// Calls `method` with the arguments in `request` and waits for its
    /// result, answering with `serve` whatever the other thread calls back
    /// in the meantime.
    pub fn call(&self, owner: u64, request: Writer, serve: Serve<'_>) -> Result<Vec<u8>, Gone> {
        self.send(CALL, request)?;
        loop {
            match self.receive()? {
                (RETURN, payload, _) => return Ok(payload),
                (CALL, payload, _held) => self.answer(owner, &payload, serve)?,
                _ => return Err(Gone),
            }
        }
    }

    /// Answers calls until the other side goes away.
    pub fn serve(&self, owner: u64, serve: Serve<'_>) -> Gone {
        loop {
            match self.receive() {
                Ok((CALL, payload, _held)) => {
                    if let Err(gone) = self.answer(owner, &payload, serve) {
                        return gone;
                    }
                }
                _ => return Gone,
            }
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // SAFETY: both handles are owned by this value and closed once. A
        // null one, from a link that was never completed, is refused.
        unsafe {
            CloseHandle(self.read);
            CloseHandle(self.write);
        }
    }
}

/// A new request for `method`.
pub fn request(method: u16) -> Writer {
    let mut writer = Writer::new();
    writer.u16(method);
    writer
}

/// Runs `call` on the link this thread is answering `owner` on, if it is.
pub fn if_serving<T>(owner: u64, call: impl FnOnce(&Link) -> T) -> Option<T> {
    let (serving, link) = SERVING.get();
    if serving != owner || link.is_null() {
        return None;
    }
    // SAFETY: the link is borrowed by the `answer` further up this thread's
    // stack for as long as it is recorded here.
    Some(call(unsafe { &*link }))
}

/// A handle's number as text, for a command line.
pub fn handle_text(handle: HANDLE) -> String {
    format!("{:x}", handle as usize)
}

pub fn parse_handle(text: &str) -> Option<u64> {
    u64::from_str_radix(text, 16).ok().filter(|&handle| handle != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Both ends of a link in one process.
    fn ends() -> (Link, Link) {
        let (near, far) = Link::new().unwrap();
        // SAFETY: the far ends are owned by nothing else once forgotten.
        let other = unsafe { Link::from_handles(far.read as u64, far.write as u64) };
        std::mem::forget(far);
        (near, other)
    }

    #[test]
    fn a_call_is_answered_and_calls_back_run_on_the_calling_thread() {
        let (near, far) = ends();
        let far = Arc::new(far);
        let caller = std::thread::current().id();
        let served = {
            let far = Arc::clone(&far);
            std::thread::spawn(move || {
                far.serve(1, &|method, arguments, reply| {
                    assert_eq!(method, 10);
                    let value = arguments.u32()?;
                    // Ask the caller to double it, down the same link.
                    let mut back = request(20);
                    back.u32(value);
                    let doubled = if_serving(1, |link| link.call(1, back, &|_, _, _| Err(Malformed)))
                        .expect("serving")
                        .expect("answered");
                    reply.bytes(&doubled);
                    Ok(())
                })
            })
        };
        let mut call = request(10);
        call.u32(21);
        let answer = near
            .call(1, call, &|method, arguments, reply| {
                assert_eq!(method, 20);
                assert_eq!(std::thread::current().id(), caller);
                reply.u32(arguments.u32()? * 2);
                Ok(())
            })
            .unwrap();
        let mut reader = Reader::new(&answer);
        assert_eq!(Reader::new(reader.bytes().unwrap()).u32(), Ok(42));
        assert!(if_serving(1, |_| ()).is_none());
        drop(near);
        assert_eq!(served.join().unwrap(), Gone);
    }

    #[test]
    fn a_frame_there_is_no_room_for_ends_the_link_before_it_is_read() {
        let (near, far) = ends();
        let budget = Budget::new(1000);
        let far = far.limited(&budget);
        let held = budget.reserve(600).unwrap();
        let served = std::thread::spawn(move || far.serve(1, &|_, _, reply| {
            reply.u8(1);
            Ok(())
        }));
        // 300 bytes fit beside the 600 held; 500 do not.
        let mut small = request(1);
        small.bytes(&[0; 300]);
        assert!(near.call(1, small, &|_, _, _| Ok(())).is_ok());
        let mut large = request(1);
        large.bytes(&[0; 500]);
        assert_eq!(near.call(1, large, &|_, _, _| Ok(())), Err(Gone));
        assert_eq!(served.join().unwrap(), Gone);
        drop(held);
        assert!(budget.reserve(1000).is_ok(), "what was held is given back");
    }

    #[test]
    fn a_size_that_is_promised_and_never_sent_takes_no_room() {
        let (near, far) = ends();
        // A header for the largest frame there is, and then nothing.
        let mut header = (LARGEST_FRAME as u32).to_le_bytes().to_vec();
        header.push(CALL);
        let mut written = 0;
        // SAFETY: the buffer is readable for its length.
        unsafe { WriteFile(near.write, header.as_ptr(), header.len() as u32, &mut written, null_mut()) };
        let served = std::thread::spawn(move || far.serve(1, &|_, _, _| Ok(())));
        std::thread::sleep(std::time::Duration::from_millis(150));
        drop(near);
        assert_eq!(served.join().unwrap(), Gone);
    }

    #[test]
    fn calls_answered_inside_one_another_stop_before_the_stack_does() {
        /// Answers the call being served on this thread with another call.
        fn again() -> Result<(), Malformed> {
            if_serving(1, |link| link.call(1, request(1), &|_, _, _| again()))
                .expect("serving")
                .map(|_| ())
                .map_err(|_| Malformed)
        }
        let (near, far) = ends();
        let served = std::thread::spawn(move || far.serve(1, &|_, _, _| again()));
        // Each side answers every call by calling the other, for ever: the
        // far side gives up first, and its link goes with it.
        assert_eq!(near.call(1, request(1), &|_, _, _| again()), Err(Gone));
        assert_eq!(served.join().unwrap(), Gone);
        assert_eq!(DEPTH.get(), 0);
    }

    #[test]
    fn a_call_fails_when_the_other_side_is_gone() {
        let (near, far) = ends();
        drop(far);
        assert_eq!(near.call(1, request(1), &|_, _, _| Ok(())), Err(Gone));
    }

    #[test]
    fn large_messages_arrive_whole() {
        let (near, far) = ends();
        let served = std::thread::spawn(move || {
            far.serve(1, &|_, arguments, reply| {
                reply.u64(arguments.bytes()?.iter().map(|&byte| u64::from(byte)).sum());
                Ok(())
            })
        });
        let data: Vec<u8> = (0..5_000_000u32).map(|at| at as u8).collect();
        let mut call = request(1);
        call.bytes(&data);
        let answer = near.call(1, call, &|_, _, _| Ok(())).unwrap();
        assert_eq!(
            Reader::new(&answer).u64(),
            Ok(data.iter().map(|&byte| u64::from(byte)).sum())
        );
        drop(near);
        served.join().unwrap();
    }
}
