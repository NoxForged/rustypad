// Virtual display for the iPad's screen.
//
// CGVirtualDisplay is an undocumented CoreGraphics class (no public header), so the
// interfaces below declare only the members used. A macOS update can change it.
//
// Display work runs on the main thread, and the main thread must run its run loop
// (rp_main_runloop): macOS only tells a process about a new or changed display
// through the main run loop.

#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#include <unistd.h>
#include <stdatomic.h>

@interface CGVirtualDisplayDescriptor : NSObject
@property(retain, nonatomic) dispatch_queue_t queue;
@property(retain, nonatomic) NSString *name;
@property(nonatomic) unsigned int maxPixelsHigh;
@property(nonatomic) unsigned int maxPixelsWide;
@property(nonatomic) CGSize sizeInMillimeters;
@property(nonatomic) unsigned int serialNum;
@property(nonatomic) unsigned int productID;
@property(nonatomic) unsigned int vendorID;
@property(copy, nonatomic) void (^terminationHandler)(id, id);
@end

@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)refreshRate;
@end

@interface CGVirtualDisplaySettings : NSObject
@property(retain, nonatomic) NSArray *modes;
@property(nonatomic) unsigned int hiDPI;
@end

@interface CGVirtualDisplay : NSObject
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)settings;
@property(readonly, nonatomic) unsigned int displayID;
@end

static CGVirtualDisplay *g_display = nil;
// Set when macOS ends the current display on its own (WindowServer restart, etc.).
// Each display gets a generation: a display RustyPad removed itself is ignored.
static _Atomic uint32_t g_generation = 0;
static _Atomic int g_terminated = 0;
// Largest backing size, so the display can later be resized in place.
static const uint32_t kMaxPixels = 4096;

static void on_main(void (^block)(void)) {
    if ([NSThread isMainThread]) block();
    else dispatch_sync(dispatch_get_main_queue(), block);
}

static uint32_t create_display(uint32_t width, uint32_t height) {
    @autoreleasepool {
        Class descClass = NSClassFromString(@"CGVirtualDisplayDescriptor");
        Class dispClass = NSClassFromString(@"CGVirtualDisplay");
        Class setClass = NSClassFromString(@"CGVirtualDisplaySettings");
        Class modeClass = NSClassFromString(@"CGVirtualDisplayMode");
        if (!descClass || !dispClass || !setClass || !modeClass) return 0;

        g_display = nil;
        CGVirtualDisplayDescriptor *d = [[descClass alloc] init];
        d.queue = dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0);
        d.name = @"RustyPad iPad";
        d.maxPixelsWide = kMaxPixels;
        d.maxPixelsHigh = kMaxPixels;
        // iPad mini-ish physical size; only affects the reported DPI.
        d.sizeInMillimeters = CGSizeMake(width * 0.164, height * 0.164);
        d.vendorID = 0x5250;   // "RP"
        d.productID = 0x0001;
        d.serialNum = 0x0001;
        uint32_t gen = atomic_fetch_add(&g_generation, 1) + 1;
        atomic_store(&g_terminated, 0);
        d.terminationHandler = ^(__unused id a, __unused id b) {
            if (atomic_load(&g_generation) == gen) atomic_store(&g_terminated, 1);
        };

        CGVirtualDisplay *disp = [[dispClass alloc] initWithDescriptor:d];
        if (!disp) return 0;

        CGVirtualDisplaySettings *s = [[setClass alloc] init];
        s.hiDPI = 1;
        s.modes = @[ [[modeClass alloc] initWithWidth:width height:height refreshRate:60] ];
        if (![disp applySettings:s]) return 0;

        g_display = disp;
        return disp.displayID;
    }
}

// macOS may pick the 1:1 (non-Retina) variant. Switch to the HiDPI mode whose point
// size is width x height. Returns 1 once the display is in that mode.
static int set_hidpi(uint32_t did, uint32_t width, uint32_t height) {
    CGDisplayModeRef cur = CGDisplayCopyDisplayMode(did);
    if (cur) {
        int done = CGDisplayModeGetWidth(cur) == width && CGDisplayModeGetHeight(cur) == height &&
                   CGDisplayModeGetPixelWidth(cur) == width * 2 && CGDisplayModeGetPixelHeight(cur) == height * 2;
        CGDisplayModeRelease(cur);
        if (done) return 1;
    }
    NSDictionary *opts = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes : @YES };
    CFArrayRef all = CGDisplayCopyAllDisplayModes(did, (__bridge CFDictionaryRef)opts);
    if (!all) return 0;
    for (CFIndex i = 0; i < CFArrayGetCount(all); i++) {
        CGDisplayModeRef m = (CGDisplayModeRef)CFArrayGetValueAtIndex(all, i);
        if (CGDisplayModeGetWidth(m) == width && CGDisplayModeGetHeight(m) == height &&
            CGDisplayModeGetPixelWidth(m) == width * 2 && CGDisplayModeGetPixelHeight(m) == height * 2) {
            CGDisplayConfigRef cfg;
            if (CGBeginDisplayConfiguration(&cfg) == kCGErrorSuccess) {
                CGConfigureDisplayWithDisplayMode(cfg, did, m, NULL);
                CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession);
            }
            break;
        }
    }
    CFRelease(all);
    return 0; // checked again on the next attempt
}

static uint32_t g_w = 0, g_h = 0;

// A run loop with no sources returns at once (so pumping it would not wait); this
// idle timer keeps the main run loop alive. Installed once, before first use.
static void install_keepalive(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        on_main(^{
            CFRunLoopTimerRef keep = CFRunLoopTimerCreateWithHandler(
                NULL, CFAbsoluteTimeGetCurrent() + 1e9, 1e9, 0, 0, ^(__unused CFRunLoopTimerRef t) {});
            CFRunLoopAddTimer(CFRunLoopGetMain(), keep, kCFRunLoopCommonModes);
        });
    });
}

static BOOL apply_size(uint32_t width, uint32_t height) {
    Class setClass = NSClassFromString(@"CGVirtualDisplaySettings");
    Class modeClass = NSClassFromString(@"CGVirtualDisplayMode");
    CGVirtualDisplaySettings *s = [[setClass alloc] init];
    s.hiDPI = 1;
    s.modes = @[ [[modeClass alloc] initWithWidth:width height:height refreshRate:60] ];
    return [g_display applySettings:s];
}

// Wait (off the main thread, or pumping the run loop on it) until the HiDPI mode
// for width x height is active. Returns 1 on success.
static int wait_hidpi(uint32_t did, uint32_t width, uint32_t height) {
    install_keepalive();
    BOOL main = [NSThread isMainThread];
    for (int attempt = 0; attempt < 50; attempt++) {
        __block int ok = 0;
        on_main(^{ ok = set_hidpi(did, width, height); });
        if (ok) return 1;
        if (main) CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, false);
        else usleep(100 * 1000);
    }
    return 0;
}

// Create the virtual display once, at startup. width/height are in points; the
// backing store is 2x (HiDPI). Returns the CGDirectDisplayID, or 0 on failure.
uint32_t rp_vdisplay_create(uint32_t width, uint32_t height) {
    if (width == 0 || height == 0 || width > kMaxPixels / 2 || height > kMaxPixels / 2) return 0;
    __block uint32_t did = 0;
    on_main(^{ did = create_display(width, height); });
    if (did == 0) return 0;
    g_w = width; g_h = height;
    if (!wait_hidpi(did, width, height))
        fprintf(stderr, "vdisplay: HiDPI mode for %ux%u did not apply\n", width, height);
    return did;
}

// Resize the existing display in place. All or nothing: on any failure the
// previous size is restored and 0 is returned; the display is never destroyed.
uint32_t rp_vdisplay_resize(uint32_t width, uint32_t height) {
    if (width == 0 || height == 0 || width > kMaxPixels / 2 || height > kMaxPixels / 2) return 0;
    __block uint32_t did = 0;
    __block BOOL applied = NO;
    on_main(^{
        if (!g_display) return;
        did = g_display.displayID;
        applied = apply_size(width, height);
    });
    if (did == 0 || !applied) return 0;
    if (wait_hidpi(did, width, height)) {
        g_w = width; g_h = height;
        return did;
    }
    fprintf(stderr, "vdisplay: %ux%u did not apply; restoring %ux%u\n", width, height, g_w, g_h);
    uint32_t ow = g_w, oh = g_h;
    __block BOOL restored = NO;
    on_main(^{ restored = apply_size(ow, oh); });
    if (restored && wait_hidpi(did, ow, oh)) return 0;
    return 0xFFFFFFFFu; // unrecovered: the caller must not trust its cached size
}

// Remove the screen. Releasing the last reference takes it away.
void rp_vdisplay_destroy(void) {
    atomic_fetch_add(&g_generation, 1); // its termination, if reported, is expected
    on_main(^{ g_display = nil; });
    g_w = 0; g_h = 0;
}

// 1 once if macOS ended the current display by itself since the last call.
int rp_vdisplay_take_terminated(void) { return atomic_exchange(&g_terminated, 0); }

// Current mode of a display: size in points and in pixels. Returns 0 on failure.
int rp_display_mode(uint32_t did, uint32_t *w_pt, uint32_t *h_pt, uint32_t *w_px, uint32_t *h_px) {
    __block int ok = 0;
    on_main(^{
        CGDisplayModeRef m = CGDisplayCopyDisplayMode(did);
        if (!m) return;
        *w_pt = (uint32_t)CGDisplayModeGetWidth(m);
        *h_pt = (uint32_t)CGDisplayModeGetHeight(m);
        *w_px = (uint32_t)CGDisplayModeGetPixelWidth(m);
        *h_px = (uint32_t)CGDisplayModeGetPixelHeight(m);
        CGDisplayModeRelease(m);
        ok = 1;
    });
    return ok;
}

// Run the main thread's run loop forever (the server runs on other threads).
void rp_main_runloop(void) {
    install_keepalive();
    for (;;) CFRunLoopRun();
}
