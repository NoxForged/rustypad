// Keep the Dock on the Mac's own screen.
//
// macOS moves the Dock to whichever display the pointer pushes against the bottom
// edge of. With Accessibility permission, RustyPad edits pointer events BEFORE the
// Dock sees them: inside the last few points of the iPad screen's bottom edge the
// pointer is held just above the edge and its downward motion is dropped, so the
// push never happens. Without the permission it falls back to watching the pointer
// and moving it back after the fact (weaker: a fast flick can still move the Dock),
// and upgrades itself as soon as the permission is granted.
//
// Screen Edge, the side edge between the iPad screen and the screen beside it. In points
// the iPad screen is usually taller than the Mac's (744x1068 next to 1408x881 on a small
// MacBook), so part of its side edge has no screen beside it and the pointer stops there.
//   No Barrier (default): a short sideways push (8 points) against such a part of the
//     iPad screen's edge moves the pointer onto the screen beside the iPad, at the nearest
//     point. Only off the iPad screen: every other screen edge behaves as macOS makes it.
//   Barrier at Bottom 20%: the same, except that in the bottom 20% of the iPad screen's
//     height the pointer never crosses between it and the screen beside it, either way.
// The pointer watcher runs while the iPad screen exists. Key presses have their own
// watcher, which runs only while Mac-only screenshots need it.

#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ApplicationServices/ApplicationServices.h>
#include <pthread.h>
#include <stdatomic.h>
#include <unistd.h>

static _Atomic uint32_t g_guard_display = 0;
static _Atomic int g_guard_enabled = 0;
// "Screenshots: Mac Screen Only": the strong tap also catches Cmd+Shift+3 while the iPad
// screen exists, and saves the Mac's own screen instead of one file per display.
static _Atomic int g_shots_mac_only = 0;
// Screen Edge: 0 = No Barrier, 1 = Barrier at Bottom 20%.
static _Atomic int g_edge_mode = 0;
void rp_screenshot(int ipad);
static CFMachPortRef g_tap = NULL;     // pointer events (Keep Dock, Screen Edge)
static CFRunLoopSourceRef g_src = NULL;
static CFMachPortRef g_keytap = NULL;  // key presses (Mac-only screenshots); strong only
static CFRunLoopSourceRef g_keysrc = NULL;
static BOOL g_active = NO; // YES = event-editing taps (strong); NO = listen-only pointer tap (weak)
// Guards the taps between the tap thread (which installs or swaps them) and the setters.
static pthread_mutex_t g_tap_lock = PTHREAD_MUTEX_INITIALIZER;
// Where the pointer was after the last pointer event, and how far it has pushed sideways
// against an edge with no screen beside it; tap thread only. Both are forgotten whenever
// g_gen changes (the iPad screen came or went, or Screen Edge changed).
static CGPoint g_last = {NAN, NAN};
static double g_push = 0;
static _Atomic unsigned g_gen = 0;

static const CGFloat kEdge = 3.0;          // points from the bottom edge that count as "pushing"
static const CGFloat kBarrierShare = 0.20; // Barrier at Bottom 20%
static const CGFloat kLand = 4.0;          // landing this far inside the other screen's top or bottom
static const double kPush = 8.0;           // sideways push held against a dead edge before crossing it
static const CGFloat kStep = 600.0;        // a bigger move between two events is a jump, not a step

// The pointer tap runs while the iPad screen exists: Screen Edge always needs it.
static BOOL pointer_wanted(void) { return atomic_load(&g_guard_display) != 0; }
// The key tap runs only while screenshots are Mac-only and the iPad screen exists.
static BOOL keys_wanted(void) { return atomic_load(&g_shots_mac_only) && atomic_load(&g_guard_display) != 0; }

static BOOL on_rect(CGRect r, CGPoint p) {
    return p.x >= CGRectGetMinX(r) && p.x < CGRectGetMaxX(r) && p.y >= CGRectGetMinY(r) && p.y < CGRectGetMaxY(r);
}
static BOOL on_any(const CGRect *s, int n, CGPoint p) {
    for (int i = 0; i < n; i++)
        if (on_rect(s[i], p)) return YES;
    return NO;
}
static CGFloat clampf(CGFloat v, CGFloat lo, CGFloat hi) { return v < lo ? lo : (v > hi ? hi : v); }

// The screen beside the iPad screen (sharing part of its side edge at x; side -1: that
// screen's right edge is at x, +1: its left edge is), nearest to height y. -1 if none.
static int beside(const CGRect *s, int n, CGRect pad, CGFloat x, int side, CGFloat y) {
    int best = -1;
    CGFloat bestd = INFINITY;
    for (int i = 0; i < n; i++) {
        if (CGRectEqualToRect(s[i], pad)) continue;
        CGFloat edge = side < 0 ? CGRectGetMaxX(s[i]) : CGRectGetMinX(s[i]);
        if (fabs(edge - x) > 1) continue;
        if (CGRectGetMaxY(s[i]) <= CGRectGetMinY(pad) || CGRectGetMinY(s[i]) >= CGRectGetMaxY(pad)) continue;
        CGFloat d = y < CGRectGetMinY(s[i]) ? CGRectGetMinY(s[i]) - y
                  : (y >= CGRectGetMaxY(s[i]) ? y - CGRectGetMaxY(s[i]) + 1 : 0);
        if (d < bestd) { bestd = d; best = i; }
    }
    return best;
}

// Screen Edge, as a pure function of the geometry (tested from Rust).
//   mode: 0 No Barrier, 1 Barrier at Bottom 20%.
//   p: where the pointer is going; last: where it was (NaN when unknown); dx: its sideways
//   movement; *push: sideways push held so far against a dead edge (kept by the caller).
//   pad: the iPad screen; s: every screen, the iPad's included (global, top-left origin).
// Only the iPad screen's side edges are touched; every other screen edge behaves as macOS
// makes it. Returns 1 and sets *out when the pointer has to go somewhere else.
int rp_edge_fix(int mode, CGPoint p, CGPoint last, double dx, double *push, CGRect pad,
                const CGRect *s, int n, CGPoint *out) {
    CGFloat L = CGRectGetMinX(pad), R = CGRectGetMaxX(pad);
    CGFloat band = CGRectGetMinY(pad) + CGRectGetHeight(pad) * (1 - kBarrierShare);
    BOOL barrier = mode == 1;

    // Barrier: no step between the iPad screen and a screen beside it may cross the side
    // edge at or below the band, however fast or slanted (the crossing point is what counts).
    if (barrier && isfinite(last.x) && isfinite(last.y) &&
        fabs(p.x - last.x) <= kStep && fabs(p.y - last.y) <= kStep) {
        BOOL was = on_rect(pad, last), now = on_rect(pad, p);
        BOOL side_out = was && !now && (p.x < L || p.x >= R) && on_any(s, n, p);
        BOOL side_in = !was && now && (last.x < L || last.x >= R) && on_any(s, n, last);
        if (side_out || side_in) {
            CGFloat outer = side_out ? p.x : last.x;
            CGFloat ex = outer < L ? L : R;  // the edge line crossed
            CGFloat ycross = p.x == last.x ? p.y : last.y + (p.y - last.y) * (ex - last.x) / (p.x - last.x);
            // Only a step to or from a screen that shares that side edge with the iPad (one
            // reaching below the iPad included); a step out through the iPad's bottom onto a
            // screen below it is not a side crossing.
            CGPoint op = side_out ? p : last;  // the end of the step off the iPad screen
            BOOL shared = NO;
            for (int k = 0; k < n && !shared; k++)
                shared = !CGRectEqualToRect(s[k], pad) && on_rect(s[k], op) &&
                         fabs((outer < L ? CGRectGetMaxX(s[k]) : CGRectGetMinX(s[k])) - ex) <= 1 &&
                         CGRectGetMaxY(s[k]) > CGRectGetMinY(pad) && CGRectGetMinY(s[k]) < CGRectGetMaxY(pad);
            if (ycross >= band && shared) {
                *push = 0;
                // Held one point inside the edge line, so a later step that leaves above the
                // band is measured from there and passes.
                if (side_out) {  // back onto the iPad screen, at the edge
                    out->x = outer < L ? L + 1 : R - 1;
                    out->y = clampf(p.y, band, CGRectGetMaxY(pad) - kEdge - 1);
                } else {         // back onto the screen it came from, at the edge
                    CGFloat x = outer < L ? L - 1 : R;
                    out->x = x;
                    out->y = on_any(s, n, CGPointMake(x, p.y)) ? p.y : last.y;
                }
                return 1;
            }
        }
    }

    // Off the iPad screen through a part of its side edge with no screen beside it (both
    // modes; the barrier keeps its band): after a short deliberate push, onto the screen
    // beside the iPad at the nearest point.
    int dir = 0;  // the dead side edge the pointer is at: -1 left, +1 right
    if (on_rect(pad, p)) {
        if (p.x < L + 1 && !on_any(s, n, CGPointMake(L - 1, p.y))) dir = -1;
        else if (p.x >= R - 1 && !on_any(s, n, CGPointMake(R, p.y))) dir = +1;
    }
    if (dir == 0 || (barrier && p.y >= band) || dx * dir < 0) {  // elsewhere, or moving away
        *push = 0;
        return 0;
    }
    // A push counts only once the pointer was already held at the edge (the move that
    // arrives there is not a push), and only if it is mostly sideways (a slanted slide along
    // the edge reaches the corner). A zero or slanted event keeps what was pushed so far.
    // In the bottom strip (where Keep Dock holds the pointer) the pointer can't go lower, so
    // a slanted push there counts too: that is the corner.
    BOOL held = isfinite(last.x) && isfinite(last.y) && (dir < 0 ? last.x < L + 1 : last.x >= R - 1);
    BOOL corner = p.y >= CGRectGetMaxY(pad) - kEdge - 1;
    if (!held || dx == 0 || (!corner && fabs(p.y - last.y) >= fabs(dx))) return 0;
    *push += dx;
    if (fabs(*push) < kPush) return 0;
    *push = 0;
    int i = beside(s, n, pad, dir < 0 ? L : R, dir, p.y);
    if (i < 0) return 0;
    out->x = dir < 0 ? CGRectGetMaxX(s[i]) - 1 : CGRectGetMinX(s[i]);
    out->y = clampf(p.y, CGRectGetMinY(s[i]) + kLand, CGRectGetMaxY(s[i]) - kLand);
    return 1;
}

// Screen Edge for one pointer event. Cheap unless the pointer is at a side edge of the
// iPad screen or has just crossed one.
static BOOL edge_check(CGEventRef event, CGPoint p, CGRect pad, CGPoint *out) {
    BOOL have_last = isfinite(g_last.x) && isfinite(g_last.y);
    CGFloat L = CGRectGetMinX(pad), R = CGRectGetMaxX(pad);
    BOOL crossed = have_last && on_rect(pad, g_last) != on_rect(pad, p);
    if (!crossed && fabs(p.x - L) > 2 && fabs(p.x - R) > 2) {
        g_push = 0;
        return NO;
    }
    CGDirectDisplayID ids[16];
    uint32_t n = 0;
    if (CGGetActiveDisplayList(16, ids, &n) != kCGErrorSuccess || n == 0) return NO;
    CGRect s[16];
    for (uint32_t i = 0; i < n; i++) s[i] = CGDisplayBounds(ids[i]);
    double dx = CGEventGetDoubleValueField(event, kCGMouseEventDeltaX);
    return rp_edge_fix(atomic_load(&g_edge_mode), p, g_last, dx, &g_push, pad, s, (int)n, out) == 1;
}

// Move the pointer: edit the event itself when the tap is strong, and warp in either case.
static void put_pointer(CGEventRef event, CGPoint to) {
    if (g_active) CGEventSetLocation(event, to);
    CGWarpMouseCursorPosition(to);
    CGAssociateMouseAndMouseCursorPosition(true);
}

static CGEventRef tap_cb(CGEventTapProxy proxy, CGEventType type, CGEventRef event, void *info) {
    (void)proxy; (void)info;
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        pthread_mutex_lock(&g_tap_lock);
        if (g_tap && pointer_wanted()) CGEventTapEnable(g_tap, true);
        if (g_keytap && keys_wanted()) CGEventTapEnable(g_keytap, true);
        pthread_mutex_unlock(&g_tap_lock);
        atomic_fetch_add(&g_gen, 1);  // events were missed: forget the last position
        return event;
    }
    if (type == kCGEventKeyDown) {
        CGEventFlags f = CGEventGetFlags(event);
        CGEventFlags mods = f & (kCGEventFlagMaskCommand | kCGEventFlagMaskShift | kCGEventFlagMaskControl | kCGEventFlagMaskAlternate);
        if (atomic_load(&g_shots_mac_only) && atomic_load(&g_guard_display) != 0 &&
            CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode) == 20 /* the 3 key */ &&
            mods == (kCGEventFlagMaskCommand | kCGEventFlagMaskShift)) {
            if (!CGEventGetIntegerValueField(event, kCGKeyboardEventAutorepeat))
                rp_screenshot(0);
            return NULL; // macOS never sees it, so it doesn't save one file per display
        }
        return event;
    }
    static unsigned seen_gen = 0;
    unsigned gen = atomic_load(&g_gen);
    if (gen != seen_gen) {  // a new iPad screen or a new Screen Edge setting: start fresh
        seen_gen = gen;
        g_last = CGPointMake(NAN, NAN);
        g_push = 0;
    }
    uint32_t did = atomic_load(&g_guard_display);
    if (did == 0) return event;

    CGPoint p = CGEventGetLocation(event); // global, top-left origin
    CGRect b = CGDisplayBounds(did);
    CGPoint to;
    // Events RustyPad posted itself (none since Tap to Click was removed) are not the
    // user pushing the pointer around, so Screen Edge leaves them alone.
    BOOL ours = CGEventGetIntegerValueField(event, kCGEventSourceUnixProcessID) == (int64_t)getpid();
    if (!ours && edge_check(event, p, b, &to)) {
        put_pointer(event, to);
        p = to;
    }
    if (atomic_load(&g_guard_enabled) &&
        p.x >= CGRectGetMinX(b) && p.x < CGRectGetMaxX(b) &&
        p.y >= CGRectGetMaxY(b) - kEdge && p.y < CGRectGetMaxY(b) + 1) {
        CGPoint held = CGPointMake(p.x, CGRectGetMaxY(b) - kEdge - 1);
        // Strong: the Dock never sees the pointer at the edge, nor its downward push.
        if (g_active && CGEventGetIntegerValueField(event, kCGMouseEventDeltaY) > 0)
            CGEventSetIntegerValueField(event, kCGMouseEventDeltaY, 0);
        put_pointer(event, held);
        p = held;
    }
    g_last = p;
    return event;
}

static void drop_tap(CFMachPortRef *tap, CFRunLoopSourceRef *src) {
    if (!*tap) return;
    CGEventTapEnable(*tap, false);
    CFRunLoopRemoveSource(CFRunLoopGetCurrent(), *src, kCFRunLoopCommonModes);
    CFRelease(*src);
    CFMachPortInvalidate(*tap);
    CFRelease(*tap);
    *tap = NULL;
    *src = NULL;
}

static BOOL install_tap(BOOL active) {
    CGEventMask mask = CGEventMaskBit(kCGEventMouseMoved) | CGEventMaskBit(kCGEventLeftMouseDragged) |
                       CGEventMaskBit(kCGEventRightMouseDragged) | CGEventMaskBit(kCGEventOtherMouseDragged);
    CFMachPortRef tap = CGEventTapCreate(kCGSessionEventTap,
                                         active ? kCGHeadInsertEventTap : kCGTailAppendEventTap,
                                         active ? kCGEventTapOptionDefault : kCGEventTapOptionListenOnly,
                                         mask, tap_cb, NULL);
    if (!tap) return NO;
    CGEventTapEnable(tap, false);  // a new tap starts enabled; on only once the settings say so
    // Keys only in a strong tap of their own: only it can swallow Cmd+Shift+3, a listen-only
    // key tap would need Input Monitoring, and it stays off unless screenshots need it.
    CFMachPortRef keytap = active ? CGEventTapCreate(kCGSessionEventTap, kCGHeadInsertEventTap, kCGEventTapOptionDefault,
                                                     CGEventMaskBit(kCGEventKeyDown), tap_cb, NULL)
                                  : NULL;
    if (keytap) CGEventTapEnable(keytap, false);
    if (active && !keytap) {
        CFMachPortInvalidate(tap);
        CFRelease(tap);
        return NO;
    }
    pthread_mutex_lock(&g_tap_lock);
    drop_tap(&g_tap, &g_src);
    drop_tap(&g_keytap, &g_keysrc);
    g_tap = tap;
    g_active = active;
    g_src = CFMachPortCreateRunLoopSource(NULL, g_tap, 0);
    CFRunLoopAddSource(CFRunLoopGetCurrent(), g_src, kCFRunLoopCommonModes);
    // Off while there is no iPad screen: pointer events then don't pass through RustyPad at all.
    CGEventTapEnable(g_tap, pointer_wanted());
    if (keytap) {
        g_keytap = keytap;
        g_keysrc = CFMachPortCreateRunLoopSource(NULL, g_keytap, 0);
        CFRunLoopAddSource(CFRunLoopGetCurrent(), g_keysrc, kCFRunLoopCommonModes);
        // Off unless screenshots are Mac-only: key presses then don't pass through RustyPad.
        CGEventTapEnable(g_keytap, keys_wanted());
    }
    pthread_mutex_unlock(&g_tap_lock);
    fprintf(stderr, "dock guard: %s\n", active ? "strong (Accessibility granted)"
                                               : "weak (grant Accessibility for the strong version)");
    return YES;
}

static void *tap_thread(void *arg) {
    (void)arg;
    if (!install_tap(YES)) {
        // Ask once, and only for a setting that needs it (Keep Dock, Mac-only screenshots):
        // Screen Edge works with the listen-only tap. macOS shows the Accessibility prompt.
        if (atomic_load(&g_guard_enabled) || atomic_load(&g_shots_mac_only)) {
            NSDictionary *opts = @{ (__bridge NSString *)kAXTrustedCheckOptionPrompt : @YES };
            AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)opts);
        }
        if (!install_tap(NO))
            fprintf(stderr, "dock guard: could not watch the pointer yet (event tap refused); retrying\n");
        // Keep trying: upgrade to the strong tap as soon as the permission is granted,
        // and install the weak one if even that was refused so far.
        CFRunLoopTimerRef t = CFRunLoopTimerCreateWithHandler(
            NULL, CFAbsoluteTimeGetCurrent() + 3, 3, 0, 0, ^(CFRunLoopTimerRef timer) {
                if (!g_active && AXIsProcessTrusted() && install_tap(YES)) {
                    CFRunLoopTimerInvalidate(timer);
                    return;
                }
                if (!g_tap) install_tap(NO);
            });
        CFRunLoopAddTimer(CFRunLoopGetCurrent(), t, kCFRunLoopCommonModes);
    }
    CFRunLoopRun();
    return NULL;
}

// Start (once) and point the guard at a display. enabled=0 turns it off.
static pthread_once_t g_once = PTHREAD_ONCE_INIT;
static void start_thread(void) {
    pthread_t t;
    if (pthread_create(&t, NULL, tap_thread, NULL) == 0) pthread_detach(t);
}

// Turn the tap on or off to match the settings; log only real changes. The settings are
// changed and applied under g_tap_lock, so two callers can't leave the tap in the wrong state.
static void apply_tap_locked(void) {
    BOOL want = pointer_wanted();
    if (g_tap) {
        BOOL on = CGEventTapIsEnabled(g_tap);
        CGEventTapEnable(g_tap, want);
        if (on != want)
            fprintf(stderr, "dock guard: %s\n", want ? "watching the pointer again" : "paused (pointer events no longer pass through RustyPad)");
    }
    if (g_keytap) {
        BOOL on = CGEventTapIsEnabled(g_keytap);
        BOOL kw = keys_wanted();
        CGEventTapEnable(g_keytap, kw);
        if (on != kw)
            fprintf(stderr, "screenshots: %s\n", kw ? "catching Cmd+Shift+3" : "key presses no longer pass through RustyPad");
    }
}

void rp_dockguard_set(uint32_t display_id, int enabled) {
    pthread_mutex_lock(&g_tap_lock);
    if (atomic_exchange(&g_guard_display, display_id) != display_id) atomic_fetch_add(&g_gen, 1);
    atomic_store(&g_guard_enabled, enabled);
    apply_tap_locked();
    BOOL want = pointer_wanted() || keys_wanted();
    pthread_mutex_unlock(&g_tap_lock);
    if (want) pthread_once(&g_once, start_thread);
}

// Screenshots: 1 = Mac screen only (Cmd+Shift+3 is caught), 0 = macOS default (one file per display).
void rp_screenshots_mac_only(int on) {
    pthread_mutex_lock(&g_tap_lock);
    atomic_store(&g_shots_mac_only, on);
    apply_tap_locked();
    BOOL want = pointer_wanted() || keys_wanted();
    pthread_mutex_unlock(&g_tap_lock);
    if (want) pthread_once(&g_once, start_thread);
}

// Screen Edge: 0 = No Barrier, 1 = Barrier at Bottom 20%. Read on every pointer event.
void rp_edge_mode(int mode) {
    if (atomic_exchange(&g_edge_mode, mode == 1 ? 1 : 0) != (mode == 1 ? 1 : 0)) atomic_fetch_add(&g_gen, 1);
}

// The iPad screen's display id, 0 when there is none.
uint32_t rp_ipad_display(void) { return atomic_load(&g_guard_display); }

// ── screenshots ──────────────────────────────────────────────────────────────

// Where macOS saves screenshots (Screenshot app → Options), else the Desktop.
static NSString *shot_folder(void) {
    NSString *loc = CFBridgingRelease(CFPreferencesCopyAppValue(CFSTR("location"), CFSTR("com.apple.screencapture")));
    if ([loc isKindOfClass:NSString.class]) {
        loc = loc.stringByExpandingTildeInPath;
        BOOL dir = NO;
        if ([NSFileManager.defaultManager fileExistsAtPath:loc isDirectory:&dir] && dir) return loc;
    }
    return [NSHomeDirectory() stringByAppendingPathComponent:@"Desktop"];
}

// One shot at a time, in order: two quick presses get two files, never one overwritten.
static dispatch_queue_t shot_queue(void) {
    static dispatch_queue_t q;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ q = dispatch_queue_create("rustypad.screenshot", DISPATCH_QUEUE_SERIAL); });
    return q;
}

// ipad = 0: every Mac screen except the iPad's, one file each (what Cmd+Shift+3 saves while
// "Mac Screen Only" is on). ipad = 1: the iPad screen only. Named like macOS's own:
// "Screenshot 2026-12-12 at 6.55.18 PM.png", then " (2)" for each further screen.
static void take_screenshot(int ipad) {
    @autoreleasepool {
        uint32_t did = atomic_load(&g_guard_display);
        CGDirectDisplayID ids[16];
        uint32_t n = 0;
        if (CGGetActiveDisplayList(16, ids, &n) != kCGErrorSuccess) return;
        // screencapture -D counts displays in this same order, from 1.
        NSMutableArray<NSNumber *> *which = [NSMutableArray array];
        for (uint32_t i = 0; i < n; i++)
            if ((ids[i] == did) == (ipad != 0)) [which addObject:@(i + 1)];
        if (which.count == 0 || (ipad && did == 0)) return;

        NSString *type = CFBridgingRelease(CFPreferencesCopyAppValue(CFSTR("type"), CFSTR("com.apple.screencapture")));
        if (![type isKindOfClass:NSString.class] || type.length == 0) type = @"png";
        // Same name as macOS gives: the date, then the time in the user's own style with
        // dots, e.g. "2026-12-12 at 6.55.18 PM".
        NSDate *now = NSDate.date;
        NSDateFormatter *day = [NSDateFormatter new];
        day.dateFormat = @"yyyy-MM-dd";
        NSDateFormatter *tf = [NSDateFormatter new];
        tf.locale = NSLocale.currentLocale;
        [tf setLocalizedDateFormatFromTemplate:@"jjmmss"];
        NSString *time = [[tf stringFromDate:now] stringByReplacingOccurrencesOfString:@":" withString:@"."];
        time = [time stringByReplacingOccurrencesOfString:@"\u202f" withString:@" "];
        NSString *stem = [NSString stringWithFormat:@"Screenshot%@ %@ at %@", ipad ? @" (iPad)" : @"", [day stringFromDate:now], time];
        NSString *folder = shot_folder();

        int saved = 0, k = 1;
        for (NSNumber *index in which) {
            NSString *path;
            do {
                NSString *name = k == 1 ? stem : [NSString stringWithFormat:@"%@ (%d)", stem, k];
                path = [folder stringByAppendingPathComponent:[name stringByAppendingPathExtension:type]];
                k++;
            } while ([NSFileManager.defaultManager fileExistsAtPath:path]);
            NSMutableArray<NSString *> *args = [NSMutableArray arrayWithObjects:@"-D", index.stringValue, @"-t", type, nil];
            if (saved > 0) [args addObject:@"-x"]; // one shutter sound per press
            [args addObject:path];
            NSTask *t = [NSTask new];
            t.executableURL = [NSURL fileURLWithPath:@"/usr/sbin/screencapture"];
            t.arguments = args;
            NSError *err = nil;
            if (![t launchAndReturnError:&err]) {
                fprintf(stderr, "screenshot: could not run screencapture: %s\n", err.localizedDescription.UTF8String);
                return;
            }
            [t waitUntilExit];
            if (t.terminationStatus == 0) saved++;
        }
        fprintf(stderr, "screenshot: %s: %d of %lu saved\n", ipad ? "iPad screen" : "Mac screens only", saved, (unsigned long)which.count);
    }
}

void rp_screenshot(int ipad) {
    dispatch_async(shot_queue(), ^{ take_screenshot(ipad); });
}
