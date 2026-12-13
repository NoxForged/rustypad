// The menu-bar app: status item, settings menu, pairing QR window, login item.
//
// Runs on the main thread ([NSApp run]); the server and capture run on other
// threads. Menu actions call rp_ctl, which only stores values and queues commands,
// so the main thread never waits on the capture thread (that thread dispatch_syncs
// display work onto main).

#import <Cocoa/Cocoa.h>
#import <CoreImage/CoreImage.h>
#import <ServiceManagement/ServiceManagement.h>

extern void rp_ctl(int cmd, int value);
extern int rp_pair_url(char *buf, int cap);
extern int rp_input_trusted(int prompt);
extern void rp_screenshots_mac_only(int on);
extern void rp_edge_mode(int mode);
extern uint32_t rp_ipad_display(void);
extern void rp_screenshot(int ipad);

enum { CTL_SHARING = 1, CTL_ORIENTATION, CTL_QUALITY, CTL_MIRROR, CTL_KEEP_DOCK, CTL_IDLE, CTL_DISCONNECT, CTL_TAP_CLICK, CTL_RESET_KEY };
enum { ST_STOPPED = 0, ST_WAITING, ST_LIVE, ST_SLEEPING, ST_PORT_BUSY };

static NSString *const kSharing = @"sharing";
static NSString *const kOrientation = @"orientation";   // 0 follow iPad, 1 portrait, 2 landscape
static NSString *const kQuality = @"quality";           // 0 smoothest … 4 sharpest
static NSString *const kMirror = @"mirror";
static NSString *const kKeepDock = @"keepDockOnMac";
static NSString *const kIdle = @"idleAction";           // 0 sleep, 1 quit, 2 never stop
static NSString *const kDisconnect = @"onDisconnect";   // 0 remove now, 1 keep 2 minutes
static NSString *const kTapClick = @"tapToClick";
static NSString *const kHideIcon = @"hideMenuBarIcon";
static NSString *const kLoginSetUp = @"loginItemSetUp";
static NSString *const kShots = @"screenshots";         // 0 Mac screen only, 1 Mac and iPad screens
static NSString *const kEdgeMode = @"screenEdge";       // 0 no barrier, 1 barrier at the bottom 20%

// A QR code for `text`, sharp edges, about `side` points wide, on white.
static NSImage *qr_image(NSString *text, CGFloat side) {
    CIFilter *f = [CIFilter filterWithName:@"CIQRCodeGenerator"];
    [f setValue:[text dataUsingEncoding:NSUTF8StringEncoding] forKey:@"inputMessage"];
    [f setValue:@"M" forKey:@"inputCorrectionLevel"];
    CIImage *ci = f.outputImage;
    if (!ci) return nil;
    CGFloat k = MAX(1, floor(side / ci.extent.size.width));
    ci = [[ci imageBySamplingNearest] imageByApplyingTransform:CGAffineTransformMakeScale(k, k)];
    NSCIImageRep *rep = [NSCIImageRep imageRepWithCIImage:ci];
    NSImage *img = [[NSImage alloc] initWithSize:rep.size];
    [img addRepresentation:rep];
    return img;
}

@interface RPApp : NSObject <NSApplicationDelegate, NSMenuDelegate, NSWindowDelegate>
@property(strong) NSStatusItem *item;
@property(strong) NSImage *monoIcon;
@property(strong) NSImage *liveIcon;
@property(strong) NSWindow *pairWindow;
@property int state;
@end

@implementation RPApp

- (NSUserDefaults *)d { return NSUserDefaults.standardUserDefaults; }

- (void)applicationDidFinishLaunching:(NSNotification *)note {
    [self.d registerDefaults:@{
        kSharing : @YES, kOrientation : @0, kQuality : @0, kMirror : @NO, kKeepDock : @YES,
        kIdle : @0, kDisconnect : @0, kTapClick : @NO, kHideIcon : @NO, kLoginSetUp : @NO,
        kShots : @0, kEdgeMode : @0,
    }];

    NSImage *mark = [NSImage imageNamed:@"menubar"];
    if (mark) {
        mark.size = NSMakeSize(26, 18);
        self.liveIcon = mark;
        self.monoIcon = [mark copy];
        self.monoIcon.template = YES;
    }
    self.item = [NSStatusBar.systemStatusBar statusItemWithLength:NSVariableStatusItemLength];
    if (!self.monoIcon) self.item.button.title = @"RP";
    NSMenu *menu = [NSMenu new];
    menu.delegate = self;
    menu.autoenablesItems = NO;
    self.item.menu = menu;
    self.item.visible = ![self.d boolForKey:kHideIcon];
    self.state = ST_STOPPED;
    [self updateIcon];

    // Start at login is on by default: register once, then leave it to the user
    // (this menu or System Settings → General → Login Items).
    if (![self.d boolForKey:kLoginSetUp]) {
        NSError *err = nil;
        if (![SMAppService.mainAppService registerAndReturnError:&err])
            fprintf(stderr, "login item: %s\n", err.localizedDescription.UTF8String);
        [self.d setBool:YES forKey:kLoginSetUp];
    }
    fprintf(stderr, "login item status: %ld\n", (long)SMAppService.mainAppService.status);

    // Push the saved settings, then start sharing (if it was on).
    rp_ctl(CTL_ORIENTATION, (int)[self.d integerForKey:kOrientation]);
    rp_ctl(CTL_QUALITY, (int)[self.d integerForKey:kQuality]);
    rp_ctl(CTL_MIRROR, [self.d boolForKey:kMirror]);
    rp_ctl(CTL_KEEP_DOCK, [self.d boolForKey:kKeepDock]);
    rp_ctl(CTL_IDLE, (int)[self.d integerForKey:kIdle]);
    rp_ctl(CTL_DISCONNECT, (int)[self.d integerForKey:kDisconnect]);
    // Tap on the iPad to Click was removed (it didn't work reliably): always off, and a
    // setting saved by an older version is forgotten.
    rp_ctl(CTL_TAP_CLICK, 0);
    [self.d removeObjectForKey:kTapClick];
    rp_screenshots_mac_only([self.d integerForKey:kShots] == 0);
    rp_edge_mode((int)[self.d integerForKey:kEdgeMode]);
    rp_ctl(CTL_SHARING, [self.d boolForKey:kSharing]);
}

// Opening RustyPad again (Finder, Spotlight, Dock) brings a hidden icon back.
- (BOOL)applicationShouldHandleReopen:(NSApplication *)app hasVisibleWindows:(BOOL)visible {
    [self.d setBool:NO forKey:kHideIcon];
    self.item.visible = YES;
    return NO;
}

- (void)setStateValue:(int)st {
    self.state = st;
    [self updateIcon];
    if (st == ST_LIVE && self.pairWindow.isVisible) [self.pairWindow close];
}

- (void)updateIcon {
    BOOL live = self.state == ST_LIVE;
    if (self.monoIcon) self.item.button.image = live ? self.liveIcon : self.monoIcon;
    self.item.button.toolTip = [@"RustyPad — " stringByAppendingString:[self statusText]];
}

- (NSString *)statusText {
    switch (self.state) {
        case ST_LIVE: return @"iPad connected";
        case ST_WAITING: return @"Waiting for the iPad";
        case ST_SLEEPING: return @"Sleeping — open RustyPad on the iPad to wake";
        case ST_PORT_BUSY: return @"Can't share: port 8765 is used by another app";
        default: return @"Sharing is off";
    }
}

// ── menu ────────────────────────────────────────────────────────────────────

- (NSMenuItem *)add:(NSMenu *)m title:(NSString *)t action:(SEL)a {
    NSMenuItem *i = [[NSMenuItem alloc] initWithTitle:t action:a keyEquivalent:@""];
    i.target = self;
    [m addItem:i];
    return i;
}

- (NSMenuItem *)check:(NSMenu *)m title:(NSString *)t action:(SEL)a on:(BOOL)on {
    NSMenuItem *i = [self add:m title:t action:a];
    i.state = on ? NSControlStateValueOn : NSControlStateValueOff;
    return i;
}

// A submenu of mutually exclusive choices; each item's tag is its value.
- (void)choices:(NSMenu *)m title:(NSString *)t items:(NSArray<NSString *> *)names key:(NSString *)key action:(SEL)a {
    NSMenuItem *parent = [[NSMenuItem alloc] initWithTitle:t action:nil keyEquivalent:@""];
    NSMenu *sub = [NSMenu new];
    sub.autoenablesItems = NO;
    NSInteger cur = [self.d integerForKey:key];
    for (NSUInteger n = 0; n < names.count; n++) {
        NSMenuItem *i = [self check:sub title:names[n] action:a on:(NSInteger)n == cur];
        i.tag = (NSInteger)n;
    }
    parent.submenu = sub;
    [m addItem:parent];
}

- (NSMenuItem *)qualityItem {
    NSView *v = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 260, 58)];
    NSTextField *title = [NSTextField labelWithString:@"Quality"];
    title.frame = NSMakeRect(20, 38, 220, 16);
    title.font = [NSFont menuFontOfSize:0];
    NSSlider *s = [NSSlider sliderWithValue:[self.d integerForKey:kQuality] minValue:0 maxValue:4 target:self action:@selector(setQuality:)];
    s.frame = NSMakeRect(18, 16, 224, 22);
    s.numberOfTickMarks = 5;
    s.allowsTickMarkValuesOnly = YES;
    s.continuous = NO;
    s.toolTip = @"Left: more frames per second. Right: sharper picture, fewer frames.";
    s.accessibilityLabel = @"Quality, smoother to sharper";
    NSTextField *l = [NSTextField labelWithString:@"Smoother"];
    NSTextField *r = [NSTextField labelWithString:@"Sharper"];
    for (NSTextField *f in @[ l, r ]) {
        f.font = [NSFont systemFontOfSize:NSFont.smallSystemFontSize];
        f.textColor = NSColor.secondaryLabelColor;
    }
    l.frame = NSMakeRect(20, 0, 100, 14);
    r.alignment = NSTextAlignmentRight;
    r.frame = NSMakeRect(140, 0, 100, 14);
    for (NSView *sub in @[ title, s, l, r ]) [v addSubview:sub];
    NSMenuItem *i = [[NSMenuItem alloc] initWithTitle:@"Quality" action:nil keyEquivalent:@""];
    i.view = v;
    return i;
}

- (void)menuNeedsUpdate:(NSMenu *)menu {
    [menu removeAllItems];
    NSMenuItem *status = [[NSMenuItem alloc] initWithTitle:[self statusText] action:nil keyEquivalent:@""];
    status.enabled = NO;
    [menu addItem:status];
    BOOL sharing = [self.d boolForKey:kSharing];
    [self add:menu title:(sharing ? @"Stop Sharing" : @"Start Sharing") action:@selector(toggleSharing:)];
    [self add:menu title:@"Pair a New iPad…" action:@selector(pair:)];
    [self add:menu title:@"Reset Pairing Key…" action:@selector(resetKey:)];
    [menu addItem:NSMenuItem.separatorItem];

    [self choices:menu title:@"Orientation" items:@[ @"Follow the iPad", @"Portrait", @"Landscape" ]
              key:kOrientation action:@selector(setOrientation:)];
    [self add:menu title:@"Screen Position…" action:@selector(openDisplays:)];
    [self choices:menu title:@"Screen Edge" items:@[ @"No Barrier", @"Barrier at Bottom 20%" ]
              key:kEdgeMode action:@selector(setEdge:)];
    [menu addItem:[self qualityItem]];
    [self check:menu title:@"Mirror My Mac's Screen" action:@selector(toggleMirror:) on:[self.d boolForKey:kMirror]];
    [self check:menu title:@"Keep Dock on Mac Screen" action:@selector(toggleDock:) on:[self.d boolForKey:kKeepDock]];
    [self choices:menu title:@"Screenshots (⌘⇧3)" items:@[ @"Mac Screen Only", @"Mac and iPad Screens" ]
              key:kShots action:@selector(setShots:)];
    if ([self.d integerForKey:kShots] == 0 && !rp_input_trusted(0)) {
        NSMenuItem *note = [[NSMenuItem alloc] initWithTitle:@"Mac Screen Only needs Accessibility permission" action:nil keyEquivalent:@""];
        note.enabled = NO;
        [menu.itemArray.lastObject.submenu addItem:NSMenuItem.separatorItem];
        [menu.itemArray.lastObject.submenu addItem:note];
    }
    NSMenuItem *ipadShot = [self add:menu title:@"Screenshot iPad Screen" action:@selector(shootIPad:)];
    ipadShot.enabled = rp_ipad_display() != 0;
    [menu addItem:NSMenuItem.separatorItem];

    [self check:menu title:@"Start at Login" action:@selector(toggleLogin:)
             on:SMAppService.mainAppService.status == SMAppServiceStatusEnabled];
    [self choices:menu title:@"After 10 Minutes with No iPad" items:@[ @"Sleep", @"Quit", @"Never Stop" ]
              key:kIdle action:@selector(setIdle:)];
    [self choices:menu title:@"When the iPad Disconnects"
            items:@[ @"Remove the Screen Right Away", @"Keep the Screen for 2 Minutes" ]
              key:kDisconnect action:@selector(setDisconnect:)];
    [self add:menu title:@"Hide Menu-Bar Icon…" action:@selector(hideIcon:)];
    [menu addItem:NSMenuItem.separatorItem];
    NSMenuItem *quit = [[NSMenuItem alloc] initWithTitle:@"Quit RustyPad" action:@selector(terminate:) keyEquivalent:@"q"];
    quit.target = NSApp;
    [menu addItem:quit];
}

// ── actions ─────────────────────────────────────────────────────────────────

- (void)setSharing:(BOOL)on {
    [self.d setBool:on forKey:kSharing];
    rp_ctl(CTL_SHARING, on);
}

- (void)toggleSharing:(id)sender { [self setSharing:![self.d boolForKey:kSharing]]; }

- (void)setOrientation:(NSMenuItem *)i {
    [self.d setInteger:i.tag forKey:kOrientation];
    rp_ctl(CTL_ORIENTATION, (int)i.tag);
}

- (void)setQuality:(NSSlider *)s {
    NSInteger q = lround(s.doubleValue);
    [self.d setInteger:q forKey:kQuality];
    rp_ctl(CTL_QUALITY, (int)q);
}

- (void)toggleMirror:(id)sender {
    BOOL on = ![self.d boolForKey:kMirror];
    [self.d setBool:on forKey:kMirror];
    rp_ctl(CTL_MIRROR, on);
}

- (void)toggleDock:(id)sender {
    BOOL on = ![self.d boolForKey:kKeepDock];
    [self.d setBool:on forKey:kKeepDock];
    rp_ctl(CTL_KEEP_DOCK, on);
    // It works without Accessibility, firmer with it: let macOS ask (once) when turned on.
    if (on) rp_input_trusted(1);
}

- (void)setShots:(NSMenuItem *)i {
    [self.d setInteger:i.tag forKey:kShots];
    rp_screenshots_mac_only(i.tag == 0);
    if (i.tag == 0 && !rp_input_trusted(1)) {
        NSAlert *a = [NSAlert new];
        a.messageText = @"Allow RustyPad to catch ⌘⇧3";
        a.informativeText = @"In System Settings → Privacy & Security → Accessibility, turn on RustyPad. Until then, macOS saves one screenshot file per screen.";
        [a addButtonWithTitle:@"OK"];
        [a runModal];
    }
}

- (void)shootIPad:(id)sender {
    rp_screenshot(1);
}

- (void)setIdle:(NSMenuItem *)i {
    [self.d setInteger:i.tag forKey:kIdle];
    rp_ctl(CTL_IDLE, (int)i.tag);
}

- (void)setDisconnect:(NSMenuItem *)i {
    [self.d setInteger:i.tag forKey:kDisconnect];
    rp_ctl(CTL_DISCONNECT, (int)i.tag);
}

// Screen Edge: where the iPad screen's side edge has no screen beside it, No Barrier moves
// the pointer across anyway; Barrier at Bottom 20% stops it in the bottom fifth.
- (void)setEdge:(NSMenuItem *)i {
    [self.d setInteger:i.tag forKey:kEdgeMode];
    rp_edge_mode((int)i.tag);
}

// Arrangement lives in System Settings → Displays (the Arrange… button).
- (void)openDisplays:(id)sender {
    [NSWorkspace.sharedWorkspace openURL:[NSURL URLWithString:@"x-apple.systempreferences:com.apple.Displays-Settings.extension"]];
}

- (void)toggleLogin:(id)sender {
    SMAppService *svc = SMAppService.mainAppService;
    NSError *err = nil;
    BOOL ok = svc.status == SMAppServiceStatusEnabled ? [svc unregisterAndReturnError:&err] : [svc registerAndReturnError:&err];
    if (!ok) fprintf(stderr, "login item: %s\n", err.localizedDescription.UTF8String);
    if (svc.status == SMAppServiceStatusRequiresApproval) [SMAppService openSystemSettingsLoginItems];
}

// A lost iPad or a leaked link: make a new key. Every paired iPad must scan again.
- (void)resetKey:(id)sender {
    NSAlert *a = [NSAlert new];
    a.messageText = @"Reset the pairing key?";
    a.informativeText = @"Every paired iPad is disconnected and must scan the new QR code (Pair a New iPad). "
                        @"On the iPad, delete the old RustyPad icon and add the new one.";
    [a addButtonWithTitle:@"Reset Key"];
    [a addButtonWithTitle:@"Cancel"];
    [NSApp activateIgnoringOtherApps:YES];
    if ([a runModal] != NSAlertFirstButtonReturn) return;
    [self.pairWindow close];
    rp_ctl(CTL_RESET_KEY, 1);
}

// The pairing window holds the key in its QR image: let it go once closed.
- (void)windowWillClose:(NSNotification *)note {
    if (note.object == self.pairWindow) {
        NSWindow *w = self.pairWindow;
        self.pairWindow = nil;
        dispatch_async(dispatch_get_main_queue(), ^{ [w.contentView setSubviews:@[]]; });
    }
}

- (void)hideIcon:(id)sender {
    NSAlert *a = [NSAlert new];
    a.messageText = @"Hide the RustyPad icon?";
    a.informativeText = @"RustyPad keeps running. To get the icon back, open RustyPad again from Finder or Spotlight.";
    [a addButtonWithTitle:@"Hide Icon"];
    [a addButtonWithTitle:@"Cancel"];
    [NSApp activateIgnoringOtherApps:YES];
    if ([a runModal] != NSAlertFirstButtonReturn) return;
    [self.d setBool:YES forKey:kHideIcon];
    self.item.visible = NO;
}

// Show the pairing link as a QR code. Scanning it once with the iPad's Camera
// opens the page with the key; the page keeps the key from then on.
- (void)pair:(id)sender {
    if (![self.d boolForKey:kSharing]) [self setSharing:YES];
    char buf[256];
    int n = rp_pair_url(buf, sizeof buf);
    NSString *url = n > 0 ? [[NSString alloc] initWithBytes:buf length:(NSUInteger)n encoding:NSUTF8StringEncoding] : nil;
    memset(buf, 0, sizeof buf);
    if (!url) {
        NSAlert *a = [NSAlert new];
        a.messageText = @"No network";
        a.informativeText = @"Connect this Mac to Wi-Fi (the same network as the iPad), then try again.";
        [NSApp activateIgnoringOtherApps:YES];
        [a runModal];
        return;
    }
    NSImage *qr = qr_image(url, 240);
    url = nil;

    [self.pairWindow close];
    NSWindow *w = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 340, 528)
                                              styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable
                                                backing:NSBackingStoreBuffered
                                                  defer:NO];
    w.title = @"Pair a New iPad";
    w.releasedWhenClosed = NO;
    w.sharingType = NSWindowSharingNone; // the QR code holds the key: keep it out of screen capture
    w.delegate = self;
    NSView *c = w.contentView;

    NSView *tile = [[NSView alloc] initWithFrame:NSMakeRect(40, 248, 260, 260)];
    tile.wantsLayer = YES;
    tile.layer.backgroundColor = NSColor.whiteColor.CGColor;
    tile.layer.cornerRadius = 10;
    NSImageView *iv = [NSImageView imageViewWithImage:qr];
    iv.frame = NSMakeRect(10, 10, 240, 240);
    iv.imageScaling = NSImageScaleProportionallyUpOrDown;
    iv.accessibilityLabel = @"Pairing QR code";
    [tile addSubview:iv];
    [c addSubview:tile];

    NSTextField *t = [NSTextField wrappingLabelWithString:
        @"1. On the iPad, open the Camera, point it at this code and tap the link. "
        @"Safari opens and shows this Mac.\n\n"
        @"2. In Safari tap Share → Add to Home Screen. Keep \u201cOpen as Web App\u201d on, then tap Add.\n\n"
        @"3. Close the Safari tab and open RustyPad from the new icon: full screen, and it stays paired.\n\n"
        @"One iPad at a time: if another iPad shows this Mac, close RustyPad there first. "
        @"Two screens are coming soon.\n\n"
        @"RustyPad collects no data: no account, no tracking, no analytics, nothing leaves your network."];
    t.alignment = NSTextAlignmentLeft;
    // Sized to its text, with the code above it, so no line is ever cut off.
    CGFloat th = ceil([t.cell cellSizeForBounds:NSMakeRect(0, 0, 292, CGFLOAT_MAX)].height);
    t.frame = NSMakeRect(24, 14, 292, th);
    [c addSubview:t];
    CGFloat tileY = 14 + th + 10;
    tile.frame = NSMakeRect(40, tileY, 260, 260);
    [w setContentSize:NSMakeSize(340, tileY + 260 + 20)];

    self.pairWindow = w;
    [w center];
    [NSApp activateIgnoringOtherApps:YES];
    [w makeKeyAndOrderFront:nil];
}

@end

static RPApp *g_app = nil;

// Core → menu: an iPad just connected (closes the pairing window).
void rp_app_viewer_joined(void) {
    dispatch_async(dispatch_get_main_queue(), ^{ [g_app.pairWindow close]; });
}

// Core → menu: the state changed. Safe from any thread; a no-op without the app.
void rp_app_set_state(int st) {
    dispatch_async(dispatch_get_main_queue(), ^{ [g_app setStateValue:st]; });
}

// Run the menu-bar app on the main thread. Never returns.
void rp_app_run(void) {
    @autoreleasepool {
        NSApplication *app = NSApplication.sharedApplication;
        g_app = [RPApp new];
        app.delegate = g_app;
        [app setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [app run];
    }
    exit(0);
}
