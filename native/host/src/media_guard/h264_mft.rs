//! Synchronous software H.264 Media Foundation Transform (`IMFTransform`)
//! powered by OpenH264.
//!
//! Used strictly as an automatic failover when `msmpeg2vdec.dll` crashes on
//! this machine. Both `MFMediaEngine` and Discord's `wmf-sw` lane activate
//! `CLSID_CMSH264DecoderMFT` through `msmpeg2vdec.dll!DllGetClassObject`;
//! returning our `IClassFactory` lets inline H.264 videos and MP4 GIFs keep
//! playing cleanly in software.

use openh264::{
    decoder::{DecodeOptions, Decoder, DecoderConfig, Flush},
    formats::YUVSource,
};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, VecDeque},
    ffi::c_void,
    ptr::null_mut,
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
};
use windows_sys::{
    Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW},
    core::{GUID, w},
};

const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
const E_POINTER: i32 = 0x8000_4003_u32 as i32;
const E_FAIL: i32 = 0x8000_4005_u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
const CLASS_E_NOAGGREGATION: i32 = 0x8004_0110_u32 as i32;
const MF_E_BUFFERTOOSMALL: i32 = 0xC00D_36B5_u32 as i32;
const MF_E_INVALIDMEDIATYPE: i32 = 0xC00D_36B4_u32 as i32;
const MF_E_NO_MORE_TYPES: i32 = 0xC00D_36B9_u32 as i32;
const MF_E_TRANSFORM_TYPE_NOT_SET: i32 = 0xC00D_6D60_u32 as i32;
const MF_E_TRANSFORM_STREAM_CHANGE: i32 = 0xC00D_6D61_u32 as i32;
const MF_E_TRANSFORM_NEED_MORE_INPUT: i32 = 0xC00D_6D72_u32 as i32;
const MF_E_INVALIDSTREAMNUMBER: i32 = 0xC00D_36B3_u32 as i32;

const MFT_INPUT_STREAM_WHOLE_SAMPLES: u32 = 0x0000_0001;
const MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES: u32 = 0x0000_0200;
const MFT_INPUT_STATUS_ACCEPT_DATA: u32 = 0x0000_0001;
const MFT_OUTPUT_STATUS_SAMPLE_READY: u32 = 0x0000_0001;
const MFT_SET_TYPE_TEST_ONLY: u32 = 0x0000_0001;

const MFT_MESSAGE_COMMAND_FLUSH: u32 = 0x0000_0000;
const MFT_MESSAGE_COMMAND_DRAIN: u32 = 0x0000_0001;
const MFT_MESSAGE_SET_D3D_MANAGER: u32 = 0x0000_0002;
const MFT_MESSAGE_COMMAND_DROP_SAMPLES: u32 = 0x0000_0003;
const MFT_MESSAGE_NOTIFY_BEGIN_STREAMING: u32 = 0x1000_0000;
const MFT_MESSAGE_NOTIFY_END_STREAMING: u32 = 0x1000_0001;
const MFT_MESSAGE_NOTIFY_END_OF_STREAM: u32 = 0x1000_0002;
const MFT_MESSAGE_NOTIFY_START_OF_STREAM: u32 = 0x1000_0003;

const MF_VIDEO_INTERLACE_PROGRESSIVE: u32 = 2;

const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_ICLASS_FACTORY: GUID = GUID::from_u128(0x00000001_0000_0000_c000_000000000046);
const IID_IMF_TRANSFORM: GUID = GUID::from_u128(0xbf94c121_5b05_4e6f_8000_ba598961414d);

const MF_MT_MAJOR_TYPE: GUID = GUID::from_u128(0x48eba18e_f8c9_4687_bf11_0a74c9f96a8f);
const MF_MT_SUBTYPE: GUID = GUID::from_u128(0xf7e34c9a_42e8_4714_b74b_cb29d72c35e5);
const MF_MT_FRAME_SIZE: GUID = GUID::from_u128(0x1652c33d_d6b2_4012_b834_72030849a37d);
const MF_MT_FRAME_RATE: GUID = GUID::from_u128(0xc459a2e8_3d2c_4e44_b132_fee5156c7bb0);
const MF_MT_PIXEL_ASPECT_RATIO: GUID = GUID::from_u128(0xc6376a1e_8d0a_4027_be45_6d9a0ad39bb6);
const MF_MT_INTERLACE_MODE: GUID = GUID::from_u128(0xe2724bb8_e676_4806_b4b2_a8d6efb44ccd);
const MF_MT_DEFAULT_STRIDE: GUID = GUID::from_u128(0x644b4e48_1e02_4516_b0eb_c01ca9d49ac6);
const MF_MT_SAMPLE_SIZE: GUID = GUID::from_u128(0xdad3ab78_1990_408b_bce2_eba673dacc10);
const MF_MT_ALL_SAMPLES_INDEPENDENT: GUID = GUID::from_u128(0xc9173739_5e56_461c_b713_46fb995cb95f);
const MF_MT_FIXED_SIZE_SAMPLES: GUID = GUID::from_u128(0xb8ebefaf_b718_4e04_b0a9_116775e3321b);
const MF_MT_MPEG_SEQUENCE_HEADER: GUID = GUID::from_u128(0x3c036de7_3ad0_4c9e_9216_ee6d6ac21cb3);

const MF_MEDIA_TYPE_VIDEO: GUID = GUID::from_u128(0x73646976_0000_0010_8000_00aa00389b71);
const MF_VIDEO_FORMAT_H264: GUID = GUID::from_u128(0x34363248_0000_0010_8000_00aa00389b71);
const MF_VIDEO_FORMAT_H264_ES: GUID = GUID::from_u128(0x3f40f4f0_5622_4ff8_b6d8_a17a584bee5e);
const MF_VIDEO_FORMAT_NV12: GUID = GUID::from_u128(0x3231564e_0000_0010_8000_00aa00389b71);
const MF_VIDEO_FORMAT_IYUV: GUID = GUID::from_u128(0x56555949_0000_0010_8000_00aa00389b71);
const MF_VIDEO_FORMAT_I420: GUID = GUID::from_u128(0x30323449_0000_0010_8000_00aa00389b71);
const MF_VIDEO_FORMAT_YV12: GUID = GUID::from_u128(0x32315659_0000_0010_8000_00aa00389b71);

const OUTPUT_SUBTYPES: [GUID; 4] = [
    MF_VIDEO_FORMAT_NV12,
    MF_VIDEO_FORMAT_IYUV,
    MF_VIDEO_FORMAT_I420,
    MF_VIDEO_FORMAT_YV12,
];

#[inline]
fn same_guid(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

struct MfPlat {
    create_attributes: unsafe extern "system" fn(*mut *mut c_void, u32) -> i32,
    create_media_type: unsafe extern "system" fn(*mut *mut c_void) -> i32,
    create_sample: unsafe extern "system" fn(*mut *mut c_void) -> i32,
    create_memory_buffer: unsafe extern "system" fn(u32, *mut *mut c_void) -> i32,
}

static MF_PLAT: OnceLock<Option<MfPlat>> = OnceLock::new();

fn mfplat() -> Option<&'static MfPlat> {
    MF_PLAT
        .get_or_init(|| unsafe {
            let module = {
                let existing = GetModuleHandleW(w!("mfplat.dll"));
                if existing.is_null() {
                    LoadLibraryW(w!("mfplat.dll"))
                } else {
                    existing
                }
            };
            if module.is_null() {
                return None;
            }
            let sym = |name: &std::ffi::CStr| GetProcAddress(module, name.as_ptr().cast());
            Some(MfPlat {
                create_attributes: std::mem::transmute(sym(c"MFCreateAttributes")?),
                create_media_type: std::mem::transmute(sym(c"MFCreateMediaType")?),
                create_sample: std::mem::transmute(sym(c"MFCreateSample")?),
                create_memory_buffer: std::mem::transmute(sym(c"MFCreateMemoryBuffer")?),
            })
        })
        .as_ref()
}

#[repr(C)]
struct MftInputStreamInfo {
    hns_max_latency: i64,
    dw_flags: u32,
    cb_size: u32,
    cb_max_lookahead: u32,
    cb_alignment: u32,
}

#[repr(C)]
struct MftOutputStreamInfo {
    dw_flags: u32,
    cb_size: u32,
    cb_alignment: u32,
}

#[repr(C)]
struct MftOutputDataBuffer {
    dw_stream_id: u32,
    p_sample: *mut c_void,
    dw_status: u32,
    p_events: *mut c_void,
}

/// Owned COM interface pointer wrapper that calls `Release` on drop.
struct ComPtr(*mut c_void);

unsafe impl Send for ComPtr {}

impl ComPtr {
    fn as_ptr(&self) -> *mut c_void {
        self.0
    }

    fn add_ref(&self) {
        if !self.0.is_null() {
            unsafe {
                let vtbl = *(self.0 as *const *const *const c_void);
                let add_ref: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(*vtbl.add(1));
                add_ref(self.0);
            }
        }
    }

    fn clone_ref(&self) -> Self {
        self.add_ref();
        Self(self.0)
    }

    fn into_raw(self) -> *mut c_void {
        let ptr = self.0;
        std::mem::forget(self);
        ptr
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let vtbl = *(self.0 as *const *const *const c_void);
                let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(*vtbl.add(2));
                release(self.0);
            }
        }
    }
}

unsafe fn attr_get_guid(attrs: *mut c_void, key: &GUID) -> Option<GUID> {
    if attrs.is_null() {
        return None;
    }
    let vtbl = unsafe { *(attrs as *const *const *const c_void) };
    let get_guid: unsafe extern "system" fn(*mut c_void, *const GUID, *mut GUID) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(10)) };
    let mut out = GUID::from_u128(0);
    (unsafe { get_guid(attrs, key, &mut out) } >= 0).then_some(out)
}

unsafe fn attr_get_u64(attrs: *mut c_void, key: &GUID) -> Option<u64> {
    if attrs.is_null() {
        return None;
    }
    let vtbl = unsafe { *(attrs as *const *const *const c_void) };
    let get_u64: unsafe extern "system" fn(*mut c_void, *const GUID, *mut u64) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(8)) };
    let mut out = 0u64;
    (unsafe { get_u64(attrs, key, &mut out) } >= 0).then_some(out)
}

unsafe fn attr_get_blob(attrs: *mut c_void, key: &GUID) -> Option<Vec<u8>> {
    if attrs.is_null() {
        return None;
    }
    let vtbl = unsafe { *(attrs as *const *const *const c_void) };
    let get_size: unsafe extern "system" fn(*mut c_void, *const GUID, *mut u32) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(14)) };
    let get_blob: unsafe extern "system" fn(*mut c_void, *const GUID, *mut u8, u32, *mut u32) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(15)) };
    let mut size = 0u32;
    if unsafe { get_size(attrs, key, &mut size) } < 0 || size == 0 || size > 1 << 20 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let mut actual = 0u32;
    (unsafe { get_blob(attrs, key, buf.as_mut_ptr(), size, &mut actual) } >= 0).then(|| {
        buf.truncate(actual as usize);
        buf
    })
}

unsafe fn attr_set_guid(attrs: *mut c_void, key: &GUID, val: &GUID) -> i32 {
    let vtbl = unsafe { *(attrs as *const *const *const c_void) };
    let set_guid: unsafe extern "system" fn(*mut c_void, *const GUID, *const GUID) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(24)) };
    unsafe { set_guid(attrs, key, val) }
}

unsafe fn attr_set_u32(attrs: *mut c_void, key: &GUID, val: u32) -> i32 {
    let vtbl = unsafe { *(attrs as *const *const *const c_void) };
    let set_u32: unsafe extern "system" fn(*mut c_void, *const GUID, u32) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(21)) };
    unsafe { set_u32(attrs, key, val) }
}

unsafe fn attr_set_u64(attrs: *mut c_void, key: &GUID, val: u64) -> i32 {
    let vtbl = unsafe { *(attrs as *const *const *const c_void) };
    let set_u64: unsafe extern "system" fn(*mut c_void, *const GUID, u64) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(22)) };
    unsafe { set_u64(attrs, key, val) }
}

unsafe fn attr_copy_all(src: *mut c_void, dst: *mut c_void) -> i32 {
    let vtbl = unsafe { *(src as *const *const *const c_void) };
    let copy: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(32)) };
    unsafe { copy(src, dst) }
}

unsafe fn clone_media_type(src: *mut c_void) -> Option<ComPtr> {
    let mf = mfplat()?;
    let mut raw = null_mut();
    if unsafe { (mf.create_media_type)(&mut raw) } < 0 || raw.is_null() {
        return None;
    }
    let dst = ComPtr(raw);
    if unsafe { attr_copy_all(src, dst.as_ptr()) } < 0 {
        return None;
    }
    Some(dst)
}

unsafe fn sample_get_time(sample: *mut c_void) -> Option<i64> {
    let vtbl = unsafe { *(sample as *const *const *const c_void) };
    let get_time: unsafe extern "system" fn(*mut c_void, *mut i64) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(35)) };
    let mut time = 0i64;
    (unsafe { get_time(sample, &mut time) } >= 0).then_some(time)
}

unsafe fn sample_set_time(sample: *mut c_void, time: i64) {
    let vtbl = unsafe { *(sample as *const *const *const c_void) };
    let set_time: unsafe extern "system" fn(*mut c_void, i64) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(36)) };
    let _ = unsafe { set_time(sample, time) };
}

unsafe fn sample_get_duration(sample: *mut c_void) -> Option<i64> {
    let vtbl = unsafe { *(sample as *const *const *const c_void) };
    let get_dur: unsafe extern "system" fn(*mut c_void, *mut i64) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(37)) };
    let mut dur = 0i64;
    (unsafe { get_dur(sample, &mut dur) } >= 0).then_some(dur)
}

unsafe fn sample_set_duration(sample: *mut c_void, dur: i64) {
    let vtbl = unsafe { *(sample as *const *const *const c_void) };
    let set_dur: unsafe extern "system" fn(*mut c_void, i64) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(38)) };
    let _ = unsafe { set_dur(sample, dur) };
}

unsafe fn sample_read_bytes(sample: *mut c_void) -> Option<Vec<u8>> {
    let vtbl = unsafe { *(sample as *const *const *const c_void) };
    let convert: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(41)) };
    let mut buf_raw = null_mut();
    if unsafe { convert(sample, &mut buf_raw) } < 0 || buf_raw.is_null() {
        return None;
    }
    let buf = ComPtr(buf_raw);
    let bvtbl = unsafe { *(buf.as_ptr() as *const *const *const c_void) };
    let lock: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32 =
        unsafe { std::mem::transmute(*bvtbl.add(3)) };
    let unlock: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(*bvtbl.add(4)) };
    let mut ptr = null_mut();
    let mut cur_len = 0u32;
    if unsafe { lock(buf.as_ptr(), &mut ptr, null_mut(), &mut cur_len) } < 0 || ptr.is_null() {
        return None;
    }
    let data = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) }.to_vec();
    unsafe { unlock(buf.as_ptr()) };
    Some(data)
}

unsafe fn sample_write_bytes(sample: *mut c_void, bytes: &[u8]) -> i32 {
    let vtbl = unsafe { *(sample as *const *const *const c_void) };
    let get_buf: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
        unsafe { std::mem::transmute(*vtbl.add(40)) };
    let mut buf_raw = null_mut();
    if unsafe { get_buf(sample, 0, &mut buf_raw) } < 0 || buf_raw.is_null() {
        return E_INVALIDARG;
    }
    let buf = ComPtr(buf_raw);
    let bvtbl = unsafe { *(buf.as_ptr() as *const *const *const c_void) };
    let lock: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32 =
        unsafe { std::mem::transmute(*bvtbl.add(3)) };
    let unlock: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(*bvtbl.add(4)) };
    let set_len: unsafe extern "system" fn(*mut c_void, u32) -> i32 =
        unsafe { std::mem::transmute(*bvtbl.add(6)) };
    let mut ptr = null_mut();
    let mut max_len = 0u32;
    if unsafe { lock(buf.as_ptr(), &mut ptr, &mut max_len, null_mut()) } < 0 || ptr.is_null() {
        return E_FAIL;
    }
    if (max_len as usize) < bytes.len() {
        unsafe { unlock(buf.as_ptr()) };
        return MF_E_BUFFERTOOSMALL;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        unlock(buf.as_ptr());
        set_len(buf.as_ptr(), bytes.len() as u32)
    }
}

unsafe fn allocate_sample_with_bytes(bytes: &[u8]) -> Result<ComPtr, i32> {
    let mf = mfplat().ok_or(E_FAIL)?;
    let mut sample_raw = null_mut();
    let hr = unsafe { (mf.create_sample)(&mut sample_raw) };
    if hr < 0 || sample_raw.is_null() {
        return Err(if hr < 0 { hr } else { E_FAIL });
    }
    let sample = ComPtr(sample_raw);
    let mut buf_raw = null_mut();
    let hr = unsafe { (mf.create_memory_buffer)(bytes.len() as u32, &mut buf_raw) };
    if hr < 0 || buf_raw.is_null() {
        return Err(if hr < 0 { hr } else { E_FAIL });
    }
    let buf = ComPtr(buf_raw);
    let bvtbl = unsafe { *(buf.as_ptr() as *const *const *const c_void) };
    let lock: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32 =
        unsafe { std::mem::transmute(*bvtbl.add(3)) };
    let unlock: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(*bvtbl.add(4)) };
    let set_len: unsafe extern "system" fn(*mut c_void, u32) -> i32 =
        unsafe { std::mem::transmute(*bvtbl.add(6)) };
    let mut ptr = null_mut();
    if unsafe { lock(buf.as_ptr(), &mut ptr, null_mut(), null_mut()) } < 0 || ptr.is_null() {
        return Err(E_FAIL);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        unlock(buf.as_ptr());
        let _ = set_len(buf.as_ptr(), bytes.len() as u32);
    }
    let svtbl = unsafe { *(sample.as_ptr() as *const *const *const c_void) };
    let add_buf: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32 =
        unsafe { std::mem::transmute(*svtbl.add(42)) };
    let hr = unsafe { add_buf(sample.as_ptr(), buf.as_ptr()) };
    if hr < 0 {
        return Err(hr);
    }
    Ok(sample)
}

#[derive(Clone, Copy)]
enum OutputFormat {
    Nv12,
    Iyuv,
    Yv12,
}

impl OutputFormat {
    fn from_guid(guid: &GUID) -> Option<Self> {
        if same_guid(guid, &MF_VIDEO_FORMAT_NV12) {
            Some(Self::Nv12)
        } else if same_guid(guid, &MF_VIDEO_FORMAT_IYUV) || same_guid(guid, &MF_VIDEO_FORMAT_I420) {
            Some(Self::Iyuv)
        } else if same_guid(guid, &MF_VIDEO_FORMAT_YV12) {
            Some(Self::Yv12)
        } else {
            None
        }
    }
}

struct DecodedFrame {
    width: u32,
    height: u32,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    time: i64,
    duration: i64,
}

impl DecodedFrame {
    fn pack(&self, format: OutputFormat) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        let cw = w / 2;
        let ch = h / 2;
        let mut out = Vec::with_capacity(w * h + 2 * cw * ch);
        out.extend_from_slice(&self.y);
        match format {
            OutputFormat::Nv12 => {
                for row in 0..ch {
                    let row_off = row * cw;
                    for col in 0..cw {
                        out.push(self.u[row_off + col]);
                        out.push(self.v[row_off + col]);
                    }
                }
            }
            OutputFormat::Iyuv => {
                out.extend_from_slice(&self.u);
                out.extend_from_slice(&self.v);
            }
            OutputFormat::Yv12 => {
                out.extend_from_slice(&self.v);
                out.extend_from_slice(&self.u);
            }
        }
        out
    }
}

fn frame_byte_size(width: u32, height: u32) -> u32 {
    let w = width as usize;
    let h = height as usize;
    (w * h + 2 * (w / 2) * (h / 2)) as u32
}

/// Parses either an Annex-B byte stream or an ISO/IEC 14496-15 `avcC` decoder
/// configuration record into Annex-B parameter sets plus optional NAL length size.
fn parse_sequence_header(header: &[u8]) -> (Vec<u8>, Option<usize>) {
    if starts_with_annex_b(header) {
        return (header.to_vec(), None);
    }
    if header.len() >= 7 && header[0] == 1 {
        let nalu_len_size = ((header[4] & 0x03) + 1) as usize;
        let mut annex_b = Vec::new();
        let mut pos = 5usize;
        let num_sps = (header[pos] & 0x1F) as usize;
        pos += 1;
        for _ in 0..num_sps {
            if pos + 2 > header.len() {
                return (Vec::new(), Some(nalu_len_size));
            }
            let len = u16::from_be_bytes([header[pos], header[pos + 1]]) as usize;
            pos += 2;
            if pos + len > header.len() {
                return (Vec::new(), Some(nalu_len_size));
            }
            annex_b.extend_from_slice(&[0, 0, 0, 1]);
            annex_b.extend_from_slice(&header[pos..pos + len]);
            pos += len;
        }
        if pos < header.len() {
            let num_pps = header[pos] as usize;
            pos += 1;
            for _ in 0..num_pps {
                if pos + 2 > header.len() {
                    break;
                }
                let len = u16::from_be_bytes([header[pos], header[pos + 1]]) as usize;
                pos += 2;
                if pos + len > header.len() {
                    break;
                }
                annex_b.extend_from_slice(&[0, 0, 0, 1]);
                annex_b.extend_from_slice(&header[pos..pos + len]);
                pos += len;
            }
        }
        return (annex_b, Some(nalu_len_size));
    }
    (Vec::new(), None)
}

fn starts_with_annex_b(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0, 0, 0, 1]) || bytes.starts_with(&[0, 0, 1])
}

/// Converts length-prefixed AVCC/AVC1 NAL units to Annex-B when the sample does
/// not already start with an Annex-B start code.
fn to_annex_b(input: &[u8], nalu_len_size: Option<usize>) -> Vec<u8> {
    if starts_with_annex_b(input) {
        return input.to_vec();
    }
    let len_size = nalu_len_size.unwrap_or(4);
    if !(1..=4).contains(&len_size) || input.len() <= len_size {
        return input.to_vec();
    }
    let mut out = Vec::with_capacity(input.len() + 16);
    let mut pos = 0usize;
    while pos + len_size <= input.len() {
        let mut len = 0usize;
        for &byte in &input[pos..pos + len_size] {
            len = (len << 8) | byte as usize;
        }
        pos += len_size;
        if len == 0 || pos + len > input.len() {
            return input.to_vec();
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&input[pos..pos + len]);
        pos += len;
    }
    if pos == input.len() && !out.is_empty() {
        out
    } else {
        input.to_vec()
    }
}

fn copy_plane(src: &[u8], stride: usize, width: usize, height: usize) -> Vec<u8> {
    let mut dst = Vec::with_capacity(width * height);
    for row in 0..height {
        let start = row * stride;
        let end = start + width;
        if end <= src.len() {
            dst.extend_from_slice(&src[start..end]);
        }
    }
    dst
}

struct DecoderState {
    decoder: Option<Decoder>,
    attributes: Option<ComPtr>,
    input_type: Option<ComPtr>,
    output_type: Option<ComPtr>,
    output_format: OutputFormat,
    width: u32,
    height: u32,
    frame_rate: u64,
    aspect_ratio: u64,
    seq_header: Vec<u8>,
    seq_header_sent: bool,
    nalu_len_size: Option<usize>,
    pending_times: BinaryHeap<Reverse<(i64, i64)>>,
    last_time: i64,
    last_duration: i64,
    queue: VecDeque<DecodedFrame>,
    stream_change_pending: bool,
}

impl DecoderState {
    fn new() -> Self {
        let attributes = mfplat().and_then(|mf| {
            let mut raw = null_mut();
            if unsafe { (mf.create_attributes)(&mut raw, 1) } >= 0 && !raw.is_null() {
                Some(ComPtr(raw))
            } else {
                None
            }
        });
        Self {
            decoder: None,
            attributes,
            input_type: None,
            output_type: None,
            output_format: OutputFormat::Nv12,
            width: 0,
            height: 0,
            frame_rate: (30u64 << 32) | 1,
            aspect_ratio: (1u64 << 32) | 1,
            seq_header: Vec::new(),
            seq_header_sent: false,
            nalu_len_size: None,
            pending_times: BinaryHeap::new(),
            last_time: 0,
            last_duration: 0,
            queue: VecDeque::new(),
            stream_change_pending: false,
        }
    }

    fn ensure_decoder(&mut self) -> Result<&mut Decoder, i32> {
        if self.decoder.is_none() {
            let config = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
            let decoder = Decoder::with_api_config(openh264::OpenH264API::from_source(), config)
                .map_err(|_| E_FAIL)?;
            self.decoder = Some(decoder);
            self.seq_header_sent = false;
        }
        Ok(self.decoder.as_mut().expect("decoder initialized"))
    }

    fn reset_decoder(&mut self) {
        self.decoder = None;
        self.seq_header_sent = false;
        self.pending_times.clear();
        self.queue.clear();
        self.stream_change_pending = false;
    }

    fn build_output_media_type(&self, subtype: &GUID) -> Result<ComPtr, i32> {
        let mf = mfplat().ok_or(E_FAIL)?;
        let mut raw = null_mut();
        let hr = unsafe { (mf.create_media_type)(&mut raw) };
        if hr < 0 || raw.is_null() {
            return Err(if hr < 0 { hr } else { E_FAIL });
        }
        let mt = ComPtr(raw);
        let width = self.width.max(16);
        let height = self.height.max(16);
        unsafe {
            attr_set_guid(mt.as_ptr(), &MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO);
            attr_set_guid(mt.as_ptr(), &MF_MT_SUBTYPE, subtype);
            attr_set_u64(mt.as_ptr(), &MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64);
            attr_set_u64(mt.as_ptr(), &MF_MT_FRAME_RATE, self.frame_rate);
            attr_set_u64(mt.as_ptr(), &MF_MT_PIXEL_ASPECT_RATIO, self.aspect_ratio);
            attr_set_u32(mt.as_ptr(), &MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE);
            attr_set_u32(mt.as_ptr(), &MF_MT_DEFAULT_STRIDE, width);
            attr_set_u32(mt.as_ptr(), &MF_MT_SAMPLE_SIZE, frame_byte_size(width, height));
            attr_set_u32(mt.as_ptr(), &MF_MT_ALL_SAMPLES_INDEPENDENT, 1);
            attr_set_u32(mt.as_ptr(), &MF_MT_FIXED_SIZE_SAMPLES, 1);
        }
        Ok(mt)
    }

    fn push_yuv(&mut self, width: usize, height: usize, strides: (usize, usize, usize), y: &[u8], u: &[u8], v: &[u8]) {
        if width == 0 || height == 0 {
            return;
        }
        let w = (width & !1).max(2);
        let h = (height & !1).max(2);
        let cw = w / 2;
        let ch = h / 2;
        let (time, duration) = self
            .pending_times
            .pop()
            .map_or((self.last_time, self.last_duration), |Reverse(pair)| pair);
        self.last_time = time;
        self.last_duration = duration;
        if w as u32 != self.width || h as u32 != self.height {
            self.width = w as u32;
            self.height = h as u32;
            self.stream_change_pending = true;
        }
        self.queue.push_back(DecodedFrame {
            width: w as u32,
            height: h as u32,
            y: copy_plane(y, strides.0, w, h),
            u: copy_plane(u, strides.1, cw, ch),
            v: copy_plane(v, strides.2, cw, ch),
            time,
            duration,
        });
    }

    fn drain(&mut self) {
        let Some(decoder) = self.decoder.as_mut() else {
            return;
        };
        let mut drained = Vec::new();
        if let Ok(frames) = decoder.flush_remaining() {
            for frame in frames {
                let (w, h) = frame.dimensions();
                let strides = frame.strides();
                drained.push((w, h, strides, frame.y().to_vec(), frame.u().to_vec(), frame.v().to_vec()));
            }
        }
        for (w, h, strides, y, u, v) in drained {
            self.push_yuv(w, h, strides, &y, &u, &v);
        }
    }
}

#[repr(transparent)]
struct Vtbl<const N: usize>([*const c_void; N]);

unsafe impl<const N: usize> Sync for Vtbl<N> {}

#[repr(C)]
struct OpenH264Mft {
    vtbl: *const Vtbl<26>,
    refs: AtomicU32,
    state: Mutex<DecoderState>,
}

static MFT_VTBL: Vtbl<26> = Vtbl([
    mft_query_interface as *const c_void,
    mft_add_ref as *const c_void,
    mft_release as *const c_void,
    mft_get_stream_limits as *const c_void,
    mft_get_stream_count as *const c_void,
    mft_get_stream_ids as *const c_void,
    mft_get_input_stream_info as *const c_void,
    mft_get_output_stream_info as *const c_void,
    mft_get_attributes as *const c_void,
    mft_get_input_stream_attributes as *const c_void,
    mft_get_output_stream_attributes as *const c_void,
    mft_delete_input_stream as *const c_void,
    mft_add_input_streams as *const c_void,
    mft_get_input_available_type as *const c_void,
    mft_get_output_available_type as *const c_void,
    mft_set_input_type as *const c_void,
    mft_set_output_type as *const c_void,
    mft_get_input_current_type as *const c_void,
    mft_get_output_current_type as *const c_void,
    mft_get_input_status as *const c_void,
    mft_get_output_status as *const c_void,
    mft_set_output_bounds as *const c_void,
    mft_process_event as *const c_void,
    mft_process_message as *const c_void,
    mft_process_input as *const c_void,
    mft_process_output as *const c_void,
]);

fn create_mft(riid: *const GUID, ppv: *mut *mut c_void) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { &*riid };
    if !same_guid(iid, &IID_IUNKNOWN) && !same_guid(iid, &IID_IMF_TRANSFORM) {
        return E_NOINTERFACE;
    }
    if mfplat().is_none() {
        return E_FAIL;
    }
    let obj = Box::into_raw(Box::new(OpenH264Mft {
        vtbl: &MFT_VTBL,
        refs: AtomicU32::new(1),
        state: Mutex::new(DecoderState::new()),
    }));
    unsafe { *ppv = obj.cast() };
    S_OK
}

#[inline]
unsafe fn mft_from<'a>(this: *mut c_void) -> &'a OpenH264Mft {
    unsafe { &*this.cast::<OpenH264Mft>() }
}

unsafe extern "system" fn mft_query_interface(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { &*riid };
    if same_guid(iid, &IID_IUNKNOWN) || same_guid(iid, &IID_IMF_TRANSFORM) {
        unsafe { mft_add_ref(this) };
        unsafe { *ppv = this };
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn mft_add_ref(this: *mut c_void) -> u32 {
    unsafe { mft_from(this) }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn mft_release(this: *mut c_void) -> u32 {
    let remaining = unsafe { mft_from(this) }.refs.fetch_sub(1, Ordering::Release) - 1;
    if remaining == 0 {
        std::sync::atomic::fence(Ordering::Acquire);
        unsafe { drop(Box::from_raw(this.cast::<OpenH264Mft>())) };
    }
    remaining
}

unsafe extern "system" fn mft_get_stream_limits(
    _this: *mut c_void,
    in_min: *mut u32,
    in_max: *mut u32,
    out_min: *mut u32,
    out_max: *mut u32,
) -> i32 {
    if in_min.is_null() || in_max.is_null() || out_min.is_null() || out_max.is_null() {
        return E_POINTER;
    }
    unsafe {
        *in_min = 1;
        *in_max = 1;
        *out_min = 1;
        *out_max = 1;
    }
    S_OK
}

unsafe extern "system" fn mft_get_stream_count(
    _this: *mut c_void,
    in_count: *mut u32,
    out_count: *mut u32,
) -> i32 {
    if in_count.is_null() || out_count.is_null() {
        return E_POINTER;
    }
    unsafe {
        *in_count = 1;
        *out_count = 1;
    }
    S_OK
}

unsafe extern "system" fn mft_get_stream_ids(
    _this: *mut c_void,
    _in_size: u32,
    _in_ids: *mut u32,
    _out_size: u32,
    _out_ids: *mut u32,
) -> i32 {
    E_NOTIMPL
}

unsafe extern "system" fn mft_get_input_stream_info(
    _this: *mut c_void,
    stream_id: u32,
    info: *mut MftInputStreamInfo,
) -> i32 {
    if stream_id != 0 {
        return MF_E_INVALIDSTREAMNUMBER;
    }
    if info.is_null() {
        return E_POINTER;
    }
    unsafe {
        *info = MftInputStreamInfo {
            hns_max_latency: 0,
            dw_flags: MFT_INPUT_STREAM_WHOLE_SAMPLES,
            cb_size: 0,
            cb_max_lookahead: 0,
            cb_alignment: 0,
        };
    }
    S_OK
}

unsafe extern "system" fn mft_get_output_stream_info(
    this: *mut c_void,
    stream_id: u32,
    info: *mut MftOutputStreamInfo,
) -> i32 {
    if stream_id != 0 {
        return MF_E_INVALIDSTREAMNUMBER;
    }
    if info.is_null() {
        return E_POINTER;
    }
    let state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    let width = state.width.max(16);
    let height = state.height.max(16);
    unsafe {
        *info = MftOutputStreamInfo {
            dw_flags: MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
            cb_size: frame_byte_size(width, height),
            cb_alignment: 0,
        };
    }
    S_OK
}

unsafe extern "system" fn mft_get_attributes(this: *mut c_void, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() };
    let state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(attrs) = state.attributes.as_ref() else {
        return E_NOTIMPL;
    };
    unsafe { *out = attrs.clone_ref().into_raw() };
    S_OK
}

unsafe extern "system" fn mft_get_input_stream_attributes(
    _this: *mut c_void,
    _stream_id: u32,
    _out: *mut *mut c_void,
) -> i32 {
    E_NOTIMPL
}

unsafe extern "system" fn mft_get_output_stream_attributes(
    _this: *mut c_void,
    _stream_id: u32,
    _out: *mut *mut c_void,
) -> i32 {
    E_NOTIMPL
}

unsafe extern "system" fn mft_delete_input_stream(_this: *mut c_void, _stream_id: u32) -> i32 {
    E_NOTIMPL
}

unsafe extern "system" fn mft_add_input_streams(
    _this: *mut c_void,
    _count: u32,
    _ids: *const u32,
) -> i32 {
    E_NOTIMPL
}

unsafe extern "system" fn mft_get_input_available_type(
    _this: *mut c_void,
    stream_id: u32,
    index: u32,
    out: *mut *mut c_void,
) -> i32 {
    if stream_id != 0 {
        return MF_E_INVALIDSTREAMNUMBER;
    }
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() };
    let subtype = match index {
        0 => &MF_VIDEO_FORMAT_H264,
        1 => &MF_VIDEO_FORMAT_H264_ES,
        _ => return MF_E_NO_MORE_TYPES,
    };
    let Some(mf) = mfplat() else {
        return E_FAIL;
    };
    let mut raw = null_mut();
    let hr = unsafe { (mf.create_media_type)(&mut raw) };
    if hr < 0 || raw.is_null() {
        return if hr < 0 { hr } else { E_FAIL };
    }
    unsafe {
        attr_set_guid(raw, &MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO);
        attr_set_guid(raw, &MF_MT_SUBTYPE, subtype);
        *out = raw;
    }
    S_OK
}

unsafe extern "system" fn mft_get_output_available_type(
    this: *mut c_void,
    stream_id: u32,
    index: u32,
    out: *mut *mut c_void,
) -> i32 {
    if stream_id != 0 {
        return MF_E_INVALIDSTREAMNUMBER;
    }
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() };
    let Some(subtype) = OUTPUT_SUBTYPES.get(index as usize) else {
        return MF_E_NO_MORE_TYPES;
    };
    let state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    if state.input_type.is_none() {
        return MF_E_TRANSFORM_TYPE_NOT_SET;
    }
    match state.build_output_media_type(subtype) {
        Ok(mt) => {
            unsafe { *out = mt.into_raw() };
            S_OK
        }
        Err(hr) => hr,
    }
}

unsafe extern "system" fn mft_set_input_type(
    this: *mut c_void,
    stream_id: u32,
    media_type: *mut c_void,
    flags: u32,
) -> i32 {
    if stream_id != 0 {
        return MF_E_INVALIDSTREAMNUMBER;
    }
    let mut state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    if media_type.is_null() {
        if flags & MFT_SET_TYPE_TEST_ONLY == 0 {
            state.input_type = None;
            state.reset_decoder();
        }
        return S_OK;
    }
    let major = unsafe { attr_get_guid(media_type, &MF_MT_MAJOR_TYPE) };
    let subtype = unsafe { attr_get_guid(media_type, &MF_MT_SUBTYPE) };
    let valid = major.as_ref().is_some_and(|g| same_guid(g, &MF_MEDIA_TYPE_VIDEO))
        && subtype
            .as_ref()
            .is_some_and(|g| same_guid(g, &MF_VIDEO_FORMAT_H264) || same_guid(g, &MF_VIDEO_FORMAT_H264_ES));
    if !valid {
        return MF_E_INVALIDMEDIATYPE;
    }
    if flags & MFT_SET_TYPE_TEST_ONLY != 0 {
        return S_OK;
    }
    let Some(cloned) = (unsafe { clone_media_type(media_type) }) else {
        return E_FAIL;
    };
    if let Some(size) = unsafe { attr_get_u64(media_type, &MF_MT_FRAME_SIZE) } {
        let w = (size >> 32) as u32;
        let h = size as u32;
        if w > 0 && h > 0 {
            state.width = w;
            state.height = h;
        }
    }
    if let Some(fps) = unsafe { attr_get_u64(media_type, &MF_MT_FRAME_RATE) }
        && fps != 0
    {
        state.frame_rate = fps;
    }
    if let Some(par) = unsafe { attr_get_u64(media_type, &MF_MT_PIXEL_ASPECT_RATIO) }
        && par != 0
    {
        state.aspect_ratio = par;
    }
    if let Some(raw_header) = unsafe { attr_get_blob(media_type, &MF_MT_MPEG_SEQUENCE_HEADER) } {
        let (annex_b, len_size) = parse_sequence_header(&raw_header);
        state.seq_header = annex_b;
        state.nalu_len_size = len_size;
    } else {
        state.seq_header.clear();
        state.nalu_len_size = None;
    }
    state.input_type = Some(cloned);
    state.reset_decoder();
    S_OK
}

unsafe extern "system" fn mft_set_output_type(
    this: *mut c_void,
    stream_id: u32,
    media_type: *mut c_void,
    flags: u32,
) -> i32 {
    if stream_id != 0 {
        return MF_E_INVALIDSTREAMNUMBER;
    }
    let mut state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    if media_type.is_null() {
        if flags & MFT_SET_TYPE_TEST_ONLY == 0 {
            state.output_type = None;
        }
        return S_OK;
    }
    if state.input_type.is_none() {
        return MF_E_TRANSFORM_TYPE_NOT_SET;
    }
    let major = unsafe { attr_get_guid(media_type, &MF_MT_MAJOR_TYPE) };
    let subtype = unsafe { attr_get_guid(media_type, &MF_MT_SUBTYPE) };
    let Some(format) = major
        .as_ref()
        .filter(|g| same_guid(g, &MF_MEDIA_TYPE_VIDEO))
        .and_then(|_| subtype.as_ref().and_then(OutputFormat::from_guid))
    else {
        return MF_E_INVALIDMEDIATYPE;
    };
    if flags & MFT_SET_TYPE_TEST_ONLY != 0 {
        return S_OK;
    }
    let Some(cloned) = (unsafe { clone_media_type(media_type) }) else {
        return E_FAIL;
    };
    if let Some(size) = unsafe { attr_get_u64(media_type, &MF_MT_FRAME_SIZE) } {
        let w = (size >> 32) as u32;
        let h = size as u32;
        if w > 0 && h > 0 {
            state.width = w;
            state.height = h;
        }
    }
    state.output_format = format;
    state.output_type = Some(cloned);
    state.stream_change_pending = false;
    S_OK
}

unsafe extern "system" fn mft_get_input_current_type(
    this: *mut c_void,
    stream_id: u32,
    out: *mut *mut c_void,
) -> i32 {
    if stream_id != 0 {
        return MF_E_INVALIDSTREAMNUMBER;
    }
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() };
    let state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(mt) = state.input_type.as_ref() else {
        return MF_E_TRANSFORM_TYPE_NOT_SET;
    };
    let Some(cloned) = (unsafe { clone_media_type(mt.as_ptr()) }) else {
        return E_FAIL;
    };
    unsafe { *out = cloned.into_raw() };
    S_OK
}

unsafe extern "system" fn mft_get_output_current_type(
    this: *mut c_void,
    stream_id: u32,
    out: *mut *mut c_void,
) -> i32 {
    if stream_id != 0 {
        return MF_E_INVALIDSTREAMNUMBER;
    }
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = null_mut() };
    let state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(mt) = state.output_type.as_ref() else {
        return MF_E_TRANSFORM_TYPE_NOT_SET;
    };
    let Some(cloned) = (unsafe { clone_media_type(mt.as_ptr()) }) else {
        return E_FAIL;
    };
    unsafe { *out = cloned.into_raw() };
    S_OK
}

unsafe extern "system" fn mft_get_input_status(
    this: *mut c_void,
    stream_id: u32,
    flags: *mut u32,
) -> i32 {
    if stream_id != 0 {
        return MF_E_INVALIDSTREAMNUMBER;
    }
    if flags.is_null() {
        return E_POINTER;
    }
    let state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    if state.input_type.is_none() || state.output_type.is_none() {
        return MF_E_TRANSFORM_TYPE_NOT_SET;
    }
    unsafe { *flags = MFT_INPUT_STATUS_ACCEPT_DATA };
    S_OK
}

unsafe extern "system" fn mft_get_output_status(this: *mut c_void, flags: *mut u32) -> i32 {
    if flags.is_null() {
        return E_POINTER;
    }
    let state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    if state.input_type.is_none() || state.output_type.is_none() {
        return MF_E_TRANSFORM_TYPE_NOT_SET;
    }
    unsafe {
        *flags = if state.queue.is_empty() {
            0
        } else {
            MFT_OUTPUT_STATUS_SAMPLE_READY
        };
    }
    S_OK
}

unsafe extern "system" fn mft_set_output_bounds(
    _this: *mut c_void,
    _lower: i64,
    _upper: i64,
) -> i32 {
    E_NOTIMPL
}

unsafe extern "system" fn mft_process_event(
    _this: *mut c_void,
    _stream_id: u32,
    _event: *mut c_void,
) -> i32 {
    E_NOTIMPL
}

unsafe extern "system" fn mft_process_message(
    this: *mut c_void,
    message: u32,
    _param: usize,
) -> i32 {
    let mut state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    match message {
        MFT_MESSAGE_COMMAND_FLUSH | MFT_MESSAGE_COMMAND_DROP_SAMPLES => {
            state.reset_decoder();
            S_OK
        }
        MFT_MESSAGE_COMMAND_DRAIN => {
            state.drain();
            S_OK
        }
        MFT_MESSAGE_SET_D3D_MANAGER => E_NOTIMPL,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING
        | MFT_MESSAGE_NOTIFY_END_STREAMING
        | MFT_MESSAGE_NOTIFY_END_OF_STREAM
        | MFT_MESSAGE_NOTIFY_START_OF_STREAM => S_OK,
        _ => S_OK,
    }
}

unsafe extern "system" fn mft_process_input(
    this: *mut c_void,
    stream_id: u32,
    sample: *mut c_void,
    _flags: u32,
) -> i32 {
    if stream_id != 0 {
        return MF_E_INVALIDSTREAMNUMBER;
    }
    if sample.is_null() {
        return E_POINTER;
    }
    let Some(bytes) = (unsafe { sample_read_bytes(sample) }) else {
        return E_INVALIDARG;
    };
    let time = unsafe { sample_get_time(sample) }.unwrap_or(0);
    let duration = unsafe { sample_get_duration(sample) }.unwrap_or(0);

    let mut state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    if state.input_type.is_none() || state.output_type.is_none() {
        return MF_E_TRANSFORM_TYPE_NOT_SET;
    }
    if bytes.is_empty() {
        return S_OK;
    }
    let mut annex_b = to_annex_b(&bytes, state.nalu_len_size);
    if !state.seq_header_sent && !state.seq_header.is_empty() {
        let mut combined = Vec::with_capacity(state.seq_header.len() + annex_b.len());
        combined.extend_from_slice(&state.seq_header);
        combined.extend_from_slice(&annex_b);
        annex_b = combined;
        state.seq_header_sent = true;
    }
    state.pending_times.push(Reverse((time, duration)));
    let decoder = match state.ensure_decoder() {
        Ok(decoder) => decoder,
        Err(hr) => return hr,
    };
    let decoded = decoder
        .decode_with_options(&annex_b, DecodeOptions::new().flush_after_decode(Flush::NoFlush))
        .ok()
        .flatten()
        .map(|yuv| {
            let (w, h) = yuv.dimensions();
            let strides = yuv.strides();
            (w, h, strides, yuv.y().to_vec(), yuv.u().to_vec(), yuv.v().to_vec())
        });
    if let Some((w, h, strides, y, u, v)) = decoded {
        state.push_yuv(w, h, strides, &y, &u, &v);
    }
    S_OK
}

unsafe extern "system" fn mft_process_output(
    this: *mut c_void,
    _flags: u32,
    count: u32,
    outputs: *mut MftOutputDataBuffer,
    status: *mut u32,
) -> i32 {
    if count != 1 || outputs.is_null() {
        return E_INVALIDARG;
    }
    if !status.is_null() {
        unsafe { *status = 0 };
    }
    let mut state = unsafe { mft_from(this) }.state.lock().unwrap_or_else(PoisonError::into_inner);
    if state.input_type.is_none() || state.output_type.is_none() {
        return MF_E_TRANSFORM_TYPE_NOT_SET;
    }
    if state.stream_change_pending {
        state.stream_change_pending = false;
        return MF_E_TRANSFORM_STREAM_CHANGE;
    }
    let Some(frame) = state.queue.pop_front() else {
        return MF_E_TRANSFORM_NEED_MORE_INPUT;
    };
    let packed = frame.pack(state.output_format);
    let output = unsafe { &mut *outputs };
    output.dw_status = 0;
    output.p_events = null_mut();
    if output.p_sample.is_null() {
        match unsafe { allocate_sample_with_bytes(&packed) } {
            Ok(sample) => {
                unsafe {
                    sample_set_time(sample.as_ptr(), frame.time);
                    sample_set_duration(sample.as_ptr(), frame.duration);
                }
                output.p_sample = sample.into_raw();
            }
            Err(hr) => {
                state.queue.push_front(frame);
                return hr;
            }
        }
    } else {
        let hr = unsafe { sample_write_bytes(output.p_sample, &packed) };
        if hr < 0 {
            state.queue.push_front(frame);
            return hr;
        }
        unsafe {
            sample_set_time(output.p_sample, frame.time);
            sample_set_duration(output.p_sample, frame.duration);
        }
    }
    S_OK
}

#[repr(C)]
struct H264ClassFactory {
    vtbl: *const Vtbl<5>,
    refs: AtomicU32,
}

static FACTORY_VTBL: Vtbl<5> = Vtbl([
    factory_query_interface as *const c_void,
    factory_add_ref as *const c_void,
    factory_release as *const c_void,
    factory_create_instance as *const c_void,
    factory_lock_server as *const c_void,
]);

/// Returns an `IClassFactory` creating our synchronous OpenH264 `IMFTransform`.
pub(super) fn create_class_factory(riid: *const GUID, ppv: *mut *mut c_void) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { &*riid };
    if !same_guid(iid, &IID_IUNKNOWN) && !same_guid(iid, &IID_ICLASS_FACTORY) {
        return E_NOINTERFACE;
    }
    let obj = Box::into_raw(Box::new(H264ClassFactory {
        vtbl: &FACTORY_VTBL,
        refs: AtomicU32::new(1),
    }));
    unsafe { *ppv = obj.cast() };
    S_OK
}

unsafe extern "system" fn factory_query_interface(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = null_mut() };
    if riid.is_null() {
        return E_POINTER;
    }
    let iid = unsafe { &*riid };
    if same_guid(iid, &IID_IUNKNOWN) || same_guid(iid, &IID_ICLASS_FACTORY) {
        unsafe { factory_add_ref(this) };
        unsafe { *ppv = this };
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn factory_add_ref(this: *mut c_void) -> u32 {
    unsafe { &*this.cast::<H264ClassFactory>() }
        .refs
        .fetch_add(1, Ordering::Relaxed)
        + 1
}

unsafe extern "system" fn factory_release(this: *mut c_void) -> u32 {
    let remaining = unsafe { &*this.cast::<H264ClassFactory>() }
        .refs
        .fetch_sub(1, Ordering::Release)
        - 1;
    if remaining == 0 {
        std::sync::atomic::fence(Ordering::Acquire);
        unsafe { drop(Box::from_raw(this.cast::<H264ClassFactory>())) };
    }
    remaining
}

unsafe extern "system" fn factory_create_instance(
    _this: *mut c_void,
    outer: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    if !outer.is_null() {
        return CLASS_E_NOAGGREGATION;
    }
    create_mft(riid, ppv)
}

unsafe extern "system" fn factory_lock_server(_this: *mut c_void, _lock: i32) -> i32 {
    S_FALSE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_avcc_sequence_header_and_sample_to_annex_b() {
        let avcc = [
            0x01, 0x64, 0x00, 0x0C, 0xFF, // version, High@1.2, 4-byte lengths
            0xE1, 0x00, 0x03, 0x67, 0x64, 0x00, // 1 SPS
            0x01, 0x00, 0x02, 0x68, 0xCE, // 1 PPS
        ];
        let (header, len_size) = parse_sequence_header(&avcc);
        assert_eq!(len_size, Some(4));
        assert_eq!(
            header,
            [0, 0, 0, 1, 0x67, 0x64, 0x00, 0, 0, 0, 1, 0x68, 0xCE]
        );
        let sample = [0, 0, 0, 3, 0x65, 0x88, 0x84];
        assert_eq!(to_annex_b(&sample, len_size), [0, 0, 0, 1, 0x65, 0x88, 0x84]);
    }

    #[test]
    fn decodes_h264_stream_through_mft_vtable() {
        use openh264::{encoder::Encoder, formats::RgbSliceU8};
        let (width, height) = (64usize, 64usize);
        let mut rgb = vec![0u8; width * height * 3];
        for y in 0..height {
            for x in 0..width {
                let idx = (y * width + x) * 3;
                rgb[idx] = (x * 4) as u8;
                rgb[idx + 1] = (y * 4) as u8;
                rgb[idx + 2] = 180;
            }
        }
        let mut encoder = Encoder::new().expect("openh264 encoder");
        let yuv = openh264::formats::YUVBuffer::from_rgb_source(RgbSliceU8::new(&rgb, (width, height)));
        let bitstream = encoder.encode(&yuv).expect("encode frame");
        let h264 = bitstream.to_vec();
        assert!(!h264.is_empty());
        unsafe {
            let mut mft_raw = null_mut();
            assert_eq!(create_mft(&IID_IMF_TRANSFORM, &mut mft_raw), S_OK);
            let mft = ComPtr(mft_raw);
            let mf = mfplat().expect("mfplat.dll");

            let mut in_mt_raw = null_mut();
            assert_eq!((mf.create_media_type)(&mut in_mt_raw), S_OK);
            let in_mt = ComPtr(in_mt_raw);
            attr_set_guid(in_mt.as_ptr(), &MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO);
            attr_set_guid(in_mt.as_ptr(), &MF_MT_SUBTYPE, &MF_VIDEO_FORMAT_H264);
            attr_set_u64(
                in_mt.as_ptr(),
                &MF_MT_FRAME_SIZE,
                ((width as u64) << 32) | height as u64,
            );
            assert_eq!(mft_set_input_type(mft.as_ptr(), 0, in_mt.as_ptr(), 0), S_OK);

            let mut out_mt_raw = null_mut();
            assert_eq!(mft_get_output_available_type(mft.as_ptr(), 0, 0, &mut out_mt_raw), S_OK);
            let out_mt = ComPtr(out_mt_raw);
            assert_eq!(mft_set_output_type(mft.as_ptr(), 0, out_mt.as_ptr(), 0), S_OK);

            let sample = allocate_sample_with_bytes(&h264).expect("sample");
            sample_set_time(sample.as_ptr(), 123_456);
            sample_set_duration(sample.as_ptr(), 333_333);
            assert_eq!(mft_process_input(mft.as_ptr(), 0, sample.as_ptr(), 0), S_OK);
            assert_eq!(mft_process_message(mft.as_ptr(), MFT_MESSAGE_COMMAND_DRAIN, 0), S_OK);

            let mut out = MftOutputDataBuffer {
                dw_stream_id: 0,
                p_sample: null_mut(),
                dw_status: 0,
                p_events: null_mut(),
            };
            let mut status = 0u32;
            let mut hr = mft_process_output(mft.as_ptr(), 0, 1, &mut out, &mut status);
            if hr == MF_E_TRANSFORM_STREAM_CHANGE {
                let mut new_mt_raw = null_mut();
                assert_eq!(mft_get_output_available_type(mft.as_ptr(), 0, 0, &mut new_mt_raw), S_OK);
                let new_mt = ComPtr(new_mt_raw);
                assert_eq!(mft_set_output_type(mft.as_ptr(), 0, new_mt.as_ptr(), 0), S_OK);
                hr = mft_process_output(mft.as_ptr(), 0, 1, &mut out, &mut status);
            }
            assert_eq!(hr, S_OK);
            let out_sample = ComPtr(out.p_sample);
            assert_eq!(sample_get_time(out_sample.as_ptr()), Some(123_456));
            let nv12 = sample_read_bytes(out_sample.as_ptr()).expect("nv12 bytes");
            assert_eq!(nv12.len(), width * height * 3 / 2);
            // Non-uniform frame must decode to non-zero luma variations.
            assert!(nv12[..width * height].iter().any(|&v| v != nv12[0]));
            assert_eq!(mft_get_output_status(mft.as_ptr(), null_mut()), E_POINTER);
        }
    }
}
