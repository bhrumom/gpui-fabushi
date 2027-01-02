// Native macOS Carbon Global Hotkey, NSPanel Overlay/Popover Polish, and Privacy Settings Bridge.
// Compiled with ARC (-fobjc-arc) on macOS via build.rs and linked against AppKit + Carbon.

#import <Cocoa/Cocoa.h>
#import <Carbon/Carbon.h>
#import <dispatch/dispatch.h>
#include <math.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>

typedef void (*FabushiHotkeyCallback)(void);

static pthread_mutex_t g_hotkey_mutex = PTHREAD_MUTEX_INITIALIZER;
static EventHotKeyRef g_hotkey_ref = NULL;
static EventHandlerRef g_event_handler_ref = NULL;
static _Atomic uintptr_t g_hotkey_callback = 0;
static uint64_t g_hotkey_gen = 0;

static const OSType kFabushiHotKeySignature = 0x46425348U; // 'FBSH'
static const UInt32 kFabushiHotKeyId = 1;

static OSStatus fabushi_hotkey_event_handler(
    EventHandlerCallRef nextHandler,
    EventRef theEvent,
    void *userData
) {
    (void)nextHandler;
    (void)userData;

    if (theEvent == NULL) {
        return eventNotHandledErr;
    }
    if (GetEventClass(theEvent) != kEventClassKeyboard ||
        GetEventKind(theEvent) != kEventHotKeyPressed) {
        return eventNotHandledErr;
    }

    EventHotKeyID hotKeyID;
    hotKeyID.signature = 0;
    hotKeyID.id = 0;
    OSStatus status = GetEventParameter(
        theEvent,
        kEventParamDirectObject,
        typeEventHotKeyID,
        NULL,
        sizeof(EventHotKeyID),
        NULL,
        &hotKeyID
    );
    if (status != noErr) {
        return eventNotHandledErr;
    }
    if (hotKeyID.signature != kFabushiHotKeySignature ||
        hotKeyID.id != kFabushiHotKeyId) {
        return eventNotHandledErr;
    }

    uintptr_t fnAddr = atomic_load_explicit(&g_hotkey_callback, memory_order_acquire);
    if (fnAddr != 0) {
        FabushiHotkeyCallback cb = (FabushiHotkeyCallback)fnAddr;
        cb();
    }
    return noErr;
}

static int32_t fabushi_register_hotkey_locked(
    uint32_t carbon_keycode,
    uint32_t carbon_modifiers,
    FabushiHotkeyCallback cb
) {
    if (g_hotkey_ref != NULL) {
        UnregisterEventHotKey(g_hotkey_ref);
        g_hotkey_ref = NULL;
    }
    atomic_store_explicit(&g_hotkey_callback, 0, memory_order_release);

    if (cb == NULL) {
        g_hotkey_gen += 1;
        return (int32_t)paramErr;
    }

    if (g_event_handler_ref == NULL) {
        EventTypeSpec eventType;
        eventType.eventClass = kEventClassKeyboard;
        eventType.eventKind = kEventHotKeyPressed;
        OSStatus installStatus = InstallApplicationEventHandler(
            fabushi_hotkey_event_handler,
            1,
            &eventType,
            NULL,
            &g_event_handler_ref
        );
        if (installStatus != noErr) {
            return (int32_t)installStatus;
        }
    }

    atomic_store_explicit(&g_hotkey_callback, (uintptr_t)cb, memory_order_release);

    EventHotKeyID hotKeyID;
    hotKeyID.signature = kFabushiHotKeySignature;
    hotKeyID.id = kFabushiHotKeyId;

    EventHotKeyRef newRef = NULL;
    OSStatus regStatus = RegisterEventHotKey(
        (UInt32)carbon_keycode,
        (UInt32)carbon_modifiers,
        hotKeyID,
        GetApplicationEventTarget(),
        0,
        &newRef
    );
    if (regStatus != noErr) {
        atomic_store_explicit(&g_hotkey_callback, 0, memory_order_release);
        return (int32_t)regStatus;
    }

    g_hotkey_ref = newRef;
    g_hotkey_gen += 1;
    return 0;
}

/// Registers a global macOS hotkey via Carbon `RegisterEventHotKey` (requires zero Accessibility
/// or Input Monitoring permissions). Safely unregisters any prior hotkey before re-registering.
/// Returns `0` (`noErr`) on success or a non-zero `OSStatus` on conflict/failure.
int32_t fabushi_macos_register_global_hotkey(
    uint32_t carbon_keycode,
    uint32_t carbon_modifiers,
    FabushiHotkeyCallback cb
) {
    __block int32_t result = (int32_t)paramErr;
    void (^work)(void) = ^{
        @autoreleasepool {
            pthread_mutex_lock(&g_hotkey_mutex);
            result = fabushi_register_hotkey_locked(carbon_keycode, carbon_modifiers, cb);
            pthread_mutex_unlock(&g_hotkey_mutex);
        }
    };

    if ([NSThread isMainThread]) {
        work();
    } else if (NSApp != nil && [NSApp isRunning]) {
        dispatch_sync(dispatch_get_main_queue(), work);
    } else {
        work();
    }
    return result;
}

/// Unregisters the active Carbon global hotkey if registered.
void fabushi_macos_unregister_global_hotkey(void) {
    atomic_store_explicit(&g_hotkey_callback, 0, memory_order_release);

    pthread_mutex_lock(&g_hotkey_mutex);
    uint64_t expectedGen = g_hotkey_gen;
    if ([NSThread isMainThread]) {
        if (g_hotkey_ref != NULL) {
            UnregisterEventHotKey(g_hotkey_ref);
            g_hotkey_ref = NULL;
            g_hotkey_gen += 1;
        }
        pthread_mutex_unlock(&g_hotkey_mutex);
        return;
    }
    pthread_mutex_unlock(&g_hotkey_mutex);

    if (NSApp != nil && [NSApp isRunning]) {
        dispatch_async(dispatch_get_main_queue(), ^{
            @autoreleasepool {
                pthread_mutex_lock(&g_hotkey_mutex);
                if (g_hotkey_gen == expectedGen && g_hotkey_ref != NULL) {
                    UnregisterEventHotKey(g_hotkey_ref);
                    g_hotkey_ref = NULL;
                    g_hotkey_gen += 1;
                }
                pthread_mutex_unlock(&g_hotkey_mutex);
            }
        });
    } else {
        pthread_mutex_lock(&g_hotkey_mutex);
        if (g_hotkey_gen == expectedGen && g_hotkey_ref != NULL) {
            UnregisterEventHotKey(g_hotkey_ref);
            g_hotkey_ref = NULL;
            g_hotkey_gen += 1;
        }
        pthread_mutex_unlock(&g_hotkey_mutex);
    }
}

static NSRect fabushi_cg_rect_to_cocoa_rect(double x, double y, double w, double h) {
    NSScreen *primaryScreen = NSScreen.screens.firstObject ?: [NSScreen mainScreen];
    CGFloat primaryHeight =
        (primaryScreen != nil && primaryScreen.frame.size.height > 0.0)
            ? primaryScreen.frame.size.height
            : 900.0;
    CGFloat cocoaY = primaryHeight - (CGFloat)y - (CGFloat)h;
    return NSMakeRect((CGFloat)x, cocoaY, (CGFloat)w, (CGFloat)h);
}

/// Configures a GPUI `WindowKind::PopUp` overlay `NSWindow`/`NSPanel` for full-screen transparent
/// Point-and-Chat selection above the menu bar and dock without activating Fabushi.
/// Coordinates `(x, y, w, h)` are in global CoreGraphics top-left screen points.
void fabushi_macos_configure_point_overlay_window(
    void *ns_view_ptr,
    double x,
    double y,
    double w,
    double h
) {
    if (ns_view_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        NSView *view = (__bridge NSView *)ns_view_ptr;
        void (^apply)(void) = ^{
            @autoreleasepool {
                NSWindow *window = [view window];
                if (window == nil) {
                    return;
                }

                NSWindowStyleMask mask = NSWindowStyleMaskBorderless;
                if ([window isKindOfClass:[NSPanel class]]) {
                    mask |= NSWindowStyleMaskNonactivatingPanel;
                }
                [window setStyleMask:mask];
                [window setHasShadow:NO];
                [window setOpaque:NO];
                [window setBackgroundColor:[NSColor clearColor]];
                [window setHidesOnDeactivate:NO];
                [window setLevel:NSScreenSaverWindowLevel];
                [window setCollectionBehavior:
                    NSWindowCollectionBehaviorCanJoinAllSpaces |
                    NSWindowCollectionBehaviorFullScreenAuxiliary |
                    NSWindowCollectionBehaviorStationary];

                if ([window isKindOfClass:[NSPanel class]]) {
                    NSPanel *panel = (NSPanel *)window;
                    [panel setFloatingPanel:YES];
                }

                if (isfinite(x) && isfinite(y) && isfinite(w) && isfinite(h) &&
                    w > 0.0 && h > 0.0) {
                    NSRect targetFrame = fabushi_cg_rect_to_cocoa_rect(x, y, w, h);
                    [window setFrame:targetFrame display:YES];
                }

                [window orderFrontRegardless];
                [window makeFirstResponder:view];
            }
        };

        if ([NSThread isMainThread]) {
            apply();
        } else {
            dispatch_async(dispatch_get_main_queue(), apply);
        }
    }
}

/// Configures the floating Point-and-Chat Ask/Chat `NSPanel` so the underlying app stays active
/// without switching spaces/apps, positions it accurately across multi-monitor setups using
/// global CoreGraphics top-left coordinates `(x, y, w, h)`, and optionally makes the panel key
/// for immediate typing.
void fabushi_macos_configure_point_popover_window(
    void *ns_view_ptr,
    double x,
    double y,
    double w,
    double h,
    int32_t make_key
) {
    if (ns_view_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        NSView *view = (__bridge NSView *)ns_view_ptr;
        void (^apply)(void) = ^{
            @autoreleasepool {
                NSWindow *window = [view window];
                if (window == nil) {
                    return;
                }

                NSWindowStyleMask mask = [window styleMask];
                if ([window isKindOfClass:[NSPanel class]]) {
                    mask |= NSWindowStyleMaskNonactivatingPanel;
                }
                [window setStyleMask:mask];
                [window setLevel:NSPopUpMenuWindowLevel];
                [window setHidesOnDeactivate:NO];
                [window setCollectionBehavior:
                    NSWindowCollectionBehaviorCanJoinAllSpaces |
                    NSWindowCollectionBehaviorFullScreenAuxiliary];

                if ([window isKindOfClass:[NSPanel class]]) {
                    NSPanel *panel = (NSPanel *)window;
                    [panel setFloatingPanel:YES];
                    [panel setBecomesKeyOnlyIfNeeded:NO];
                }

                if (isfinite(x) && isfinite(y) && isfinite(w) && isfinite(h) &&
                    w > 0.0 && h > 0.0) {
                    NSRect targetFrame = fabushi_cg_rect_to_cocoa_rect(x, y, w, h);
                    [window setFrame:targetFrame display:YES];
                }

                [window orderFrontRegardless];
                if (make_key != 0) {
                    [window makeKeyWindow];
                    [window makeFirstResponder:view];
                }
            }
        };

        if ([NSThread isMainThread]) {
            apply();
        } else {
            dispatch_async(dispatch_get_main_queue(), apply);
        }
    }
}

/// Opens macOS System Settings -> Privacy & Security pane:
///   0 = Screen Recording (`Privacy_ScreenCapture`)
///   1 = Accessibility (`Privacy_Accessibility`)
void fabushi_macos_open_privacy_settings(int32_t kind) {
    @autoreleasepool {
        NSString *urlString = (kind == 1)
            ? @"x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            : @"x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
        void (^openBlock)(void) = ^{
            @autoreleasepool {
                NSURL *url = [NSURL URLWithString:urlString];
                if (url != nil) {
                    [[NSWorkspace sharedWorkspace] openURL:url];
                }
            }
        };
        if ([NSThread isMainThread]) {
            openBlock();
        } else {
            dispatch_async(dispatch_get_main_queue(), openBlock);
        }
    }
}
