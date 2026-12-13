// Tap to Click (removed; never runs: forced off at launch). Would turn touches on the iPad into
// mouse events on the shared screen.
//
// Posting mouse events needs Accessibility permission (the same grant the strong
// Dock guard uses). Coordinates arrive normalized (0..1) over the shared display and
// are clamped to it, so a viewer can only click inside the screen it is shown.

#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ApplicationServices/ApplicationServices.h>
#include <math.h>
#include <pthread.h>

enum { PH_DOWN = 0, PH_MOVE = 1, PH_UP = 2, PH_CANCEL = 3 };

static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;
static int g_down = 0;
static int g_clicks = 1;
static CGPoint g_last_up;
static CFAbsoluteTime g_last_up_at = 0;
static CGPoint g_pos;

static void post(CGEventType type, CGPoint p) {
    CGEventRef e = CGEventCreateMouseEvent(NULL, type, p, kCGMouseButtonLeft);
    if (!e) return;
    CGEventSetIntegerValueField(e, kCGMouseEventClickState, g_clicks);
    CGEventPost(kCGHIDEventTap, e);
    CFRelease(e);
}

// phase: 0 down, 1 move, 2 up, 3 cancel (release a held button, e.g. the iPad left mid-drag).
void rp_input_pointer(uint32_t did, int phase, double x, double y) {
    pthread_mutex_lock(&g_lock);
    if (phase == PH_CANCEL) {
        if (g_down) post(kCGEventLeftMouseUp, g_pos);
        g_down = 0;
        pthread_mutex_unlock(&g_lock);
        return;
    }
    CGRect b = CGDisplayBounds(did);
    if (did == 0 || CGRectIsEmpty(b) || !isfinite(x) || !isfinite(y)) {
        pthread_mutex_unlock(&g_lock);
        return;
    }
    x = fmin(fmax(x, 0), 1);
    y = fmin(fmax(y, 0), 1);
    CGPoint p = CGPointMake(b.origin.x + x * (b.size.width - 1), b.origin.y + y * (b.size.height - 1));
    g_pos = p;
    switch (phase) {
        case PH_DOWN: {
            if (g_down) post(kCGEventLeftMouseUp, p);
            CFAbsoluteTime now = CFAbsoluteTimeGetCurrent();
            BOOL again = now - g_last_up_at < 0.4 && hypot(p.x - g_last_up.x, p.y - g_last_up.y) < 12;
            g_clicks = again ? (g_clicks % 3) + 1 : 1; // double and triple taps
            post(kCGEventMouseMoved, p);
            post(kCGEventLeftMouseDown, p);
            g_down = 1;
            break;
        }
        case PH_MOVE:
            post(g_down ? kCGEventLeftMouseDragged : kCGEventMouseMoved, p);
            break;
        case PH_UP:
            if (g_down) {
                post(kCGEventLeftMouseUp, p);
                g_down = 0;
                g_last_up = p;
                g_last_up_at = CFAbsoluteTimeGetCurrent();
            }
            break;
    }
    pthread_mutex_unlock(&g_lock);
}

// 1 if RustyPad may post input events. prompt=1 asks macOS to show the
// Accessibility prompt when it may not.
int rp_input_trusted(int prompt) {
    if (prompt) {
        NSDictionary *opts = @{ (__bridge NSString *)kAXTrustedCheckOptionPrompt : @YES };
        return AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)opts) ? 1 : 0;
    }
    return AXIsProcessTrusted() ? 1 : 0;
}
