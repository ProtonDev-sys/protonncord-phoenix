//! Theme backgrounds: an image or animated GIF drawn behind Phoenix's UI.
//!
//! Phoenix's GPUI shows each window through DirectComposition: a visual
//! whose content is a premultiplied-alpha swap chain, set as the root of the
//! window's topmost composition target. (A second target below it holds one
//! visual in the theme's base colour; a window without it may be see-through
//! on purpose, and gets no background.) Before Phoenix starts, the host
//! redirects its imports of `DCompositionCreateDevice*`, then replaces
//! `CreateTargetForHwnd` on the devices it makes, `SetRoot` on their targets
//! and `SetContent` on their visuals (each slot shared by every object of its
//! kind). When GPUI sets its visual as a window's root, the host sets a
//! container instead, holding GPUI's visual over one of its own. That visual
//! shows a swap chain the host renders on its own thread and device, so
//! Windows composites the image under whatever GPUI draws, and an animation
//! never makes GPUI redraw. The device and swap chains are made with the
//! first background shown: until then the visual is empty and costs nothing.
//!
//! The image shows wherever GPUI's frame lets it, and GPUI paints an opaque
//! window: it clears the back buffer to white, then draws a full-window quad
//! in the base colour (and Discord's gradient client themes paint opaque
//! panels outside the colour tokens). So the host also redirects
//! `D3D11CreateDevice` and `D3D11On12CreateDevice` and, while a background is
//! shown, makes those frames see-through, through four slots of each
//! immediate context's vtable. When GPUI binds a window's back buffer to
//! start a pass (`OMSetRenderTargets`), the host clears to transparent what
//! the pass redraws: the whole buffer, or the dirty rectangle GPUI set with
//! `RSSetScissorRects`, since Phoenix redraws only what changed. And it
//! fades the base-layer quads as GPUI uploads them (`Map` and `Unmap`).
//! `Present` and `Present1` on GPUI's swap chains mark where a frame ends.
//! (From 2.0.102306 GPUI keeps records from frame to frame and writes only
//! those that changed, past `Map`; `write_whole_frames` has it write them all
//! again, which this and `shapes.rs` and `focus.rs` change.)
//!
//! That vtable is the context's own, and Direct3D writes its functions back
//! into it as it goes: the clear and draw slots between frames, so nothing
//! here relies on those, and every slot when the context's state is swapped
//! (`SwapDeviceContextState`), which Phoenix does in the middle of a frame
//! to draw other content in a state of its own. So the host hooks the swap
//! as well: after one it has Direct3D restore the table at once and puts
//! its hooks back, and it leaves alone what Phoenix draws in the other
//! state. As a net for anything else that takes the hooks out, each present
//! of a window checks them, and if one was gone the windows are drawn again:
//! a frame drawn without the hooks is opaque, and Phoenix only repaints what
//! changes.
//!
//! GPUI draws nothing for a redraw request while its scene is unchanged, so
//! where a whole frame is needed (there, and when a background comes or
//! goes) the host has the palette move the surfaces' opacity by a step too
//! small to see: Phoenix's theme update then draws every window whole. It
//! asks again until each window has drawn.
//!
//! Images are decoded with WIC (PNG, JPEG, WebP, BMP and GIF, whose frames
//! are composited and animated with their own delays) on a worker thread,
//! so choosing a theme never blocks Phoenix.

use std::{
    ffi::c_void,
    panic::AssertUnwindSafe,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};
use windows::{
    Win32::{
        Foundation::GENERIC_READ,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Fxc::D3DCompile, ID3DBlob},
            Direct3D11::*,
            DirectComposition::*,
            Dxgi::{Common::*, *},
            Imaging::*,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                StructuredStorage::{PROPVARIANT, PropVariantClear},
            },
            Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect},
        },
    },
    core::{GUID, HRESULT, HSTRING, IUnknown, Interface, PCSTR, s},
};
use windows::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, IsWindow, IsWindowVisible};

/// How the image fills the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fit {
    /// Fills the window, cropping the overflow.
    Cover,
    /// Shows the whole image, centred.
    Contain,
    /// Fills the window, ignoring the aspect ratio.
    Stretch,
    /// Repeats at the image's own size.
    Tile,
}

impl Fit {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "cover" => Some(Self::Cover),
            "contain" => Some(Self::Contain),
            "stretch" | "fill" => Some(Self::Stretch),
            "tile" | "repeat" => Some(Self::Tile),
            _ => None,
        }
    }
}

/// A theme's background, as theme.json describes it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Spec {
    pub(crate) path: PathBuf,
    pub(crate) fit: Fit,
    /// How much of the image shows over Phoenix's clear colour, 0 to 1.
    pub(crate) opacity: f32,
    /// How much it is darkened, 0 to 1, for legibility.
    pub(crate) dim: f32,
    /// How opaque Phoenix's main surfaces stay over it, 0 to 1.
    pub(crate) surfaces: f32,
    /// The colour (hue, saturation, lightness, each 0 to 1) to paint the
    /// panels of a gradient client theme in. Those are not in any token
    /// colour, so a theme's colours do not reach them.
    pub(crate) panels: Option<[f32; 3]>,
}

/// Decoded frames, each `width * height` straight-alpha BGRA pixels.
struct Frames {
    width: u32,
    height: u32,
    pixels: Vec<Vec<u8>>,
    delays: Vec<Duration>,
}

struct Active {
    id: u64,
    spec: Spec,
    /// The file's size and when it was written, as it was decoded.
    stamp: (u64, Option<SystemTime>),
    frames: Arc<Frames>,
}

/// Largest file read, and largest decoded animation kept.
const MAX_FILE: u64 = 64 << 20;
const MAX_ANIMATION_BYTES: usize = 128 << 20;
/// Larger images are scaled down to fit this.
const MAX_SIDE: u32 = 8192;

static ACTIVE: RwLock<Option<Arc<Active>>> = RwLock::new(None);
/// Whether a background is shown, for the per-frame hooks.
static SHOWING: AtomicBool = AtomicBool::new(false);
/// The animation frame to draw.
static FRAME: AtomicUsize = AtomicUsize::new(0);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// The latest request; a slower decode of an older one is dropped.
struct Wanted {
    spec: Spec,
    stamp: (u64, Option<SystemTime>),
    id: u64,
}
static WANTED: Mutex<Option<Wanted>> = Mutex::new(None);
static ANIMATOR: OnceLock<()> = OnceLock::new();
/// Published by the renderer when a window can show the animated backdrop.
static ANIMATION_DRAWABLE: AtomicBool = AtomicBool::new(false);
static ANIMATOR_WAKE: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

/// Each patched context vtable with the `OMSetRenderTargets`, `Map`, `Unmap`
/// and `RSSetScissorRects` it held.
static PATCHED: RwLock<Vec<Originals>> = RwLock::new(Vec::new());
/// Quad instance buffers mapped for writing, with their data and the size of
/// the window they are laid out in, until unmapped.
static MAPPED: Mutex<Vec<(usize, usize, u32, (f32, f32))>> = Mutex::new(Vec::new());
/// The buffers of records GPUI maps in any window, to be changed as they
/// are unmapped: resource, mapped memory, record count and size.
static SCENE: Mutex<Vec<(usize, usize, u32, u32)>> = Mutex::new(Vec::new());
/// What GPUI is drawing on each of its contexts while a background is shown.
static FRAMES: Mutex<Vec<Frame>> = Mutex::new(Vec::new());
/// Whether `FRAMES` holds anything, so the hooks pass through without a lock
/// when no background is shown.
static TRACKING: AtomicBool = AtomicBool::new(false);
/// The windows whose frame no longer suits the background or was drawn
/// while Direct3D had the hooks out, until GPUI draws each whole again.
static STALE: Mutex<Stale> = Mutex::new(Stale { windows: Vec::new(), asked: None, tries: 0 });
/// How many windows `STALE` holds, so the hooks pass through without a lock
/// when none is.
static STALE_COUNT: AtomicUsize = AtomicUsize::new(0);
/// How often a window is asked to draw again before it is given up on: a
/// minimised one draws nothing, and draws whole when it comes back. The
/// first `REDRAW_QUICK` requests come `REDRAW_PAUSE` apart, the rest a
/// second apart.
const REDRAW_TRIES: u32 = 20;
const REDRAW_QUICK: u32 = 8;
const REDRAW_PAUSE: Duration = Duration::from_millis(250);

struct Stale {
    /// Each window's swap chain, by COM identity, and whether GPUI has
    /// presented it since: only a frame begun after that counts, as one
    /// under way when the window went stale may be half drawn the old way.
    windows: Vec<(usize, bool)>,
    /// When the windows were last asked to draw, and how often since the
    /// last change.
    asked: Option<Instant>,
    tries: u32,
}

/// GPUI's progress through a frame on one device context.
struct Frame {
    context: usize,
    /// The swap chain or composition surface of the window back buffer
    /// last bound, by COM identity.
    chain: usize,
    /// The size of the back buffer bound now, when it belongs to a window
    /// with a background layer.
    target: Option<(f32, f32)>,
    /// The dirty rectangle GPUI set since it last presented; none in a frame
    /// that redraws the whole window.
    scissor: Option<RECT>,
    /// Whether the next bind of a back buffer starts a pass, whose pixels
    /// GPUI redraws from nothing.
    fresh: bool,
}
/// GPUI's `Quad` instance: order, border style, bounds, content mask, a
/// `Background` (tag, colour space, solid `Hsla`, angle, two gradient stops
/// of `Hsla` and percentage), border colour, radii and widths.
const QUAD_SIZE: u32 = 160;
/// A quad in `u32`s.
const QUAD_WORDS: usize = QUAD_SIZE as usize / 4;
/// `u32` indices into a quad: its draw order, its bounds and its content
/// mask (each x, y, width, height), its fill's tag (0 solid, 1 a linear
/// gradient), the solid colour (hue, saturation, lightness, alpha), and the
/// gradient's two stops (each a colour and a percentage).
const QUAD_ORDER: usize = 0;
const QUAD_BOUNDS: usize = 2;
const QUAD_MASK: usize = 6;
const QUAD_TAG: usize = 10;
const QUAD_SOLID: usize = 12;
const QUAD_STOPS: [usize; 2] = [17, 22];
/// The order the host writes over every quad of a buffer GPUI maps: GPUI
/// fills only the quads of its scene, and the rest keep this.
const QUAD_UNUSED: u32 = u32::MAX;
/// `D3D11_MAP_WRITE_DISCARD`: the buffer's old content is given up.
const MAP_WRITE_DISCARD: i32 = 4;
/// The environment variable in which Phoenix, from 2.0.102306, takes the
/// parts of GPUI's retained drawing to leave off, as numbers with commas
/// between them. It reads it with its first frame.
const RETAINED_OFF: &str = "GPUI_RETAINED_OFF";
/// The parts that keep records in buffers from frame to frame, where only
/// what changed is written, with `UpdateSubresource`: 15 compares a frame's
/// records with the last one's, and 21 splits a scene into segments with
/// buffers of their own, whose quads carry an order within the segment. With
/// both off each frame is mapped and written whole, as in every build before.
const KEPT_RECORDS: [u8; 2] = [15, 21];
static CREATE_DEVICE: AtomicUsize = AtomicUsize::new(0);
static CREATE_ON12: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct Originals {
    table: usize,
    bind: usize,
    map: usize,
    unmap: usize,
    scissor: usize,
    /// `SwapDeviceContextState`; 0 in a table that is not also the
    /// context's `ID3D11DeviceContext1`.
    swap: usize,
    wide: bool,
}

/// The device context state each of Phoenix's contexts draws in, by the
/// state objects' addresses, once it has swapped states. GPUI draws its
/// frames in the one a context starts with (`home`); Phoenix swaps another
/// in to draw other content into the frame, and back.
static STATES: Mutex<Vec<State>> = Mutex::new(Vec::new());
/// How many contexts are in a state other than GPUI's, so the hooks ask
/// `STATES` only while one is.
static AWAY: AtomicUsize = AtomicUsize::new(0);

struct State {
    context: usize,
    /// 0 until the first swap names the state the context started in.
    home: usize,
    /// 0 until the first swap.
    current: usize,
}

/// Phoenix's imports of `DCompositionCreateDevice`, `…Device2` and `…Device3`.
const COMPOSITION_IMPORTS: [&str; 3] =
    ["DCompositionCreateDevice", "DCompositionCreateDevice2", "DCompositionCreateDevice3"];
static CREATE_COMPOSITION: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
/// Each patched composition device vtable with the `CreateTargetForHwnd` it
/// held.
static TARGET_MAKERS: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
/// Each patched composition target vtable with the `SetRoot` it held.
static ROOT_SETTERS: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
/// Each patched composition visual vtable with the `SetContent` it held.
static CONTENT_SETTERS: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
/// Each patched swap chain vtable with the `Present` and `Present1` it held.
static PRESENTERS: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
static PRESENTERS_1: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
/// Each patched composition surface vtable with the `BeginDraw` and
/// `EndDraw` it held.
static DRAW_BEGINNERS: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
static DRAW_ENDERS: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
/// The swap chain or composition surface each of Phoenix's visuals shows,
/// by COM identity; the newest last.
static CONTENTS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
/// Each patched composition visual vtable with the `AddVisual` it held.
static CHILD_ADDERS: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
/// Each of Phoenix's visuals added to another, with that one, by COM
/// identity; the newest last.
static PARENTS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
/// Visuals remembered in `PARENTS`.
const MAX_PARENTS: usize = 256;
/// Composition surfaces being drawn, the newest last.
static DRAWS: Mutex<Vec<Draw>> = Mutex::new(Vec::new());
/// Draws remembered in `DRAWS`: one per window at a time.
const MAX_DRAWS: usize = 16;

/// A composition surface GPUI is drawing to, between `BeginDraw` and
/// `EndDraw`: since 2498 a window's root shows a virtual surface, which
/// GPUI draws through a texture `BeginDraw` gives it, not a swap chain.
struct Draw {
    /// The texture, by COM identity.
    texture: usize,
    /// The surface, by COM identity.
    surface: usize,
    /// Where the draw is in the texture; `BeginDraw` may give part of a
    /// larger one.
    area: RECT,
    /// The immediate context of the texture's device, which draws it.
    context: usize,
}
/// Visuals remembered in `CONTENTS`; Phoenix makes one per window.
const MAX_CONTENTS: usize = 64;
/// Windows with a second composition target below GPUI's, which Phoenix
/// fills with the theme's base colour. Only these show a background: a
/// window without one may be see-through on purpose.
static UNDERLAID: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Phoenix's topmost composition targets, one per window.
static WINDOWS: Mutex<Vec<Window>> = Mutex::new(Vec::new());
/// Layers added under a window, waiting for the render thread.
static NEW_LAYERS: Mutex<Vec<Layer>> = Mutex::new(Vec::new());
static WAKE: Condvar = Condvar::new();
static PENDING: Mutex<bool> = Mutex::new(false);
static RENDERER: OnceLock<()> = OnceLock::new();
/// The host's own Direct3D device, for the layers' swap chains.
static SHARED: OnceLock<Option<Shared>> = OnceLock::new();
/// The host device's immediate context, which the bind hook ignores.
static OUR_CONTEXT: AtomicUsize = AtomicUsize::new(0);

type BindFn = unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void, *mut c_void);
type MapFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    u32,
    i32,
    u32,
    *mut D3D11_MAPPED_SUBRESOURCE,
) -> i32;
type UnmapFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32);
type ScissorFn = unsafe extern "system" fn(*mut c_void, u32, *const RECT);
type SwapFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void);
type PresentFn = unsafe extern "system" fn(*mut c_void, u32, u32) -> i32;
type Present1Fn = unsafe extern "system" fn(*mut c_void, u32, u32, *const DXGI_PRESENT_PARAMETERS) -> i32;
type CreateCompositionFn = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
type CreateTargetFn = unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *mut *mut c_void) -> i32;
type SetRootFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
type SetContentFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
type AddVisualFn = unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *mut c_void) -> i32;
type BeginDrawFn = unsafe extern "system" fn(*mut c_void, *const RECT, *const GUID, *mut *mut c_void, *mut POINT) -> i32;
type EndDrawFn = unsafe extern "system" fn(*mut c_void) -> i32;

/// `E_FAIL`, for a detour that lost its original.
const E_FAIL: i32 = 0x8000_4005_u32 as i32;

fn stamp(spec: &Spec) -> (u64, Option<SystemTime>) {
    std::fs::metadata(&spec.path)
        .map(|meta| (meta.len(), meta.modified().ok()))
        .unwrap_or((0, None))
}

/// How a theme has the panels of a gradient client theme painted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Recolour {
    /// One colour (hue, saturation, lightness) for them.
    pub(crate) panels: Option<[f32; 3]>,
    /// Whether the theme colours the surfaces under them, which show
    /// where `panels` gives no colour.
    pub(crate) surfaces: bool,
    /// How saturated they are, 0 to 1.
    pub(crate) saturation: f32,
    /// The theme's colours for the panels Phoenix paints in the client
    /// theme's fills alone: at the window's edges, and the rest.
    pub(crate) bare: [Option<[f32; 3]>; 2],
    /// The hues and saturations of the theme's surface colours, which are
    /// never the client theme's.
    pub(crate) own: [Option<[f32; 2]>; OWN_KEPT],
}

/// How many of a theme's surface colours `Recolour` keeps.
pub(crate) const OWN_KEPT: usize = 12;

static RECOLOUR: RwLock<Option<Recolour>> = RwLock::new(None);
/// Whether `RECOLOUR` holds anything, for the per-frame hooks.
static RECOLOURING: AtomicBool = AtomicBool::new(false);

/// Has the panels of a gradient client theme painted in a theme's colours,
/// or as Phoenix paints them. Takes effect with each window's next frame,
/// and asks for one.
pub(crate) fn set_recolour(recolour: Option<Recolour>) {
    {
        let mut current = RECOLOUR.write().unwrap_or_else(PoisonError::into_inner);
        if *current == recolour {
            return;
        }
        *current = recolour;
        RECOLOURING.store(recolour.is_some(), Ordering::Release);
    }
    // Where the last theme's surfaces were says nothing of this one's.
    {
        let mut client = CLIENT.lock().unwrap_or_else(PoisonError::into_inner);
        client.tokens.clear();
        client.painted.clear();
    }
    redraw_windows();
}

/// Whether the per-frame hooks have something to do: a background shows,
/// or the panels are recoloured.
fn drawing() -> bool {
    SHOWING.load(Ordering::Acquire) || RECOLOURING.load(Ordering::Acquire)
}

/// Images that could not be shown, as they were then, with why.
type Failure = (PathBuf, (u64, Option<SystemTime>), String);
static FAILED: Mutex<Vec<Failure>> = Mutex::new(Vec::new());

/// Why the image at `path` could not be shown, while it is the file that
/// failed: a file changed since is tried again.
pub(crate) fn failure(path: &std::path::Path) -> Option<String> {
    let failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
    let (_, stamp, error) = failed.iter().find(|(known, ..)| known == path)?;
    let now = std::fs::metadata(path).map(|meta| (meta.len(), meta.modified().ok())).unwrap_or((0, None));
    (*stamp == now).then(|| error.clone())
}

/// Shows `spec` behind Phoenix, or nothing. Returns at once; decoding runs
/// on a worker thread and the background changes when it is ready.
pub(crate) fn set(spec: Option<Spec>) {
    let Some(spec) = spec else {
        let mut current = WANTED.lock().unwrap_or_else(PoisonError::into_inner);
        *current = None;
        let old = ACTIVE.write().unwrap_or_else(PoisonError::into_inner).take();
        SHOWING.store(false, Ordering::Release);
        drop(current);
        if old.is_some() {
            drop(old);
            wake_animator();
            wake();
            // GPUI's base layer comes back with its next upload.
            redraw_windows();
        }
        return;
    };
    let stamp = stamp(&spec);
    let id = {
        let mut current = WANTED.lock().unwrap_or_else(PoisonError::into_inner);
        if current.as_ref().is_some_and(|request| request.spec == spec && request.stamp == stamp) {
            return;
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        *current = Some(Wanted { spec: spec.clone(), stamp, id });
        // A style-only change shares the decoded frames and animation position.
        let mut active = ACTIVE.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(shown) = active.as_ref().filter(|shown| shown.spec.path == spec.path && shown.stamp == stamp) {
            let next = Active { id: shown.id, spec, stamp, frames: shown.frames.clone() };
            let old = active.replace(Arc::new(next));
            drop(active);
            drop(current);
            drop(old);
            wake();
            redraw_windows();
            return;
        }
        id
    };
    let _ = std::thread::Builder::new()
        .name("protoncord-backdrop".into())
        .spawn(move || {
            let decoded = decode(&spec.path);
            // Keep the request locked through publication: a removal or new
            // request must not interleave with a completion of this one.
            let mut current = WANTED.lock().unwrap_or_else(PoisonError::into_inner);
            if !current.as_ref().is_some_and(|wanted| wanted.id == id) {
                return;
            }
            let frames = match decoded {
                Ok(frames) => frames,
                Err(error) => {
                    *current = None;
                    let old = ACTIVE.write().unwrap_or_else(PoisonError::into_inner).take();
                    SHOWING.store(false, Ordering::Release);
                    {
                        let mut failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
                        failed.retain(|(path, ..)| *path != spec.path);
                        failed.push((spec.path.clone(), stamp, error.clone()));
                    }
                    drop(current);
                    crate::log("theme", "WARN", &format!("could not load {}: {error}", spec.path.display()));
                    if old.is_some() {
                        drop(old);
                        wake();
                        redraw_windows();
                    }
                    // The theme is shown without it, and says why.
                    crate::settings::background_failed();
                    return;
                }
            };
            FAILED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(path, ..)| *path != spec.path);
            let animated = frames.pixels.len() > 1;
            let message = format!(
                "background {} ({}x{}, {} frame{})",
                spec.path.display(),
                frames.width,
                frames.height,
                frames.pixels.len(),
                if animated { "s" } else { "" }
            );
            let mut active = ACTIVE.write().unwrap_or_else(PoisonError::into_inner);
            FRAME.store(0, Ordering::Release);
            let old = active.replace(Arc::new(Active {
                id,
                spec,
                stamp,
                frames: Arc::new(frames),
            }));
            SHOWING.store(true, Ordering::Release);
            drop(active);
            drop(current);
            drop(old);
            crate::log("theme", "INFO", &message);
            if animated {
                start_animator();
            }
            wake_animator();
            wake();
            redraw_windows();
        });
}

fn wake_animator() {
    let (lock, condvar) = &ANIMATOR_WAKE;
    let mut seq = lock.lock().unwrap_or_else(PoisonError::into_inner);
    *seq = seq.wrapping_add(1);
    condvar.notify_one();
}

/// Advances animated backgrounds by their frame delays. Parks on a condvar
/// while no animated background is active.
fn start_animator() {
    ANIMATOR.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("protoncord-backdrop-frames".into())
            .stack_size(128 * 1024)
            .spawn(|| {
                let (lock, condvar) = &ANIMATOR_WAKE;
                loop {
                    let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    let generation = *guard;
                    let tick = ACTIVE.read().unwrap_or_else(PoisonError::into_inner)
                        .as_ref()
                        .filter(|active| ANIMATION_DRAWABLE.load(Ordering::Acquire) && active.frames.pixels.len() > 1)
                        .map(|active| {
                            let count = active.frames.pixels.len();
                            let frame = FRAME.load(Ordering::Acquire) % count;
                            (active.id, (frame + 1) % count, active.frames.delays[frame])
                        });
                    let Some((id, next, delay)) = tick else {
                        drop(condvar.wait_while(guard, |seq| *seq == generation));
                        continue;
                    };
                    let (guard, timeout) = condvar
                        .wait_timeout_while(guard, delay, |seq| *seq == generation)
                        .unwrap_or_else(PoisonError::into_inner);
                    if timeout.timed_out() && *guard == generation && ANIMATION_DRAWABLE.load(Ordering::Acquire) {
                        let active = ACTIVE.read().unwrap_or_else(PoisonError::into_inner);
                        if active.as_ref().is_some_and(|current| current.id == id) {
                            FRAME.store(next, Ordering::Release);
                            wake();
                        }
                    }
                }
            });
    });
}

type CreateDeviceFn = unsafe extern "system" fn(
    *mut c_void,
    i32,
    *mut c_void,
    u32,
    *const i32,
    u32,
    u32,
    *mut *mut c_void,
    *mut i32,
    *mut *mut c_void,
) -> i32;
type CreateOn12Fn = unsafe extern "system" fn(
    *mut c_void,
    u32,
    *const i32,
    u32,
    *const *mut c_void,
    u32,
    u32,
    *mut *mut c_void,
    *mut *mut c_void,
    *mut i32,
) -> i32;

/// Redirects Phoenix's DirectComposition and Direct3D 11 device creation,
/// so every window it composes and every device it renders with gets the
/// background hooks.
///
/// # Safety
/// Must be called before Phoenix's entry point while no thread runs.
pub(crate) unsafe fn install(image: &protoncord_hook::Image) -> Result<(), String> {
    // SAFETY: the caller guarantees that no thread runs yet.
    unsafe { write_whole_frames() };
    let redirect = |dll: &str, name: &str, detour: usize, original: &AtomicUsize| -> Result<bool, String> {
        let Some(slot) = image.find_import(dll, name) else {
            return Ok(false);
        };
        let current = image.read_usize(slot).ok_or("unreadable import")?;
        original.store(current, Ordering::Release);
        // SAFETY: replaces an import slot with a function of the same
        // signature before any Phoenix code runs.
        unsafe { image.patch(slot, &detour.to_le_bytes())? };
        Ok(true)
    };
    let compositions: [usize; 3] = [
        create_composition_0 as CreateCompositionFn as usize,
        create_composition_1 as CreateCompositionFn as usize,
        create_composition_2 as CreateCompositionFn as usize,
    ];
    let mut composed = false;
    for ((name, detour), original) in COMPOSITION_IMPORTS.iter().zip(compositions).zip(&CREATE_COMPOSITION) {
        composed |= redirect("dcomp.dll", name, detour, original)?;
    }
    if !composed {
        return Err("Phoenix does not import DirectComposition".into());
    }
    redirect("d3d11.dll", "D3D11CreateDevice", create_device_detour as CreateDeviceFn as usize, &CREATE_DEVICE)?;
    redirect("d3d11.dll", "D3D11On12CreateDevice", create_on12_detour as CreateOn12Fn as usize, &CREATE_ON12)?;
    Ok(())
}

/// Has GPUI write every record of every frame, for the hooks to see. A
/// build that keeps none does not read the variable.
///
/// # Safety
/// Must be called while no other thread runs.
unsafe fn write_whole_frames() {
    let off = retained_off(std::env::var(RETAINED_OFF).ok().as_deref());
    // SAFETY: the caller guarantees that nothing reads the environment now.
    unsafe { std::env::set_var(RETAINED_OFF, off) };
}

/// [`KEPT_RECORDS`] after what is left off already.
fn retained_off(set: Option<&str>) -> String {
    let mut off: Vec<String> =
        set.unwrap_or_default().split(',').map(|part| part.trim().to_owned()).filter(|part| !part.is_empty()).collect();
    for part in KEPT_RECORDS.map(|part| part.to_string()) {
        if !off.contains(&part) {
            off.push(part);
        }
    }
    off.join(",")
}

unsafe extern "system" fn create_device_detour(
    adapter: *mut c_void,
    driver: i32,
    software: *mut c_void,
    flags: u32,
    levels: *const i32,
    count: u32,
    version: u32,
    device: *mut *mut c_void,
    level: *mut i32,
    context: *mut *mut c_void,
) -> i32 {
    // SAFETY: the import held this function, which has this signature.
    let original: CreateDeviceFn =
        unsafe { std::mem::transmute(CREATE_DEVICE.load(Ordering::Acquire)) };
    let result = unsafe {
        original(adapter, driver, software, flags, levels, count, version, device, level, context)
    };
    if result >= 0 {
        // SAFETY: on success the out pointers, when given, hold live objects.
        unsafe { patch_created(device, context) };
    }
    result
}

unsafe extern "system" fn create_on12_detour(
    device12: *mut c_void,
    flags: u32,
    levels: *const i32,
    count: u32,
    queues: *const *mut c_void,
    queue_count: u32,
    node: u32,
    device: *mut *mut c_void,
    context: *mut *mut c_void,
    level: *mut i32,
) -> i32 {
    // SAFETY: as above.
    let original: CreateOn12Fn = unsafe { std::mem::transmute(CREATE_ON12.load(Ordering::Acquire)) };
    let result = unsafe {
        original(device12, flags, levels, count, queues, queue_count, node, device, context, level)
    };
    if result >= 0 {
        // SAFETY: as above.
        unsafe { patch_created(device, context) };
    }
    result
}

/// Hooks the immediate context of a device Phoenix just created.
unsafe fn patch_created(device: *mut *mut c_void, context: *mut *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the out pointers come from a successful creation call.
        let context = unsafe {
            if !context.is_null() && !(*context).is_null() {
                *context
            } else if !device.is_null()
                && let Some(device) = ID3D11Device::from_raw_borrowed(&*device)
                && let Ok(immediate) = device.GetImmediateContext()
            {
                // The device keeps its immediate context alive.
                immediate.as_raw()
            } else {
                return;
            }
        };
        // A context freed earlier may have had this address.
        {
            let mut states = STATES.lock().unwrap_or_else(PoisonError::into_inner);
            states.retain(|known| known.context != context as usize);
            let away = states.iter().filter(|known| known.home != 0 && known.current != known.home).count();
            AWAY.store(away, Ordering::Release);
        }
        // SAFETY: the live context just created.
        unsafe { patch_context(context) };
    });
}

/// Swaps the pointer in `slot` for `detour`, returning the previous one.
unsafe fn swap_slot(slot: *mut usize, detour: usize) -> Option<usize> {
    let mut old = PAGE_PROTECTION_FLAGS::default();
    // SAFETY: `slot` is a vtable entry; the swap is one aligned store.
    unsafe {
        VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old).ok()?;
        let previous = (*(slot as *const AtomicUsize)).swap(detour, Ordering::AcqRel);
        let mut ignored = PAGE_PROTECTION_FLAGS::default();
        let _ = VirtualProtect(slot.cast(), size_of::<usize>(), old, &mut ignored);
        Some(previous)
    }
}

/// Replaces the slot at byte `offset` of `object`'s vtable with `detour`,
/// once per vtable, remembering the original in `patched`.
unsafe fn patch_slot(patched: &RwLock<Vec<(usize, usize)>>, object: *mut c_void, offset: usize, detour: usize) {
    let mut patched = patched.write().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: a COM object starts with its vtable pointer.
    unsafe {
        let table = *(object as *const *mut usize);
        if patched.iter().any(|&(known, _)| known == table as usize) {
            return;
        }
        let slot = table.add(offset / size_of::<usize>());
        // Record the original before the detour can run.
        patched.push((table as usize, *slot));
        drop(patched);
        swap_slot(slot, detour);
    }
}

/// The original a `patch_slot` detour replaced on `object`'s vtable.
fn original_slot(patched: &RwLock<Vec<(usize, usize)>>, object: *mut c_void) -> Option<usize> {
    // SAFETY: a live COM object's first field is its vtable pointer.
    let table = unsafe { *(object as *const usize) };
    patched
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|&&(known, _)| known == table)
        .map(|&(_, original)| original)
}

/// Puts the bind, map, unmap, scissor and state swap detours in `context`'s
/// vtable wherever they are missing, remembering what each slot held, and
/// returns whether any was. Direct3D keeps a vtable inside each context and
/// writes its own functions back into the slots as it goes: the clear and
/// draw slots between frames, and all of them when the context's state is
/// swapped. So this runs again after each swap and each frame.
unsafe fn patch_context(context: *mut c_void) -> bool {
    // SAFETY: a COM object starts with its vtable pointer.
    unsafe {
        let table = *(context as *const *mut usize);
        let known = PATCHED
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|known| known.table == table as usize)
            .map(|known| known.wide);
        // `SwapDeviceContextState` is in this table when the context is its
        // own `ID3D11DeviceContext1`.
        let wide = known.unwrap_or_else(|| {
            ID3D11DeviceContext::from_raw_borrowed(&context)
                .and_then(|context| context.cast::<ID3D11DeviceContext1>().ok())
                .is_some_and(|wider| wider.as_raw() == context)
        });
        let slot = |field: usize| table.add(field / size_of::<usize>());
        let slots = [
            (slot(std::mem::offset_of!(ID3D11DeviceContext_Vtbl, OMSetRenderTargets)), bind_detour as BindFn as usize),
            (slot(std::mem::offset_of!(ID3D11DeviceContext_Vtbl, Map)), map_detour as MapFn as usize),
            (slot(std::mem::offset_of!(ID3D11DeviceContext_Vtbl, Unmap)), unmap_detour as UnmapFn as usize),
            (slot(std::mem::offset_of!(ID3D11DeviceContext_Vtbl, RSSetScissorRects)), scissor_detour as ScissorFn as usize),
            (slot(std::mem::offset_of!(ID3D11DeviceContext1_Vtbl, SwapDeviceContextState)), swap_detour as SwapFn as usize),
        ];
        let slots = &slots[..if wide { 5 } else { 4 }];
        if slots.iter().all(|&(slot, detour)| *slot == detour) {
            return false;
        }
        let mut patched = PATCHED.write().unwrap_or_else(PoisonError::into_inner);
        let index = match patched.iter().position(|known| known.table == table as usize) {
            Some(index) => index,
            None => {
                patched.push(Originals {
                    table: table as usize,
                    bind: 0,
                    map: 0,
                    unmap: 0,
                    scissor: 0,
                    swap: 0,
                    wide,
                });
                patched.len() - 1
            }
        };
        // Record the originals before a detour can run.
        let known = &mut patched[index];
        for (original, &(slot, detour)) in
            [&mut known.bind, &mut known.map, &mut known.unmap, &mut known.scissor, &mut known.swap].into_iter().zip(slots)
        {
            if *slot != detour {
                *original = *slot;
            }
        }
        drop(patched);
        for &(slot, detour) in slots {
            if *slot != detour {
                swap_slot(slot, detour);
            }
        }
        true
    }
}

fn context_originals(context: *mut c_void) -> Option<Originals> {
    // SAFETY: a live COM object's first field is its vtable pointer.
    let table = unsafe { *(context as *const usize) };
    PATCHED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|known| known.table == table)
        .copied()
        .filter(|known| known.bind != 0 && known.map != 0 && known.unmap != 0 && known.scissor != 0)
}

/// Passes the swap through, notes which state the context is in now, and
/// puts the hooks back. A swap leaves every slot of the context's table on a
/// function that applies the new state when first called and then restores
/// the whole table, so the hooks would be gone from the middle of a frame
/// on: the host makes a call of its own that changes nothing, for the table
/// to be restored now, and hooks it again.
unsafe extern "system" fn swap_detour(context: *mut c_void, state: *mut c_void, previous: *mut *mut c_void) {
    let Some(original) = context_originals(context).map(|known| known.swap).filter(|&swap| swap != 0) else {
        return;
    };
    // The state the context started in has no name until it is swapped out;
    // ask for it then even if Phoenix does not.
    let mut named: *mut c_void = std::ptr::null_mut();
    let ask = previous.is_null() && !swapped(context);
    // SAFETY: the slot held this function, and the arguments are the
    // caller's, or a pointer of the host's own for the previous state.
    unsafe {
        std::mem::transmute::<usize, SwapFn>(original)(context, state, if ask { &raw mut named } else { previous });
    }
    // SAFETY: Direct3D filled the pointer it was given.
    let before = if ask { named } else if previous.is_null() { std::ptr::null_mut() } else { unsafe { *previous } };
    let _ = std::panic::catch_unwind(|| {
        note_state(context, state, before);
        // SAFETY: Direct3D's live context, on the thread drawing with it.
        unsafe {
            if let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&context) {
                context.PSSetSamplers(0, None);
            }
            patch_context(context);
        }
    });
    if !named.is_null() {
        // SAFETY: the reference Direct3D returned to the host's own pointer.
        drop(unsafe { IUnknown::from_raw(named) });
    }
}

/// Whether `context`'s state has been swapped before.
fn swapped(context: *mut c_void) -> bool {
    STATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|known| known.context == context as usize)
}

/// Remembers that `context` now draws in `state`, having left `before`.
fn note_state(context: *mut c_void, state: *mut c_void, before: *mut c_void) {
    let mut states = STATES.lock().unwrap_or_else(PoisonError::into_inner);
    let index = match states.iter().position(|known| known.context == context as usize) {
        Some(index) => index,
        None => {
            // Phoenix keeps a context or two; forget the oldest of many.
            if states.len() >= 16 {
                states.remove(0);
            }
            states.push(State {
                context: context as usize,
                home: before as usize,
                current: 0,
            });
            states.len() - 1
        }
    };
    states[index].current = state as usize;
    let away = states.iter().filter(|known| known.home != 0 && known.current != known.home).count();
    AWAY.store(away, Ordering::Release);
}

/// Whether `context` is in a state other than the one GPUI draws in: what
/// Phoenix binds, maps and clips there is not GPUI's frame.
fn away(context: *mut c_void) -> bool {
    AWAY.load(Ordering::Acquire) != 0
        && STATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|known| known.context == context as usize && known.home != 0 && known.current != known.home)
}

/// Takes the state `context` is in as the one GPUI draws in, and returns
/// whether it was thought to be another: a window's frame just ended in it.
fn settle(context: *mut c_void) -> bool {
    if AWAY.load(Ordering::Acquire) == 0 {
        return false;
    }
    let mut states = STATES.lock().unwrap_or_else(PoisonError::into_inner);
    let mut settled = false;
    for known in states.iter_mut().filter(|known| known.context == context as usize) {
        settled |= known.home != 0 && known.current != known.home;
        known.home = known.current;
    }
    let away = states.iter().filter(|known| known.home != 0 && known.current != known.home).count();
    AWAY.store(away, Ordering::Release);
    settled
}

/// The size of the window back buffer GPUI is drawing to on `context`, when
/// a background shows behind it.
fn target_of(context: *mut c_void) -> Option<(f32, f32)> {
    if !TRACKING.load(Ordering::Acquire) || !drawing() || away(context) {
        return None;
    }
    let bound = FRAMES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|frame| frame.context == context as usize)
        .and_then(|frame| frame.target);
    bound.or_else(drawn_window)
}

/// The size of the window whose surface GPUI is drawing now, between
/// `BeginDraw` and `EndDraw`. Since 2498 GPUI uploads a frame's records
/// before it binds the surface's texture, so they are not seen as a
/// window's by the bind.
fn drawn_window() -> Option<(f32, f32)> {
    let size = *LAST_DRAWN.lock().unwrap_or_else(PoisonError::into_inner);
    probe_step("records taken to be the window's whose surface was drawn last");
    size
}

/// The size of the window whose composition surface GPUI began drawing
/// last, if it shows a background layer: since 2498 GPUI uploads a frame's
/// records before `BeginDraw`, so they are taken to be that window's.
static LAST_DRAWN: Mutex<Option<(f32, f32)>> = Mutex::new(None);
/// Whether Phoenix draws its windows through composition surfaces, as
/// since 2498, whose quads are not uploaded in the order they are painted.
static SURFACE_FRAMES: AtomicBool = AtomicBool::new(false);

/// Notes the window a surface's draw is for, as [`LAST_DRAWN`].
fn note_drawn(surface: usize) {
    let known = WINDOWS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|window| window.chain == surface && window.tree.is_some())
        .map(|window| window.hwnd);
    let size = known
        .or_else(|| surface_window(surface))
        .filter(|&hwnd| underlaid(hwnd))
        .and_then(client_size)
        .map(|(width, height)| (width as f32, height as f32));
    // A window without one takes the guess away: its records are not
    // recoloured as another's.
    *LAST_DRAWN.lock().unwrap_or_else(PoisonError::into_inner) = size;
}

/// Remembers the quad buffers GPUI maps while it draws over a background.
unsafe extern "system" fn map_detour(
    context: *mut c_void,
    resource: *mut c_void,
    subresource: u32,
    kind: i32,
    flags: u32,
    mapped: *mut D3D11_MAPPED_SUBRESOURCE,
) -> i32 {
    let Some(originals) = context_originals(context) else {
        return E_FAIL;
    };
    // SAFETY: the slot held this function, and the arguments are the caller's.
    let result = unsafe {
        std::mem::transmute::<usize, MapFn>(originals.map)(context, resource, subresource, kind, flags, mapped)
    };
    if result < 0 || mapped.is_null() || kind != MAP_WRITE_DISCARD {
        return result;
    }
    let target = target_of(context);
    let scene = changes_scene() && !away(context);
    if target.is_none() && !scene {
        return result;
    }
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: a live resource just mapped; `mapped` was filled in.
        unsafe {
            let Some(buffer) = ID3D11Resource::from_raw_borrowed(&resource)
                .and_then(|resource| resource.cast::<ID3D11Buffer>().ok())
            else {
                return;
            };
            let mut desc = D3D11_BUFFER_DESC::default();
            buffer.GetDesc(&mut desc);
            let stride = desc.StructureByteStride;
            let data = (*mapped).pData;
            let target = target.filter(|_| stride == QUAD_SIZE);
            let scene = scene && scene_handles(stride);
            if data.is_null() || (target.is_none() && !scene) {
                return;
            }
            let count = desc.ByteWidth / stride;
            // GPUI writes its records from the first on; the rest keep this.
            let orders = data.cast::<u32>();
            for record in 0..count as usize {
                orders.add(record * stride as usize / 4).write_unaligned(QUAD_UNUSED);
            }
            // An earlier mapping of this buffer is over, seen or not.
            if let Some(target) = target {
                let mut known = MAPPED.lock().unwrap_or_else(PoisonError::into_inner);
                known.retain(|&(known, ..)| known != resource as usize);
                known.push((resource as usize, data as usize, count, target));
            }
            if scene {
                let mut known = SCENE.lock().unwrap_or_else(PoisonError::into_inner);
                known.retain(|&(known, ..)| known != resource as usize);
                // A buffer never unmapped, such as one whose device went,
                // is not kept for ever.
                if known.len() >= 64 {
                    known.remove(0);
                }
                known.push((resource as usize, data as usize, count, stride));
            }
        }
    });
    result
}

/// Whether anything changes GPUI's records in every window, background or
/// not.
fn changes_scene() -> bool {
    crate::focus::active() || crate::shapes::active()
}

/// Whether the records of a buffer `stride` bytes apart are changed for
/// every window.
fn scene_handles(stride: u32) -> bool {
    (stride == QUAD_SIZE && crate::focus::active()) || (crate::shapes::active() && crate::shapes::handles(stride))
}

/// Changes GPUI's records for every window: the focus ring, corners and
/// shadows.
fn change_scene(data: usize, count: u32, stride: u32) {
    // SAFETY: the buffer's mapped memory holds `count` records until
    // unmapped.
    let records = unsafe { std::slice::from_raw_parts_mut(data as *mut u32, count as usize * stride as usize / 4) };
    if stride == QUAD_SIZE {
        crate::focus::apply(records);
    }
    if crate::shapes::active() {
        crate::shapes::apply(records, stride, crate::window::dpi().unwrap_or(96) as f32);
    }
}

/// Fades GPUI's base layer before its upload reaches the GPU.
unsafe extern "system" fn unmap_detour(context: *mut c_void, resource: *mut c_void, subresource: u32) {
    let Some(originals) = context_originals(context) else {
        return;
    };
    // Every remembered buffer is forgotten here, shown or not: its memory
    // is gone after this call.
    let mapped = {
        let mut mapped = MAPPED.lock().unwrap_or_else(PoisonError::into_inner);
        mapped
            .iter()
            .rposition(|&(known, ..)| known == resource as usize)
            .map(|index| mapped.remove(index))
    };
    if let Some((_, data, count, (width, height))) = mapped {
        let active = ACTIVE
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|active| (active.spec.surfaces, active.spec.panels));
        let recolour = *RECOLOUR.read().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: the buffer's mapped memory holds `count` quads until unmapped.
        let quads = unsafe {
            std::slice::from_raw_parts_mut(data as *mut u32, count as usize * QUAD_WORDS)
        };
        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
            if recolour.is_some() {
                probe_panels(quads, width, height, "before");
            }
            if let Some(recolour) = recolour {
                // Over a background the panels are faded next, in the
                // colour `panels` says.
                let recolour = Recolour { panels: recolour.panels.filter(|_| active.is_none()), ..recolour };
                recolour_panels(quads, width, height, recolour);
                probe_panels(quads, width, height, "after");
            }
            if let Some((surfaces, panels)) = active {
                probe_panels(quads, width, height, "unfaded");
                probe_timeline(|| {
                    let stacks: Vec<String> = panel_stacks(quads, width, height)
                        .iter()
                        .map(|(rect, fills)| {
                            let kinds: String = fills
                                .iter()
                                .map(|&start| match quads[start + QUAD_TAG] {
                                    1 => 'g',
                                    _ if f32::from_bits(quads[start + QUAD_SOLID + 3]) >= 0.999 => 'O',
                                    _ => 't',
                                })
                                .collect();
                            format!("{:?}:{kinds}", rect.map(f32::round))
                        })
                        .collect();
                    format!("batch {} quads: {}", count, stacks.join(" "))
                });
                let ordered = !SURFACE_FRAMES.load(Ordering::Acquire);
                fade_panels(quads, width, height, surfaces, crate::palette::surface_alphas(), panels, ordered);
                probe_panels(quads, width, height, "faded");
            }
        }));
    }
    let scene = {
        let mut scene = SCENE.lock().unwrap_or_else(PoisonError::into_inner);
        scene.iter().rposition(|&(known, ..)| known == resource as usize).map(|index| scene.remove(index))
    };
    if let Some((_, data, count, stride)) = scene {
        let _ = std::panic::catch_unwind(|| change_scene(data, count, stride));
    }
    // SAFETY: the slot held this function, and the arguments are the caller's.
    unsafe { std::mem::transmute::<usize, UnmapFn>(originals.unmap)(context, resource, subresource) };
}

/// A large fill of Phoenix's base layer.
struct Fill {
    /// Where its quad starts.
    start: usize,
    /// What it covers, its bounds within its content mask: left, top,
    /// right, bottom.
    rect: [f32; 4],
    /// Its bounds, before its content mask: left, top, right, bottom.
    bounds: [f32; 4],
    /// Its opacity where a gradient starts and where it ends; the same for
    /// a solid fill.
    alpha: [f32; 2],
    gradient: bool,
    /// Whether it is in a surface colour the palette lowered.
    token: bool,
}

/// Fills of one size over one another: a panel as Phoenix paints it.
struct Stack {
    /// Its fills in `Fill`s, in the order they are painted.
    fills: Vec<usize>,
    /// What all of them cover.
    rect: [f32; 4],
    /// Whether nothing shows through them.
    opaque: bool,
    /// Whether fills clipped to less of it joined it, as a gradient of a
    /// 2498 client theme's does: its fill that shows is clipped to all of
    /// it.
    merged: bool,
}

/// Fades Phoenix's base layer (draw order 1) for a background, so that the
/// image shows through the window evenly: `surfaces` is how opaque the
/// window stays, however many fills lie over one another.
///
/// Phoenix paints a panel as a stack of fills of one size (a surface in a
/// token colour, and for a gradient client theme an opaque colour and a
/// gradient over it), and fading each fill alike would leave a stack of
/// three far more opaque than a stack of one. So each stack is faded as one:
/// every fill keeps the share of the panel's colour it had, and an opaque
/// stack's opacity comes to `surfaces`. (A tint with nothing opaque under
/// it stays nearly as it is: it is there to be seen.) Under a gradient a
/// fill shows unevenly, in a way no alpha of its own gives back, so a stack
/// with a gradient becomes that one gradient, from the colour the stack has
/// where it starts to the colour it has where it ends.
///
/// Panels lie over one another too: the window's own fill under all of
/// them, a toolbar over the top of the chat. A stack is cut down to where
/// no opaque stack painted after it covers it (with `ordered` false, as
/// since 2498 where the buffer is not in paint order: no smaller opaque
/// stack inside it), its spare fills taking the
/// further rectangles of what is left; a stack with too few for them stays
/// whole, and is more opaque where it is covered. And where two panels
/// leave a pixel between them, which the window's fill no longer covers,
/// the first grows over it.
///
/// `tokens` are the alphas an opaque surface colour comes with, as the
/// palette has already lowered those: they count as opaque here. Anything
/// else in such a colour, a card or a layer over the panels such as User
/// Settings, gets its opacity back: only the panels are see-through.
///
/// A fade is not painted over a panel: a small gradient from nothing to a
/// surface's colour, which hides what runs under a panel's edge (a
/// channel's topic under its toolbar) by ending in the panel's own colour.
/// On a see-through panel it would lie as a band of that colour. Inside a
/// layer that stays solid it fades into that, as before.
///
/// `panels`, where a theme gives it, is the colour a stack with a gradient
/// gets in place of its own: a gradient client theme's panels are in the
/// colours of that theme, which no token changes.
fn fade_panels(
    quads: &mut [u32],
    width: f32,
    height: f32,
    surfaces: f32,
    tokens: [f32; 2],
    panels: Option<[f32; 3]>,
    ordered: bool,
) {
    /// What a panel spans of the window's width or height, at least.
    const SPAN: f32 = 0.4;
    /// Its least width and height, and the share of the window that makes
    /// any fill a panel.
    const THICK: f32 = 24.0;
    const SHARE: f32 = 0.02;
    /// How far the edges of one stack's fills may differ.
    const SAME: f32 = 2.0;
    /// The opacity from which a stack hides what is under it.
    const OPAQUE: f32 = 0.999;
    if surfaces >= 1.0 || !(width >= 1.0 && height >= 1.0) {
        return;
    }
    let float = |word: u32| f32::from_bits(word);
    let rect = |quad: &[u32], at: usize| {
        let [x, y, w, h] = [0, 1, 2, 3].map(|index| float(quad[at + index]));
        [x, y, x + w, y + h]
    };
    let lowered = |alpha: f32| tokens.iter().any(|&token| token < 1.0 && (alpha - token).abs() < 0.002);
    let covered = |quad: &[u32]| {
        let (bounds, mask) = (rect(quad, QUAD_BOUNDS), rect(quad, QUAD_MASK));
        let covers = [
            bounds[0].max(mask[0]).max(0.0),
            bounds[1].max(mask[1]).max(0.0),
            bounds[2].min(mask[2]).min(width),
            bounds[3].min(mask[3]).min(height),
        ];
        (bounds, covers)
    };
    // A NaN fails every comparison.
    let sized = |w: f32, h: f32| {
        w >= THICK && h >= THICK && (w >= width * SPAN || h >= height * SPAN || w * h >= width * height * SHARE)
    };
    // The layers over the panels that stay solid: what a fade inside one
    // fades into.
    let solid_layers: Vec<[f32; 4]> = quads
        .chunks_exact(QUAD_WORDS)
        .filter(|quad| quad[QUAD_ORDER] != QUAD_UNUSED && quad[QUAD_ORDER] > 1 && quad[QUAD_TAG] == 0)
        .filter(|quad| {
            let alpha = float(quad[QUAD_SOLID + 3]);
            alpha >= OPAQUE || lowered(alpha)
        })
        .map(|quad| covered(quad).1)
        .filter(|covers| sized(covers[2] - covers[0], covers[3] - covers[1]))
        .collect();
    let mut layers: Vec<Fill> = Vec::new();
    for (index, quad) in quads.chunks_exact_mut(QUAD_WORDS).enumerate() {
        if quad[QUAD_ORDER] == QUAD_UNUSED || quad[QUAD_TAG] > 1 {
            continue;
        }
        let (bounds, covers) = covered(quad);
        let (w, h) = (covers[2] - covers[0], covers[3] - covers[1]);
        let gradient = quad[QUAD_TAG] == 1;
        // A piece of a panel is a panel's too. Since 2498 a gradient client
        // theme's fill of one panel comes as several quads with the
        // panel's bounds, each clipped to a part of it: the Friends page's
        // toolbar is a block under its tabs, the rest of the row, and a
        // strip a few pixels high above and below. Left opaque, those lie
        // solid in a see-through panel.
        let solid = float(quad[QUAD_SOLID + 3]);
        let piece = !gradient
            && (solid >= OPAQUE || lowered(solid))
            && w >= 1.0
            && h >= 1.0
            && sized(bounds[2].min(width) - bounds[0].max(0.0), bounds[3].min(height) - bounds[1].max(0.0));
        let panel = sized(w, h) || piece;
        if quad[QUAD_ORDER] > 1 || !panel {
            // Not a panel: a card, a control or a layer over the panels, in
            // a surface colour the palette lowered for the panels' sake. It
            // is solid again, as it was; left lowered it would stack over
            // the see-through panel under it, more opaque than the panels
            // around it and less than itself.
            let colours: &[usize] = if gradient { &QUAD_STOPS } else { &[QUAD_SOLID] };
            // A fade into a panel's colour, over the panel: not painted.
            // What is gone is black as well as clear.
            let stops = QUAD_STOPS.map(|stop| float(quad[stop + 3]));
            let fade = gradient && (0..2).any(|end| stops[end].abs() <= 0.002 && lowered(stops[1 - end]));
            let within = |layer: &[f32; 4]| {
                layer[0] <= covers[0] + 1.0 && layer[1] <= covers[1] + 1.0 && layer[2] >= covers[2] - 1.0 && layer[3] >= covers[3] - 1.0
            };
            if fade && !solid_layers.iter().any(within) {
                for at in QUAD_STOPS {
                    quad[at + 2] = 0.0f32.to_bits();
                    quad[at + 3] = 0.0f32.to_bits();
                }
                continue;
            }
            for at in colours.iter().map(|at| at + 3) {
                if lowered(float(quad[at])) {
                    quad[at] = 1.0f32.to_bits();
                }
            }
            continue;
        }
        let alpha = if gradient {
            QUAD_STOPS.map(|stop| float(quad[stop + 3]))
        } else {
            [float(quad[QUAD_SOLID + 3]); 2]
        };
        if !alpha.iter().all(|alpha| alpha.is_finite()) {
            continue;
        }
        let token = !gradient && lowered(alpha[0]);
        let alpha = alpha.map(|alpha| if lowered(alpha) { 1.0 } else { alpha.clamp(0.0, 1.0) });
        layers.push(Fill { start: index * QUAD_WORDS, rect: covers, bounds, alpha, gradient, token });
    }

    let mut stacks: Vec<Stack> = Vec::new();
    for (index, layer) in layers.iter().enumerate() {
        let same = |stack: &&mut Stack| {
            let first = &layers[stack.fills[0]].rect;
            first.iter().zip(&layer.rect).all(|(a, b)| (a - b).abs() <= SAME)
        };
        match stacks.iter_mut().find(same) {
            Some(stack) => {
                stack.fills.push(index);
                let [left, top, right, bottom] = stack.rect;
                stack.rect = [
                    left.max(layer.rect[0]),
                    top.max(layer.rect[1]),
                    right.min(layer.rect[2]),
                    bottom.min(layer.rect[3]),
                ];
            }
            None => stacks.push(Stack { fills: vec![index], rect: layer.rect, opaque: false, merged: false }),
        }
    }
    let opaque = |stack: &Stack| {
        (0..2).all(|end| {
            let through: f32 = stack.fills.iter().map(|&fill| 1.0 - layers[fill].alpha[end]).product();
            through <= 1.0 - OPAQUE
        })
    };
    for stack in &mut stacks {
        stack.opaque = opaque(stack);
    }
    // Since 2498 a panel's fills are not all clipped alike: a gradient
    // client theme's gradient may cover less of the panel than the fills
    // under it, though its bounds are the panel's. Such fills, see-through
    // alone, join the opaque stack they lie in.
    let mut index = 0;
    while index < stacks.len() {
        let joins = if stacks[index].opaque {
            None
        } else {
            stacks.iter().position(|other| {
                let inside = (0..2).all(|at| other.rect[at] <= stacks[index].rect[at] + 1.0)
                    && (2..4).all(|at| other.rect[at] >= stacks[index].rect[at] - 1.0);
                let same = stacks[index].fills.iter().all(|&fill| {
                    other.fills.iter().any(|&known| {
                        layers[known].bounds.iter().zip(&layers[fill].bounds).all(|(a, b)| (a - b).abs() <= SAME)
                    })
                });
                other.opaque && !std::ptr::eq(other, &stacks[index]) && inside && same
            })
        };
        match joins {
            Some(into) => {
                let joined = stacks.remove(index);
                let into = if into > index { into - 1 } else { into };
                stacks[into].fills.extend(joined.fills);
                stacks[into].merged = true;
            }
            None => index += 1,
        }
    }
    // Since 2498 the fills' order in the buffer is not the order they are
    // painted in: a stack is taken as Phoenix paints a panel, token
    // surfaces, then other opaque fills, then gradients over them, then
    // tints; in the buffer's order within each.
    for stack in &mut stacks {
        stack.fills.sort_by_key(|&fill| {
            let layer = &layers[fill];
            match (layer.token, layer.gradient, layer.alpha[0] >= OPAQUE) {
                (true, ..) => 0,
                (false, false, true) => 1,
                (false, true, _) => 2,
                (false, false, false) => 3,
            }
        });
    }
    let whole = |rect: &[f32; 4]| {
        rect[0] <= 0.5 && rect[1] <= 0.5 && rect[2] >= width - 1.0 && rect[3] >= height - 1.0
    };

    // A pixel between two panels: nothing half a pixel out from a side, a
    // panel a pixel and a half out, all along it.
    for index in 0..stacks.len() {
        if whole(&stacks[index].rect) {
            continue;
        }
        for side in 0..4 {
            let [left, top, right, bottom] = stacks[index].rect;
            let out = |along: f32, far: f32| match side {
                0 => [left - far, top + (bottom - top) * along],
                1 => [left + (right - left) * along, top - far],
                2 => [right + far, top + (bottom - top) * along],
                _ => [left + (right - left) * along, bottom + far],
            };
            let panel_at = |[x, y]: [f32; 2]| {
                stacks.iter().enumerate().any(|(other, stack)| {
                    let [left, top, right, bottom] = stack.rect;
                    other != index && !whole(&stack.rect) && x >= left && x < right && y >= top && y < bottom
                })
            };
            let gap = [0.1, 0.3, 0.5, 0.7, 0.9]
                .into_iter()
                .all(|along| !panel_at(out(along, 0.5)) && panel_at(out(along, 1.5)));
            if !gap {
                continue;
            }
            stacks[index].rect[side] += if side < 2 { -1.0 } else { 1.0 };
            for &fill in &stacks[index].fills {
                for at in [QUAD_BOUNDS, QUAD_MASK] {
                    let quad = &mut quads[layers[fill].start + at..][..4];
                    // The size grows; the left and top sides move as well.
                    quad[2 + side % 2] = (float(quad[2 + side % 2]) + 1.0).to_bits();
                    if side < 2 {
                        quad[side] = (float(quad[side]) - 1.0).to_bits();
                    }
                }
            }
        }
    }

    for stack in &stacks {
        // What is left of it, in rectangles, where later panels cover it.
        let covers: Vec<[f32; 4]> = stacks
            .iter()
            .filter(|other| {
                // In buffer order a later panel covers an earlier one. Out
                // of order, a panel covers the larger ones it lies in, as
                // Phoenix lays them out.
                let inside = |outer: &[f32; 4], inner: &[f32; 4]| {
                    outer[0] <= inner[0] + 1.0 && outer[1] <= inner[1] + 1.0 && outer[2] >= inner[2] - 1.0 && outer[3] >= inner[3] - 1.0
                };
                let area = |rect: &[f32; 4]| (rect[2] - rect[0]) * (rect[3] - rect[1]);
                other.opaque
                    && if ordered {
                        other.fills[0] > stack.fills[0]
                    } else {
                        inside(&stack.rect, &other.rect) && area(&other.rect) < area(&stack.rect)
                    }
            })
            .map(|other| other.rect)
            .filter(|cover| {
                cover[0] < stack.rect[2] && cover[2] > stack.rect[0] && cover[1] < stack.rect[3] && cover[3] > stack.rect[1]
            })
            .collect();
        let parts = (!covers.is_empty())
            .then(|| uncovered(stack.rect, &covers))
            .filter(|parts| parts.len() <= stack.fills.len());
        // Black as well as clear: what does not show adds no colour, even
        // where it is blended as already multiplied by its alpha.
        let zero = |quads: &mut [u32], fill: usize| {
            let quad = &mut quads[layers[fill].start..][..QUAD_WORDS];
            for at in [QUAD_SOLID, QUAD_STOPS[0], QUAD_STOPS[1]] {
                quad[at + 2] = 0;
                quad[at + 3] = 0;
            }
        };
        if parts.as_ref().is_some_and(Vec::is_empty) {
            for &fill in &stack.fills {
                zero(quads, fill);
            }
            continue;
        }
        // From the top fill down, the share each has of the stack's colour
        // at each end of a gradient, and the stack's opacity there.
        let mut shows = [1.0f32; 2];
        let mut shares = vec![[0.0f32; 2]; stack.fills.len()];
        for (share, &fill) in shares.iter_mut().zip(&stack.fills).rev() {
            for end in 0..2 {
                share[end] = layers[fill].alpha[end] * shows[end];
                shows[end] *= 1.0 - layers[fill].alpha[end];
            }
        }
        // An opaque stack keeps `surfaces` of its opacity, a faint one
        // nearly all.
        let keep = shows.map(|through| 1.0 - (1.0 - surfaces) * (1.0 - through));
        let gradient = stack.fills.iter().rev().copied().find(|&fill| layers[fill].gradient);
        let seen = shares.iter().filter(|share| share[0] > 0.0 || share[1] > 0.0).count();
        let carrier = if gradient.is_none() && (parts.is_none() || seen <= 1) {
            // Solid fills, each keeping its share as an alpha of its own.
            let mut taken = 0.0f32;
            for (share, &fill) in shares.iter().zip(&stack.fills).rev() {
                let share = keep[0] * share[0];
                let room = 1.0 - taken;
                let alpha = if room > 1e-4 { (share / room).clamp(0.0, 1.0) } else { 0.0 };
                taken += share;
                quads[layers[fill].start + QUAD_SOLID + 3] = alpha.to_bits();
            }
            shares.iter().zip(&stack.fills).find(|(share, _)| share[0] > 0.0).map(|(_, &fill)| fill)
        } else {
            // One fill takes the stack's colour at each end: the sum of the
            // shares, or the colour of the one fill that is all of it.
            let mut colour = [[0.0f32; 3]; 2];
            let mut weight = [0.0f32; 2];
            let mut only: [Option<[u32; 3]>; 2] = [None; 2];
            let mut most = (0.0f32, stack.fills[0]);
            for (share, &fill) in shares.iter().zip(&stack.fills) {
                let quad = &quads[layers[fill].start..][..QUAD_WORDS];
                for end in 0..2 {
                    if share[end] <= 0.0 {
                        continue;
                    }
                    let at = if layers[fill].gradient { QUAD_STOPS[end] } else { QUAD_SOLID };
                    let hsl = [quad[at], quad[at + 1], quad[at + 2]];
                    if share[end] >= OPAQUE {
                        only[end] = Some(hsl);
                    }
                    let rgb = hsl_to_rgb(hsl.map(f32::from_bits));
                    for channel in 0..3 {
                        colour[end][channel] += share[end] * rgb[channel];
                    }
                    weight[end] += share[end];
                }
                if share[0] >= most.0 {
                    most = (share[0], fill);
                }
            }
            for &fill in &stack.fills {
                zero(quads, fill);
            }
            let carrier = gradient.unwrap_or(most.1);
            let quad = &mut quads[layers[carrier].start..][..QUAD_WORDS];
            for end in 0..2 {
                let at = if gradient.is_some() { QUAD_STOPS[end] } else { QUAD_SOLID };
                if weight[end] > 1e-4 {
                    let hsl = match panels.filter(|_| gradient.is_some()) {
                        Some(panels) => panels.map(f32::to_bits),
                        None => only[end]
                            .unwrap_or_else(|| rgb_to_hsl(colour[end].map(|sum| sum / weight[end])).map(f32::to_bits)),
                    };
                    quad[at..at + 3].copy_from_slice(&hsl);
                }
                quad[at + 3] = (keep[end] * weight[end]).clamp(0.0, 1.0).to_bits();
            }
            Some(carrier)
        };
        let Some(carrier) = carrier else {
            continue;
        };
        let from = layers[carrier].start;
        let Some(parts) = parts else {
            if stack.merged {
                let [left, top, right, bottom] = stack.rect;
                quads[from + QUAD_MASK..from + QUAD_MASK + 4]
                    .copy_from_slice(&[left, top, right - left, bottom - top].map(f32::to_bits));
            }
            continue;
        };
        let mut copy = [0u32; QUAD_WORDS];
        copy.copy_from_slice(&quads[from..from + QUAD_WORDS]);
        let mask = if stack.merged { stack.rect } else { rect(&copy, QUAD_MASK) };
        let mut spare = stack.fills.iter().copied().filter(|&fill| fill != carrier);
        for (index, part) in parts.iter().enumerate() {
            let to = match index {
                0 => from,
                _ => match spare.next() {
                    Some(fill) => layers[fill].start,
                    None => break,
                },
            };
            let cut = [mask[0].max(part[0]), mask[1].max(part[1]), mask[2].min(part[2]), mask[3].min(part[3])];
            let cut = [cut[0], cut[1], (cut[2] - cut[0]).max(0.0), (cut[3] - cut[1]).max(0.0)];
            quads[to..to + QUAD_WORDS].copy_from_slice(&copy);
            quads[to + QUAD_MASK..to + QUAD_MASK + 4].copy_from_slice(&cut.map(f32::to_bits));
        }
    }
}

/// The panels of Phoenix's base layer (draw order 1), as stacks of fills of
/// one size, in the order painted: what each covers, and its fills by
/// where their quads start, in the order painted.
fn panel_stacks(quads: &[u32], width: f32, height: f32) -> Vec<([f32; 4], Vec<usize>)> {
    /// As in `fade_panels`.
    const SPAN: f32 = 0.4;
    const THICK: f32 = 24.0;
    const SHARE: f32 = 0.02;
    const SAME: f32 = 2.0;
    let float = |word: u32| f32::from_bits(word);
    let mut stacks: Vec<([f32; 4], Vec<usize>)> = Vec::new();
    for (index, quad) in quads.chunks_exact(QUAD_WORDS).enumerate() {
        if quad[QUAD_ORDER] == QUAD_UNUSED || quad[QUAD_ORDER] > 1 || quad[QUAD_TAG] > 1 {
            continue;
        }
        // By the fill's own bounds, not its content mask: since 2498 a
        // client theme's gradient comes with another mask than the fills
        // under it, though it paints the same panel.
        let [x, y, w, h] = [0, 1, 2, 3].map(|at| float(quad[QUAD_BOUNDS + at]));
        let covers = [x.max(0.0), y.max(0.0), (x + w).min(width), (y + h).min(height)];
        let (w, h) = (covers[2] - covers[0], covers[3] - covers[1]);
        // A NaN fails every comparison.
        let panel = w >= THICK && h >= THICK && (w >= width * SPAN || h >= height * SPAN || w * h >= width * height * SHARE);
        if !panel {
            continue;
        }
        match stacks.iter_mut().find(|(rect, _)| rect.iter().zip(&covers).all(|(a, b)| (a - b).abs() <= SAME)) {
            Some((_, fills)) => fills.push(index * QUAD_WORDS),
            None => stacks.push((covers, vec![index * QUAD_WORDS])),
        }
    }
    stacks
}

/// The hues and saturations of a gradient client theme's fills, as last
/// seen in the panels: its opaque colours and its gradients.
static CLIENT: Mutex<ClientColours> =
    Mutex::new(ClientColours { solids: Vec::new(), gradients: Vec::new(), tokens: Vec::new(), painted: Vec::new() });

struct ClientColours {
    solids: Vec<[f32; 2]>,
    gradients: Vec<[f32; 2]>,
    /// The token surfaces of the panels, as last seen in each window: what
    /// the client theme's fills over them are painted as. Phoenix does not
    /// send a surface with every frame it sends the fills over it.
    tokens: Vec<Shown>,
    /// The panels the client theme's fills were painted as, as last seen:
    /// what its fills outside the panels, over them, are painted as.
    painted: Vec<Shown>,
}

/// A panel in one of the theme's colours.
#[derive(Clone, Copy)]
struct Shown {
    /// The size of the window it is in.
    window: [f32; 2],
    /// What it covers: left, top, right, bottom.
    rect: [f32; 4],
    /// The bounds of its element, of which a content mask may leave less.
    bounds: [f32; 4],
    /// Its hue, saturation and lightness, as a quad holds them.
    colour: [u32; 3],
}

/// How many of each `CLIENT` remembers: a window has a few panels, and a
/// panel is sent in a few pieces.
const SHOWN_KEPT: usize = 48;

/// Whether two elements' bounds are the same, to the two pixels a stack's
/// fills differ by.
fn alike(a: &[f32; 4], b: &[f32; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 2.0)
}

/// Whether `outer` covers `inner`, to a pixel.
fn covers(outer: &[f32; 4], inner: &[f32; 4]) -> bool {
    outer[0] <= inner[0] + 1.0 && outer[1] <= inner[1] + 1.0 && outer[2] >= inner[2] - 1.0 && outer[3] >= inner[3] - 1.0
}

fn area(rect: &[f32; 4]) -> f32 {
    (rect[2] - rect[0]).max(0.0) * (rect[3] - rect[1]).max(0.0)
}

/// Remembers `shown`, in place of what was known of where it lies: the
/// same panel, or panels of a layout the window no longer has.
fn remember(known: &mut Vec<Shown>, shown: Shown) {
    let apart = |a: &[f32; 4], b: &[f32; 4]| a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1];
    known.retain(|other| {
        // One inside the other is a panel within a panel: both are kept.
        let nested = covers(&other.rect, &shown.rect) || covers(&shown.rect, &other.rect);
        let same = other.rect.iter().zip(&shown.rect).all(|(a, b)| (a - b).abs() <= 2.0);
        other.window != shown.window || apart(&other.rect, &shown.rect) || (nested && !same)
    });
    if known.len() >= SHOWN_KEPT {
        known.remove(0);
    }
    known.push(shown);
}

/// The smallest of `known` in a window of this size that `wanted` picks.
fn smallest(known: &[Shown], window: [f32; 2], wanted: impl Fn(&Shown) -> bool) -> Option<Shown> {
    // Of two with the same bounds, the later is painted over the earlier.
    known
        .iter()
        .rev()
        .filter(|shown| shown.window == window && wanted(shown))
        .min_by(|a, b| area(&a.rect).total_cmp(&area(&b.rect)))
        .copied()
}

/// How many of each `CLIENT` keeps: a client theme has a few.
const CLIENT_KEPT: usize = 8;
/// How far a hue or saturation may be from one of the client theme's.
const CLIENT_NEAR: f32 = 0.004;

fn near_any(known: &[[f32; 2]], colour: [f32; 2]) -> bool {
    known.iter().any(|known| (known[0] - colour[0]).abs() <= CLIENT_NEAR && (known[1] - colour[1]).abs() <= CLIENT_NEAR)
}

fn learn(known: &mut Vec<[f32; 2]>, colour: [f32; 2]) {
    if !colour.iter().all(|value| value.is_finite()) || near_any(known, colour) {
        return;
    }
    if known.len() >= CLIENT_KEPT {
        known.remove(0);
    }
    known.push(colour);
}

/// Paints the panels of a gradient client theme as a theme asks: in one
/// colour, `panels`, where it gives one; otherwise in the surface colours
/// the gradient covers, where the theme sets those; and at its saturation.
///
/// Phoenix paints such a panel as one or two surfaces in token colours,
/// then an opaque colour and a gradient from it, sometimes twice: the part
/// from the opaque fill under the first gradient up is the client theme's.
/// Its opaque fill is painted in the colour of the token surface under it
/// and its gradient goes. The fill is painted, not taken away to show the
/// surface: Phoenix does not send a surface with every frame it sends the
/// fills over it, and what would show then is whatever the window was
/// cleared to. A surface seen in one frame is remembered for the frames
/// without it, so a panel is one colour whichever way it is sent.
///
/// A panel that is only the client theme's, and the window's own fills,
/// take the theme's base colours: `background-base-lowest` at the window's
/// left and top edges (the title bar, the server list),
/// `background-base-lower` elsewhere (the chat). The window's token
/// surface, under all of them, colours them only where the theme has no
/// base colour and the frame has that surface.
///
/// The account panel in the corner is a card over the sidebar, too small
/// to count as a panel, painted only in the client theme's opaque colour
/// and gradient. Those fills, and any others outside the panels in the
/// client theme's colours (an opaque fill, or a gradient from clear to
/// opaque, of a hue and saturation the panels' had), are painted as the
/// panels are, but stay solid: the opaque fill takes `panels`, or the
/// colour of the theme's panel it lies over, and the gradient goes.
fn recolour_panels(quads: &mut [u32], width: f32, height: f32, recolour: Recolour) {
    if !(width >= 1.0 && height >= 1.0) {
        return;
    }
    let alpha = |quad: &[u32], at: usize| f32::from_bits(quad[at + 3]);
    let hue = |quad: &[u32], at: usize| [f32::from_bits(quad[at]), f32::from_bits(quad[at + 1])];
    let opaque = |quad: &[u32]| quad[QUAD_TAG] == 0 && alpha(quad, QUAD_SOLID) >= 0.999;
    let stacks = panel_stacks(quads, width, height);
    let mut client = CLIENT.lock().unwrap_or_else(PoisonError::into_inner);
    let own_colours: Vec<[f32; 2]> = recolour.own.iter().flatten().copied().collect();
    let own = |colour: [f32; 2]| near_any(&own_colours, colour);
    // The client theme's opaque colour, learnt first from every stack: the
    // one opaque fill clipped as a gradient of the stack is, or else the
    // opaque fill painted just before the first gradient.
    for (_, fills) in &stacks {
        for &gradient in fills.iter().filter(|&&start| quads[start + QUAD_TAG] == 1) {
            let mut alike = fills.iter().filter(|&&start| {
                opaque(&quads[start..]) && quads[start + QUAD_MASK..start + QUAD_MASK + 4] == quads[gradient + QUAD_MASK..gradient + QUAD_MASK + 4]
            });
            if let (Some(&only), None) = (alike.next(), alike.next()) {
                let colour = hue(&quads[only..], QUAD_SOLID);
                if !own(colour) {
                    learn(&mut client.solids, colour);
                }
            }
            learn(&mut client.gradients, hue(&quads[gradient..], QUAD_STOPS[0]));
        }
        if let Some(first) = fills.iter().position(|&start| quads[start + QUAD_TAG] == 1) {
            if let Some(&under) = first.checked_sub(1).map(|below| &fills[below]).filter(|&&under| opaque(&quads[under..])) {
                let colour = hue(&quads[under..], QUAD_SOLID);
                if !own(colour) {
                    learn(&mut client.solids, colour);
                }
            }
        }
    }
    // Since 2498 the order of the fills in the buffer is not the order they
    // are painted in, so each stack is taken as a whole: its gradients and
    // its opaque fills in the client theme's colour are the client
    // theme's; any other opaque fill is a token surface it covers. Phoenix
    // paints some panels, such as the chat, in the client theme's fills
    // alone; those take the theme's own base colour.
    let theirs = |quad: &[u32]| quad[QUAD_TAG] == 1 || (opaque(quad) && near_any(&client.solids, hue(quad, QUAD_SOLID)));
    let clipped = |quad: &[u32]| {
        let [x, y, w, h] = [0, 1, 2, 3].map(|at| f32::from_bits(quad[QUAD_BOUNDS + at]));
        let [mx, my, mw, mh] = [0, 1, 2, 3].map(|at| f32::from_bits(quad[QUAD_MASK + at]));
        [x.max(mx).max(0.0), y.max(my).max(0.0), (x + w).min(mx + mw).min(width), (y + h).min(my + mh).min(height)]
    };
    // A token surface is opaque, or as opaque as the palette leaves the
    // surfaces under a background; a hover's tint over a panel is neither.
    let lowered = crate::palette::surface_alphas();
    let token = |quad: &[u32]| {
        let alpha = alpha(quad, QUAD_SOLID);
        quad[QUAD_TAG] == 0 && (alpha >= 0.9 || lowered.iter().any(|&lowered| (alpha - lowered).abs() < 1e-3)) && !theirs(quad)
    };
    let window = [width, height];
    let whole = |rect: &[f32; 4]| rect[0] <= 0.5 && rect[1] <= 0.5 && rect[2] >= width - 1.0 && rect[3] >= height - 1.0;
    let bounds = |quad: &[u32]| {
        let [x, y, w, h] = [0, 1, 2, 3].map(|at| f32::from_bits(quad[QUAD_BOUNDS + at]));
        [x, y, x + w, y + h]
    };
    let mut here: Vec<Shown> = Vec::new();
    for (_, fills) in &stacks {
        for &start in fills {
            let quad = &quads[start..start + QUAD_WORDS];
            if token(quad) {
                let colour = [0, 1, 2].map(|at| quad[QUAD_SOLID + at]);
                here.push(Shown { window, rect: clipped(quad), bounds: bounds(quad), colour });
            }
        }
    }
    // The client theme's fills of each stack, by what they cover: since
    // 2498 one stack can hold several panels' fills, each clipped to its
    // own.
    let mut groups: Vec<([f32; 4], Vec<usize>)> = Vec::new();
    for (_, fills) in &stacks {
        let first = groups.len();
        for &start in fills.iter().filter(|&&start| theirs(&quads[start..])) {
            let rect = clipped(&quads[start..]);
            match groups[first..].iter_mut().find(|(known, _)| known.iter().zip(&rect).all(|(a, b)| (a - b).abs() <= 2.0)) {
                Some((_, mine)) => mine.push(start),
                None => groups.push((rect, vec![start])),
            }
        }
    }
    let mut painted: Vec<Shown> = Vec::new();
    for (rect, mine) in groups {
        // The window's own fills, however little of the window is left of
        // them: the title bar, a pixel between two panels.
        let element = bounds(&quads[mine[0]..]);
        let windows = whole(&element);
        // The panel's own token surface under them: the smallest that
        // covers them, in this frame or remembered from another, or the
        // one of their own element, which may be clipped to less than they
        // are (the message box's is, by its border). The window's, under
        // everything, is no panel's own.
        let under = |known: &[Shown], windows: bool| {
            smallest(known, window, |shown| {
                whole(&shown.rect) == windows && (covers(&shown.rect, &rect) || (!windows && alike(&shown.bounds, &element)))
            })
        };
        let token = under(&here, false)
            .or_else(|| under(&client.tokens, false))
            .filter(|_| recolour.surfaces && !windows);
        let frame = under(&here, true);
        // A panel the theme's surfaces do not reach: the window's edges
        // (the title bar, the server list) in its lowest base colour, the
        // rest in the one above.
        let edge = windows || !(rect[0] > 1.0 && rect[1] > 1.0);
        let bare = recolour.bare[usize::from(!edge)].filter(|_| recolour.surfaces);
        let theme = |[hue, saturation, lightness]: [f32; 3]| [hue, saturation * recolour.saturation, lightness].map(f32::to_bits);
        let colour = recolour
            .panels
            .map(theme)
            // A token colour is as the palette gave it, saturation and all.
            .or(token.map(|token| token.colour))
            .or(bare.map(theme))
            // No base colour of the theme's for it: the window's surface,
            // where this frame has it under them.
            .or(frame.filter(|_| recolour.surfaces).map(|frame| frame.colour));
        let carrier = mine.iter().copied().find(|&start| quads[start + QUAD_TAG] == 0).unwrap_or(mine[0]);
        for &start in &mine {
            let quad = &mut quads[start..start + QUAD_WORDS];
            match colour {
                Some(colour) if start == carrier => paint(quad, colour),
                _ => recolour_fill(quad, colour.is_some(), recolour.saturation),
            }
        }
        if let Some(colour) = colour {
            painted.push(Shown { window, rect, bounds: element, colour });
        }
    }
    // A surface over the whole window is the window's, or a layer over all
    // of it such as User Settings: neither is a panel's.
    for shown in here.into_iter().filter(|shown| !whole(&shown.rect)) {
        remember(&mut client.tokens, shown);
    }
    for &shown in &painted {
        remember(&mut client.painted, shown);
    }
    if client.solids.is_empty() && client.gradients.is_empty() {
        return;
    }
    let mut in_panels: Vec<usize> = stacks.iter().flat_map(|(_, fills)| fills.iter().copied()).collect();
    in_panels.sort_unstable();
    for (index, quad) in quads.chunks_exact_mut(QUAD_WORDS).enumerate() {
        if quad[QUAD_ORDER] == QUAD_UNUSED || quad[QUAD_TAG] > 1 || in_panels.binary_search(&(index * QUAD_WORDS)).is_ok() {
            continue;
        }
        let solid = quad[QUAD_TAG] == 0;
        let theirs = if solid {
            alpha(quad, QUAD_SOLID) >= 0.999 && near_any(&client.solids, hue(quad, QUAD_SOLID))
        } else {
            alpha(quad, QUAD_STOPS[0]) <= 0.001
                && alpha(quad, QUAD_STOPS[1]) >= 0.999
                && near_any(&client.gradients, hue(quad, QUAD_STOPS[0]))
        };
        if !theirs {
            continue;
        }
        // The colour of the theme's panel under the fill's middle: the
        // smallest of those it lies in, a surface or a panel painted as
        // one.
        let [x, y, w, h] = [0, 1, 2, 3].map(|at| f32::from_bits(quad[QUAD_BOUNDS + at]));
        let (x, y) = (x + w / 2.0, y + h / 2.0);
        let holds = |shown: &Shown| x >= shown.rect[0] && x < shown.rect[2] && y >= shown.rect[1] && y < shown.rect[3];
        let over = [smallest(&client.tokens, window, holds), smallest(&client.painted, window, holds)]
            .into_iter()
            .flatten()
            .min_by(|a, b| area(&a.rect).total_cmp(&area(&b.rect)))
            .map(|shown| shown.colour);
        let colour = match (recolour.panels, over) {
            (Some([hue, saturation, lightness]), _) => Some([hue, saturation * recolour.saturation, lightness].map(f32::to_bits)),
            (None, Some(over)) if recolour.surfaces => Some(over),
            _ => None,
        };
        let colours = [QUAD_SOLID, QUAD_STOPS[0], QUAD_STOPS[1]];
        match colour {
            Some(colour) if solid => {
                quad[QUAD_SOLID..QUAD_SOLID + 3].copy_from_slice(&colour);
                quad[QUAD_SOLID + 3] = 1.0f32.to_bits();
            }
            Some(_) => {
                for at in colours {
                    quad[at + 2] = 0;
                    quad[at + 3] = 0;
                }
            }
            None if recolour.saturation < 1.0 => {
                for at in colours {
                    let saturation = f32::from_bits(quad[at + 1]);
                    if saturation.is_finite() {
                        quad[at + 1] = (saturation * recolour.saturation).to_bits();
                    }
                }
            }
            None => {}
        }
    }
}

/// Paints one of a client theme's fills opaque in `colour`: hue, saturation
/// and lightness as a quad holds them.
fn paint(quad: &mut [u32], colour: [u32; 3]) {
    quad[QUAD_TAG] = 0;
    for at in [QUAD_SOLID, QUAD_STOPS[0], QUAD_STOPS[1]] {
        quad[at..at + 3].copy_from_slice(&colour);
        quad[at + 3] = 1.0f32.to_bits();
    }
}

/// Hides one of a client theme's fills, or brings it to the theme's
/// saturation.
fn recolour_fill(quad: &mut [u32], hide: bool, saturation: f32) {
    let colours = [QUAD_SOLID, QUAD_STOPS[0], QUAD_STOPS[1]];
    if hide {
        // Black as well as clear: Phoenix blends some frames' fills as
        // already multiplied by their alpha, and a clear fill that kept its
        // colour is added to what is under it there.
        for at in colours {
            quad[at + 2] = 0;
            quad[at + 3] = 0;
        }
    } else if saturation < 1.0 {
        for at in colours {
            let value = f32::from_bits(quad[at + 1]);
            if value.is_finite() {
                quad[at + 1] = (value * saturation).to_bits();
            }
        }
    }
}

/// Logs each step of the frame hooks the first time it is taken, under
/// `PROTONCORD_PROBE_PANELS`: the step a new build no longer reaches.
fn probe_step(step: &str) {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    if !probing() {
        return;
    }
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    if seen.len() >= 64 || seen.iter().any(|known| known == step) {
        return;
    }
    seen.push(step.to_owned());
    drop(seen);
    crate::log("theme", "INFO", &format!("frame step: {step}"));
}

/// Logs the first events of the frames drawn over a background, under
/// `PROTONCORD_PROBE_PANELS`.
fn probe_timeline(event: impl FnOnce() -> String) {
    static LINES: AtomicUsize = AtomicUsize::new(0);
    if !probing() || !SHOWING.load(Ordering::Acquire) || LINES.fetch_add(1, Ordering::Relaxed) >= 120 {
        return;
    }
    crate::log("theme", "INFO", &format!("timeline: {}", event()));
}

/// Whether `PROTONCORD_PROBE_PANELS` asks for the frame hooks' probes.
fn probing() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| std::env::var_os("PROTONCORD_PROBE_PANELS").is_some())
}

/// The points `PROTONCORD_PROBE_PANELS` names, as `x,y;x,y`, or else four
/// of a 2576 by 1408 window: the chat, the server list, the title bar and
/// the sidebar.
fn probe_points() -> &'static [[f32; 2]] {
    static POINTS: OnceLock<Vec<[f32; 2]>> = OnceLock::new();
    POINTS.get_or_init(|| {
        let named: Vec<[f32; 2]> = std::env::var("PROTONCORD_PROBE_PANELS")
            .unwrap_or_default()
            .split(';')
            .filter_map(|point| {
                let (x, y) = point.split_once(',')?;
                Some([x.trim().parse().ok()?, y.trim().parse().ok()?])
            })
            .collect();
        if named.is_empty() {
            vec![[800.0, 1000.0], [30.0, 1000.0], [800.0, 15.0], [250.0, 1000.0]]
        } else {
            named
        }
    })
}

/// How many frames a window's surface has ended, for the probes to tell one
/// frame's uploads from the next's.
static PROBED_FRAMES: AtomicUsize = AtomicUsize::new(0);

/// Logs each new set of the base layer's fills under the probe's points,
/// `before` and `after` the recolour, under `PROTONCORD_PROBE_PANELS`, and
/// for the first uploads which set each was and in which frame.
fn probe_panels(quads: &[u32], width: f32, height: f32, label: &str) {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static UPLOADS: AtomicUsize = AtomicUsize::new(0);
    if !probing() {
        return;
    }
    let float = |word: u32| f32::from_bits(word);
    let mut lines = vec![format!("{label} {} quads in {width}x{height}:", quads.len() / QUAD_WORDS)];
    for (index, quad) in quads.chunks_exact(QUAD_WORDS).enumerate() {
        if quad[QUAD_ORDER] == QUAD_UNUSED || quad[QUAD_TAG] > 1 {
            continue;
        }
        let bounds = [0, 1, 2, 3].map(|at| float(quad[QUAD_BOUNDS + at]));
        let mask = [0, 1, 2, 3].map(|at| float(quad[QUAD_MASK + at]));
        let inside = |[x, y]: [f32; 2]| {
            [bounds, mask].iter().all(|r| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])
        };
        let hits: Vec<usize> = probe_points()
            .iter()
            .enumerate()
            .filter(|&(_, point)| inside(*point))
            .map(|(at, _)| at)
            .collect();
        if hits.is_empty() || bounds[2] < 24.0 || bounds[3] < 24.0 {
            continue;
        }
        let hsla = |at: usize| format!("{:.2},{:.2},{:.2},{:.2}", float(quad[at]), float(quad[at + 1]), float(quad[at + 2]), float(quad[at + 3]));
        let kind = match quad[QUAD_TAG] {
            0 => format!("solid {}", hsla(QUAD_SOLID)),
            _ => format!("gradient {} -> {}", hsla(QUAD_STOPS[0]), hsla(QUAD_STOPS[1])),
        };
        let words: Vec<String> = quad[QUAD_TAG + 1..QUAD_SOLID].iter().chain(&quad[QUAD_STOPS[1] + 4..QUAD_STOPS[1] + 8]).map(|w| format!("{w:x}")).collect();
        lines.push(format!(
            "  #{index} at {hits:?} order {} {kind} bounds {:?} mask {:?} extra {}",
            quad[QUAD_ORDER],
            bounds.map(f32::round),
            mask.map(f32::round),
            words.join(",")
        ));
    }
    // Each new set of fills once, by what they are, not where they sit.
    let key: String = lines[1..].iter().map(|line| line.split_once(" order ").map_or("", |(_, rest)| rest)).collect();
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    let known = seen.iter().position(|known| *known == format!("{label}{key}"));
    if label == "before" && lines.len() >= 2 {
        let upload = UPLOADS.fetch_add(1, Ordering::Relaxed);
        if upload < 6000 {
            let set = known.map_or_else(|| format!("new {}", seen.len()), |known| known.to_string());
            let frame = PROBED_FRAMES.load(Ordering::Relaxed);
            crate::log("theme", "INFO", &format!("upload {upload} in frame {frame}: set {set}"));
        }
    }
    if lines.len() < 2 || seen.len() >= 400 || known.is_some() {
        return;
    }
    lines[0] = format!("set {}: {}", seen.len(), lines[0]);
    seen.push(format!("{label}{key}"));
    drop(seen);
    crate::log("theme", "INFO", &lines.join("
"));
}

/// `rect` without `covers`, as rectangles that do not overlap: the cells of
/// the grid the covers' edges make, joined along rows and then down.
fn uncovered(rect: [f32; 4], covers: &[[f32; 4]]) -> Vec<[f32; 4]> {
    let edges = |low: usize, high: usize| {
        let mut edges = vec![rect[low], rect[high]];
        for cover in covers {
            edges.extend([cover[low], cover[high]].map(|edge| edge.clamp(rect[low], rect[high])));
        }
        edges.sort_by(f32::total_cmp);
        edges.dedup_by(|a, b| (*a - *b).abs() < 0.01);
        edges
    };
    let (xs, ys) = (edges(0, 2), edges(1, 3));
    if xs.len() < 2 || ys.len() < 2 {
        return Vec::new();
    }
    let (columns, rows) = (xs.len() - 1, ys.len() - 1);
    let mut free: Vec<bool> = (0..columns * rows)
        .map(|cell| {
            let (x, y) = ((xs[cell % columns] + xs[cell % columns + 1]) / 2.0, (ys[cell / columns] + ys[cell / columns + 1]) / 2.0);
            !covers.iter().any(|cover| x >= cover[0] && x < cover[2] && y >= cover[1] && y < cover[3])
        })
        .collect();
    let mut parts = Vec::new();
    for row in 0..rows {
        for column in 0..columns {
            if !free[row * columns + column] {
                continue;
            }
            let mut right = column;
            while right + 1 < columns && free[row * columns + right + 1] {
                right += 1;
            }
            let mut bottom = row;
            while bottom + 1 < rows && (column..=right).all(|cell| free[(bottom + 1) * columns + cell]) {
                bottom += 1;
            }
            for cell in (row..=bottom).flat_map(|row| (column..=right).map(move |column| row * columns + column)) {
                free[cell] = false;
            }
            parts.push([xs[column], ys[row], xs[right + 1], ys[bottom + 1]]);
        }
    }
    parts
}

/// GPUI's hue, saturation and lightness, each 0 to 1, as red, green and
/// blue.
pub(crate) fn hsl_to_rgb([hue, saturation, lightness]: [f32; 3]) -> [f32; 3] {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sector = hue.rem_euclid(1.0) * 6.0;
    let second = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let (red, green, blue) = match sector as u32 {
        0 => (chroma, second, 0.0),
        1 => (second, chroma, 0.0),
        2 => (0.0, chroma, second),
        3 => (0.0, second, chroma),
        4 => (second, 0.0, chroma),
        _ => (chroma, 0.0, second),
    };
    let base = lightness - chroma / 2.0;
    [red + base, green + base, blue + base]
}

/// The reverse of `hsl_to_rgb`.
pub(crate) fn rgb_to_hsl([red, green, blue]: [f32; 3]) -> [f32; 3] {
    let (most, least) = (red.max(green).max(blue), red.min(green).min(blue));
    let (lightness, chroma) = ((most + least) / 2.0, most - least);
    if chroma <= f32::EPSILON {
        return [0.0, 0.0, lightness];
    }
    let saturation = chroma / (1.0 - (2.0 * lightness - 1.0).abs()).max(f32::EPSILON);
    let sector = if most == red {
        ((green - blue) / chroma).rem_euclid(6.0)
    } else if most == green {
        (blue - red) / chroma + 2.0
    } else {
        (red - green) / chroma + 4.0
    };
    [sector / 6.0, saturation.clamp(0.0, 1.0), lightness]
}

/// The frame state of `context`, added on first use.
fn frame_of(frames: &mut Vec<Frame>, context: *mut c_void) -> &mut Frame {
    let index = match frames.iter().position(|frame| frame.context == context as usize) {
        Some(index) => index,
        None => {
            // Phoenix keeps a context or two; forget the oldest of many.
            if frames.len() >= 16 {
                frames.remove(0);
            }
            frames.push(Frame {
                context: context as usize,
                chain: 0,
                target: None,
                scissor: None,
                fresh: true,
            });
            frames.len() - 1
        }
    };
    &mut frames[index]
}

/// A COM object's identity: its `IUnknown`.
fn identity(object: &impl Interface) -> Option<usize> {
    object.cast::<IUnknown>().ok().map(|unknown| unknown.as_raw() as usize)
}

/// The back buffer of a window that shows a background, as GPUI bound it.
struct Bound {
    /// The window's swap chain or composition surface, by COM identity.
    chain: usize,
    /// The window's size, which GPUI's scene is laid out in.
    size: (f32, f32),
    context: ID3D11DeviceContext1,
    view: ID3D11View,
    /// For a surface, where its draw is in the texture bound.
    area: Option<RECT>,
}

/// `view` as the back buffer of a window that shows a background, if it is
/// one: a window with the host's layer, and Phoenix's base colour below it.
unsafe fn window_target(context: *mut c_void, view: *mut c_void) -> Option<Bound> {
    // SAFETY: COM queries on Direct3D's own context and view, borrowed for
    // this call.
    unsafe {
        let view = ID3D11RenderTargetView::from_raw_borrowed(&view)?;
        let resource = view.GetResource().ok()?;
        let texture = identity(&resource)?;
        let drawn = DRAWS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .find(|draw| draw.texture == texture)
            .map(|draw| (draw.surface, draw.area));
        if let Some((surface, area)) = drawn {
            probe_step("bound a surface's draw");
            let known = WINDOWS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|window| window.chain == surface && window.tree.is_some())
                .map(|window| window.hwnd);
            let hwnd = known.or_else(|| surface_window(surface))?;
            probe_step("the surface is a window's");
            if !underlaid(hwnd) {
                return None;
            }
            let (width, height) = client_size(hwnd)?;
            probe_step("the surface is an underlaid window's");
            return Some(Bound {
                chain: surface,
                size: (width as f32, height as f32),
                context: ID3D11DeviceContext::from_raw_borrowed(&context)?.cast().ok()?,
                view: view.cast().ok()?,
                area: Some(area),
            });
        }
        probe_step("bound a texture that is not a surface's draw");
        let usage = resource.cast::<IDXGIResource>().ok()?.GetUsage().ok()?;
        if usage.0 & DXGI_USAGE_BACK_BUFFER.0 == 0 {
            return None;
        }
        let chain = resource.cast::<IDXGISurface>().ok()?.GetParent::<IDXGISwapChain1>().ok()?;
        let chain = identity(&chain)?;
        let hwnd = WINDOWS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|window| window.chain == chain && window.tree.is_some())
            .map(|window| window.hwnd)?;
        if !underlaid(hwnd) {
            return None;
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        resource.cast::<ID3D11Texture2D>().ok()?.GetDesc(&mut desc);
        Some(Bound {
            chain,
            size: (desc.Width as f32, desc.Height as f32),
            context: ID3D11DeviceContext::from_raw_borrowed(&context)?.cast().ok()?,
            view: view.cast().ok()?,
            area: None,
        })
    }
}

/// Passes the bind through. While a background is shown and GPUI binds the
/// back buffer of a window with a layer, this clears what the pass redraws
/// (GPUI's own clear, to opaque white, came just before) and remembers the
/// window's size for the quads GPUI uploads next.
unsafe extern "system" fn bind_detour(
    context: *mut c_void,
    count: u32,
    views: *const *mut c_void,
    depth: *mut c_void,
) {
    let Some(originals) = context_originals(context) else {
        return;
    };
    // SAFETY: the slot held this function, and the arguments are the caller's.
    unsafe { std::mem::transmute::<usize, BindFn>(originals.bind)(context, count, views, depth) };
    let showing = SHOWING.load(Ordering::Acquire);
    if !drawing() && STALE_COUNT.load(Ordering::Acquire) == 0 {
        // Frames in progress go with the background, once every window
        // has been drawn without it.
        if TRACKING.swap(false, Ordering::AcqRel) {
            FRAMES.lock().unwrap_or_else(PoisonError::into_inner).clear();
        }
        return;
    }
    if context as usize == OUR_CONTEXT.load(Ordering::Acquire) || away(context) {
        return;
    }
    // SAFETY: `views` holds `count` entries.
    let view = if count == 0 || views.is_null() { std::ptr::null_mut() } else { unsafe { *views } };
    // SAFETY: Direct3D's live context, and the view just bound or null.
    let bound = std::panic::catch_unwind(|| unsafe { window_target(context, view) })
        .ok()
        .flatten();
    let clear = {
        let mut frames = FRAMES.lock().unwrap_or_else(PoisonError::into_inner);
        TRACKING.store(true, Ordering::Release);
        let frame = frame_of(&mut frames, context);
        match &bound {
            // An intermediate texture, or a window without a layer.
            None => {
                frame.target = None;
                None
            }
            Some(bound) => {
                if frame.chain != bound.chain {
                    frame.chain = bound.chain;
                    frame.fresh = true;
                }
                frame.target = Some(bound.size);
                // Binding the buffer again within a pass keeps what the
                // pass has drawn.
                std::mem::take(&mut frame.fresh).then_some(frame.scissor)
            }
        }
    };
    if let (Some(rect), Some(bound)) = (clear, bound) {
        let (rect, whole) = drawn_part(rect, bound.area, bound.size);
        if showing && rect.is_none_or(|rect| rect.right > rect.left && rect.bottom > rect.top) {
            // SAFETY: clears the view GPUI just bound, outside the scissor
            // it keeps for its own draws.
            unsafe {
                bound
                    .context
                    .ClearView(&bound.view, &[0.0; 4], rect.as_ref().map(std::slice::from_ref));
            }
        }
        if whole && STALE_COUNT.load(Ordering::Acquire) != 0 {
            // GPUI draws this window whole: nothing of a stale frame stays.
            let mut stale = STALE.lock().unwrap_or_else(PoisonError::into_inner);
            stale.windows.retain(|&(chain, armed)| chain != bound.chain || !armed);
            STALE_COUNT.store(stale.windows.len(), Ordering::Release);
            if stale.windows.is_empty() {
                // For the render thread to settle the surfaces.
                wake();
            }
        }
    }
}

/// The windows that show a background, with the swap chain GPUI draws each
/// to.
fn shown_windows() -> Vec<(usize, usize)> {
    let windows: Vec<(usize, usize)> = WINDOWS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|window| window.tree.is_some())
        .map(|window| (window.hwnd, window.chain))
        .collect();
    windows.into_iter().filter(|&(hwnd, _)| underlaid(hwnd)).collect()
}

/// What of the texture bound a pass draws, given its scissor, and whether
/// that is the whole window. A surface's texture may hold more than its
/// draw (`area`): only that is cleared. And a surface is drawn in parts,
/// each as large as what changed: a part is all of its own draw, and is the
/// whole window only when it is as large as the window. A part counted as
/// the whole would have a window that was to be drawn again, for a theme
/// just chosen, taken as drawn when the mouse lit one button.
fn drawn_part(scissor: Option<RECT>, area: Option<RECT>, size: (f32, f32)) -> (Option<RECT>, bool) {
    match area {
        Some(area) => {
            let rect = scissor.map_or(area, |rect| RECT {
                left: rect.left.max(area.left),
                top: rect.top.max(area.top),
                right: rect.right.min(area.right),
                bottom: rect.bottom.min(area.bottom),
            });
            let all = (area.right - area.left) as f32 >= size.0 && (area.bottom - area.top) as f32 >= size.1;
            (Some(rect), all && rect == area)
        }
        None => {
            let whole = scissor.is_none_or(|rect| rect.left <= 0 && rect.top <= 0 && rect.right as f32 >= size.0 && rect.bottom as f32 >= size.1);
            (scissor, whole)
        }
    }
}

/// Has Phoenix draw every window that shows a background again, all of it:
/// the frame each holds does not suit the background, or the hooks, of now.
/// The windows are noted as stale, and the render thread asks again until
/// GPUI has drawn each.
fn redraw_windows() {
    {
        let mut stale = STALE.lock().unwrap_or_else(PoisonError::into_inner);
        for (_, chain) in shown_windows().into_iter().filter(|&(_, chain)| chain != 0) {
            match stale.windows.iter_mut().find(|(known, _)| *known == chain) {
                Some((_, armed)) => *armed = false,
                None => stale.windows.push((chain, false)),
            }
        }
        stale.asked = Some(Instant::now());
        stale.tries = 0;
        STALE_COUNT.store(stale.windows.len(), Ordering::Release);
    }
    crate::palette::redraw_windows();
    wake();
}

/// A frame was drawn at least in part without the hooks, so it may be
/// opaque, and buffers mapped since were unmapped unseen: every window with
/// a background is to be drawn whole again.
fn unhooked() {
    static LOGGED: AtomicUsize = AtomicUsize::new(0);
    MAPPED.lock().unwrap_or_else(PoisonError::into_inner).clear();
    SCENE.lock().unwrap_or_else(PoisonError::into_inner).clear();
    redraw_windows();
    if LOGGED.fetch_add(1, Ordering::Relaxed) < 4 {
        crate::log("theme", "INFO", "Direct3D replaced the frame hooks; installed them again");
    }
}

/// Asks for the windows still in `STALE` to be drawn once more, when the
/// last request is old enough. Called by the render thread as it wakes.
fn redraw_stale() {
    if STALE_COUNT.load(Ordering::Acquire) == 0 {
        // The last request may have left the surfaces a step off.
        crate::palette::settle_surfaces();
        return;
    }
    let shown = shown_windows();
    {
        let mut stale = STALE.lock().unwrap_or_else(PoisonError::into_inner);
        let pause = if stale.tries < REDRAW_QUICK { REDRAW_PAUSE } else { Duration::from_secs(1) };
        if stale.asked.is_some_and(|at| at.elapsed() < pause) {
            return;
        }
        // A window that closed, or draws to a new swap chain, owes nothing.
        stale.windows.retain(|&(chain, _)| shown.iter().any(|&(_, known)| known == chain));
        if stale.tries >= REDRAW_TRIES {
            stale.windows.clear();
        }
        stale.asked = Some(Instant::now());
        stale.tries += 1;
        STALE_COUNT.store(stale.windows.len(), Ordering::Release);
        if stale.windows.is_empty() {
            return;
        }
    }
    crate::palette::redraw_windows();
}

/// Passes the scissor through, and remembers it while a background is shown:
/// GPUI sets one to redraw only a dirty rectangle, before it binds the back
/// buffer.
unsafe extern "system" fn scissor_detour(context: *mut c_void, count: u32, rects: *const RECT) {
    let Some(originals) = context_originals(context) else {
        return;
    };
    // SAFETY: the slot held this function, and the arguments are the caller's.
    unsafe { std::mem::transmute::<usize, ScissorFn>(originals.scissor)(context, count, rects) };
    if (!drawing() && STALE_COUNT.load(Ordering::Acquire) == 0)
        || context as usize == OUR_CONTEXT.load(Ordering::Acquire)
        || away(context)
    {
        return;
    }
    // Only the first rectangle clips GPUI's one viewport.
    // SAFETY: `rects` holds `count` rectangles.
    let rect = (count > 0 && !rects.is_null()).then(|| unsafe { *rects });
    let mut frames = FRAMES.lock().unwrap_or_else(PoisonError::into_inner);
    TRACKING.store(true, Ordering::Release);
    let frame = frame_of(&mut frames, context);
    frame.scissor = rect;
    frame.fresh = true;
}

/// Whether the end of a frame has anything to do.
fn frames_followed() -> bool {
    STALE_COUNT.load(Ordering::Acquire) != 0
        || drawing()
        || AWAY.load(Ordering::Acquire) != 0
        || TRACKING.load(Ordering::Acquire)
}

/// Starts the next frame of a swap chain that was just presented.
unsafe fn presented(chain: *mut c_void) {
    if !frames_followed() {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the caller's live swap chain, borrowed for this call.
        let Some(unknown) = (unsafe { IUnknown::from_raw_borrowed(&chain) }) else {
            return;
        };
        let Some(chain) = identity(unknown) else {
            return;
        };
        // The host's layers and Phoenix's other swap chains present here
        // too; only a window's is the end of a GPUI frame.
        let window = WINDOWS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|window| window.chain == chain);
        // SAFETY: COM queries on the live swap chain.
        let context = window
            .then(|| unsafe {
                unknown
                    .cast::<IDXGISwapChain>()
                    .and_then(|chain| chain.GetDevice::<ID3D11Device>())
                    .and_then(|device| device.GetImmediateContext())
                    .ok()
            })
            .flatten();
        // SAFETY: the swap chain's device's context, which drew its frame.
        unsafe { frame_ended(chain, context.as_ref().map(|context| context.as_raw() as usize)) };
    });
}

/// Starts the next frame of what a window's root shows, a swap chain or a
/// composition surface, by COM identity, after a frame of it ended. The
/// context hooks go back in if Direct3D took them out in a way the swap
/// hook does not see. `context` drew the frame, if it is a window's.
unsafe fn frame_ended(chain: usize, context: Option<usize>) {
    let stale = STALE_COUNT.load(Ordering::Acquire) != 0;
    let showing = stale || drawing();
    let swapped = AWAY.load(Ordering::Acquire) != 0;
    if !showing && !swapped && !TRACKING.load(Ordering::Acquire) {
        return;
    }
    if let Some(context) = context.filter(|_| showing || swapped) {
        let context = context as *mut c_void;
        let settled = settle(context);
        // SAFETY: this thread is the one drawing with the context.
        let hooked = showing && unsafe { patch_context(context) };
        if probing() {
            probe_step(&format!("a frame ended: hooks put back {hooked}, showing {showing}"));
        }
        if showing && (settled || hooked) {
            unhooked();
        }
    }
    {
        let mut frames = FRAMES.lock().unwrap_or_else(PoisonError::into_inner);
        for frame in frames.iter_mut().filter(|frame| frame.chain == chain) {
            frame.scissor = None;
            frame.fresh = true;
        }
    }
    if STALE_COUNT.load(Ordering::Acquire) != 0 {
        // The window's next frame starts after it went stale.
        let mut stale = STALE.lock().unwrap_or_else(PoisonError::into_inner);
        for (_, armed) in stale.windows.iter_mut().filter(|(known, _)| *known == chain) {
            *armed = true;
        }
    }
}

unsafe extern "system" fn present_detour(chain: *mut c_void, interval: u32, flags: u32) -> i32 {
    let Some(original) = original_slot(&PRESENTERS, chain) else {
        return E_FAIL;
    };
    // SAFETY: the slot held this function, and the arguments are the caller's.
    let result = unsafe { std::mem::transmute::<usize, PresentFn>(original)(chain, interval, flags) };
    // SAFETY: the caller's live swap chain.
    unsafe { presented(chain) };
    result
}

unsafe extern "system" fn present_1_detour(
    chain: *mut c_void,
    interval: u32,
    flags: u32,
    parameters: *const DXGI_PRESENT_PARAMETERS,
) -> i32 {
    let Some(original) = original_slot(&PRESENTERS_1, chain) else {
        return E_FAIL;
    };
    // SAFETY: as above.
    let result = unsafe {
        std::mem::transmute::<usize, Present1Fn>(original)(chain, interval, flags, parameters)
    };
    // SAFETY: as above.
    unsafe { presented(chain) };
    result
}

unsafe extern "system" fn create_composition_0(rendering: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: the caller's arguments for the import this replaced.
    unsafe { create_composition(0, rendering, iid, out) }
}

unsafe extern "system" fn create_composition_1(rendering: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: as above.
    unsafe { create_composition(1, rendering, iid, out) }
}

unsafe extern "system" fn create_composition_2(rendering: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: as above.
    unsafe { create_composition(2, rendering, iid, out) }
}

/// Creates a composition device for Phoenix, and hooks the window targets
/// and the visuals it makes.
unsafe fn create_composition(index: usize, rendering: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: the import held this function, which has this signature.
    let original: CreateCompositionFn =
        unsafe { std::mem::transmute(CREATE_COMPOSITION[index].load(Ordering::Acquire)) };
    let result = unsafe { original(rendering, iid, out) };
    if probing() {
        probe_step(&format!("composition device {index} made"));
    }
    if result >= 0 && !out.is_null() {
        // SAFETY: on success `out` holds the new device.
        let device = unsafe { *out };
        let _ = std::panic::catch_unwind(|| {
            // SAFETY: COM queries on the live device.
            unsafe {
                let Some(device) = IUnknown::from_raw_borrowed(&device) else {
                    return;
                };
                let mut kinds = Vec::new();
                if let Ok(classic) = device.cast::<IDCompositionDevice>() {
                    patch_slot(
                        &TARGET_MAKERS,
                        classic.as_raw(),
                        std::mem::offset_of!(IDCompositionDevice_Vtbl, CreateTargetForHwnd),
                        create_target_detour as CreateTargetFn as usize,
                    );
                    kinds.push(Device::Classic(classic));
                }
                if let Ok(desktop) = device.cast::<IDCompositionDesktopDevice>() {
                    patch_slot(
                        &TARGET_MAKERS,
                        desktop.as_raw(),
                        std::mem::offset_of!(IDCompositionDesktopDevice_Vtbl, CreateTargetForHwnd),
                        create_target_detour as CreateTargetFn as usize,
                    );
                    kinds.push(Device::Desktop(desktop));
                }
                // Visuals of a kind share a vtable; one made here stands
                // for all of them. A visual has a vtable per interface, and
                // Phoenix may call `SetContent` through any of them: 2498's
                // desktop device's visuals are used as `IDCompositionVisual2`.
                for kind in kinds {
                    let Ok(visual) = kind.visual() else { continue };
                    let second = visual.cast::<IDCompositionVisual2>().ok();
                    let third = visual.cast::<IDCompositionVisual3>().ok();
                    let pointers =
                        [Some(visual.as_raw()), second.as_ref().map(Interface::as_raw), third.as_ref().map(Interface::as_raw)];
                    for pointer in pointers.into_iter().flatten() {
                        patch_content(pointer);
                    }
                }
            }
        });
    }
    result
}

/// Hooks `SetContent` and `AddVisual` in the vtable of `visual`, any
/// interface of a visual: each interface has them in the same place.
unsafe fn patch_content(visual: *mut c_void) {
    // SAFETY: a live visual's interface pointer.
    unsafe {
        patch_slot(
            &CONTENT_SETTERS,
            visual,
            std::mem::offset_of!(IDCompositionVisual_Vtbl, SetContent),
            set_content_detour as SetContentFn as usize,
        );
        patch_slot(
            &CHILD_ADDERS,
            visual,
            std::mem::offset_of!(IDCompositionVisual_Vtbl, AddVisual),
            add_visual_detour as AddVisualFn as usize,
        );
    }
}

/// Passes the call through, and remembers which visual `child` went in:
/// since 2498 a window's surface is shown by a visual under GPUI's root.
unsafe extern "system" fn add_visual_detour(
    parent: *mut c_void,
    child: *mut c_void,
    above: i32,
    reference: *mut c_void,
) -> i32 {
    let Some(original) = original_slot(&CHILD_ADDERS, parent) else {
        return E_FAIL;
    };
    // SAFETY: the slot held this function, and the arguments are the caller's.
    let result = unsafe { std::mem::transmute::<usize, AddVisualFn>(original)(parent, child, above, reference) };
    if result >= 0 {
        let _ = std::panic::catch_unwind(|| {
            // SAFETY: the caller's live visuals, borrowed for this call.
            let (Some(parent), Some(child)) = (unsafe {
                (
                    IUnknown::from_raw_borrowed(&parent).and_then(identity),
                    IUnknown::from_raw_borrowed(&child).and_then(identity),
                )
            }) else {
                return;
            };
            let mut parents = PARENTS.lock().unwrap_or_else(PoisonError::into_inner);
            parents.retain(|&(known, _)| known != child);
            if parents.len() >= MAX_PARENTS {
                parents.remove(0);
            }
            parents.push((child, parent));
        });
    }
    result
}

/// The window a composition surface is drawn in: the one whose root is,
/// or holds, a visual that shows it. It becomes what the window shows.
fn surface_window(surface: usize) -> Option<usize> {
    /// Visuals nest a few deep.
    const DEEPEST: usize = 16;
    let visuals: Vec<usize> = CONTENTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|&&(_, shown)| shown == surface)
        .map(|&(visual, _)| visual)
        .collect();
    let parents = PARENTS.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let mut windows = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
    for visual in visuals {
        let mut at = visual;
        for _ in 0..DEEPEST {
            if let Some(window) = windows
                .iter_mut()
                .find(|window| window.tree.as_ref().is_some_and(|(_, _, root)| identity(root) == Some(at)))
            {
                window.chain = surface;
                return Some(window.hwnd);
            }
            match parents.iter().rev().find(|&&(child, _)| child == at) {
                Some(&(_, parent)) => at = parent,
                None => break,
            }
        }
    }
    None
}

/// A composition device, of whichever kind Phoenix made.
#[derive(Clone)]
enum Device {
    Classic(IDCompositionDevice),
    Desktop(IDCompositionDesktopDevice),
}

impl Device {
    unsafe fn visual(&self) -> windows::core::Result<IDCompositionVisual> {
        // SAFETY: plain object creation on the device.
        unsafe {
            match self {
                Self::Classic(device) => device.CreateVisual(),
                Self::Desktop(device) => device.CreateVisual()?.cast(),
            }
        }
    }

    /// Has what was changed on the device's visuals shown.
    unsafe fn commit(&self) -> windows::core::Result<()> {
        // SAFETY: a call any thread may make.
        unsafe {
            match self {
                Self::Classic(device) => device.Commit(),
                Self::Desktop(device) => device.Commit(),
            }
        }
    }
}

/// A window's topmost composition target.
struct Window {
    target: usize,
    hwnd: usize,
    device: Device,
    /// Once GPUI sets its root: the container set in its place, the host's
    /// layer and GPUI's root.
    tree: Option<(IDCompositionVisual, IDCompositionVisual, IDCompositionVisual)>,
    /// What GPUI's root shows, by COM identity: a swap chain, or since 2498
    /// a composition surface; 0 while unknown.
    chain: usize,
}

// SAFETY: DirectComposition objects may be used from any thread.
unsafe impl Send for Window {}

fn is_window(hwnd: usize) -> bool {
    // SAFETY: `IsWindow` accepts any value.
    unsafe { IsWindow(hwnd as _) != 0 }
}

/// Whether Phoenix fills `hwnd` with the base colour below GPUI's frame.
fn underlaid(hwnd: usize) -> bool {
    UNDERLAID
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&hwnd)
}

/// Remembers the target Phoenix made for a window. A topmost one, where
/// GPUI's frame goes, gets its `SetRoot` hooked.
unsafe extern "system" fn create_target_detour(
    device: *mut c_void,
    hwnd: *mut c_void,
    topmost: i32,
    target: *mut *mut c_void,
) -> i32 {
    let Some(original) = original_slot(&TARGET_MAKERS, device) else {
        return E_FAIL;
    };
    // SAFETY: the slot held this function, and the arguments are the caller's.
    let result = unsafe { std::mem::transmute::<usize, CreateTargetFn>(original)(device, hwnd, topmost, target) };
    if result < 0 || target.is_null() {
        return result;
    }
    // SAFETY: on success `target` holds the new target.
    let target = unsafe { *target };
    let _ = std::panic::catch_unwind(|| {
        if topmost == 0 {
            let mut underlaid = UNDERLAID.lock().unwrap_or_else(PoisonError::into_inner);
            underlaid.retain(|&known| known != hwnd as usize && is_window(known));
            underlaid.push(hwnd as usize);
            drop(underlaid);
            // The window's layer may have waited for this.
            wake();
            return;
        }
        // SAFETY: COM queries on the live device and target.
        unsafe {
            let Some(unknown) = IUnknown::from_raw_borrowed(&device) else {
                return;
            };
            let device = match unknown.cast::<IDCompositionDesktopDevice>() {
                Ok(desktop) => Device::Desktop(desktop),
                Err(_) => match unknown.cast::<IDCompositionDevice>() {
                    Ok(classic) => Device::Classic(classic),
                    Err(_) => return,
                },
            };
            patch_slot(
                &ROOT_SETTERS,
                target,
                std::mem::offset_of!(IDCompositionTarget_Vtbl, SetRoot),
                set_root_detour as SetRootFn as usize,
            );
            crate::window::notify_window_created();
            let mut windows = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
            windows.retain(|window| window.target != target as usize && is_window(window.hwnd));
            windows.push(Window {
                target: target as usize,
                hwnd: hwnd as usize,
                device,
                tree: None,
                chain: 0,
            });
        }
    });
    result
}

/// Passes the content through, and notes the swap chain a visual shows:
/// GPUI's is the one whose frames get a background.
unsafe extern "system" fn set_content_detour(visual: *mut c_void, content: *mut c_void) -> i32 {
    let Some(original) = original_slot(&CONTENT_SETTERS, visual) else {
        return E_FAIL;
    };
    // SAFETY: the slot held this function, and the arguments are the caller's.
    let result = unsafe { std::mem::transmute::<usize, SetContentFn>(original)(visual, content) };
    if result >= 0 {
        // SAFETY: Phoenix's live visual, and its content or null.
        let _ = std::panic::catch_unwind(|| unsafe { note_content(visual, content) });
    }
    result
}

/// Remembers that `visual` shows `content`, hooking its presents if it is a
/// swap chain.
unsafe fn note_content(visual: *mut c_void, content: *mut c_void) {
    // SAFETY: the caller's live objects, borrowed for this call.
    let (visual, chain) = unsafe {
        let Some(visual) = IUnknown::from_raw_borrowed(&visual).and_then(identity) else {
            return;
        };
        let content = IUnknown::from_raw_borrowed(&content);
        let chain = content.and_then(|content| content.cast::<IDXGISwapChain1>().ok());
        if let Some(surface) = content.and_then(|content| content.cast::<IDCompositionSurface>().ok()) {
            // Through the interfaces themselves: the pointer given may be
            // another of the surface's, whose vtable is laid out otherwise.
            patch_surface(surface.as_raw());
            if let Ok(virtual_surface) = surface.cast::<IDCompositionVirtualSurface>() {
                patch_surface(virtual_surface.as_raw());
            }
            probe_step("a visual shows a composition surface");
            return note_shown(visual, identity(&surface).unwrap_or(0));
        }
        if let Some(chain) = &chain {
            patch_slot(
                &PRESENTERS,
                chain.as_raw(),
                std::mem::offset_of!(IDXGISwapChain_Vtbl, Present),
                present_detour as PresentFn as usize,
            );
            patch_slot(
                &PRESENTERS_1,
                chain.as_raw(),
                std::mem::offset_of!(IDXGISwapChain1_Vtbl, Present1),
                present_1_detour as Present1Fn as usize,
            );
        }
        (visual, chain.as_ref().and_then(identity).unwrap_or(0))
    };
    note_shown(visual, chain);
}

/// Remembers that `visual` shows `chain`, a swap chain or a composition
/// surface by COM identity, or nothing (0).
fn note_shown(visual: usize, chain: usize) {
    {
        let mut contents = CONTENTS.lock().unwrap_or_else(PoisonError::into_inner);
        contents.retain(|&(known, _)| known != visual);
        if chain != 0 {
            if contents.len() >= MAX_CONTENTS {
                contents.remove(0);
            }
            contents.push((visual, chain));
        }
    }
    // A window already showing this visual draws to the new chain from now.
    let mut windows = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
    for window in windows.iter_mut() {
        if window.tree.as_ref().is_some_and(|(_, _, root)| identity(root) == Some(visual)) {
            window.chain = chain;
        }
    }
}

/// Hooks `BeginDraw` and `EndDraw` in the vtable of `surface`, any
/// interface of a composition surface: both are in the same place in each.
unsafe fn patch_surface(surface: *mut c_void) {
    // SAFETY: a live surface's interface pointer.
    unsafe {
        patch_slot(
            &DRAW_BEGINNERS,
            surface,
            std::mem::offset_of!(IDCompositionSurface_Vtbl, BeginDraw),
            begin_draw_detour as BeginDrawFn as usize,
        );
        patch_slot(
            &DRAW_ENDERS,
            surface,
            std::mem::offset_of!(IDCompositionSurface_Vtbl, EndDraw),
            end_draw_detour as EndDrawFn as usize,
        );
    }
}

/// Passes the call through, and remembers the texture GPUI draws the
/// surface through.
unsafe extern "system" fn begin_draw_detour(
    surface: *mut c_void,
    update: *const RECT,
    iid: *const GUID,
    object: *mut *mut c_void,
    offset: *mut POINT,
) -> i32 {
    let Some(original) = original_slot(&DRAW_BEGINNERS, surface) else {
        return E_FAIL;
    };
    // SAFETY: the slot held this function, and the arguments are the caller's.
    let result = unsafe { std::mem::transmute::<usize, BeginDrawFn>(original)(surface, update, iid, object, offset) };
    if result >= 0 && !object.is_null() {
        // SAFETY: on success `object` holds the texture, `offset` where the
        // draw starts in it, and `update` is the caller's rectangle or null.
        let _ = std::panic::catch_unwind(|| unsafe { note_draw(surface, update, *object, offset) });
    }
    result
}

unsafe fn note_draw(surface: *mut c_void, update: *const RECT, texture: *mut c_void, offset: *const POINT) {
    // SAFETY: the caller's live objects, borrowed for this call.
    let (surface, texture, context) = unsafe {
        let Some(surface) = IUnknown::from_raw_borrowed(&surface).and_then(identity) else {
            return;
        };
        let Some(unknown) = IUnknown::from_raw_borrowed(&texture) else {
            return;
        };
        let Some(texture) = identity(unknown) else {
            return;
        };
        // The device keeps its immediate context alive while it lives.
        let context = unknown
            .cast::<ID3D11DeviceChild>()
            .and_then(|child| child.GetDevice())
            .and_then(|device| device.GetImmediateContext())
            .map_or(0, |context| context.as_raw() as usize);
        (surface, texture, context)
    };
    // SAFETY: as the caller says.
    let (offset, update) = unsafe { (offset.as_ref().copied().unwrap_or_default(), update.as_ref().copied()) };
    // Without a rectangle the whole surface is drawn: the window's size.
    let size = update.map(|rect| (rect.right - rect.left, rect.bottom - rect.top)).or_else(|| {
        let known = WINDOWS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|window| window.chain == surface)
            .map(|window| window.hwnd);
        let hwnd = known.or_else(|| surface_window(surface))?;
        client_size(hwnd).map(|(width, height)| (width as i32, height as i32))
    });
    if probing() {
        probe_step(&format!("a surface's draw began, its rectangle given: {}", update.is_some()));
    }
    probe_timeline(|| format!("begin {:?} at {:?}", update.map(|rect| (rect.left, rect.top, rect.right, rect.bottom)), (offset.x, offset.y)));
    let Some((width, height)) = size else { return };
    let area = RECT { left: offset.x, top: offset.y, right: offset.x + width, bottom: offset.y + height };
    let mut draws = DRAWS.lock().unwrap_or_else(PoisonError::into_inner);
    draws.retain(|draw| draw.surface != surface && draw.texture != texture);
    if draws.len() >= MAX_DRAWS {
        draws.remove(0);
    }
    draws.push(Draw { texture, surface, area, context });
    SURFACE_FRAMES.store(true, Ordering::Release);
    drop(draws);
    note_drawn(surface);
}

/// Passes the call through: the end of a frame of a window whose root shows
/// a surface, as a present is for one that shows a swap chain.
unsafe extern "system" fn end_draw_detour(surface: *mut c_void) -> i32 {
    let Some(original) = original_slot(&DRAW_ENDERS, surface) else {
        return E_FAIL;
    };
    // SAFETY: the slot held this function, and the argument is the caller's.
    let result = unsafe { std::mem::transmute::<usize, EndDrawFn>(original)(surface) };
    PROBED_FRAMES.fetch_add(1, Ordering::Relaxed);
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the caller's live surface, borrowed for this call.
        let Some(surface) = (unsafe { IUnknown::from_raw_borrowed(&surface) }).and_then(identity) else {
            return;
        };
        let context = {
            let mut draws = DRAWS.lock().unwrap_or_else(PoisonError::into_inner);
            let context = draws.iter().find(|draw| draw.surface == surface).map(|draw| draw.context);
            draws.retain(|draw| draw.surface != surface);
            context.filter(|&context| context != 0)
        };
        probe_step("a surface's draw ended");
        // Only a window's surface ends a GPUI frame.
        let window = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|window| window.chain == surface);
        if probing() {
            probe_step(&format!("a surface's draw ended: a window's {window}, its context known {}", context.is_some()));
        }
        let context = context.filter(|_| window);
        probe_timeline(|| format!("end, a window's {window}"));
        // SAFETY: the context drew this surface's frame on this thread.
        unsafe { frame_ended(surface, context) };
    });
    result
}

/// Sets a container holding GPUI's root over the host's layer in its place.
unsafe extern "system" fn set_root_detour(target: *mut c_void, root: *mut c_void) -> i32 {
    let Some(original) = original_slot(&ROOT_SETTERS, target) else {
        return E_FAIL;
    };
    // SAFETY: the slot held this function, with this signature.
    let original = unsafe { std::mem::transmute::<usize, SetRootFn>(original) };
    if !root.is_null() {
        let adopted = std::panic::catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: Phoenix's live target and visual, for this call.
            unsafe { adopt(target, root) }
        }));
        match adopted {
            Ok(Ok(Some(container))) => {
                // SAFETY: the original method with a live visual.
                let result = unsafe { original(target, container.as_raw()) };
                if result >= 0 {
                    return result;
                }
                release(target);
            }
            Ok(Ok(None)) => {}
            Ok(Err(error)) => {
                crate::log("theme", "WARN", &format!("no background layer for a window: {error}"));
                release(target);
            }
            Err(_) => release(target),
        }
    }
    // SAFETY: the caller's own call.
    unsafe { original(target, root) }
}

/// The container to set as `target`'s root in place of `root`, built on
/// first use; `None` for a target the host does not know.
unsafe fn adopt(target: *mut c_void, root: *mut c_void) -> Result<Option<IDCompositionVisual>, String> {
    let fail = |what: &'static str| move |error: windows::core::Error| format!("{what}: {error}");
    // SAFETY: Phoenix's visual, live for this call; cloning adds a reference.
    let Some(root) = (unsafe { IDCompositionVisual::from_raw_borrowed(&root) }).cloned() else {
        return Ok(None);
    };
    // Looked up before the windows are locked, so the two locks never nest.
    let shows = identity(&root).and_then(|visual| {
        CONTENTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|&&(known, _)| known == visual)
            .map(|&(_, chain)| chain)
    });
    // GPUI's root, whatever interface it came as, has its content noted.
    // SAFETY: Phoenix's live visual.
    unsafe { patch_content(root.as_raw()) };
    let mut windows = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(window) = windows.iter_mut().find(|window| window.target == target as usize) else {
        return Ok(None);
    };
    // SAFETY: DirectComposition calls on Phoenix's device and visuals.
    unsafe {
        if let Some((container, layer, current)) = &mut window.tree {
            if current.as_raw() != root.as_raw() {
                container.RemoveVisual(&*current).map_err(fail("swap root"))?;
                container.AddVisual(&root, true, &*layer).map_err(fail("swap root"))?;
                *current = root;
                window.chain = shows.unwrap_or(0);
            }
            return Ok(Some(container.clone()));
        }
        let container = window.device.visual().map_err(fail("visual"))?;
        let layer = window.device.visual().map_err(fail("visual"))?;
        container.AddVisual(&layer, false, None).map_err(fail("layer"))?;
        container.AddVisual(&root, true, &layer).map_err(fail("root"))?;
        window.tree = Some((container.clone(), layer.clone(), root));
        window.chain = shows.unwrap_or(0);
        NEW_LAYERS.lock().unwrap_or_else(PoisonError::into_inner).push(Layer {
            hwnd: window.hwnd,
            device: window.device.clone(),
            visual: layer,
            chain: None,
            size: (1, 1),
            shown: None,
        });
        start_renderer();
        wake();
        Ok(Some(container))
    }
}

/// Forgets the visuals built for `target` after Phoenix's root could not go
/// in a container, detaching its root again.
fn release(target: *mut c_void) {
    let mut windows = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(window) = windows.iter_mut().find(|window| window.target == target as usize)
        && let Some((container, _, root)) = window.tree.take()
    {
        // SAFETY: the host's own container and the root it holds.
        let _ = unsafe { container.RemoveVisual(&root) };
    }
}

/// The host's own Direct3D device and the factory of its adapter.
struct Shared {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    factory: IDXGIFactory2,
}

// SAFETY: a Direct3D 11 device is free threaded; its immediate context is
// only used by the render thread.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    unsafe fn new() -> Result<Self, String> {
        let fail = |what: &'static str| move |error: windows::core::Error| format!("{what}: {error}");
        let mut device = None;
        let mut context = None;
        // SAFETY: device creation through the host's own import, not
        // Phoenix's redirected one.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(fail("device"))?;
            let device: ID3D11Device = device.ok_or("device")?;
            let context: ID3D11DeviceContext = context.ok_or("device")?;
            let factory = device
                .cast::<IDXGIDevice>()
                .and_then(|device| device.GetAdapter())
                .and_then(|adapter| adapter.GetParent::<IDXGIFactory2>())
                .map_err(fail("factory"))?;
            OUR_CONTEXT.store(context.as_raw() as usize, Ordering::Release);
            Ok(Self { device, context, factory })
        }
    }

    /// A 1x1 premultiplied swap chain for a visual; the render thread sizes it.
    unsafe fn chain(&self) -> windows::core::Result<IDXGISwapChain1> {
        // SAFETY: swap chain creation on the host's device.
        unsafe {
            self.factory.CreateSwapChainForComposition(
                &self.device,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: 1,
                    Height: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                    ..Default::default()
                },
                None,
            )
        }
    }
}

fn shared() -> Option<&'static Shared> {
    SHARED
        .get_or_init(|| {
            // SAFETY: plain device creation.
            match std::panic::catch_unwind(|| unsafe { Shared::new() }) {
                Ok(Ok(shared)) => Some(shared),
                Ok(Err(error)) => {
                    crate::log("theme", "WARN", &format!("backgrounds unavailable: {error}"));
                    None
                }
                Err(_) => None,
            }
        })
        .as_ref()
}

/// A window's background layer, as the render thread last drew it.
struct Layer {
    hwnd: usize,
    /// Phoenix's device for the window, and the host's visual made on it.
    device: Device,
    visual: IDCompositionVisual,
    /// What the visual shows, once a background was shown in the window.
    chain: Option<IDXGISwapChain1>,
    size: (u32, u32),
    /// The size and image frame (or none) last presented.
    shown: Option<((u32, u32), Option<(u64, usize)>)>,
}

// SAFETY: DirectComposition objects may be used from any thread, and a swap
// chain of the host's free-threaded device by one at a time.
unsafe impl Send for Layer {}

fn wake() {
    *PENDING.lock().unwrap_or_else(PoisonError::into_inner) = true;
    WAKE.notify_one();
}

fn start_renderer() {
    RENDERER.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("protoncord-backdrop-render".into())
            .stack_size(256 * 1024)
            .spawn(render_loop);
    });
}

/// Draws each window's layer whenever the background, its frame or the
/// window's size changes. While a background is shown, sizes are polled.
fn render_loop() {
    let mut layers: Vec<Layer> = Vec::new();
    let mut gpu: Option<Gpu> = None;
    let mut failure: Option<String> = None;
    loop {
        {
            let timeout = if SHOWING.load(Ordering::Acquire) || STALE_COUNT.load(Ordering::Acquire) != 0 {
                Duration::from_millis(33)
            } else if layers.iter().any(|layer| layer.chain.is_some()) {
                Duration::from_secs(1)
            } else {
                // Only to let go of windows that closed.
                Duration::from_secs(30)
            };
            let pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
            let (mut pending, _) = WAKE
                .wait_timeout_while(pending, timeout, |pending| !*pending)
                .unwrap_or_else(PoisonError::into_inner);
            *pending = false;
        }
        layers.append(&mut NEW_LAYERS.lock().unwrap_or_else(PoisonError::into_inner));
        layers.retain(|layer| is_window(layer.hwnd));
        redraw_stale();
        let active = ACTIVE.read().unwrap_or_else(PoisonError::into_inner).clone();
        if active.is_none() && layers.iter().all(|layer| layer.chain.is_none()) {
            continue;
        }
        let Some(shared) = shared() else {
            continue;
        };
        if active.is_none() && let Some(gpu) = gpu.as_mut() {
            gpu.image = None;
        }
        let animated = active.as_ref().is_some_and(|active| active.frames.pixels.len() > 1);
        let drawable = animated && layers.iter().any(|layer| {
            underlaid(layer.hwnd)
                // SAFETY: these calls only query a window handle.
                && unsafe { IsWindowVisible(layer.hwnd as _) != 0 && IsIconic(layer.hwnd as _) == 0 }
        });
        if ANIMATION_DRAWABLE.swap(drawable, Ordering::AcqRel) != drawable {
            wake_animator();
        }
        for layer in &mut layers {
            let drawn = std::panic::catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: the host's own device, used only on this thread.
                unsafe { layer.update(shared, &mut gpu, active.as_deref()) }
            }));
            let error = match drawn {
                Ok(Ok(())) => continue,
                Ok(Err(error)) => error,
                Err(_) => "the background renderer panicked".to_owned(),
            };
            // Start over on the next pass; say so once per kind of failure.
            gpu = None;
            layer.shown = None;
            if failure.as_ref() != Some(&error) {
                crate::log("theme", "WARN", &format!("background not drawn: {error}"));
                failure = Some(error);
            }
        }
    }
}

/// The client size of `hwnd`, if it has one.
fn client_size(hwnd: usize) -> Option<(u32, u32)> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: `rect` receives the client rectangle.
    if unsafe { GetClientRect(hwnd as _, (&raw mut rect).cast()) } == 0 {
        return None;
    }
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    (width > 0 && height > 0).then_some((width as u32, height as u32))
}

impl Layer {
    /// Has the layer's visual show `chain`, which has been presented.
    unsafe fn attach(&self, chain: &IDXGISwapChain1) -> windows::core::Result<()> {
        // SAFETY: the host's live visual, and the content hook's signature.
        unsafe {
            // Around the content hook: this content is the host's own.
            match original_slot(&CONTENT_SETTERS, self.visual.as_raw()) {
                Some(original) => {
                    HRESULT(std::mem::transmute::<usize, SetContentFn>(original)(self.visual.as_raw(), chain.as_raw())).ok()?
                }
                None => self.visual.SetContent(chain)?,
            }
            self.device.commit()
        }
    }

    /// Presents the background (or, with none or in a window that shows
    /// none, one transparent pixel) at the window's size, unless that is
    /// what it shows already. Nothing is made for a window that has shown
    /// none yet.
    unsafe fn update(&mut self, shared: &Shared, gpu: &mut Option<Gpu>, active: Option<&Active>) -> Result<(), String> {
        let fail = |what: &'static str| move |error: windows::core::Error| format!("{what}: {error}");
        let active = active.filter(|_| underlaid(self.hwnd));
        let size = match active {
            Some(_) => client_size(self.hwnd).unwrap_or(self.size),
            None => (1, 1),
        };
        let content = active.map(|active| (active.id, FRAME.load(Ordering::Acquire) % active.frames.pixels.len()));
        if self.shown == Some((size, content)) || (active.is_none() && self.chain.is_none()) {
            return Ok(());
        }
        // SAFETY: the host's own swap chain, device and context; nothing
        // holds a buffer across the resize.
        unsafe {
            let (chain, new) = match &self.chain {
                Some(chain) => (chain.clone(), false),
                None => (shared.chain().map_err(fail("swap chain"))?, true),
            };
            if size != self.size || new {
                chain
                    .ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))
                    .map_err(fail("resize"))?;
                self.size = size;
            }
            let buffer: ID3D11Texture2D = chain.GetBuffer(0).map_err(fail("back buffer"))?;
            let mut view = None;
            shared
                .device
                .CreateRenderTargetView(&buffer, None, Some(&mut view))
                .map_err(fail("render target"))?;
            let view = view.ok_or("render target")?;
            match active {
                Some(active) => {
                    if gpu.is_none() {
                        *gpu = Some(Gpu::new(&shared.device)?);
                    }
                    let gpu = gpu.as_mut().expect("created above");
                    gpu.draw(&shared.device, &shared.context, &view, size, active)?;
                }
                None => shared.context.ClearRenderTargetView(&view, &[0.0; 4]),
            }
            shared.context.ClearState();
            chain.Present(0, DXGI_PRESENT(0)).ok().map_err(fail("present"))?;
            if new {
                self.attach(&chain).map_err(fail("layer content"))?;
                self.chain = Some(chain);
            }
        }
        self.shown = Some((size, content));
        Ok(())
    }
}

/// Shaders compiled once; device independent.
fn bytecode() -> Result<&'static (Vec<u8>, Vec<u8>), String> {
    static CODE: OnceLock<Result<(Vec<u8>, Vec<u8>), String>> = OnceLock::new();
    const SOURCE: &str = r"
cbuffer Params : register(b0) {
    float2 scale;
    float2 offset;
    float opacity;
    float dim;
    float outside;
    float unused;
};
Texture2D image : register(t0);
SamplerState sampled : register(s0);
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 corner = float2((id << 1) & 2, id & 2);
    return float4(corner * float2(2, -2) + float2(-1, 1), 0, 1);
}
float4 ps(float4 position : SV_Position) : SV_Target {
    float2 uv = position.xy * scale + offset;
    float4 texel = image.Sample(sampled, uv);
    if (outside > 0.5 && (any(uv < 0) || any(uv > 1))) texel = 0;
    float alpha = texel.a * opacity;
    // Premultiplied: Phoenix's base colour shows where the image is
    // transparent or faded.
    return float4(texel.rgb * (1 - dim) * alpha, alpha);
}
";
    CODE.get_or_init(|| {
        let compile = |entry: PCSTR, target: PCSTR| -> Result<Vec<u8>, String> {
            let mut code: Option<ID3DBlob> = None;
            let mut errors: Option<ID3DBlob> = None;
            // SAFETY: the source and names outlive the call.
            let result = unsafe {
                D3DCompile(
                    SOURCE.as_ptr().cast(),
                    SOURCE.len(),
                    s!("backdrop"),
                    None,
                    None,
                    entry,
                    target,
                    0,
                    0,
                    &mut code,
                    Some(&mut errors),
                )
            };
            let blob = |blob: &ID3DBlob| {
                // SAFETY: a blob's pointer and size describe its bytes.
                unsafe {
                    std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
                        .to_vec()
                }
            };
            match (result, code) {
                (Ok(()), Some(code)) => Ok(blob(&code)),
                _ => Err(errors.map_or_else(
                    || "shader compilation failed".to_owned(),
                    |errors| String::from_utf8_lossy(&blob(&errors)).into_owned(),
                )),
            }
        };
        Ok((compile(s!("vs"), s!("vs_4_0"))?, compile(s!("ps"), s!("ps_4_0"))?))
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// The render thread's pipeline objects and image texture.
struct Gpu {
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    params: ID3D11Buffer,
    clamp: ID3D11SamplerState,
    wrap: ID3D11SamplerState,
    raster: ID3D11RasterizerState,
    image: Option<Image>,
}

struct Image {
    active: u64,
    frame: usize,
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
}

#[repr(C)]
struct Params {
    scale: [f32; 2],
    offset: [f32; 2],
    opacity: f32,
    dim: f32,
    outside: f32,
    unused: f32,
}

impl Gpu {
    unsafe fn new(device: &ID3D11Device) -> Result<Self, String> {
        let (vs, ps) = bytecode()?;
        let fail = |what: &'static str| move |error: windows::core::Error| format!("{what}: {error}");
        // SAFETY: plain object creation on the host's device.
        unsafe {
            let mut vertex = None;
            device
                .CreateVertexShader(vs, None, Some(&mut vertex))
                .map_err(fail("vertex shader"))?;
            let mut pixel = None;
            device
                .CreatePixelShader(ps, None, Some(&mut pixel))
                .map_err(fail("pixel shader"))?;
            let mut params = None;
            device
                .CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: size_of::<Params>() as u32,
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut params),
                )
                .map_err(fail("constant buffer"))?;
            let sampler = |address| -> Result<ID3D11SamplerState, String> {
                let mut state = None;
                device
                    .CreateSamplerState(
                        &D3D11_SAMPLER_DESC {
                            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                            AddressU: address,
                            AddressV: address,
                            AddressW: address,
                            MaxLOD: f32::MAX,
                            ..Default::default()
                        },
                        Some(&mut state),
                    )
                    .map_err(fail("sampler"))?;
                state.ok_or_else(|| "sampler".to_owned())
            };
            let mut raster = None;
            device
                .CreateRasterizerState(
                    &D3D11_RASTERIZER_DESC {
                        FillMode: D3D11_FILL_SOLID,
                        CullMode: D3D11_CULL_NONE,
                        DepthClipEnable: true.into(),
                        ..Default::default()
                    },
                    Some(&mut raster),
                )
                .map_err(fail("rasterizer"))?;
            Ok(Self {
                vertex: vertex.ok_or("vertex shader")?,
                pixel: pixel.ok_or("pixel shader")?,
                params: params.ok_or("constant buffer")?,
                clamp: sampler(D3D11_TEXTURE_ADDRESS_CLAMP)?,
                wrap: sampler(D3D11_TEXTURE_ADDRESS_WRAP)?,
                raster: raster.ok_or("rasterizer")?,
                image: None,
            })
        }
    }

    /// The texture for `active`'s current frame, created or updated.
    unsafe fn image(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        active: &Active,
    ) -> Result<&ID3D11ShaderResourceView, String> {
        let frames = &active.frames;
        let frame = FRAME.load(Ordering::Acquire) % frames.pixels.len();
        let pitch = frames.width * 4;
        if self.image.as_ref().is_none_or(|image| image.active != active.id) {
            // Release the old texture before making a new one.
            self.image = None;
            let mut texture = None;
            // SAFETY: the initial data holds `height` rows of `pitch` bytes.
            unsafe {
                device
                    .CreateTexture2D(
                        &D3D11_TEXTURE2D_DESC {
                            Width: frames.width,
                            Height: frames.height,
                            MipLevels: 1,
                            ArraySize: 1,
                            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Usage: D3D11_USAGE_DEFAULT,
                            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                            ..Default::default()
                        },
                        Some(&D3D11_SUBRESOURCE_DATA {
                            pSysMem: frames.pixels[frame].as_ptr().cast(),
                            SysMemPitch: pitch,
                            SysMemSlicePitch: 0,
                        }),
                        Some(&mut texture),
                    )
                    .map_err(|error| format!("texture: {error}"))?;
            }
            let texture = texture.ok_or("texture")?;
            let mut view = None;
            // SAFETY: a view of the texture just created.
            unsafe {
                device
                    .CreateShaderResourceView(&texture, None, Some(&mut view))
                    .map_err(|error| format!("texture view: {error}"))?;
            }
            self.image = Some(Image {
                active: active.id,
                frame,
                texture,
                view: view.ok_or("texture view")?,
            });
        }
        let image = self.image.as_mut().expect("image created above");
        if image.frame != frame {
            // SAFETY: the frame has the texture's size and pitch.
            unsafe {
                context.UpdateSubresource(
                    &image.texture,
                    0,
                    None,
                    frames.pixels[frame].as_ptr().cast(),
                    pitch,
                    0,
                )
            };
            image.frame = frame;
        }
        Ok(&image.view)
    }

    /// Draws `active` into `view`, a `size` target, covering every pixel.
    unsafe fn draw(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        view: &ID3D11RenderTargetView,
        size: (u32, u32),
        active: &Active,
    ) -> Result<(), String> {
        // SAFETY: as for `image`.
        let image = unsafe { self.image(device, context, active)?.clone() };
        let frames = &active.frames;
        let (scale, offset, outside) = placement(
            active.spec.fit,
            (size.0 as f32, size.1 as f32),
            (frames.width as f32, frames.height as f32),
        );
        let params = Params {
            scale,
            offset,
            opacity: active.spec.opacity,
            dim: active.spec.dim,
            outside: if outside { 1.0 } else { 0.0 },
            unused: 0.0,
        };
        let sampler = if active.spec.fit == Fit::Tile { &self.wrap } else { &self.clamp };
        // SAFETY: pipeline setup on the host's own context; the caller
        // clears its state afterwards.
        unsafe {
            context.UpdateSubresource(&self.params, 0, None, (&raw const params).cast(), 0, 0);
            context.OMSetRenderTargets(Some(&[Some(view.clone())]), None);
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: size.0 as f32,
                Height: size.1 as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.pixel, None);
            context.PSSetShaderResources(0, Some(&[Some(image)]));
            context.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
            context.PSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            context.RSSetState(&self.raster);
            context.Draw(3, 0);
        }
        Ok(())
    }
}

/// Maps a target pixel to image coordinates for `fit`: `(scale, offset,
/// clip outside)`.
fn placement(fit: Fit, target: (f32, f32), image: (f32, f32)) -> ([f32; 2], [f32; 2], bool) {
    let (width, height) = target;
    let (w, h) = image;
    let fitted = |scale: f32| {
        let (dw, dh) = (w * scale, h * scale);
        let (ox, oy) = ((width - dw) / 2.0, (height - dh) / 2.0);
        ([1.0 / dw, 1.0 / dh], [-ox / dw, -oy / dh])
    };
    match fit {
        Fit::Cover => {
            let (scale, offset) = fitted((width / w).max(height / h));
            (scale, offset, false)
        }
        Fit::Contain => {
            let (scale, offset) = fitted((width / w).min(height / h));
            (scale, offset, true)
        }
        Fit::Stretch => ([1.0 / width, 1.0 / height], [0.0, 0.0], false),
        Fit::Tile => ([1.0 / w, 1.0 / h], [0.0, 0.0], false),
    }
}

/// Reads a small integer from a metadata query, if present.
fn metadata(reader: &IWICMetadataQueryReader, name: &str) -> Option<u32> {
    let mut value = PROPVARIANT::default();
    // SAFETY: `value` receives the property, cleared before it is dropped.
    unsafe {
        reader.GetMetadataByName(&HSTRING::from(name), &mut value).ok()?;
        let raw = (&raw const value).cast::<u8>();
        let kind = raw.cast::<u16>().read();
        let number = match kind {
            // VT_UI1, VT_UI2, VT_UI4
            17 => Some(u32::from(raw.add(8).read())),
            18 => Some(u32::from(raw.add(8).cast::<u16>().read_unaligned())),
            19 => Some(raw.add(8).cast::<u32>().read_unaligned()),
            _ => None,
        };
        let _ = PropVariantClear(&mut value);
        number
    }
}

/// Decodes `path` into straight-alpha BGRA frames, compositing GIF frames
/// onto the logical screen as browsers do.
fn decode(path: &std::path::Path) -> Result<Frames, String> {
    let size = std::fs::metadata(path).map_err(|error| error.to_string())?.len();
    if size > MAX_FILE {
        return Err(format!("the image is over {} MB", MAX_FILE >> 20));
    }
    let fail = |what: &'static str| move |error: windows::core::Error| format!("{what}: {error}");
    // SAFETY: WIC on this worker thread, which joins the multithreaded
    // apartment for its lifetime.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(fail("WIC"))?;
        let decoder = factory
            .CreateDecoderFromFilename(
                &HSTRING::from(path.as_os_str()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|_| {
                let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
                format!("{name} is damaged or not an image")
            })?;
        let gif = decoder.GetContainerFormat().map_err(fail("format"))? == GUID_ContainerFormatGif;
        let count = if gif { decoder.GetFrameCount().map_err(fail("frames"))?.max(1) } else { 1 };
        let pixels_of = |source: &IWICBitmapSource| -> Result<(u32, u32, Vec<u8>), String> {
            let mut source = source.clone();
            let (mut width, mut height) = (0, 0);
            source.GetSize(&mut width, &mut height).map_err(fail("size"))?;
            if width.max(height) > MAX_SIDE {
                let scale = MAX_SIDE as f32 / width.max(height) as f32;
                let scaler = factory.CreateBitmapScaler().map_err(fail("scaler"))?;
                width = ((width as f32 * scale) as u32).max(1);
                height = ((height as f32 * scale) as u32).max(1);
                scaler
                    .Initialize(&source, width, height, WICBitmapInterpolationModeFant)
                    .map_err(fail("scaler"))?;
                source = scaler.cast().map_err(fail("scaler"))?;
            }
            let converter = factory.CreateFormatConverter().map_err(fail("converter"))?;
            converter
                .Initialize(
                    &source,
                    &GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .map_err(fail("converter"))?;
            let mut pixels = vec![0u8; width as usize * height as usize * 4];
            converter
                .CopyPixels(std::ptr::null(), width * 4, &mut pixels)
                .map_err(fail("pixels"))?;
            Ok((width, height, pixels))
        };
        if !gif {
            let frame = decoder.GetFrame(0).map_err(fail("frame"))?;
            let (width, height, pixels) = pixels_of(&frame.cast().map_err(fail("frame"))?)?;
            return Ok(Frames {
                width,
                height,
                pixels: vec![pixels],
                delays: vec![Duration::ZERO],
            });
        }
        // GIF: frames are patches over a logical screen.
        let screen = decoder.GetMetadataQueryReader().ok();
        let first = decoder.GetFrame(0).map_err(fail("frame"))?;
        let (mut fw, mut fh) = (0, 0);
        first.GetSize(&mut fw, &mut fh).map_err(fail("size"))?;
        let width = screen
            .as_ref()
            .and_then(|reader| metadata(reader, "/logscrdesc/Width"))
            .filter(|&width| width > 0)
            .unwrap_or(fw)
            .min(MAX_SIDE);
        let height = screen
            .as_ref()
            .and_then(|reader| metadata(reader, "/logscrdesc/Height"))
            .filter(|&height| height > 0)
            .unwrap_or(fh)
            .min(MAX_SIDE);
        let stride = width as usize * 4;
        let canvas_bytes = stride
            .checked_mul(height as usize)
            .filter(|&bytes| bytes <= MAX_ANIMATION_BYTES)
            .ok_or_else(|| format!("the GIF canvas exceeds {} MiB decoded", MAX_ANIMATION_BYTES >> 20))?;
        let mut canvas = vec![0u8; canvas_bytes];
        let mut frames = Frames {
            width,
            height,
            pixels: Vec::new(),
            delays: Vec::new(),
        };
        for index in 0..count {
            if (frames.pixels.len() + 1) * canvas.len() > MAX_ANIMATION_BYTES {
                break;
            }
            let frame = decoder.GetFrame(index).map_err(fail("frame"))?;
            let reader = frame.GetMetadataQueryReader().ok();
            let read = |name| reader.as_ref().and_then(|reader| metadata(reader, name));
            let (left, top) = (read("/imgdesc/Left").unwrap_or(0), read("/imgdesc/Top").unwrap_or(0));
            // Hundredths of a second; browsers treat tiny delays as 100 ms.
            let delay = read("/grctlext/Delay").unwrap_or(0);
            let delay = if delay <= 1 { 100 } else { delay * 10 };
            let disposal = read("/grctlext/Disposal").unwrap_or(0);
            let (pw, ph, patch) = pixels_of(&frame.cast().map_err(fail("frame"))?)?;
            let previous = (disposal == 3).then(|| canvas.clone());
            for y in 0..ph.min(height.saturating_sub(top)) {
                for x in 0..pw.min(width.saturating_sub(left)) {
                    let source = (y as usize * pw as usize + x as usize) * 4;
                    if patch[source + 3] == 0 {
                        continue;
                    }
                    let target = (y + top) as usize * stride + (x + left) as usize * 4;
                    canvas[target..target + 4].copy_from_slice(&patch[source..source + 4]);
                }
            }
            frames.pixels.push(canvas.clone());
            frames.delays.push(Duration::from_millis(u64::from(delay)));
            match disposal {
                // Restore the frame's area to the transparent background.
                2 => {
                    for y in top..(top + ph).min(height) {
                        let row = y as usize * stride;
                        let start = row + left.min(width) as usize * 4;
                        let end = row + (left + pw).min(width) as usize * 4;
                        canvas[start..end].fill(0);
                    }
                }
                3 => canvas = previous.expect("kept above"),
                _ => {}
            }
        }
        if frames.pixels.is_empty() {
            return Err("no frames".into());
        }
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code;
    use iced_x86::{Mnemonic, OpKind, Register};
    use protoncord_hook::Image;

    #[test]
    fn leaves_off_what_keeps_records_beside_what_is_left_off_already() {
        assert_eq!(retained_off(None), "15,21");
        assert_eq!(retained_off(Some("")), "15,21");
        assert_eq!(retained_off(Some("3, 21")), "3,21,15");
    }

    /// The parts of GPUI's retained drawing that its renderer asks about
    /// before it writes a frame's records, read from the function that
    /// decides whether they are kept; `None` for a build without any.
    fn kept_records(image: &Image) -> Result<Option<Vec<u8>>, String> {
        let named = image.find_data(RETAINED_OFF.as_bytes());
        let functions = |sites: Vec<(usize, usize)>| {
            let mut functions: Vec<usize> =
                sites.into_iter().filter_map(|(_, site)| image.function(site).map(|(start, _)| start)).collect();
            functions.sort_unstable();
            functions.dedup();
            functions
        };
        let [reads] = functions(image.lea_references(&named))[..] else {
            return if named.is_empty() { Ok(None) } else { Err("the variable is not read in one place".into()) };
        };
        // What reads it is the last method of the closure that fills the
        // mask in once, whose table the function that waits for it loads.
        let tables: Vec<usize> =
            image.find_data(&(reads as u64).to_le_bytes()).into_iter().map(|entry| entry - 4 * size_of::<usize>()).collect();
        let [wait] = functions(image.lea_references(&tables))[..] else {
            return Err("the mask is not waited for in one place".into());
        };
        let users = functions(image.call_references(&[wait]));
        let ip_relative = |ins: &iced_x86::Instruction| {
            (0..ins.op_count()).any(|operand| ins.op_kind(operand) == OpKind::Memory) && ins.is_ip_rel_memory_operand()
        };
        let mut found = Vec::new();
        for user in users {
            let body = code::function(image, user).ok_or("a user of the mask is unmapped")?;
            // It asks for two parts by their bits and calls nothing else.
            if body.len() > 60 || code::calls(&body).iter().any(|call| call.target != wait) {
                continue;
            }
            let Some(mask) = code::calls(&body).first().and_then(|call| match call.args[0] {
                code::Value::Static(mask) => Some(mask),
                _ => None,
            }) else {
                continue;
            };
            let bit = |ins: &iced_x86::Instruction, tested: u64| {
                let at = (ins.ip_rel_memory_address() as usize).checked_sub(mask).filter(|&at| at < 16)?;
                (tested.count_ones() == 1).then(|| at as u8 * 8 + tested.trailing_zeros() as u8)
            };
            let mut parts: Vec<u8> = Vec::new();
            for (at, ins) in body.iter().enumerate().filter(|(_, ins)| ip_relative(ins)) {
                let part = match ins.mnemonic() {
                    // `test byte ptr [mask + n], bit`
                    Mnemonic::Test => bit(ins, ins.immediate(1) & 0xff),
                    // `movzx eax, byte ptr [mask + n]`, then `and al, bit`
                    Mnemonic::Movzx => body[at + 1..]
                        .iter()
                        .take(1)
                        .find(|next| next.mnemonic() == Mnemonic::And && next.op0_register() == Register::AL)
                        .and_then(|next| bit(ins, next.immediate(1) & 0xff)),
                    _ => None,
                };
                parts.extend(part);
            }
            parts.sort_unstable();
            parts.dedup();
            // Whoever asks is the renderer, about to write a frame's records.
            let writes = functions(image.call_references(&[user]))
                .into_iter()
                .any(|caller| code::loads_text(image, caller, b"kept instances above").is_some());
            if parts.len() == 2 && writes {
                found.push(parts);
            }
        }
        match found.len() {
            1 => Ok(found.pop()),
            _ => Err(format!("{} functions say whether records are kept", found.len())),
        }
    }

    /// Were GPUI to number the parts anew, or to keep records in another
    /// way, a frame's records would no longer all come through `Map`, and
    /// nothing else would say so.
    #[test]
    fn what_keeps_records_has_the_same_numbers_on_every_windows_build() {
        let history = protoncord_hook::builds::windows_history().into_iter().map(|(_, path)| path);
        for exe in crate::windows_builds().into_iter().chain(history) {
            let image = Image::open(&exe, None).unwrap();
            let kept = kept_records(&image).unwrap_or_else(|why| panic!("{}: {why}", exe.display()));
            assert!(kept.as_ref().is_none_or(|kept| kept[..] == KEPT_RECORDS), "{}: {kept:?}", exe.display());
            eprintln!("{}: records are kept by {kept:?}", exe.display());
        }
    }

    /// A solid quad of `alpha`, with a content mask of the whole window.
    fn quad(order: u32, bounds: [f32; 4], alpha: f32) -> [u32; QUAD_WORDS] {
        let mut quad = [0u32; QUAD_WORDS];
        quad[QUAD_ORDER] = order;
        quad[QUAD_BOUNDS..QUAD_BOUNDS + 4].copy_from_slice(&bounds.map(f32::to_bits));
        quad[QUAD_MASK..QUAD_MASK + 4].copy_from_slice(&[0.0, 0.0, 1080.0, 1872.0].map(f32::to_bits));
        quad[QUAD_SOLID..QUAD_SOLID + 4].copy_from_slice(&[0.6, 0.5, 0.1, alpha].map(f32::to_bits));
        quad
    }

    /// A gradient quad from `alphas[0]` to `alphas[1]`.
    fn gradient(bounds: [f32; 4], alphas: [f32; 2]) -> [u32; QUAD_WORDS] {
        let mut quad = quad(1, bounds, 0.0);
        quad[QUAD_TAG] = 1;
        for ((stop, alpha), percentage) in QUAD_STOPS.into_iter().zip(alphas).zip([0.0f32, 1.0]) {
            quad[stop..stop + 5].copy_from_slice(&[0.7, 0.9, 0.3, alpha, percentage].map(f32::to_bits));
        }
        quad
    }

    fn mask(quads: &[u32], quad: usize) -> [f32; 4] {
        [0, 1, 2, 3].map(|index| word(quads, quad, QUAD_MASK + index))
    }

    fn word(quads: &[u32], quad: usize, word: usize) -> f32 {
        f32::from_bits(quads[quad * QUAD_WORDS + word])
    }

    /// What the image keeps of its strength under `quads`, painted in order
    /// at the gradients' `end`.
    fn through(quads: &[u32], end: usize) -> f32 {
        quads
            .chunks_exact(QUAD_WORDS)
            .map(|quad| match quad[QUAD_TAG] {
                1 => f32::from_bits(quad[QUAD_STOPS[end] + 3]),
                _ => f32::from_bits(quad[QUAD_SOLID + 3]),
            })
            .fold(1.0, |through, alpha| through * (1.0 - alpha))
    }

    const WINDOW: [f32; 4] = [0.0, 0.0, 1080.0, 1872.0];
    const CHAT: [f32; 4] = [375.0, 81.0, 705.0, 1791.0];
    const NO_TOKENS: [f32; 2] = [1.0, 1.0];

    #[test]
    fn fades_only_large_base_layer_quads() {
        let mut quads: Vec<u32> = [
            quad(1, CHAT, 1.0),
            quad(1, [10.0, 10.0, 140.0, 36.0], 1.0),
            quad(3, CHAT, 1.0),
            quad(QUAD_UNUSED, CHAT, 1.0),
        ]
        .concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.5, NO_TOKENS);
        let alphas = [0, 1, 2, 3].map(|index| word(&quads, index, QUAD_SOLID + 3));
        assert_eq!(alphas, [0.5, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn cards_in_a_lowered_surface_colour_are_solid_again() {
        // The chat, a card on it, the card's lower half in a second surface
        // colour, a card drawn above the base layer, a gradient one, and a
        // hover tint that is see-through of its own.
        let tokens = [89.0 / 255.0, 91.0 / 255.0];
        let card = [1500.0, 190.0, 385.0, 135.0];
        let mut quads: Vec<u32> = [
            quad(1, CHAT, tokens[0]),
            quad(1, [10.0, 10.0, 140.0, 36.0], tokens[0]),
            quad(1, [1500.0, 260.0, 385.0, 65.0], tokens[1]),
            quad(3, card, tokens[0]),
            gradient([10.0, 60.0, 140.0, 36.0], [tokens[0], tokens[1]]),
            quad(3, card, 0.12),
        ]
        .concat();
        fade_base_layer(&mut quads, 1904.0, 1064.0, 0.35, tokens);
        assert!((word(&quads, 0, QUAD_SOLID + 3) - 0.35).abs() < 1e-4);
        let alphas = [1, 2, 3, 5].map(|index| word(&quads, index, QUAD_SOLID + 3));
        assert_eq!(alphas, [1.0, 1.0, 1.0, 0.12]);
        let stops = QUAD_STOPS.map(|stop| word(&quads, 4, stop + 3));
        assert_eq!(stops, [1.0, 1.0]);
    }

    #[test]
    fn only_a_draw_as_large_as_the_window_is_the_whole_window() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        let size = (1920.0, 1080.0);
        // A swap chain's back buffer: all of it without a scissor, or with
        // one that leaves nothing out.
        assert_eq!(drawn_part(None, None, size), (None, true));
        assert!(drawn_part(Some(rect(0, 0, 1920, 1080)), None, size).1);
        assert!(!drawn_part(Some(rect(0, 0, 72, 1080)), None, size).1);
        // A surface drawn whole, where its texture puts it.
        let all = rect(8, 8, 1928, 1088);
        assert_eq!(drawn_part(None, Some(all), size), (Some(all), true));
        assert_eq!(drawn_part(Some(rect(0, 0, 4000, 4000)), Some(all), size), (Some(all), true));
        // The part of a surface that changed is all of its own draw, and
        // not the window: one button under the mouse.
        let part = rect(8, 40, 80, 112);
        assert_eq!(drawn_part(None, Some(part), size), (Some(part), false));
        assert_eq!(drawn_part(Some(part), Some(part), size), (Some(part), false));
        // And a scissor inside a whole draw is less than the window.
        assert_eq!(drawn_part(Some(rect(8, 8, 80, 1088)), Some(all), size), (Some(rect(8, 8, 80, 1088)), false));
    }

    #[test]
    fn a_fade_into_a_panels_colour_is_not_painted_over_the_panel() {
        // The chat, the fade at the end of its header's text, and User
        // Settings over them with a fade of its own inside it.
        let tokens = [89.0 / 255.0, 91.0 / 255.0];
        let settings = [200.0, 300.0, 1500.0, 700.0];
        let mut quads: Vec<u32> = [
            quad(1, CHAT, tokens[0]),
            gradient([1700.0, 40.0, 8.0, 28.0], [0.0, tokens[0]]),
            gradient([1300.0, 40.0, 8.0, 28.0], [tokens[1], 0.0]),
            quad(2, settings, tokens[0]),
            gradient([260.0, 340.0, 200.0, 16.0], [0.0, tokens[0]]),
        ]
        .concat();
        fade_base_layer(&mut quads, 1904.0, 1064.0, 0.35, tokens);
        let stops = |quad: usize| QUAD_STOPS.map(|stop| [word(&quads, quad, stop + 2), word(&quads, quad, stop + 3)]);
        // Over the panel, whichever way it runs: clear, and black.
        assert_eq!(stops(1), [[0.0, 0.0]; 2]);
        assert_eq!(stops(2), [[0.0, 0.0]; 2]);
        // In the layer that stays solid, it ends in the layer's colour.
        assert_eq!(word(&quads, 3, QUAD_SOLID + 3), 1.0);
        assert_eq!(stops(4).map(|[_, alpha]| alpha), [0.0, 1.0]);
    }

    #[test]
    fn a_stack_of_fills_is_as_see_through_as_one() {
        // A surface the palette lowered to 0.749, one a pixel larger, an
        // opaque colour, and a tint over them.
        let tokens = [191.0 / 255.0, 189.0 / 255.0];
        let mut quads: Vec<u32> = [
            quad(1, [375.0, 80.0, 705.0, 1792.0], tokens[0]),
            quad(1, CHAT, tokens[1]),
            quad(1, CHAT, 1.0),
            quad(1, CHAT, 0.2),
        ]
        .concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.75, tokens);
        assert!((through(&quads, 0) - 0.25).abs() < 1e-4);
        // The fills under the opaque one showed nothing and still do; the
        // tint keeps a fifth of the panel's colour.
        assert_eq!(word(&quads, 0, QUAD_SOLID + 3), 0.0);
        assert_eq!(word(&quads, 1, QUAD_SOLID + 3), 0.0);
        assert!((word(&quads, 3, QUAD_SOLID + 3) - 0.15).abs() < 1e-4);
        // A tint with nothing opaque under it stays nearly as it is.
        let mut tint = quad(1, CHAT, 0.2).to_vec();
        fade_base_layer(&mut tint, 1080.0, 1872.0, 0.75, tokens);
        assert!((word(&tint, 0, QUAD_SOLID + 3) - 0.19).abs() < 1e-4);
    }

    /// [`fade_panels`] for a theme that names no colour for the panels.
    fn fade_base_layer(quads: &mut [u32], width: f32, height: f32, surfaces: f32, tokens: [f32; 2]) {
        fade_panels(quads, width, height, surfaces, tokens, None, true);
    }

    #[test]
    fn a_themes_panel_colour_replaces_a_gradients_and_no_other() {
        const PINE: [f32; 3] = [0.42, 0.44, 0.1];
        let mut quads: Vec<u32> = [quad(1, CHAT, 1.0), gradient(CHAT, [0.0, 1.0])].concat();
        fade_panels(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS, Some(PINE), true);
        // Both ends of the panel are the theme's colour, as see-through as
        // the theme asks.
        for end in 0..2 {
            let stop = [0, 1, 2, 3].map(|index| word(&quads, 1, QUAD_STOPS[end] + index));
            assert_eq!(stop, [PINE[0], PINE[1], PINE[2], 0.75]);
        }
        assert_eq!(word(&quads, 0, QUAD_SOLID + 3), 0.0);

        // A panel in a token colour is the theme's already: it keeps it.
        let mut solid = quad(1, CHAT, 1.0).to_vec();
        fade_panels(&mut solid, 1080.0, 1872.0, 0.75, NO_TOKENS, Some(PINE), true);
        let colour = [0, 1, 2, 3].map(|index| word(&solid, 0, QUAD_SOLID + index));
        assert_eq!(colour, [0.6, 0.5, 0.1, 0.75]);
    }

    #[test]
    fn a_layer_over_the_whole_window_hides_what_is_under_it() {
        let tokens = [184.0 / 255.0, 182.0 / 255.0];
        const WINDOW: [f32; 4] = [0.0, 0.0, 1080.0, 1872.0];
        let mut quads: Vec<u32> = [
            // User Settings: two fills over the window and its two panes.
            quad(5, WINDOW, tokens[0]),
            quad(6, WINDOW, tokens[1]),
            quad(6, [0.0, 33.0, 253.0, 1839.0], tokens[0]),
            // A dialog's shade is no surface colour, and stays.
            quad(7, WINDOW, 0.7),
        ]
        .concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.72, tokens);
        let alphas = [0, 1, 2, 3].map(|index| word(&quads, index, QUAD_SOLID + 3));
        assert_eq!(alphas, [1.0, 1.0, 1.0, 0.7]);
    }

    #[test]
    fn a_stack_with_a_gradient_becomes_that_gradient() {
        let mut quads: Vec<u32> = [quad(1, CHAT, 1.0), gradient(CHAT, [0.0, 1.0])].concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS);
        // The solid fill shows nothing, and adds nothing even where it is
        // blended as already multiplied by its alpha; the gradient runs
        // from its colour.
        assert_eq!(word(&quads, 0, QUAD_SOLID + 3), 0.0);
        assert_eq!(word(&quads, 0, QUAD_SOLID + 2), 0.0);
        let stop = |end: usize| [0, 1, 2, 3].map(|index| word(&quads, 1, QUAD_STOPS[end] + index));
        assert_eq!(stop(0), [0.6, 0.5, 0.1, 0.75]);
        assert_eq!(stop(1), [0.7, 0.9, 0.3, 0.75]);

        // Where two fills share the stack's colour, it is their mix.
        let mut quads: Vec<u32> = [quad(1, CHAT, 1.0), gradient(CHAT, [0.5, 0.5])].concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS);
        let stop = [0, 1, 2].map(|index| word(&quads, 1, QUAD_STOPS[0] + index));
        let (under, over) = (hsl_to_rgb([0.6, 0.5, 0.1]), hsl_to_rgb([0.7, 0.9, 0.3]));
        for (channel, mixed) in hsl_to_rgb(stop).into_iter().enumerate() {
            assert!((mixed - (under[channel] + over[channel]) / 2.0).abs() < 1e-4);
        }
        assert_eq!(word(&quads, 1, QUAD_STOPS[0] + 3), 0.75);
    }

    #[test]
    fn the_window_fill_is_cut_to_what_the_panels_leave() {
        let panels = [
            quad(1, [0.0, 32.0, 72.0, 1840.0], 1.0),
            quad(1, [72.0, 32.0, 1008.0, 1840.0], 1.0),
        ];
        let mut quads: Vec<u32> = [vec![quad(1, WINDOW, 1.0)], panels.to_vec()].concat().concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS);
        assert_eq!(word(&quads, 0, QUAD_SOLID + 3), 0.75);
        assert_eq!(mask(&quads, 0), [0.0, 0.0, 1080.0, 32.0]);
        assert_eq!(mask(&quads, 1), WINDOW);
        // Alone it keeps the whole window, and so it does around a panel
        // that leaves more rectangles than it has fills.
        for others in [vec![], vec![quad(1, [300.0, 600.0, 480.0, 400.0], 1.0)]] {
            let mut quads: Vec<u32> = [vec![quad(1, WINDOW, 1.0)], others].concat().concat();
            fade_base_layer(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS);
            assert_eq!(word(&quads, 0, QUAD_SOLID + 3), 0.75);
            assert_eq!(mask(&quads, 0), WINDOW);
        }
        // With a fill for each rectangle, the spare ones take the others in
        // the colour of the one that showed.
        let fills = [quad(1, WINDOW, 1.0), quad(1, WINDOW, 1.0), gradient(WINDOW, [0.0, 1.0]), quad(1, WINDOW, 0.0)];
        let mut quads: Vec<u32> = [fills.to_vec(), vec![quad(1, [300.0, 600.0, 480.0, 400.0], 1.0)]].concat().concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS);
        let mut masks = [0, 1, 2, 3].map(|index| mask(&quads, index));
        masks.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(
            masks,
            [
                [0.0, 0.0, 1080.0, 600.0],
                [0.0, 600.0, 300.0, 1272.0],
                [300.0, 1000.0, 480.0, 872.0],
                [780.0, 600.0, 300.0, 1272.0],
            ]
        );
        for index in 0..4 {
            assert_eq!(quads[index * QUAD_WORDS + QUAD_TAG], 1);
            assert_eq!(word(&quads, index, QUAD_STOPS[1] + 3), 0.75);
        }
    }

    #[test]
    fn a_panel_is_cut_where_a_later_one_covers_it() {
        // A toolbar over the top of the chat, and a panel wholly under it.
        let toolbar = [375.0, 81.0, 705.0, 48.0];
        let mut quads: Vec<u32> = [
            quad(1, CHAT, 1.0),
            gradient(CHAT, [0.0, 1.0]),
            quad(1, [400.0, 81.0, 600.0, 40.0], 1.0),
            quad(1, toolbar, 1.0),
        ]
        .concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS);
        assert_eq!(mask(&quads, 1), [375.0, 129.0, 705.0, 1743.0]);
        assert_eq!(word(&quads, 1, QUAD_STOPS[0] + 3), 0.75);
        assert_eq!(word(&quads, 2, QUAD_SOLID + 3), 0.0);
        assert_eq!(word(&quads, 3, QUAD_SOLID + 3), 0.75);
        // A tint over it covers nothing.
        let mut quads: Vec<u32> = [quad(1, CHAT, 1.0), quad(1, toolbar, 0.2)].concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS);
        assert_eq!(mask(&quads, 0), WINDOW);
    }

    #[test]
    fn out_of_order_a_panel_covers_the_larger_one_it_lies_in() {
        // As 2498 uploads them: the chat, the window's full height, before
        // the window it lies in.
        let chat = [375.0, 0.0, 705.0, 1872.0];
        let mut quads: Vec<u32> = [quad(1, chat, 1.0), quad(1, WINDOW, 1.0)].concat();
        fade_panels(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS, None, false);
        // The window's fill is cut to what the chat leaves; the chat keeps
        // its own.
        assert_eq!(mask(&quads, 1), [0.0, 0.0, 375.0, 1872.0]);
        assert_eq!(mask(&quads, 0), WINDOW);
        assert_eq!([0, 1].map(|index| word(&quads, index, QUAD_SOLID + 3)), [0.75, 0.75]);
    }

    #[test]
    fn a_panel_grows_over_a_pixel_between_two() {
        let mut quads: Vec<u32> = [
            quad(1, [0.0, 32.0, 72.0, 1840.0], 1.0),
            quad(1, [73.0, 81.0, 1007.0, 1791.0], 1.0),
            quad(1, [73.0, 32.0, 1007.0, 48.0], 1.0),
        ]
        .concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS);
        let bounds = |quad: usize| [0, 1, 2, 3].map(|index| word(&quads, quad, QUAD_BOUNDS + index));
        // The first panel grows right, over the pixel before the others;
        // the second up, over the pixel under the third; nothing grows
        // towards the title bar or the window's edge.
        assert_eq!(bounds(0), [0.0, 32.0, 73.0, 1840.0]);
        assert_eq!(bounds(1), [73.0, 80.0, 1007.0, 1792.0]);
        assert_eq!(bounds(2), [73.0, 32.0, 1007.0, 48.0]);
    }

    #[test]
    fn a_panels_pieces_are_as_see_through_as_the_panel() {
        // The Friends page's toolbar under a gradient client theme, once
        // its fills are in the theme's colour: one panel's bounds, clipped
        // to the block under the tabs, the rest of the row, and a strip
        // above it. A card of its own size stays solid.
        let toolbar = [73.0, 33.0, 1007.0, 48.0];
        let piece = |mask: [f32; 4]| {
            let mut quad = quad(1, toolbar, 1.0);
            quad[QUAD_MASK..QUAD_MASK + 4].copy_from_slice(&mask.map(f32::to_bits));
            quad
        };
        let mut quads: Vec<u32> = [
            piece([73.0, 42.0, 200.0, 30.0]),
            piece([273.0, 42.0, 807.0, 30.0]),
            piece([73.0, 33.0, 1007.0, 9.0]),
            quad(1, [100.0, 300.0, 200.0, 30.0], 1.0),
        ]
        .concat();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 0.75, NO_TOKENS);
        for (quad, alpha) in [0.75f32, 0.75, 0.75, 1.0].into_iter().enumerate() {
            assert!((word(&quads, quad, QUAD_SOLID + 3) - alpha).abs() < 1e-6, "fill {quad}");
        }
    }

    #[test]
    fn uncovered_rectangles_do_not_overlap() {
        let rect = [0.0, 0.0, 100.0, 100.0];
        assert_eq!(uncovered(rect, &[rect]), Vec::<[f32; 4]>::new());
        assert_eq!(uncovered(rect, &[[0.0, 0.0, 100.0, 30.0]]), [[0.0, 30.0, 100.0, 100.0]]);
        let parts = uncovered(rect, &[[20.0, 20.0, 60.0, 50.0], [50.0, 40.0, 120.0, 90.0]]);
        let area: f32 = parts.iter().map(|part| (part[2] - part[0]) * (part[3] - part[1])).sum();
        // The covers take 1200 and 2500 of it, 100 of that twice.
        assert_eq!(area, 10000.0 - 1200.0 - 2500.0 + 100.0);
    }

    #[test]
    fn colours_survive_the_round_trip() {
        for rgb in [[0.1, 0.2, 0.9], [0.9, 0.2, 0.1], [0.2, 0.9, 0.1], [0.5, 0.5, 0.5], [1.0, 0.0, 1.0]] {
            let back = hsl_to_rgb(rgb_to_hsl(rgb));
            for channel in 0..3 {
                assert!((back[channel] - rgb[channel]).abs() < 1e-5, "{rgb:?} came back as {back:?}");
            }
        }
        assert_eq!(hsl_to_rgb([0.0, 1.0, 0.5]), [1.0, 0.0, 0.0]);
    }

    #[test]
    fn opaque_surfaces_leave_the_base_layer_alone() {
        let before: Vec<u32> = [quad(1, WINDOW, 1.0), quad(1, CHAT, 1.0), gradient(CHAT, [0.0, 1.0])].concat();
        let mut quads = before.clone();
        fade_base_layer(&mut quads, 1080.0, 1872.0, 1.0, NO_TOKENS);
        assert_eq!(quads, before);
    }

    #[test]
    fn placement_covers_contains_and_tiles() {
        // A 200x100 image in a 100x100 window.
        let (scale, offset, outside) = placement(Fit::Cover, (100.0, 100.0), (200.0, 100.0));
        assert!(!outside);
        // Scaled to 200x100 tall-fit, centred: x from -50 to 150.
        assert_eq!(scale, [1.0 / 200.0, 1.0 / 100.0]);
        assert_eq!(offset, [0.25, 0.0]);
        let (scale, offset, outside) = placement(Fit::Contain, (100.0, 100.0), (200.0, 100.0));
        assert!(outside);
        assert_eq!(scale, [1.0 / 100.0, 1.0 / 50.0]);
        assert_eq!(offset, [0.0, -0.5]);
        assert_eq!(placement(Fit::Tile, (100.0, 100.0), (20.0, 10.0)).0, [0.05, 0.1]);
        assert_eq!(Fit::parse(" Cover "), Some(Fit::Cover));
        assert_eq!(Fit::parse("repeat"), Some(Fit::Tile));
        assert_eq!(Fit::parse("zoom"), None);
    }

    #[test]
    fn decodes_bitmaps_and_shaders_compile() {
        let folder = std::env::temp_dir().join(format!("protoncord-backdrop-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("image.bmp");
        std::fs::write(&path, bmp(3, 2, [0x20, 0x40, 0x80])).unwrap();
        let frames = decode(&path).unwrap();
        assert_eq!((frames.width, frames.height, frames.pixels.len()), (3, 2, 1));
        assert_eq!(&frames.pixels[0][..4], &[0x20, 0x40, 0x80, 0xff]);
        std::fs::remove_dir_all(&folder).unwrap();
        bytecode().unwrap();
    }

    #[test]
    fn decodes_gif_frames_with_their_delays() {
        // Two 1x1 frames over a red/black palette: red for 100 ms, then
        // black for 300 ms.
        let frame = |delay: u8, data: [u8; 2]| {
            let mut bytes = vec![0x21, 0xf9, 0x04, 0x00, delay, 0x00, 0x00, 0x00];
            bytes.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
            bytes.extend_from_slice(&[0x02, 0x02, data[0], data[1], 0x00]);
            bytes
        };
        let mut gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\x00\x00\x00\x00\x00".to_vec();
        gif.extend_from_slice(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
        gif.extend(frame(10, [0x44, 0x01]));
        gif.extend(frame(30, [0x4c, 0x01]));
        gif.push(0x3b);
        let folder = std::env::temp_dir().join(format!("protoncord-gif-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("frames.gif");
        std::fs::write(&path, gif).unwrap();
        let frames = decode(&path).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(frames.pixels.len(), 2);
        assert_eq!(frames.pixels[0], [0x00, 0x00, 0xff, 0xff]);
        assert_eq!(frames.pixels[1], [0x00, 0x00, 0x00, 0xff]);
        assert_eq!(frames.delays, [Duration::from_millis(100), Duration::from_millis(300)]);
    }

    /// A 24-bit bottom-up BMP of one BGR colour.
    pub(crate) fn bmp(width: u32, height: u32, bgr: [u8; 3]) -> Vec<u8> {
        let row = (width * 3).next_multiple_of(4);
        let size = 54 + row * height;
        let mut file = Vec::new();
        file.extend_from_slice(b"BM");
        file.extend_from_slice(&size.to_le_bytes());
        file.extend_from_slice(&[0; 4]);
        file.extend_from_slice(&54u32.to_le_bytes());
        file.extend_from_slice(&40u32.to_le_bytes());
        file.extend_from_slice(&(width as i32).to_le_bytes());
        file.extend_from_slice(&(height as i32).to_le_bytes());
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&24u16.to_le_bytes());
        file.extend_from_slice(&[0; 24]);
        for _ in 0..height {
            let mut line: Vec<u8> = (0..width).flat_map(|_| bgr).collect();
            line.resize(row as usize, 0);
            file.extend_from_slice(&line);
        }
        file
    }

    /// A gradient client theme's panels: the window (a token surface, the
    /// client theme's opaque colour and gradient), the server list over it
    /// (only the client theme's), and the chat with two token surfaces and
    /// the client theme's fills twice.
    fn client_theme() -> Vec<u32> {
        let window = [0.0, 0.0, 1080.0, 1872.0];
        let rail = [0.0, 32.0, 72.0, 1790.0];
        let chat = [375.0, 80.0, 705.0, 1792.0];
        let opaque = |bounds| {
            let mut quad = quad(1, bounds, 1.0);
            quad[QUAD_SOLID..QUAD_SOLID + 3].copy_from_slice(&[0.65f32, 0.68, 0.16].map(f32::to_bits));
            quad
        };
        [
            quad(1, window, 1.0),
            opaque(window),
            gradient(window, [0.0, 1.0]),
            opaque(rail),
            gradient(rail, [0.0, 1.0]),
            quad(1, chat, 1.0),
            quad(1, chat, 1.0),
            opaque(chat),
            gradient(chat, [0.0, 1.0]),
            opaque(chat),
            gradient(chat, [0.0, 1.0]),
            // A control over the panels, not part of them.
            quad(2, [400.0, 140.0, 200.0, 40.0], 1.0),
        ]
        .concat()
    }

    /// `CLIENT` is the process's, so the tests that recolour take turns,
    /// each from nothing learnt.
    fn fresh_client() -> std::sync::MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let mut client = CLIENT.lock().unwrap_or_else(PoisonError::into_inner);
        *client = ClientColours { solids: Vec::new(), gradients: Vec::new(), tokens: Vec::new(), painted: Vec::new() };
        turn
    }

    const RECOLOUR_NONE: Recolour = Recolour { panels: None, surfaces: false, saturation: 1.0, bare: [None, None], own: [None; OWN_KEPT] };

    fn alphas(quads: &[u32]) -> Vec<f32> {
        (0..quads.len() / QUAD_WORDS)
            .map(|quad| {
                let at = if quads[quad * QUAD_WORDS + QUAD_TAG] == 1 { QUAD_STOPS[1] } else { QUAD_SOLID };
                word(quads, quad, at + 3)
            })
            .collect()
    }

    #[test]
    fn the_themes_surfaces_show_in_place_of_a_client_theme() {
        let _turn = fresh_client();
        let mut quads = client_theme();
        recolour_panels(&mut quads, 1080.0, 1872.0, Recolour { surfaces: true, ..RECOLOUR_NONE });
        // The token surfaces stay. Of the client theme's fills, one opaque
        // fill of each panel is painted as the surface under it (the server
        // list's as the window's, which this theme gives no base colour
        // in place of) and the rest are gone.
        assert_eq!(alphas(&quads), [1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        let colour = |quad: usize| [0, 1, 2].map(|at| word(&quads, quad, QUAD_SOLID + at));
        for quad in [1, 3, 7] {
            assert_eq!(colour(quad), colour(0), "{quad}");
        }
        // What is gone is black as well as clear: it adds no colour where
        // Phoenix blends it as already multiplied by its alpha.
        for quad in [2, 4, 8, 9, 10] {
            for at in [QUAD_SOLID, QUAD_STOPS[0], QUAD_STOPS[1]] {
                assert_eq!([word(&quads, quad, at + 2), word(&quads, quad, at + 3)], [0.0, 0.0], "{quad}");
            }
        }
        // A theme that colours no surfaces leaves them.
        let mut quads = client_theme();
        recolour_panels(&mut quads, 1080.0, 1872.0, RECOLOUR_NONE);
        assert_eq!(quads, client_theme());
    }

    /// The panels as Phoenix 2498 sends them: each fill clipped on its own,
    /// in no particular order, the chat and the server list in the client
    /// theme's fills alone, and the sidebar's token surface after them.
    fn client_theme_2498() -> Vec<u32> {
        let clip = |mut quad: [u32; QUAD_WORDS], mask: [f32; 4]| {
            quad[QUAD_MASK..QUAD_MASK + 4].copy_from_slice(&mask.map(f32::to_bits));
            quad
        };
        let client = |bounds, lightness: f32| {
            let mut quad = quad(1, bounds, 1.0);
            quad[QUAD_SOLID..QUAD_SOLID + 3].copy_from_slice(&[0.65f32, 0.68, lightness].map(f32::to_bits));
            quad
        };
        let rail = [0.0, 32.0, 72.0, 1642.0];
        let sidebar = [73.0, 33.0, 302.0, 1839.0];
        let chat = [375.0, 33.0, 705.0, 1839.0];
        let mut green = quad(1, sidebar, 1.0);
        green[QUAD_SOLID..QUAD_SOLID + 3].copy_from_slice(&[0.33f32, 1.0, 0.1].map(f32::to_bits));
        [
            clip(gradient(rail, [0.0, 1.0]), [0.0, 37.0, 67.0, 1494.0]),
            clip(gradient(sidebar, [0.0, 1.0]), [73.0, 69.0, 302.0, 1591.0]),
            clip(gradient(chat, [0.0, 1.0]), [375.0, 81.0, 705.0, 1791.0]),
            clip(client(sidebar, 0.13), sidebar),
            clip(green, sidebar),
            clip(client(rail, 0.16), [0.0, 37.0, 67.0, 1494.0]),
            clip(client(chat, 0.11), [375.0, 81.0, 705.0, 1791.0]),
        ]
        .concat()
    }

    #[test]
    fn the_themes_surfaces_show_whatever_order_the_fills_come_in() {
        let _turn = fresh_client();
        let lowest = [0.33, 1.0, 0.1];
        let lower = [0.33, 1.0, 0.13];
        let mut own = [None; OWN_KEPT];
        own[0] = Some([0.33, 1.0]);
        let recolour = Recolour { surfaces: true, bare: [Some(lowest), Some(lower)], own, ..RECOLOUR_NONE };
        let mut quads = client_theme_2498();
        recolour_panels(&mut quads, 1080.0, 1872.0, recolour);
        // The sidebar's fills are painted as its token surface (its
        // gradient too, clipped to less of it than its opaque fill is); the
        // server list at the window's edge and the chat take the theme's
        // base colours.
        assert_eq!(alphas(&quads), [0.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
        let colour = |quad: usize| [0, 1, 2].map(|at| word(&quads, quad, QUAD_SOLID + at));
        for quad in [1, 3, 4] {
            assert_eq!(colour(quad), [0.33, 1.0, 0.1], "{quad}");
        }
        assert_eq!(colour(5), lowest);
        assert_eq!(colour(6), lower);
    }

    /// Phoenix 2498 leaves out of a frame what an opaque fill hides, and a
    /// frame may be only what changed: the sidebar comes without its token
    /// surface, the window's surface with or without the panels over it.
    /// Each panel is the same colour however it is sent, and never a hole.
    #[test]
    fn a_panel_is_one_colour_however_its_frame_is_sent() {
        let _turn = fresh_client();
        let lowest = [0.33, 1.0, 0.1];
        let lower = [0.33, 1.0, 0.13];
        let mut own = [None; OWN_KEPT];
        own[0] = Some([0.33, 1.0]);
        let recolour = Recolour { surfaces: true, bare: [Some(lowest), Some(lower)], own, ..RECOLOUR_NONE };
        let colour = |quads: &[u32], quad: usize| [0, 1, 2].map(|at| word(quads, quad, QUAD_SOLID + at));
        let mut quads = client_theme_2498();
        recolour_panels(&mut quads, 1080.0, 1872.0, recolour);
        // A frame with the window's surface under the window's own fills
        // (the title bar's part of them) and under the chat's.
        let window = [0.0, 0.0, 1080.0, 1872.0];
        let chat = [375.0, 33.0, 705.0, 1839.0];
        let client = |bounds, lightness: f32, mask: [f32; 4]| {
            let mut quad = quad(1, bounds, 1.0);
            quad[QUAD_SOLID..QUAD_SOLID + 3].copy_from_slice(&[0.65f32, 0.68, lightness].map(f32::to_bits));
            quad[QUAD_MASK..QUAD_MASK + 4].copy_from_slice(&mask.map(f32::to_bits));
            quad
        };
        let clip = |mut quad: [u32; QUAD_WORDS], mask: [f32; 4]| {
            quad[QUAD_MASK..QUAD_MASK + 4].copy_from_slice(&mask.map(f32::to_bits));
            quad
        };
        let mut surface = quad(1, window, 1.0);
        surface[QUAD_SOLID..QUAD_SOLID + 3].copy_from_slice(&[0.33f32, 1.0, 0.07].map(f32::to_bits));
        let title = [0.0, 0.0, 1080.0, 32.0];
        let mut quads = [
            surface,
            client(window, 0.16, title),
            clip(gradient(window, [0.0, 1.0]), title),
            client(chat, 0.11, chat),
            clip(gradient(chat, [0.0, 1.0]), chat),
        ]
        .concat();
        recolour_panels(&mut quads, 1080.0, 1872.0, recolour);
        assert_eq!(alphas(&quads), [1.0, 1.0, 0.0, 1.0, 0.0]);
        // The title bar and the chat in the theme's base colours, not in
        // the colour of the surface under the whole window.
        assert_eq!(colour(&quads, 1), lowest);
        assert_eq!(colour(&quads, 3), lower);
        // Then the same panels with no surface at all: the sidebar's fills
        // without its own, and a card over it in the client theme's colour
        // (the account panel).
        let sidebar = [73.0, 33.0, 302.0, 1839.0];
        let card = [81.0, 1780.0, 286.0, 56.0];
        let mut quads = [
            client(window, 0.16, title),
            client(sidebar, 0.13, sidebar),
            clip(gradient(sidebar, [0.0, 1.0]), [73.0, 69.0, 302.0, 1591.0]),
            client(chat, 0.11, chat),
            client(card, 0.13, card),
        ]
        .concat();
        recolour_panels(&mut quads, 1080.0, 1872.0, recolour);
        assert_eq!(alphas(&quads), [1.0, 1.0, 1.0, 1.0, 1.0]);
        assert_eq!(colour(&quads, 0), lowest);
        // As its token surface, seen two frames before.
        assert_eq!(colour(&quads, 1), [0.33, 1.0, 0.1]);
        assert_eq!(colour(&quads, 2), [0.33, 1.0, 0.1]);
        assert_eq!(colour(&quads, 3), lower);
        assert_eq!(colour(&quads, 4), [0.33, 1.0, 0.1]);
    }

    #[test]
    fn a_panel_takes_the_surface_of_its_own_element() {
        let _turn = fresh_client();
        let lower = [0.33, 1.0, 0.13];
        let mut own = [None; OWN_KEPT];
        own[0] = Some([0.33, 1.0]);
        let recolour = Recolour { surfaces: true, bare: [Some([0.33, 1.0, 0.1]), Some(lower)], own, ..RECOLOUR_NONE };
        let colour = |quads: &[u32], quad: usize| [0, 1, 2].map(|at| word(quads, quad, QUAD_SOLID + at));
        let mut quads = client_theme_2498();
        recolour_panels(&mut quads, 1080.0, 1872.0, recolour);
        // The message box: its token surface is clipped inside its border,
        // so it covers less than the client theme's fills over it.
        let message_box = [384.0, 1700.0, 640.0, 56.0];
        let raised = [0.33, 1.0, 0.2];
        let mut surface = quad(1, message_box, 1.0);
        surface[QUAD_SOLID..QUAD_SOLID + 3].copy_from_slice(&raised.map(f32::to_bits));
        surface[QUAD_MASK..QUAD_MASK + 4].copy_from_slice(&[393.0f32, 1701.0, 622.0, 54.0].map(f32::to_bits));
        let mut client = quad(1, message_box, 1.0);
        client[QUAD_SOLID..QUAD_SOLID + 3].copy_from_slice(&[0.65f32, 0.68, 0.19].map(f32::to_bits));
        client[QUAD_MASK..QUAD_MASK + 4].copy_from_slice(&message_box.map(f32::to_bits));
        let mut over = gradient(message_box, [0.0, 1.0]);
        over[QUAD_MASK..QUAD_MASK + 4].copy_from_slice(&message_box.map(f32::to_bits));
        let mut quads = [surface, client, over].concat();
        recolour_panels(&mut quads, 1080.0, 1872.0, recolour);
        assert_eq!(alphas(&quads), [1.0, 1.0, 0.0]);
        assert_eq!(colour(&quads, 1), raised);
        // Most frames bring the fills without the surface.
        let mut quads = [client, over].concat();
        recolour_panels(&mut quads, 1080.0, 1872.0, recolour);
        assert_eq!(alphas(&quads), [1.0, 0.0]);
        assert_eq!(colour(&quads, 0), raised);
    }

    #[test]
    fn one_panels_colour_replaces_a_client_theme() {
        let _turn = fresh_client();
        let mut quads = client_theme();
        let orange = [0.083, 1.0, 0.35];
        recolour_panels(&mut quads, 1080.0, 1872.0, Recolour { panels: Some(orange), ..RECOLOUR_NONE });
        assert_eq!(alphas(&quads), [1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        for quad in [1, 3, 7] {
            assert_eq!([0, 1, 2].map(|at| word(&quads, quad, QUAD_SOLID + at)), orange);
        }
    }

    #[test]
    fn saturation_reaches_a_client_themes_panels() {
        let _turn = fresh_client();
        let mut quads = client_theme();
        recolour_panels(&mut quads, 1080.0, 1872.0, Recolour { saturation: 0.0, ..RECOLOUR_NONE });
        assert_eq!(alphas(&quads), alphas(&client_theme()));
        for quad in [1, 2, 3, 4, 7, 8, 9, 10] {
            assert_eq!(word(&quads, quad, QUAD_SOLID + 1), 0.0, "{quad}");
            assert_eq!(word(&quads, quad, QUAD_STOPS[1] + 1), 0.0, "{quad}");
        }
        // Token surfaces are the palette's to desaturate.
        assert_eq!(word(&quads, 0, QUAD_SOLID + 1), 0.5);
    }
}
