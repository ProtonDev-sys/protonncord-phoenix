//! Phoenix's own Mention item, in the menus of people it leaves it out of.
//!
//! Phoenix has it in servers and group DMs. Whoever opens a person's menu
//! gives its builder a host object, which makes the items the builder has
//! no code for when asked: Mention is a request with the channel to write
//! in and the text to write. The item writes it in the open chat's message
//! box when clicked. Here the same is asked in a DM.

use super::*;
use crate::tweaks::Tweak;
use iced_x86::Instruction;

/// The builder asking for it: `mov qword [r8], 6`, the request's kind (see
/// [`asks_at`]).
const ASKS: Pattern = Pattern::new("49 C7 00 06 00 00 00");
/// The request for a Mention.
const MENTION: usize = 6;
/// Where the object's vtable has the function that makes items, and the
/// one that names the open channel.
const MAKES_ITEMS: usize = 0x70;
const OPEN_CHANNEL: usize = 0x28;
/// The text's template, `<@{}>`, as Rust compiles it.
const TEXT: &[u8] = b"\x02<@\xc0\x01>";
/// More room than any request takes, in words.
const REQUEST: usize = 32;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Mention in DMs",
    sites: &["menu_mention"],
    find: find_sites,
    check,
    install: allow,
};

pub(crate) const PATTERNS: [Pattern; 1] = [ASKS];

/// The image's first and last address, once the request was checked.
static IMAGE: OnceLock<(usize, usize)> = OnceLock::new();

/// Whether the [`ASKS`] at `at` in `body` asks the object for a Mention: the
/// channel (`[r8 + 8]`, 16 bytes) and the text (`[r8 + 0x18]`, 16 bytes, and
/// `[r8 + 0x28]`) are stored in the request too, and `mov rax, [vtable +
/// 0x70]` loads the function that is called with it. The vtable is loaded
/// from the frame until 2.0.102228, and kept in a register in 2.0.102306.
fn asks_at(body: &[Instruction], at: usize) -> bool {
    use iced_x86::{FlowControl, Mnemonic};
    let Some(kind) = body.iter().position(|instruction| instruction.ip() as usize == at) else { return false };
    let leaves = |instruction: &Instruction| instruction.flow_control() != FlowControl::Next;
    let start = body[..kind].iter().rposition(leaves).map_or(0, |index| index + 1);
    let Some(call) = body[kind..].iter().position(leaves).map(|index| kind + index) else { return false };
    let run = &body[start..call];
    let stores = |offset: usize, size: usize| {
        run.iter().any(|instruction| {
            instruction.op0_kind() == OpKind::Memory
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register().size() == size
                && code::displacement(instruction, Register::R8) == Some(offset)
        })
    };
    let makes = code::last_write(run, run.len(), Register::RAX).is_some_and(|write| {
        run[write].code() == Code::Mov_r64_rm64
            && run[write].op1_kind() == OpKind::Memory
            && code::displacement(&run[write], run[write].memory_base()) == Some(MAKES_ITEMS)
    });
    matches!(body[call].mnemonic(), Mnemonic::Call) && stores(8, 16) && stores(0x18, 16) && stores(0x28, 8) && makes
}

/// Where `function` asks for a Mention.
fn asks_in(image: &Image, function: usize) -> Option<usize> {
    let body = code::function(image, function)?;
    let code = image.function_code(function)?;
    ASKS.find_in(code).into_iter().map(|offset| function + offset).find(|&at| asks_at(&body, at))
}

fn find_sites(image: &Image) -> Vec<Site> {
    let mut asking: Vec<usize> =
        image.scan(ASKS).into_iter().filter_map(|at| image.function(at).map(|(start, _)| start)).collect();
    asking.dedup();
    vec![unique(asking.into_iter().filter(|&function| asks_in(image, function).is_some()), "Mention")]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let &[builder] = sites else { return Err("one site is needed".into()) };
    // The last thing done before the request is stored is to write its text.
    let asks = asks_in(image, builder);
    let body = code::function(image, builder);
    let writes = asks.zip(body).and_then(|(asks, body)| {
        let before = |call: &code::Call| call.at < asks && asks - call.at < 0x40;
        code::calls(&body).into_iter().rfind(before)
    });
    let written = writes.is_some_and(|call| code::loads_text(image, call.target, TEXT).is_some());
    written.then_some(()).ok_or_else(|| "how a person's menu asks for Mention changed".into())
}

unsafe fn allow(image: &Image, _: &[usize]) -> Result<(), String> {
    let _ = IMAGE.set((image.base(), image.base() + image.build().2 as usize));
    Ok(())
}

type MakesFn = unsafe extern "C" fn(*mut [usize; 3], usize, *mut [usize; REQUEST]) -> Ptr;

/// The object a menu's builder was given, if that is what `object` and
/// `vtable` are. They come from the builder's arguments, whose places are
/// checked for the menus' IDs but not for these.
fn host(object: usize, vtable: usize) -> Option<(usize, usize)> {
    let &(start, end) = IMAGE.get()?;
    let within = |address: usize| (start..end).contains(&address);
    if object < 0x10000 || !object.is_multiple_of(8) || !within(vtable) {
        return None;
    }
    let words = protoncord_hook::memory::read(vtable, MAKES_ITEMS + 8)?;
    let word = |at: usize| words[at..].first_chunk().map(|bytes| usize::from_le_bytes(*bytes)).unwrap_or(0);
    let shaped = word(8) <= 0x100 && word(16) == 8 && (0x18..=MAKES_ITEMS).step_by(8).all(|slot| within(word(slot)));
    shaped.then_some((object, vtable))
}

/// The channel open beside the menu, by the object's own answer.
///
/// # Safety
/// `host` must have made them, from a builder still being called.
#[cfg(target_arch = "x86_64")]
unsafe fn open_channel((object, vtable): (usize, usize)) -> Option<u64> {
    let (named, channel): (usize, u64);
    // SAFETY: `fn(&self) -> Option<ChannelId>`, which returns the tag and
    // the channel in two registers, as no `extern "C"` function does.
    unsafe {
        std::arch::asm!(
            "sub rsp, 0x20",
            "call r10",
            "add rsp, 0x20",
            in("r10") ((vtable + OPEN_CHANNEL) as *const usize).read(),
            in("rcx") object,
            lateout("rax") named,
            lateout("rdx") channel,
            clobber_abi("C"),
        );
    }
    (named & 1 == 1).then_some(channel)
}

#[cfg(not(target_arch = "x86_64"))]
unsafe fn open_channel(_: (usize, usize)) -> Option<u64> {
    None
}

/// Puts Mention under Profile in the menu of `user` in `list`, if a DM is
/// open and Phoenix put no Mention there.
///
/// # Safety
/// `list` must be the `Vec` of items the person's menu's builder returned,
/// and `object` and `vtable` the arguments it was given, on Phoenix's UI
/// thread before it is told of the list.
pub(super) unsafe fn add(list: Ptr, user: u64, object: usize, vtable: usize) {
    // SAFETY: passed on from the caller.
    let _ = std::panic::catch_unwind(|| unsafe {
        add_to(list, user, (object, vtable), |channel| crate::events::channel_kind(channel) == Some(DM))
    });
}

/// Discord's channel type for a DM. In every other channel Phoenix decides,
/// by whether the account can write there.
const DM: i64 = 1;

pub(super) unsafe fn add_to(list: Ptr, user: u64, (object, vtable): (usize, usize), is_dm: impl Fn(u64) -> bool) -> Option<()> {
    let host = host(object, vtable)?;
    // SAFETY: passed on from the caller; `host` checked the object.
    unsafe {
        let ids = fold::ids(list)?;
        let named = |name: &str| ids.iter().position(|id| id.as_deref().is_some_and(|id| id.strip_prefix("row-").unwrap_or(id) == name));
        if named("mention").is_some() {
            return None;
        }
        let profile = named("user-profile")?;
        let channel = open_channel(host).filter(|&channel| is_dm(channel))?;
        let mut made = ask(host, channel, user)?;
        // Phoenix gives it its ID, as here, once the object has made it.
        let mut item = fold::take_only(&mut made)?;
        APPEND.get()?(list, fold::identified(&mut item, "row-mention").0.as_mut_ptr().cast());
        move_last(list, profile + 1);
    }
    Some(())
}

/// The items the object makes for a Mention of `user` in `channel`.
unsafe fn ask((object, vtable): (usize, usize), channel: u64, user: u64) -> Option<[usize; 3]> {
    let text = format!("<@{user}>");
    let written = fold::room(text.len())?;
    let mut request = [0usize; REQUEST];
    let mut made = [0usize, 8, 0];
    // SAFETY: `fn(&self, Request) -> Vec<Item>`. The request holds an
    // `Option` of the channel, then the text as a `String` of Phoenix's
    // allocator, which the function takes.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), written, text.len());
        request[..6].copy_from_slice(&[MENTION, 1, channel as usize, text.len(), written as usize, text.len()]);
        let makes: MakesFn = std::mem::transmute(((vtable + MAKES_ITEMS) as *const usize).read());
        makes(&raw mut made, object, &raw mut request);
    }
    Some(made)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Lets an object be anywhere, as one of a test's is in no image.
    pub(in super::super) fn anywhere() {
        let _ = IMAGE.set((0, usize::MAX));
    }

    #[test]
    fn finds_mention_on_every_windows_build() {
        for path in crate::windows_builds() {
            let image = Image::open(&path, None).unwrap();
            let found = find_sites(&image).remove(0).and_then(|site| check(&image, &[site]).map(|()| site - image.base()));
            eprintln!("{}: {found:x?}", path.display());
            assert!(found.is_ok() || !fold::tests::orders_menus(&path), "{}: {found:x?}", path.display());
        }
    }

    #[test]
    fn an_argument_that_is_no_object_is_not_called() {
        assert_eq!(host(0, 0), None);
        let words = [0usize; 32];
        let _ = IMAGE.set((words.as_ptr() as usize, words.as_ptr_range().end as usize));
        assert_eq!(host(&raw const words as usize, words.as_ptr() as usize), None);
        assert_eq!(host(&raw const words as usize, 1), None);
    }
}
