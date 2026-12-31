use iced_x86::{Code, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, Pattern, memory};
use protoncord_phoenix_api::{ERROR, INVALID_STATE, OK, Status};
use std::{
    mem::size_of,
    sync::{
        Condvar, LazyLock, Mutex, OnceLock, PoisonError,
        atomic::{AtomicIsize, AtomicU32, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    Graphics::Dwm::{DWMWA_BORDER_COLOR, DwmSetWindowAttribute},
    Graphics::Gdi::InvalidateRect,
    System::Threading::GetCurrentProcessId,
    UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GWLP_USERDATA, GetClassNameW, GetForegroundWindow, GetWindow,
        GetWindowLongPtrW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_USER,
    },
};

static FOUND: AtomicIsize = AtomicIsize::new(0);
static WINDOW_SIGNAL: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

/// Wakes [`wait_for_main_window`] immediately when GPUI creates a window target.
pub(crate) fn notify_window_created() {
    let (lock, condvar) = &WINDOW_SIGNAL;
    let mut generation = lock.lock().unwrap_or_else(PoisonError::into_inner);
    *generation = generation.wrapping_add(1);
    condvar.notify_all();
}

pub(crate) fn handle() -> HWND {
    FOUND.load(Ordering::Acquire) as HWND
}

/// The dots per inch of the display Phoenix's window is on: 96 at 100%
/// scaling.
pub(crate) fn dpi() -> Option<u32> {
    let window = handle();
    if window.is_null() {
        return None;
    }
    // SAFETY: only reads the window's DPI.
    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(window) };
    (dpi > 0).then_some(dpi)
}

/// How wide and how tall the inside of Phoenix's window is, in the pixels
/// its layout counts in: the screen's, less the display's scaling.
pub(crate) fn client_size() -> Option<(f32, f32)> {
    use windows_sys::Win32::{
        Foundation::RECT,
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::GetClientRect},
    };
    let window = handle();
    if window.is_null() {
        return None;
    }
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: both calls only read the window; `rect` receives its size.
    let dpi = unsafe {
        if GetClientRect(window, &raw mut rect) == 0 {
            return None;
        }
        GetDpiForWindow(window)
    };
    let (width, height) = ((rect.right - rect.left) as f32, (rect.bottom - rect.top) as f32);
    let scale = 96.0 / dpi as f32;
    (width > 0.0 && height > 0.0 && dpi > 0).then_some((width * scale, height * scale))
}

/// Shows a notification from Windows' notification area, under an icon
/// that is this window's and `id`'s. `tip` is what the icon says of itself.
pub(crate) fn balloon(id: u32, tip: &str, title: &str, body: &str) -> Result<(), &'static str> {
    show_balloon(id, tip, title, body, false)
}

/// As [`balloon`], but Windows plays no sound for it: for one shown in
/// place of Phoenix's own notification, whose sound Phoenix plays itself.
pub(crate) fn quiet_balloon(id: u32, tip: &str, title: &str, body: &str) -> Result<(), &'static str> {
    show_balloon(id, tip, title, body, true)
}

fn show_balloon(id: u32, tip: &str, title: &str, body: &str, quiet: bool) -> Result<(), &'static str> {
    use windows_sys::Win32::UI::{
        Shell::{NIF_ICON, NIF_INFO, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW},
        WindowsAndMessaging::{IDI_APPLICATION, LoadIconW},
    };
    use zeroize::Zeroize;
    /// As much of `source` as fits, cut between characters.
    fn copy<const N: usize>(target: &mut [u16; N], source: &str) {
        let mut index = 0;
        for c in source.chars() {
            let mut units = [0; 2];
            let units = c.encode_utf16(&mut units);
            if index + units.len() >= N {
                break;
            }
            target[index..index + units.len()].copy_from_slice(units);
            index += units.len();
        }
    }
    let mut data = NOTIFYICONDATAW::default();
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = handle();
    data.uID = id;
    if data.hWnd.is_null() {
        return Err("Phoenix window is unavailable");
    }
    data.uFlags = NIF_ICON | NIF_TIP | NIF_INFO;
    data.dwInfoFlags = if quiet { NIIF_INFO | NIIF_NOSOUND } else { NIIF_INFO };
    copy(&mut data.szTip, tip);
    copy(&mut data.szInfoTitle, title);
    copy(&mut data.szInfo, body);
    // SAFETY: the data is whole and names a live window; the icon is one
    // of Windows' own.
    let shown = unsafe {
        data.hIcon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
        Shell_NotifyIconW(NIM_MODIFY, &data) != 0 || Shell_NotifyIconW(NIM_ADD, &data) != 0
    };
    // The text can be a decrypted message: no copy of it stays behind.
    data.szInfoTitle.zeroize();
    data.szInfo.zeroize();
    shown.then_some(()).ok_or("could not display the notification")
}
static REFRESH_TOKEN_OFFSET: AtomicUsize = AtomicUsize::new(0);
/// The forced redraw message, `WM_USER + 5` until 2.0.101989's `WM_USER + 4`.
static REFRESH_MESSAGE: AtomicU32 = AtomicU32::new(WM_USER + 5);

/// Phoenix's window procedure only accepts its forced redraw message,
/// `WM_USER + 5`, when wParam equals a per-window validation number. Find the
/// message-range check (`lea eax, [msg - 0x401]; cmp eax, 0x13; ja; bt`)
/// followed by a compare of wParam with a field of the window's state
/// (`cmp r14, [rdx + offset]` in 2208; 2498 first reloads the state from
/// its frame, and 2.0.101321 wParam too) and keep that field offset. Without it, a redraw only
/// repaints the previous frame.
pub(crate) const CHECK: Pattern =
    Pattern::new("8D ?? FF FB FF FF 83 F8 13 0F 87 ?? ?? ?? ?? B9 ?? ?? ?? ?? 0F A3 C1 0F 83 ?? ?? ?? ??");

/// 2.0.101989 compares wParam first, in the function that handles only
/// Phoenix's own messages, then switches on the message through a table:
/// `cmp r9, [rcx + offset]; jne; mov [rbp + x], rcx; lea eax, [r8 - 0x401];
/// cmp eax, 0x13; ja`. Its forced redraw is `WM_USER + 4`, found by what
/// that case does (see [`redraw_case`]). The state it is given is past the
/// counts of the `Rc` the window keeps (see [`handed_past`]).
pub(crate) const CHECK_FIRST: Pattern = Pattern::new(
    "4C 3B 89 ?? ?? ?? ?? 0F 85 ?? ?? ?? ?? 48 89 8D ?? ?? ?? ?? 41 8D 80 FF FB FF FF 83 F8 13 0F 87 ?? ?? ?? ??",
);

/// Where Phoenix checks a forced redraw, as the hook needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refresh {
    /// The validation number's offset from what the window's user data points
    /// at.
    pub(crate) offset: usize,
    /// The message that asks for the redraw.
    pub(crate) message: u32,
}

pub(crate) fn find_refresh_check(image: &Image) -> Result<usize, String> {
    let mut sites: Vec<usize> = image
        .scan(CHECK)
        .into_iter()
        .chain(image.scan(CHECK_FIRST))
        .filter(|&site| refresh_plan(image, site).is_ok())
        .collect();
    sites.sort_unstable();
    sites.dedup();
    match sites[..] {
        [site] => Ok(site),
        _ => Err(format!(
            "GPUI window validation check expected one match, found {}",
            sites.len()
        )),
    }
}

/// The validation number's offset and the redraw message, read from the
/// checked site.
pub(crate) fn refresh_plan(image: &Image, site: usize) -> Result<Refresh, String> {
    if image.is_code(site)
        && image
            .read(site, CHECK_FIRST.span())
            .is_some_and(|code| CHECK_FIRST.matches(code))
    {
        return refresh_first(image, site);
    }
    let offset = refresh_token_offset(image, site)?;
    Ok(Refresh { offset, message: WM_USER + 5 })
}

/// 2.0.101989's check: the offset is the first compare's, and the redraw
/// is the one case of the switch that calls a function with the window's
/// state, its handle and `true`, as `WM_USER + 5` did in 2.0.101652
/// (`mov rcx, state; mov rdx, rsi; mov r8b, 1; call`).
fn refresh_first(image: &Image, site: usize) -> Result<Refresh, String> {
    let code = image
        .read(site, CHECK_FIRST.span() + 0x40)
        .ok_or("GPUI window validation check is unreadable")?;
    let instructions: Vec<_> = crate::code::instructions(code, site).take(12).collect();
    let offset = instructions
        .first()
        .filter(|compare| compare.mnemonic() == Mnemonic::Cmp && compare.op0_register() == Register::R9)
        .and_then(|compare| crate::code::displacement(compare, Register::RCX))
        .ok_or("GPUI window validation check does not compare a state field")?;
    if !(0x400..=0x4000).contains(&offset) {
        return Err(format!("GPUI window validation offset out of range ({offset:#x})"));
    }
    let offset = offset + handed_past(image, site)?;
    // `mov rsi, rdx` keeps the handle, then the table's address is loaded
    // and indexed: `lea rdx, [table]; movsxd rax, [rdx + rax*4]; add rax,
    // rdx; jmp rax`.
    let handle = instructions
        .iter()
        .find(|instruction| {
            is_register_move(instruction)
                && instruction.op1_register() == Register::RDX
        })
        .map(|instruction| instruction.op0_register())
        .ok_or("GPUI window message switch does not keep the window")?;
    let table = instructions
        .windows(4)
        .find_map(|window| {
            let [lea, load, add, jump] = window else { return None };
            (lea.code() == Code::Lea_r64_m
                && lea.is_ip_rel_memory_operand()
                && load.mnemonic() == Mnemonic::Movsxd
                && load.memory_base() == lea.op0_register()
                && load.memory_index_scale() == 4
                && add.mnemonic() == Mnemonic::Add
                && jump.mnemonic() == Mnemonic::Jmp
                && jump.op0_kind() == OpKind::Register)
                .then(|| lea.ip_rel_memory_address() as usize)
        })
        .ok_or("GPUI window message switch has no table")?;
    let mut redraws = Vec::new();
    for case in 0..0x14u32 {
        let entry = image.read(table + case as usize * 4, 4).ok_or("GPUI window message table is unreadable")?;
        let target = table.wrapping_add_signed(i32::from_le_bytes(entry.try_into().unwrap()) as isize);
        if image.function(target).map(|(start, _)| start) != image.function(site).map(|(start, _)| start) {
            return Err("GPUI window message table leaves its function".into());
        }
        if redraw_case(image, target, handle) {
            redraws.push(case);
        }
    }
    match redraws[..] {
        [case] => Ok(Refresh { offset, message: WM_USER + 1 + case }),
        _ => Err(format!("GPUI forced redraw case: expected one match, found {}", redraws.len())),
    }
}

/// How far past the `Rc` its user data points at the window procedure hands
/// the state to the function checking the message at `site`: a reference to
/// what an `Rc` holds is past its two counts, `add rcx, 0x10; call`. Phoenix
/// drops a message that carries any other field than the number.
fn handed_past(image: &Image, site: usize) -> Result<usize, String> {
    let (function, _) = image.function(site).ok_or("GPUI window validation check is outside a function")?;
    let mut past = Vec::new();
    for (_, call) in image.call_references(&[function]) {
        let (procedure, _) = image.function(call).ok_or("a call of GPUI's window message switch is outside a function")?;
        let body = crate::code::function(image, procedure).ok_or("GPUI's window procedure is unreadable")?;
        let handed = body
            .iter()
            .position(|instruction| instruction.ip() as usize == call)
            .and_then(|index| crate::code::last_write(&body, index, Register::RCX))
            .map(|index| &body[index])
            .and_then(|instruction| match instruction.code() {
                Code::Add_rm64_imm8 => Some(instruction.immediate(1) as usize),
                Code::Lea_r64_m => crate::code::displacement(instruction, instruction.memory_base()),
                _ => None,
            })
            .ok_or("GPUI's window procedure does not hand over the state of its Rc")?;
        past.push(handed);
    }
    past.sort_unstable();
    past.dedup();
    match past[..] {
        [RC_COUNTS] => Ok(RC_COUNTS),
        _ => Err(format!("GPUI's window procedure hands over its state at {past:x?}, not past the counts")),
    }
}

/// An `Rc`'s two counts, before what it holds.
const RC_COUNTS: usize = 2 * size_of::<usize>();

/// Whether the case at `target` starts by calling a function with the
/// window's state, its handle in `handle` and `true`.
fn redraw_case(image: &Image, target: usize, handle: Register) -> bool {
    let Some(code) = image.read(target, 32) else { return false };
    let instructions: Vec<_> = crate::code::instructions(code, target).take(4).collect();
    let [state, window, flag, call] = &instructions[..] else { return false };
    state.mnemonic() == Mnemonic::Mov
        && state.op0_register() == Register::RCX
        && is_register_move(window)
        && window.op0_register() == Register::RDX
        && window.op1_register() == handle
        && flag.code() == Code::Mov_r8_imm8
        && flag.op0_register() == Register::R8L
        && flag.immediate8() == 1
        && call.code() == Code::Call_rel32_64
}

/// `mov r64, r64`, in either of its encodings.
fn is_register_move(instruction: &iced_x86::Instruction) -> bool {
    matches!(instruction.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
}

/// The validation number's field offset, read from the checked site.
pub(crate) fn refresh_token_offset(image: &Image, site: usize) -> Result<usize, String> {
    if image.is_code(site)
        && image
            .read(site, CHECK_FIRST.span())
            .is_some_and(|code| CHECK_FIRST.matches(code))
    {
        return refresh_first(image, site).map(|refresh| refresh.offset);
    }
    if !image.is_code(site)
        || !image
            .read(site, CHECK.span())
            .is_some_and(|code| CHECK.matches(code))
    {
        return Err("GPUI window validation check changed".into());
    }
    // The state and wParam are in registers, or loaded into them from the
    // frame first.
    let after = site + CHECK.span();
    let code = image
        .read(after, 48)
        .ok_or("GPUI window validation check is unreadable")?;
    let offset = crate::code::instructions(code, after)
        .take(3)
        .find(|instruction| instruction.mnemonic() == iced_x86::Mnemonic::Cmp)
        .filter(|compare| {
            compare.op0_kind() == iced_x86::OpKind::Register
                && compare.op0_register().is_gpr64()
                && compare.op1_kind() == iced_x86::OpKind::Memory
                && !matches!(compare.memory_base(), iced_x86::Register::RBP | iced_x86::Register::RSP)
        })
        .and_then(|compare| crate::code::displacement(&compare, compare.memory_base()))
        .ok_or("GPUI window validation check does not compare a state field")?;
    if !(0x400..=0x4000).contains(&offset) {
        return Err(format!(
            "GPUI window validation offset out of range ({offset:#x})"
        ));
    }
    Ok(offset)
}

pub(crate) fn set_refresh(refresh: Refresh) {
    REFRESH_MESSAGE.store(refresh.message, Ordering::Release);
    REFRESH_TOKEN_OFFSET.store(refresh.offset, Ordering::Release);
}

/// Shortest time between two forced redraws: about one frame.
const REFRESH_INTERVAL: Duration = Duration::from_millis(16);

static REFRESH_WANTED: Mutex<bool> = Mutex::new(false);
static REFRESH_WAKE: Condvar = Condvar::new();
static REFRESH_THREAD: OnceLock<bool> = OnceLock::new();

/// Asks Phoenix for a forced redraw. A redraw re-renders the whole window,
/// so requests share posts: the first is posted at once, and any made
/// within the next frame are merged into one more. A page of messages that
/// decrypt together then redraws once per frame instead of once per message.
pub(crate) fn refresh() {
    let started = *REFRESH_THREAD.get_or_init(|| {
        thread::Builder::new()
            .name("protoncord-refresh".into())
            .stack_size(128 * 1024)
            .spawn(|| {
                loop {
                    let mut wanted = REFRESH_WANTED.lock().unwrap_or_else(PoisonError::into_inner);
                    while !*wanted {
                        wanted = REFRESH_WAKE
                            .wait(wanted)
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                    *wanted = false;
                    drop(wanted);
                    refresh_now();
                    thread::sleep(REFRESH_INTERVAL);
                }
            })
            .is_ok()
    });
    if !started {
        refresh_now();
        return;
    }
    let mut wanted = REFRESH_WANTED.lock().unwrap_or_else(PoisonError::into_inner);
    if !*wanted {
        *wanted = true;
        REFRESH_WAKE.notify_one();
    }
}

fn refresh_now() {
    // Settings may run in a different window from the first main client
    // window found at startup. Prefer the active window of this process.
    let window = unsafe {
        let foreground = GetForegroundWindow();
        let mut pid = 0;
        if !foreground.is_null()
            && GetWindowThreadProcessId(foreground, &mut pid) != 0
            && pid == GetCurrentProcessId()
        {
            foreground
        } else {
            FOUND.load(Ordering::Acquire) as HWND
        }
    };
    if !window.is_null() {
        crate::palette::request_refresh_windows();
        redraw(window);
    }
}

/// Asks Phoenix to draw all of `window` again, now.
pub(crate) fn redraw(window: HWND) {
    let offset = REFRESH_TOKEN_OFFSET.load(Ordering::Acquire);
    if offset != 0
        && let Some(token) = refresh_token(window, offset)
    {
        // SAFETY: the window class and its GPUI validation token were
        // checked immediately before posting its force-refresh message.
        if unsafe { PostMessageW(window, REFRESH_MESSAGE.load(Ordering::Acquire), token, 0) } != 0 {
            return;
        }
    }
    // SAFETY: Windows validates the window handle. A null rectangle
    // invalidates the window's full client area.
    unsafe { InvalidateRect(window, std::ptr::null(), 0) };
}

const GPUI_WINDOW_CLASS: &[u16] = &[90, 101, 100, 58, 58, 87, 105, 110, 100, 111, 119];

fn is_gpui_window(window: HWND, expected_pid: u32) -> bool {
    let mut name = [0u16; 32];
    let mut process = 0;
    // SAFETY: these are read-only Win32 queries with writable output buffers.
    unsafe {
        GetWindowThreadProcessId(window, &mut process);
        if process != expected_pid {
            return false;
        }
        let size = GetClassNameW(window, name.as_mut_ptr(), name.len() as i32);
        name.get(..size as usize) == Some(GPUI_WINDOW_CLASS)
    }
}

fn refresh_token(window: HWND, offset: usize) -> Option<usize> {
    if !is_gpui_window(window, unsafe { GetCurrentProcessId() }) {
        return None;
    }
    let word = |address| {
        let pointer = memory::read_usize(address)?;
        (pointer != 0 && pointer != usize::MAX).then_some(pointer)
    };
    // SAFETY: Win32 query. Reading the resulting address uses a checked
    // process-memory copy, since a window can be closed during this query.
    let data = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as usize;
    let inner = word(data)?;
    word(inner)?;
    word(inner.checked_add(offset)?)
}

unsafe extern "system" fn find_window(window: HWND, parameter: LPARAM) -> i32 {
    let process = parameter as u32;
    // SAFETY: the queried window handle is supplied by EnumWindows.
    if is_gpui_window(window, process)
        && unsafe { IsWindowVisible(window) } != 0
        && unsafe { GetWindow(window, GW_OWNER) }.is_null()
    {
        FOUND.store(window as isize, Ordering::Release);
        return 0;
    }
    1
}

/// The Discord updater and a start minimized to the tray can both delay
/// the first visible window indefinitely. Keep listening for creation, with
/// a low-frequency fallback when a build cannot signal it.
fn poll_interval(elapsed: Duration) -> Duration {
    Duration::from_millis(match elapsed.as_secs() {
        0 => 10,
        1..=4 => 50,
        5..=44 => 250,
        _ => 2_000,
    })
}

pub(crate) fn wait_for_main_window() -> HWND {
    let started = Instant::now();
    let (lock, condvar) = &WINDOW_SIGNAL;
    let mut seen = *lock.lock().unwrap_or_else(PoisonError::into_inner);
    let mut warned = false;
    loop {
        // SAFETY: callback obeys EnumWindows' contract; LPARAM carries a PID.
        unsafe { EnumWindows(Some(find_window), GetCurrentProcessId() as LPARAM) };
        let window = FOUND.load(Ordering::Acquire) as HWND;
        if !window.is_null() {
            return window;
        }
        let elapsed = started.elapsed();
        if elapsed.as_secs() >= 45 && !warned {
            crate::log("host", "WARN", "still waiting for a visible Phoenix window");
            warned = true;
        }
        let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let (guard, _) = condvar
            .wait_timeout_while(guard, poll_interval(elapsed), |generation| *generation == seen)
            .unwrap_or_else(PoisonError::into_inner);
        seen = *guard;
    }
}

const DEFAULT_BORDER_COLOR: u32 = 0xffff_ffff;

/// Tracks window border colour contributions per plugin generation so
/// unloading or resetting one plugin restores the previous active plugin's
/// colour instead of resetting unconditionally. Also tracks the last colour
/// actually applied by DWM so a failed DWM update (including on forced
/// revocation) stays pending and is retried on the next border operation.
struct BorderTracker {
    contributions: Vec<(u64, u32)>,
    applied_color: u32,
}

impl Default for BorderTracker {
    fn default() -> Self {
        Self {
            contributions: Vec::new(),
            applied_color: DEFAULT_BORDER_COLOR,
        }
    }
}

impl BorderTracker {
    fn set(&mut self, generation_id: u64, color: u32) -> u32 {
        self.contributions.retain(|&(id, _)| id != generation_id);
        self.contributions.push((generation_id, color));
        color
    }

    /// Computes what the effective border colour would be if `generation_id`
    /// were removed, without mutating `contributions`.
    fn color_without(&self, generation_id: u64) -> u32 {
        self.contributions
            .iter()
            .rev()
            .find(|&&(id, _)| id != generation_id)
            .map_or(DEFAULT_BORDER_COLOR, |&(_, color)| color)
    }

    /// Removes `generation_id`'s contribution if present and returns the new
    /// effective border colour when the visible colour changed.
    fn remove(&mut self, generation_id: u64) -> Option<u32> {
        let before = self.effective_color();
        let previous_len = self.contributions.len();
        self.contributions.retain(|&(id, _)| id != generation_id);
        if self.contributions.len() == previous_len {
            return None;
        }
        let after = self.effective_color();
        (after != before).then_some(after)
    }

    fn effective_color(&self) -> u32 {
        self.contributions
            .last()
            .map_or(DEFAULT_BORDER_COLOR, |&(_, color)| color)
    }
}

static BORDER: LazyLock<Mutex<BorderTracker>> = LazyLock::new(|| Mutex::new(BorderTracker::default()));

fn apply_border_color(window: HWND, color: u32) -> Status {
    if window.is_null() {
        return ERROR;
    }
    // SAFETY: window is the live Phoenix HWND stored by the host.
    let result = unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_BORDER_COLOR as u32,
            (&raw const color).cast(),
            size_of::<u32>() as u32,
        )
    };
    if result >= 0 { OK } else { ERROR }
}

fn set_in_tracker(
    tracker: &mut BorderTracker,
    generation_id: u64,
    color: u32,
    is_active: impl FnOnce() -> bool,
    apply: impl FnOnce(u32) -> Status,
) -> Status {
    if !is_active() {
        return INVALID_STATE;
    }
    let status = apply(color);
    if status == OK {
        tracker.set(generation_id, color);
        tracker.applied_color = color;
    }
    status
}

fn reset_in_tracker(
    tracker: &mut BorderTracker,
    generation_id: u64,
    apply: impl FnOnce(u32) -> Status,
) -> Status {
    let desired = tracker.color_without(generation_id);
    if desired != tracker.applied_color {
        let status = apply(desired);
        if status != OK {
            return status;
        }
        tracker.applied_color = desired;
    }
    let _ = tracker.remove(generation_id);
    OK
}

fn revoke_in_tracker(
    tracker: &mut BorderTracker,
    generation_id: u64,
    apply: impl FnOnce(u32) -> Status,
) {
    // Always remove the revoked generation from desired state; if DWM fails,
    // `applied_color` stays stale so the next border operation retries it.
    tracker.contributions.retain(|&(id, _)| id != generation_id);
    let desired = tracker.effective_color();
    if desired != tracker.applied_color && apply(desired) == OK {
        tracker.applied_color = desired;
    }
}

pub(crate) fn set_generation_border_color(
    window: HWND,
    generation_id: u64,
    color: u32,
    is_active: impl FnOnce() -> bool,
) -> Status {
    if window.is_null() {
        return ERROR;
    }
    let mut tracker = BORDER.lock().unwrap_or_else(PoisonError::into_inner);
    set_in_tracker(&mut tracker, generation_id, color, is_active, |c| {
        apply_border_color(window, c)
    })
}

pub(crate) fn reset_generation_border_color(window: HWND, generation_id: u64) -> Status {
    if window.is_null() {
        return ERROR;
    }
    let mut tracker = BORDER.lock().unwrap_or_else(PoisonError::into_inner);
    reset_in_tracker(&mut tracker, generation_id, |c| apply_border_color(window, c))
}

pub(crate) fn revoke_generation_border_color(window: HWND, generation_id: u64) {
    let mut tracker = BORDER.lock().unwrap_or_else(PoisonError::into_inner);
    revoke_in_tracker(&mut tracker, generation_id, |c| apply_border_color(window, c));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_discovery_backs_off_without_expiring() {
        use std::time::Duration;
        let delay = |seconds| super::poll_interval(Duration::from_secs(seconds));
        assert!(delay(0) <= Duration::from_millis(10));
        assert!(delay(1) <= delay(5));
        assert!(delay(45) >= Duration::from_secs(1));
        assert_eq!(delay(45), delay(3600));
    }

    /// Where Phoenix's window procedure reads the validation number from when
    /// it sends the window one of its messages itself: `mov rcx, [window +
    /// offset]; mov rdx, [window + offset + 8]; call`, of a function sending
    /// a message of the range with it.
    fn sent_from(image: &Image, site: usize) -> Vec<usize> {
        let (function, _) = image.function(site).unwrap();
        let mut procedures: Vec<usize> = image
            .call_references(&[function])
            .into_iter()
            .filter_map(|(_, call)| image.function(call).map(|(start, _)| start))
            .chain([function])
            .collect();
        procedures.sort_unstable();
        procedures.dedup();
        let sends = |target: usize| {
            crate::code::function(image, target).is_some_and(|body| {
                body.len() < 80
                    && body.iter().any(|instruction| {
                        instruction.code() == Code::Mov_r32_imm32
                            && instruction.op0_register() == Register::EDX
                            && (WM_USER + 1..=WM_USER + 0x14).contains(&instruction.immediate32())
                    })
            })
        };
        let mut found = Vec::new();
        for procedure in procedures {
            let body = crate::code::function(image, procedure).unwrap();
            for window in body.windows(3) {
                let [number, handle, call] = window else { continue };
                let base = number.memory_base();
                let loads = |instruction: &iced_x86::Instruction, register| {
                    (instruction.code() == Code::Mov_r64_rm64 && instruction.op0_register() == register)
                        .then(|| crate::code::displacement(instruction, base))
                        .flatten()
                };
                if let (Some(number), Some(handle)) = (loads(number, Register::RCX), loads(handle, Register::RDX))
                    && handle == number + 8
                    && call.code() == Code::Call_rel32_64
                    && sends(call.near_branch64() as usize)
                {
                    found.push(number);
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    #[test]
    fn the_validation_number_is_the_one_phoenix_sends_itself() {
        let history = protoncord_hook::builds::windows_history().into_iter().map(|(_, path)| path);
        for exe in crate::windows_builds().into_iter().chain(history) {
            let image = Image::open(&exe, None).unwrap();
            let site = find_refresh_check(&image).unwrap_or_else(|why| panic!("{}: {why}", exe.display()));
            let refresh = refresh_plan(&image, site).unwrap();
            let sent = sent_from(&image, site);
            eprintln!("{}: redraw {refresh:x?}, Phoenix sends the number from {sent:x?}", exe.display());
            assert_eq!(sent, [refresh.offset], "{}", exe.display());
        }
    }

    #[test]
    fn border_tracker_recomputes_effective_color_per_generation() {
        let mut tracker = BorderTracker::default();
        assert_eq!(tracker.effective_color(), DEFAULT_BORDER_COLOR);

        // Plugin 1 sets blue.
        assert_eq!(tracker.set(1, 0x00f2_6558), 0x00f2_6558);
        assert_eq!(tracker.effective_color(), 0x00f2_6558);

        // Plugin 2 (no contribution) unloading must leave plugin 1's colour untouched.
        assert_eq!(tracker.remove(2), None);
        assert_eq!(tracker.effective_color(), 0x00f2_6558);

        // Plugin 2 sets green, taking precedence.
        assert_eq!(tracker.set(2, 0x0000_ff00), 0x0000_ff00);
        assert_eq!(tracker.effective_color(), 0x0000_ff00);

        // Plugin 3 sets red; plugin 1 unloading underneath does not change the top colour.
        assert_eq!(tracker.set(3, 0x0000_00ff), 0x0000_00ff);
        assert_eq!(tracker.remove(1), None);
        assert_eq!(tracker.effective_color(), 0x0000_00ff);

        // Plugin 3 unloading restores plugin 2's green.
        assert_eq!(tracker.remove(3), Some(0x0000_ff00));
        assert_eq!(tracker.effective_color(), 0x0000_ff00);

        // Plugin 2 unloading restores the default border colour.
        assert_eq!(tracker.remove(2), Some(DEFAULT_BORDER_COLOR));
        assert_eq!(tracker.effective_color(), DEFAULT_BORDER_COLOR);
    }

    #[test]
    fn set_rejects_inactive_generation_and_reset_preserves_contribution_on_dwm_failure() {
        let mut tracker = BorderTracker::default();
        let mut applied = Vec::new();

        // Active generation sets blue.
        assert_eq!(
            set_in_tracker(&mut tracker, 1, 0x0011_2233, || true, |c| {
                applied.push(c);
                OK
            }),
            OK
        );
        assert_eq!(tracker.effective_color(), 0x0011_2233);

        // Inactive/draining generation cannot restore a border colour under the tracker lock.
        assert_eq!(
            set_in_tracker(&mut tracker, 2, 0x0044_5566, || false, |c| {
                applied.push(c);
                OK
            }),
            INVALID_STATE
        );
        assert_eq!(tracker.effective_color(), 0x0011_2233);
        assert_eq!(applied, vec![0x0011_2233]);

        // If DWM fails during reset, generation 1's contribution stays so a retry applies it.
        assert_eq!(
            reset_in_tracker(&mut tracker, 1, |c| {
                applied.push(c);
                ERROR
            }),
            ERROR
        );
        assert_eq!(tracker.effective_color(), 0x0011_2233);

        // Retrying reset succeeds and removes the contribution.
        assert_eq!(
            reset_in_tracker(&mut tracker, 1, |c| {
                applied.push(c);
                OK
            }),
            OK
        );
        assert_eq!(tracker.effective_color(), DEFAULT_BORDER_COLOR);
        assert_eq!(
            applied,
            vec![0x0011_2233, DEFAULT_BORDER_COLOR, DEFAULT_BORDER_COLOR]
        );
    }

    #[test]
    fn forced_revoke_retains_pending_dwm_update_on_failure_and_retries_later() {
        let mut tracker = BorderTracker::default();
        let mut applied = Vec::new();

        // Generation 1 sets blue.
        assert_eq!(
            set_in_tracker(&mut tracker, 1, 0x0011_2233, || true, |c| {
                applied.push(c);
                OK
            }),
            OK
        );
        assert_eq!(tracker.applied_color, 0x0011_2233);

        // Forced revocation hits a transient DWM error: contribution is removed
        // from desired state, while `applied_color` remains stale so the update stays pending.
        revoke_in_tracker(&mut tracker, 1, |c| {
            applied.push(c);
            ERROR
        });
        assert_eq!(tracker.effective_color(), DEFAULT_BORDER_COLOR);
        assert_eq!(tracker.applied_color, 0x0011_2233);

        // A later reset (even for a generation with no contribution) flushes
        // the pending DWM update to DEFAULT_BORDER_COLOR.
        assert_eq!(
            reset_in_tracker(&mut tracker, 1, |c| {
                applied.push(c);
                OK
            }),
            OK
        );
        assert_eq!(tracker.applied_color, DEFAULT_BORDER_COLOR);
        assert_eq!(
            applied,
            vec![0x0011_2233, DEFAULT_BORDER_COLOR, DEFAULT_BORDER_COLOR]
        );
    }
}
