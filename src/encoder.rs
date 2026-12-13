//! Hardware H.264 encoder on Apple VideoToolbox, called through a small
//! hand-written FFI layer. Input: CVPixelBuffer frames. Output: Annex-B
//! access units (start-code prefixed NALs, SPS/PPS before every keyframe).

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFArrayRef = *const c_void;
type CFNumberRef = *const c_void;
type CFBooleanRef = *const c_void;
type VTCompressionSessionRef = *mut c_void;
type CMSampleBufferRef = *mut c_void;
type CMBlockBufferRef = *mut c_void;
type CMFormatDescriptionRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CMTime {
    pub value: i64,
    pub timescale: i32,
    pub flags: u32,
    pub epoch: i64,
}

impl CMTime {
    pub const INVALID: CMTime = CMTime { value: 0, timescale: 0, flags: 0, epoch: 0 };
}

const K_CMVIDEO_CODEC_TYPE_H264: u32 = u32::from_be_bytes(*b"avc1");
const K_CFNUMBER_SINT32_TYPE: isize = 3;

type OutputCallback = extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CMSampleBufferRef);

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTCompressionSessionCreate(
        allocator: *const c_void,
        width: i32,
        height: i32,
        codec_type: u32,
        encoder_specification: CFDictionaryRef,
        source_image_buffer_attributes: CFDictionaryRef,
        compressed_data_allocator: *const c_void,
        output_callback: Option<OutputCallback>,
        output_callback_ref_con: *mut c_void,
        compression_session_out: *mut VTCompressionSessionRef,
    ) -> OSStatus;
    fn VTSessionSetProperty(session: *mut c_void, key: CFStringRef, value: CFTypeRef) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(session: VTCompressionSessionRef) -> OSStatus;
    fn VTCompressionSessionEncodeFrame(
        session: VTCompressionSessionRef,
        image_buffer: *mut c_void,
        presentation_time_stamp: CMTime,
        duration: CMTime,
        frame_properties: CFDictionaryRef,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OSStatus;
    fn VTCompressionSessionInvalidate(session: VTCompressionSessionRef);
    fn VTCompressionSessionCompleteFrames(session: VTCompressionSessionRef, complete_until: CMTime) -> OSStatus;

    static kVTCompressionPropertyKey_RealTime: CFStringRef;
    static kVTCompressionPropertyKey_ProfileLevel: CFStringRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFStringRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFStringRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFStringRef;
    static kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel: CFStringRef;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: CFStringRef;
    static kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: CFStringRef;
    static kVTVideoEncoderSpecification_EnableLowLatencyRateControl: CFStringRef;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetDataBuffer(sbuf: CMSampleBufferRef) -> CMBlockBufferRef;
    fn CMSampleBufferGetFormatDescription(sbuf: CMSampleBufferRef) -> CMFormatDescriptionRef;
    fn CMSampleBufferGetSampleAttachmentsArray(sbuf: CMSampleBufferRef, create: u8) -> CFArrayRef;
    fn CMBlockBufferGetDataLength(buf: CMBlockBufferRef) -> usize;
    fn CMBlockBufferCopyDataBytes(buf: CMBlockBufferRef, offset: usize, len: usize, dest: *mut c_void) -> OSStatus;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        desc: CMFormatDescriptionRef,
        index: usize,
        ptr_out: *mut *const u8,
        size_out: *mut usize,
        count_out: *mut usize,
        nal_header_len_out: *mut i32,
    ) -> OSStatus;
    static kCMSampleAttachmentKey_NotSync: CFStringRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFNumberCreate(allocator: *const c_void, the_type: isize, value_ptr: *const c_void) -> CFNumberRef;
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFArrayGetCount(array: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFArrayRef, idx: isize) -> *const c_void;
    fn CFDictionaryContainsKey(dict: CFDictionaryRef, key: *const c_void) -> u8;
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    static kCFBooleanTrue: CFBooleanRef;
    static kCFBooleanFalse: CFBooleanRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
}

/// One encoded access unit in Annex-B form.
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

struct CallbackState {
    tx: Sender<EncodedFrame>,
}

pub struct Encoder {
    session: VTCompressionSessionRef,
    state: *mut CallbackState,
    force_key: AtomicBool,
    key_props: CFDictionaryRef,
    /// The last captured image (retained) and its time, so a keyframe can be sent on a still
    /// screen, where the capture delivers no new frames. Also serializes encode calls.
    last: std::sync::Mutex<Option<LastFrame>>,
}

struct LastFrame {
    image: *mut c_void,
    pts: CMTime,
    at: std::time::Instant,
}

// The session is used from the capture queue only; VideoToolbox sessions are
// thread-safe for encode calls.
unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}

unsafe fn cf_i32(v: i32) -> CFNumberRef {
    CFNumberCreate(ptr::null(), K_CFNUMBER_SINT32_TYPE, &v as *const i32 as *const c_void)
}

unsafe fn cf_dict(keys: &[*const c_void], values: &[*const c_void]) -> CFDictionaryRef {
    CFDictionaryCreate(
        ptr::null(),
        keys.as_ptr(),
        values.as_ptr(),
        keys.len() as isize,
        &kCFTypeDictionaryKeyCallBacks as *const c_void,
        &kCFTypeDictionaryValueCallBacks as *const c_void,
    )
}

impl Encoder {
    pub fn new(width: i32, height: i32, fps: i32, bitrate: i32, tx: Sender<EncodedFrame>) -> Result<Self, String> {
        unsafe {
            let spec = cf_dict(
                // Low-latency rate control: frames leave the encoder immediately and
                // keyframes stay small, so the stream doesn't stall on bursts.
                &[kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder, kVTVideoEncoderSpecification_EnableLowLatencyRateControl],
                &[kCFBooleanTrue, kCFBooleanTrue],
            );
            let state = Box::into_raw(Box::new(CallbackState { tx }));
            let mut session: VTCompressionSessionRef = ptr::null_mut();
            let st = VTCompressionSessionCreate(
                ptr::null(),
                width,
                height,
                K_CMVIDEO_CODEC_TYPE_H264,
                spec,
                ptr::null(),
                ptr::null(),
                Some(output_callback),
                state as *mut c_void,
                &mut session,
            );
            CFRelease(spec);
            if st != 0 || session.is_null() {
                drop(Box::from_raw(state));
                return Err(format!("VTCompressionSessionCreate failed: {st}"));
            }
            let set = |k: CFStringRef, v: CFTypeRef, name: &str| -> Result<(), String> {
                let s = VTSessionSetProperty(session, k, v);
                if s != 0 { Err(format!("set {name} failed: {s}")) } else { Ok(()) }
            };
            let set_i32 = |k: CFStringRef, v: i32, name: &str| -> Result<(), String> {
                let n = cf_i32(v);
                let r = set(k, n, name);
                CFRelease(n);
                r
            };
            let configured = (|| {
                set(kVTCompressionPropertyKey_RealTime, kCFBooleanTrue, "RealTime")?;
                set(kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse, "AllowFrameReordering")?;
                set(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel, "ProfileLevel")?;
                set_i32(kVTCompressionPropertyKey_MaxKeyFrameInterval, fps * 2, "MaxKeyFrameInterval")?;
                set_i32(kVTCompressionPropertyKey_AverageBitRate, bitrate, "AverageBitRate")?;
                set_i32(kVTCompressionPropertyKey_ExpectedFrameRate, fps, "ExpectedFrameRate")?;
                let st = VTCompressionSessionPrepareToEncodeFrames(session);
                if st != 0 { Err(format!("PrepareToEncodeFrames failed: {st}")) } else { Ok(()) }
            })();
            if let Err(e) = configured {
                // Nothing was encoded yet, so no callback can still be running.
                VTCompressionSessionInvalidate(session);
                CFRelease(session as CFTypeRef);
                drop(Box::from_raw(state));
                return Err(e);
            }
            let key_props = cf_dict(&[kVTEncodeFrameOptionKey_ForceKeyFrame], &[kCFBooleanTrue]);
            Ok(Encoder { session, state, force_key: AtomicBool::new(true), key_props, last: std::sync::Mutex::new(None) })
        }
    }

    /// Ask for a keyframe on the next encoded frame (new viewer, packet loss).
    pub fn request_keyframe(&self) {
        self.force_key.store(true, Ordering::Relaxed);
    }

    /// Encode one CVImageBufferRef (borrowed; VideoToolbox retains it).
    pub fn encode(&self, image_buffer: *mut c_void, pts: CMTime) -> Result<(), String> {
        if image_buffer.is_null() {
            return Ok(());
        }
        let mut last = self.last.lock().unwrap();
        let props = if self.force_key.swap(false, Ordering::Relaxed) { self.key_props } else { ptr::null() };
        let st = unsafe {
            VTCompressionSessionEncodeFrame(self.session, image_buffer, pts, CMTime::INVALID, props, ptr::null_mut(), ptr::null_mut())
        };
        unsafe { CFRetain(image_buffer as CFTypeRef) };
        if let Some(old) = last.replace(LastFrame { image: image_buffer, pts, at: std::time::Instant::now() }) {
            unsafe { CFRelease(old.image as CFTypeRef) };
        }
        if st != 0 { Err(format!("EncodeFrame failed: {st}")) } else { Ok(()) }
    }

    /// How long ago the last frame was captured, if any.
    pub fn last_frame_age(&self) -> Option<std::time::Duration> {
        self.last.lock().unwrap().as_ref().map(|l| l.at.elapsed())
    }

    /// Encode the last captured image again, as a keyframe (still screen: nothing new is
    /// coming). Returns false if there is no frame yet.
    pub fn repeat_as_keyframe(&self) -> Result<bool, String> {
        let mut last = self.last.lock().unwrap();
        let Some(l) = last.as_mut() else { return Ok(false) };
        // Presentation times must keep increasing: the old time plus the time since.
        let ts = l.pts.timescale.max(1) as f64;
        let step = ((l.at.elapsed().as_secs_f64() * ts) as i64).max(1);
        let pts = CMTime { value: l.pts.value + step, ..l.pts };
        self.force_key.store(false, Ordering::Relaxed);
        let st = unsafe {
            VTCompressionSessionEncodeFrame(self.session, l.image, pts, CMTime::INVALID, self.key_props, ptr::null_mut(), ptr::null_mut())
        };
        if st != 0 {
            return Err(format!("EncodeFrame (repeat) failed: {st}"));
        }
        l.pts = pts;
        l.at = std::time::Instant::now();
        Ok(true)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            // Finish frames still inside VideoToolbox, so no output callback runs after the
            // callback state below is freed.
            VTCompressionSessionCompleteFrames(self.session, CMTime::INVALID);
            VTCompressionSessionInvalidate(self.session);
            if let Some(l) = self.last.lock().unwrap().take() {
                CFRelease(l.image as CFTypeRef);
            }
            CFRelease(self.session as CFTypeRef);
            CFRelease(self.key_props);
            drop(Box::from_raw(self.state));
        }
    }
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

extern "C" fn output_callback(
    refcon: *mut c_void,
    _source_frame: *mut c_void,
    status: OSStatus,
    _flags: u32,
    sbuf: CMSampleBufferRef,
) {
    if status != 0 || sbuf.is_null() || refcon.is_null() {
        return;
    }
    let state = unsafe { &*(refcon as *const CallbackState) };
    if let Some(frame) = unsafe { to_annex_b(sbuf) } {
        let _ = state.tx.send(frame);
    }
}

unsafe fn is_keyframe(sbuf: CMSampleBufferRef) -> bool {
    let arr = CMSampleBufferGetSampleAttachmentsArray(sbuf, 0);
    if arr.is_null() || CFArrayGetCount(arr) == 0 {
        return true;
    }
    let dict = CFArrayGetValueAtIndex(arr, 0);
    dict.is_null() || CFDictionaryContainsKey(dict, kCMSampleAttachmentKey_NotSync) == 0
}

unsafe fn to_annex_b(sbuf: CMSampleBufferRef) -> Option<EncodedFrame> {
    let keyframe = is_keyframe(sbuf);
    let mut out = Vec::new();
    let mut nal_len_size: i32 = 4;
    if keyframe {
        let desc = CMSampleBufferGetFormatDescription(sbuf);
        if desc.is_null() {
            return None;
        }
        let mut count = 0usize;
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(desc, 0, ptr::null_mut(), ptr::null_mut(), &mut count, &mut nal_len_size);
        for i in 0..count {
            let mut p: *const u8 = ptr::null();
            let mut size = 0usize;
            if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(desc, i, &mut p, &mut size, ptr::null_mut(), ptr::null_mut()) == 0 && !p.is_null() {
                out.extend_from_slice(&START_CODE);
                out.extend_from_slice(std::slice::from_raw_parts(p, size));
            }
        }
    }
    let block = CMSampleBufferGetDataBuffer(sbuf);
    if block.is_null() {
        return None;
    }
    let len = CMBlockBufferGetDataLength(block);
    let mut avcc = vec![0u8; len];
    if CMBlockBufferCopyDataBytes(block, 0, len, avcc.as_mut_ptr() as *mut c_void) != 0 {
        return None;
    }
    // AVCC: each NAL is prefixed by a big-endian length of nal_len_size bytes.
    let ls = if (1..=4).contains(&nal_len_size) { nal_len_size as usize } else { 4 };
    let mut i = 0usize;
    while i + ls <= avcc.len() {
        let mut n = 0usize;
        for b in &avcc[i..i + ls] {
            n = (n << 8) | *b as usize;
        }
        i += ls;
        if n == 0 || i + n > avcc.len() {
            break;
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(&avcc[i..i + n]);
        i += n;
    }
    Some(EncodedFrame { data: out, keyframe })
}
