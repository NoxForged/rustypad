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
    /// When the picture last changed for the iPad: a newly captured frame, or a keyframe.
    fresh_at: std::time::Instant,
}

// The session is used from the capture queue (`encode`) and the capture thread (`repeat`);
// VideoToolbox sessions are thread-safe for encode calls.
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
                // Keyframes only when asked for (a new viewer, or the iPad lost a frame and says
                // so). One every 2 s also came on a still screen, where the last frame is sent
                // again: about 1 MB each time, and a soft picture until the next frames sharpen it.
                set_i32(kVTCompressionPropertyKey_MaxKeyFrameInterval, i32::MAX, "MaxKeyFrameInterval")?;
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
        // Times must keep increasing. A frame sent again got its time from the clock, which
        // can be just past the capture time of a frame that was already on its way.
        let pts = match last.as_ref() {
            Some(l) if l.pts.timescale == pts.timescale && pts.value <= l.pts.value => CMTime { value: l.pts.value + 1, ..pts },
            _ => pts,
        };
        let key = self.force_key.swap(false, Ordering::Relaxed);
        let props = if key { self.key_props } else { ptr::null() };
        let st = unsafe {
            VTCompressionSessionEncodeFrame(self.session, image_buffer, pts, CMTime::INVALID, props, ptr::null_mut(), ptr::null_mut())
        };
        unsafe { CFRetain(image_buffer as CFTypeRef) };
        let now = std::time::Instant::now();
        if let Some(old) = last.replace(LastFrame { image: image_buffer, pts, at: now, fresh_at: now }) {
            unsafe { CFRelease(old.image as CFTypeRef) };
        }
        if st != 0 {
            if key {
                self.force_key.store(true, Ordering::Relaxed); // still wanted: the next frame asks again
            }
            return Err(format!("EncodeFrame failed: {st}"));
        }
        Ok(())
    }

    /// How long ago a frame was last encoded (a captured one, or the last one sent again), if any.
    pub fn last_frame_age(&self) -> Option<std::time::Duration> {
        self.last.lock().unwrap().as_ref().map(|l| l.at.elapsed())
    }

    /// How long since the picture last changed for the iPad (a newly captured frame, or a
    /// keyframe): for a while after that, sending the frame again still sharpens it.
    pub fn fresh_age(&self) -> Option<std::time::Duration> {
        self.last.lock().unwrap().as_ref().map(|l| l.fresh_at.elapsed())
    }

    /// A keyframe was asked for and has not gone out yet.
    pub fn keyframe_wanted(&self) -> bool {
        self.force_key.load(Ordering::Relaxed)
    }

    /// Encode the last captured image again (still screen: nothing new is coming). A keyframe
    /// when `key` is set or one was asked for; otherwise an ordinary frame, which sharpens the
    /// picture the iPad already has. Returns false if there is no frame yet.
    pub fn repeat(&self, key: bool) -> Result<bool, String> {
        let mut last = self.last.lock().unwrap();
        let Some(l) = last.as_mut() else { return Ok(false) };
        // Presentation times must keep increasing: the old time plus the time since.
        let ts = l.pts.timescale.max(1) as f64;
        let step = ((l.at.elapsed().as_secs_f64() * ts) as i64).max(1);
        let pts = CMTime { value: l.pts.value + step, ..l.pts };
        let key = self.force_key.swap(false, Ordering::Relaxed) || key;
        let props = if key { self.key_props } else { ptr::null() };
        let st = unsafe {
            VTCompressionSessionEncodeFrame(self.session, l.image, pts, CMTime::INVALID, props, ptr::null_mut(), ptr::null_mut())
        };
        // Also on failure, so the caller tries again at its own pace and not on every pass.
        l.at = std::time::Instant::now();
        if st != 0 {
            if key {
                self.force_key.store(true, Ordering::Relaxed); // still wanted: the next frame asks again
            }
            return Err(format!("EncodeFrame (repeat) failed: {st}"));
        }
        l.pts = pts;
        if key {
            l.fresh_at = l.at;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        fn CVPixelBufferCreate(allocator: *const c_void, width: usize, height: usize, format: u32, attrs: CFDictionaryRef, out: *mut *mut c_void) -> i32;
        fn CVPixelBufferLockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
        fn CVPixelBufferUnlockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
        fn CVPixelBufferGetBaseAddress(pb: *mut c_void) -> *mut u8;
        fn CVPixelBufferGetBytesPerRow(pb: *mut c_void) -> usize;
        static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
    }

    // The iPad mini's screen at the default quality step.
    const W: usize = 1488;
    const H: usize = 2200;
    const FPS: i32 = 60;
    const BITRATE: i32 = 10_000_000;

    /// A page of small dark marks on white, like text: too much detail for one small frame.
    fn text_like_image() -> *mut c_void {
        unsafe {
            let empty = cf_dict(&[], &[]);
            let attrs = cf_dict(&[kCVPixelBufferIOSurfacePropertiesKey], &[empty]);
            let mut pb: *mut c_void = ptr::null_mut();
            assert_eq!(CVPixelBufferCreate(ptr::null(), W, H, u32::from_be_bytes(*b"BGRA"), attrs, &mut pb), 0);
            CFRelease(attrs);
            CFRelease(empty);
            CVPixelBufferLockBaseAddress(pb, 0);
            let (base, stride) = (CVPixelBufferGetBaseAddress(pb), CVPixelBufferGetBytesPerRow(pb));
            for y in 0..H {
                let row = std::slice::from_raw_parts_mut(base.add(y * stride), W * 4);
                for x in 0..W {
                    // One mark per 3x2 cell, on in about a third of the cells, in lines with gaps.
                    let cell = (x / 3) as u32 * 2_654_435_761 ^ (y / 2) as u32 * 40_503;
                    let dark = (y / 9) % 2 == 0 && cell.wrapping_mul(2_246_822_519) >> 24 < 85;
                    let v = if dark { 30 } else { 245 };
                    row[x * 4..x * 4 + 4].copy_from_slice(&[v, v, v, 255]);
                }
            }
            CVPixelBufferUnlockBaseAddress(pb, 0);
            pb
        }
    }

    fn next(rx: &mpsc::Receiver<EncodedFrame>) -> EncodedFrame {
        rx.recv_timeout(Duration::from_secs(3)).expect("the encoder sent no frame")
    }

    /// None where this machine has no H.264 encoder to give (some CI runners): the test passes unrun.
    fn started() -> Option<(Encoder, mpsc::Receiver<EncodedFrame>)> {
        let (tx, rx) = mpsc::channel();
        let enc = match Encoder::new(W as i32, H as i32, FPS, BITRATE, tx) {
            Ok(enc) => enc,
            Err(e) => {
                eprintln!("skipped: no encoder here ({e})");
                return None;
            }
        };
        let image = text_like_image();
        enc.encode(image, CMTime { value: 0, timescale: 1000, flags: 1, epoch: 0 }).expect("encode");
        unsafe { CFRelease(image as CFTypeRef) };
        Some((enc, rx))
    }

    #[test]
    fn repeat_is_an_ordinary_frame_unless_a_keyframe_is_wanted() {
        let Some((enc, rx)) = started() else { return };
        assert!(next(&rx).keyframe, "the first frame is a keyframe");
        std::thread::sleep(Duration::from_millis(20));
        assert!(enc.repeat(false).unwrap());
        assert!(!next(&rx).keyframe, "a plain repeat must not be a keyframe");
        // A keyframe asked for (PLI) just before a plain repeat is not lost.
        enc.request_keyframe();
        std::thread::sleep(Duration::from_millis(20));
        assert!(enc.repeat(false).unwrap());
        assert!(next(&rx).keyframe, "a wanted keyframe rides on the next repeat");
        std::thread::sleep(Duration::from_millis(20));
        assert!(enc.repeat(true).unwrap());
        assert!(next(&rx).keyframe);
        // A captured frame whose time is not after the last repeat's is still encoded.
        let image = text_like_image();
        enc.encode(image, CMTime { value: 0, timescale: 1000, flags: 1, epoch: 0 }).unwrap();
        unsafe { CFRelease(image as CFTypeRef) };
        assert!(!next(&rx).keyframe);
    }

    #[test]
    fn a_failed_submit_keeps_the_keyframe_request() {
        let Some((enc, rx)) = started() else { return };
        next(&rx);
        // An invalidated session refuses every frame.
        unsafe { VTCompressionSessionInvalidate(enc.session) };
        assert!(enc.repeat(false).is_err());
        assert!(!enc.keyframe_wanted(), "a plain repeat that failed asks for nothing");
        assert!(enc.repeat(true).is_err());
        assert!(enc.keyframe_wanted(), "the keyframe that failed is still wanted");
        let image = text_like_image();
        assert!(enc.encode(image, CMTime { value: 9000, timescale: 1000, flags: 1, epoch: 0 }).is_err());
        unsafe { CFRelease(image as CFTypeRef) };
        assert!(enc.keyframe_wanted(), "also after a captured frame failed");
    }

    #[test]
    fn a_still_screen_gets_no_keyframes_of_its_own() {
        let Some((enc, rx)) = started() else { return };
        next(&rx);
        // More repeats than the old limit of one keyframe every 2 s of frames (120).
        for i in 1..=150 {
            std::thread::sleep(Duration::from_millis(5));
            enc.repeat(false).unwrap();
            assert!(!next(&rx).keyframe, "repeat {i} came out as a keyframe");
        }
    }

    /// Measurement, not a check: how many bytes each repeat of a still picture carries.
    /// Run: cargo test --release still_screen_sizes -- --ignored --nocapture
    #[test]
    #[ignore]
    fn still_screen_sizes() {
        let Some((enc, rx)) = started() else { return };
        let mut line = format!("keyframe {} B;", next(&rx).data.len());
        for (gap_ms, count) in [(100u64, 15), (1000, 6)] {
            line += &format!(" every {gap_ms} ms:");
            for _ in 0..count {
                std::thread::sleep(Duration::from_millis(gap_ms));
                enc.repeat(false).unwrap();
                let f = next(&rx);
                line += &format!(" {}{}", f.data.len(), if f.keyframe { "K" } else { "" });
            }
        }
        // A keyframe on a still screen (PLI), then repeats once a second only.
        enc.repeat(true).unwrap();
        line += &format!("\nkeyframe {} B; every 1000 ms:", next(&rx).data.len());
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(1000));
            enc.repeat(false).unwrap();
            line += &format!(" {}", next(&rx).data.len());
        }
        println!("{line}");
    }

    /// Measurement: does the encoder add its own keyframe during a long still stretch, and
    /// how long do the repeats after it stay big?
    /// Run: cargo test --release still_screen_own_keyframes -- --ignored --nocapture
    #[test]
    #[ignore]
    fn still_screen_own_keyframes() {
        let Some((enc, rx)) = started() else { return };
        next(&rx);
        let mut line = String::new();
        for i in 1..=300 {
            std::thread::sleep(Duration::from_millis(40));
            enc.repeat(false).unwrap();
            let f = next(&rx);
            if f.keyframe || f.data.len() >= 2000 {
                line += &format!(" #{i}:{}{}", f.data.len(), if f.keyframe { "K" } else { "" });
            }
        }
        println!("repeats that were keyframes (K) or 2 kB and more:{line}");
    }
}
