//! Native macOS sibling `NSView` overlay for the fullscreen floating Bot dock (`MinimizedIcon`).
//!
//! Renders the live bot avatar (and optional activity status pill) strictly above embedded
//! `WKWebView` child views (Mini Apps and Built-in WebKit Browser tabs) in `parent_ns_view`,
//! forwarding clicks and hover reactions back into `AppShell` while passing all pointer events
//! outside the avatar/pill straight through to the `WKWebView` underneath.

#![cfg(target_os = "macos")]
#![allow(unexpected_cfgs)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use gpui::Window;
use objc::declare::ClassDecl;
use objc::rc::autoreleasepool;
use objc::runtime::{Class, Object, Sel, BOOL, NO, YES};
use objc::{class, msg_send, sel, sel_impl};
use parking_lot::Mutex;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use super::bot_dock_overlay::{
    point_hits_overlay_interactive_region, BotDockOverlayGeometry, BotDockPillStyle, LocalRectPx,
};
use super::macos_wkwebview::{CgPoint, CgRect, CgSize, EmbeddedWkWebView};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
    ) -> *mut c_void;
    fn CGBitmapContextGetData(ctx: *mut c_void) -> *mut c_void;
    fn CGBitmapContextGetBytesPerRow(ctx: *mut c_void) -> usize;
    fn CGBitmapContextCreateImage(ctx: *mut c_void) -> *mut c_void;
    fn CGContextRelease(ctx: *mut c_void);
    fn CGImageRelease(image: *mut c_void);
}

const SHARED_IVAR_NAME: &str = "_fabushiBotDockShared";
const BITMAP_INFO_BGRA8_PREMUL: u32 = 2 | (2 << 12);
const NS_WINDOW_ABOVE: isize = 1;
const NS_IMAGE_SCALE_AXES_INDEPENDENTLY: usize = 1;
const NS_TEXT_ALIGNMENT_CENTER: isize = 2;
const NS_LINE_BREAK_BY_TRUNCATING_TAIL: usize = 4;
const NS_FOCUS_RING_TYPE_NONE: usize = 1;
const NS_TRACKING_MOUSE_ENTERED_AND_EXITED: usize = 0x01;
const NS_TRACKING_ACTIVE_IN_KEY_WINDOW: usize = 0x20;
const MAX_NS_IMAGE_CACHE_ENTRIES: usize = 64;
const MIN_OVERLAY_IMAGE_UPDATE_INTERVAL_MS: u64 = 80;

thread_local! {
    /// Tracks the active native bot-dock overlay `NSView` per parent `NSView` on the AppKit main
    /// thread so any `WKWebView` `addSubview:` / `bring_to_front` immediately re-raises the dock
    /// strictly above all webviews.
    static ACTIVE_BOT_DOCK_OVERLAY_BY_PARENT: RefCell<HashMap<usize, *mut Object>> =
        RefCell::new(HashMap::new());
}

/// Re-orders any visible native bot dock overlay attached to `parent_ns_view` above all sibling
/// `WKWebView` subviews. Safe to call on the AppKit main thread whenever a `WKWebView` is added
/// or brought to front.
pub fn raise_bot_dock_overlay_above_subviews(parent_ns_view: *mut Object) {
    if parent_ns_view.is_null() {
        return;
    }
    let parent_addr = parent_ns_view as usize;
    let overlay_opt =
        ACTIVE_BOT_DOCK_OVERLAY_BY_PARENT.with(|map| map.borrow().get(&parent_addr).copied());
    let Some(overlay_view) = overlay_opt else {
        return;
    };
    if overlay_view.is_null() {
        return;
    }
    unsafe {
        let hidden: BOOL = msg_send![overlay_view, isHidden];
        if hidden != NO {
            return;
        }
        let subviews: *mut Object = msg_send![parent_ns_view, subviews];
        let is_topmost = if !subviews.is_null() {
            let last: *mut Object = msg_send![subviews, lastObject];
            last == overlay_view
        } else {
            true
        };
        if !is_topmost {
            let _: () = msg_send![
                parent_ns_view,
                addSubview: overlay_view
                positioned: NS_WINDOW_ABOVE
                relativeTo: ptr::null_mut::<Object>()
            ];
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct OverlayHitRects {
    avatar_hit: Option<LocalRectPx>,
    pill_hit: Option<LocalRectPx>,
}

struct SharedBotDockState {
    alive: AtomicBool,
    ignore_hit_test: AtomicBool,
    clicked: AtomicBool,
    hovered: AtomicBool,
    hover_changed: AtomicBool,
    hit_rects: Mutex<OverlayHitRects>,
    wakeup_tx: Mutex<Option<UnboundedSender<()>>>,
}

impl SharedBotDockState {
    fn new(wakeup_tx: UnboundedSender<()>) -> Self {
        Self {
            alive: AtomicBool::new(true),
            ignore_hit_test: AtomicBool::new(true),
            clicked: AtomicBool::new(false),
            hovered: AtomicBool::new(false),
            hover_changed: AtomicBool::new(false),
            hit_rects: Mutex::new(OverlayHitRects::default()),
            wakeup_tx: Mutex::new(Some(wakeup_tx)),
        }
    }

    fn notify_wakeup(&self) {
        if let Some(ref tx) = *self.wakeup_tx.lock() {
            let _ = tx.send(());
        }
    }
}

unsafe fn alloc_nsstring(s: &str) -> *mut Object {
    let bytes = s.as_bytes();
    unsafe {
        let obj: *mut Object = msg_send![class!(NSString), alloc];
        msg_send![
            obj,
            initWithBytes: bytes.as_ptr() as *const c_void
            length: bytes.len()
            encoding: 4usize // NSUTF8StringEncoding
        ]
    }
}

unsafe fn ns_color_rgba(r: f64, g: f64, b: f64, a: f64) -> *mut Object {
    unsafe {
        msg_send![
            class!(NSColor),
            colorWithSRGBRed: r.clamp(0.0, 1.0)
            green: g.clamp(0.0, 1.0)
            blue: b.clamp(0.0, 1.0)
            alpha: a.clamp(0.0, 1.0)
        ]
    }
}

unsafe fn ns_color_rgb_u32(rgb: u32, a: f64) -> *mut Object {
    let r = f64::from((rgb >> 16) & 0xFF) / 255.0;
    let g = f64::from((rgb >> 8) & 0xFF) / 255.0;
    let b = f64::from(rgb & 0xFF) / 255.0;
    unsafe { ns_color_rgba(r, g, b, a) }
}

fn cg_rect_from_local(r: LocalRectPx) -> CgRect {
    CgRect {
        origin: CgPoint {
            x: f64::from(r.x),
            y: f64::from(r.y),
        },
        size: CgSize {
            width: f64::from(r.width.max(0.0)),
            height: f64::from(r.height.max(0.0)),
        },
    }
}

unsafe fn get_shared_from_ivar<'a>(this: &'a Object) -> Option<&'a SharedBotDockState> {
    unsafe {
        let ptr: *mut c_void = *this.get_ivar(SHARED_IVAR_NAME);
        if ptr.is_null() {
            None
        } else {
            Some(&*(ptr as *const SharedBotDockState))
        }
    }
}

extern "C" fn dock_overlay_is_opaque(_this: &Object, _cmd: Sel) -> BOOL {
    NO
}

extern "C" fn dock_overlay_accepts_first_mouse(
    _this: &Object,
    _cmd: Sel,
    _event: *mut Object,
) -> BOOL {
    YES
}

extern "C" fn dock_overlay_hit_test(this: &Object, _cmd: Sel, point: CgPoint) -> *mut Object {
    unsafe {
        let Some(shared) = get_shared_from_ivar(this) else {
            return ptr::null_mut();
        };
        if !shared.alive.load(Ordering::Acquire) || shared.ignore_hit_test.load(Ordering::Acquire) {
            return ptr::null_mut();
        }
        let superview: *mut Object = msg_send![this, superview];
        if superview.is_null() {
            return ptr::null_mut();
        }
        let local: CgPoint = msg_send![this, convertPoint: point fromView: superview];
        let rects = *shared.hit_rects.lock();
        let Some(avatar_hit) = rects.avatar_hit else {
            return ptr::null_mut();
        };
        if point_hits_overlay_interactive_region(
            local.x as f32,
            local.y as f32,
            avatar_hit,
            rects.pill_hit,
        ) {
            this as *const Object as *mut Object
        } else {
            ptr::null_mut()
        }
    }
}

extern "C" fn dock_overlay_mouse_down(this: &Object, _cmd: Sel, _event: *mut Object) {
    unsafe {
        let Some(shared) = get_shared_from_ivar(this) else {
            return;
        };
        if !shared.alive.load(Ordering::Acquire) || shared.ignore_hit_test.load(Ordering::Acquire) {
            return;
        }
        let superview: *mut Object = msg_send![this, superview];
        if !superview.is_null() {
            let win: *mut Object = msg_send![superview, window];
            if !win.is_null() {
                let current_fr: *mut Object = msg_send![win, firstResponder];
                if current_fr != superview {
                    let _: BOOL = msg_send![win, makeFirstResponder: superview];
                }
            }
        }
        shared.clicked.store(true, Ordering::Release);
        shared.notify_wakeup();
    }
}

extern "C" fn dock_overlay_mouse_entered(this: &Object, _cmd: Sel, _event: *mut Object) {
    unsafe {
        let Some(shared) = get_shared_from_ivar(this) else {
            return;
        };
        if !shared.alive.load(Ordering::Acquire) || shared.ignore_hit_test.load(Ordering::Acquire) {
            return;
        }
        if !shared.hovered.swap(true, Ordering::AcqRel) {
            shared.hover_changed.store(true, Ordering::Release);
            shared.notify_wakeup();
        }
    }
}

extern "C" fn dock_overlay_mouse_exited(this: &Object, _cmd: Sel, _event: *mut Object) {
    unsafe {
        let Some(shared) = get_shared_from_ivar(this) else {
            return;
        };
        if !shared.alive.load(Ordering::Acquire) {
            return;
        }
        if shared.hovered.swap(false, Ordering::AcqRel) {
            shared.hover_changed.store(true, Ordering::Release);
            shared.notify_wakeup();
        }
    }
}

extern "C" fn dock_overlay_reset_cursor_rects(this: &Object, _cmd: Sel) {
    unsafe {
        let _: () = msg_send![this, discardCursorRects];
        let Some(shared) = get_shared_from_ivar(this) else {
            return;
        };
        if !shared.alive.load(Ordering::Acquire) || shared.ignore_hit_test.load(Ordering::Acquire) {
            return;
        }
        let rects = *shared.hit_rects.lock();
        let cursor: *mut Object = msg_send![class!(NSCursor), pointingHandCursor];
        if cursor.is_null() {
            return;
        }
        if let Some(av) = rects.avatar_hit {
            let cg = cg_rect_from_local(av);
            let _: () = msg_send![this, addCursorRect: cg cursor: cursor];
        }
        if let Some(pill) = rects.pill_hit {
            let cg = cg_rect_from_local(pill);
            let _: () = msg_send![this, addCursorRect: cg cursor: cursor];
        }
    }
}

extern "C" fn dock_overlay_update_tracking_areas(this: &Object, _cmd: Sel) {
    unsafe {
        if let Some(ns_view_cls) = Class::get("NSView") {
            let _: () = msg_send![super(this, ns_view_cls), updateTrackingAreas];
        }
        let existing: *mut Object = msg_send![this, trackingAreas];
        if !existing.is_null() {
            let count: usize = msg_send![existing, count];
            let mut to_remove = Vec::with_capacity(count);
            for idx in 0..count {
                let area: *mut Object = msg_send![existing, objectAtIndex: idx];
                if !area.is_null() {
                    to_remove.push(area);
                }
            }
            for area in to_remove {
                let _: () = msg_send![this, removeTrackingArea: area];
            }
        }
        let Some(shared) = get_shared_from_ivar(this) else {
            return;
        };
        if !shared.alive.load(Ordering::Acquire) || shared.ignore_hit_test.load(Ordering::Acquire) {
            return;
        }
        let rects = *shared.hit_rects.lock();
        let opts: usize = NS_TRACKING_MOUSE_ENTERED_AND_EXITED | NS_TRACKING_ACTIVE_IN_KEY_WINDOW;
        let owner = this as *const Object as *mut Object;
        for rect_opt in [rects.avatar_hit, rects.pill_hit] {
            if let Some(r) = rect_opt {
                if r.width > 1.0 && r.height > 1.0 {
                    let area_alloc: *mut Object = msg_send![class!(NSTrackingArea), alloc];
                    let cg = cg_rect_from_local(r);
                    let area: *mut Object = msg_send![
                        area_alloc,
                        initWithRect: cg
                        options: opts
                        owner: owner
                        userInfo: ptr::null_mut::<Object>()
                    ];
                    if !area.is_null() {
                        let _: () = msg_send![this, addTrackingArea: area];
                        let _: () = msg_send![area, release];
                    }
                }
            }
        }
    }
}

extern "C" fn dock_overlay_dealloc(this: &mut Object, _cmd: Sel) {
    unsafe {
        let ptr: *mut c_void = *this.get_ivar(SHARED_IVAR_NAME);
        if !ptr.is_null() {
            drop(Arc::from_raw(ptr as *const SharedBotDockState));
            this.set_ivar(SHARED_IVAR_NAME, ptr::null_mut::<c_void>());
        }
        if let Some(ns_view_cls) = Class::get("NSView") {
            let _: () = msg_send![super(this, ns_view_cls), dealloc];
        }
    }
}

fn get_or_register_overlay_view_class() -> Option<&'static Class> {
    static REGISTER_ONCE: Once = Once::new();
    REGISTER_ONCE.call_once(|| {
        if Class::get("GPUIBotDockOverlayView").is_some() {
            return;
        }
        let Some(superclass) = Class::get("NSView") else {
            return;
        };
        let Some(mut decl) = ClassDecl::new("GPUIBotDockOverlayView", superclass) else {
            return;
        };
        decl.add_ivar::<*mut c_void>(SHARED_IVAR_NAME);
        unsafe {
            decl.add_method(
                sel!(isOpaque),
                dock_overlay_is_opaque as extern "C" fn(&Object, Sel) -> BOOL,
            );
            decl.add_method(
                sel!(acceptsFirstMouse:),
                dock_overlay_accepts_first_mouse
                    as extern "C" fn(&Object, Sel, *mut Object) -> BOOL,
            );
            decl.add_method(
                sel!(hitTest:),
                dock_overlay_hit_test as extern "C" fn(&Object, Sel, CgPoint) -> *mut Object,
            );
            decl.add_method(
                sel!(mouseDown:),
                dock_overlay_mouse_down as extern "C" fn(&Object, Sel, *mut Object),
            );
            decl.add_method(
                sel!(mouseEntered:),
                dock_overlay_mouse_entered as extern "C" fn(&Object, Sel, *mut Object),
            );
            decl.add_method(
                sel!(mouseExited:),
                dock_overlay_mouse_exited as extern "C" fn(&Object, Sel, *mut Object),
            );
            decl.add_method(
                sel!(resetCursorRects),
                dock_overlay_reset_cursor_rects as extern "C" fn(&Object, Sel),
            );
            decl.add_method(
                sel!(updateTrackingAreas),
                dock_overlay_update_tracking_areas as extern "C" fn(&Object, Sel),
            );
            decl.add_method(
                sel!(dealloc),
                dock_overlay_dealloc as extern "C" fn(&mut Object, Sel),
            );
        }
        decl.register();
    });
    Class::get("GPUIBotDockOverlayView")
}

unsafe fn create_cg_image_from_premul_bgra8(
    premul_bgra: &[u8],
    width: u32,
    height: u32,
) -> *mut c_void {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = match w.checked_mul(4) {
        Some(rb) if rb > 0 => rb,
        _ => return ptr::null_mut(),
    };
    let expected = match row_bytes.checked_mul(h) {
        Some(total) if total > 0 && premul_bgra.len() >= total => total,
        _ => return ptr::null_mut(),
    };
    let _ = expected;
    unsafe {
        let cs = CGColorSpaceCreateDeviceRGB();
        if cs.is_null() {
            return ptr::null_mut();
        }
        let ctx = CGBitmapContextCreate(
            ptr::null_mut(),
            w,
            h,
            8,
            row_bytes,
            cs,
            BITMAP_INFO_BGRA8_PREMUL,
        );
        CGColorSpaceRelease(cs);
        if ctx.is_null() {
            return ptr::null_mut();
        }
        let dst = CGBitmapContextGetData(ctx) as *mut u8;
        let dst_bpr = CGBitmapContextGetBytesPerRow(ctx);
        if dst.is_null() || dst_bpr < row_bytes {
            CGContextRelease(ctx);
            return ptr::null_mut();
        }
        if dst_bpr == row_bytes {
            ptr::copy_nonoverlapping(premul_bgra.as_ptr(), dst, row_bytes * h);
        } else {
            for y in 0..h {
                ptr::copy_nonoverlapping(
                    premul_bgra.as_ptr().add(y * row_bytes),
                    dst.add(y * dst_bpr),
                    row_bytes,
                );
            }
        }
        let cg_img = CGBitmapContextCreateImage(ctx);
        CGContextRelease(ctx);
        cg_img
    }
}

/// Manages a single topmost native AppKit overlay `NSView` for the fullscreen floating Bot dock.
pub struct MacOsFullViewBotDockOverlay {
    shared: Arc<SharedBotDockState>,
    parent_ns_view: *mut Object,
    overlay_view: *mut Object,
    avatar_image_view: *mut Object,
    initials_label: *mut Object,
    pill_view: *mut Object,
    pill_dot_view: *mut Object,
    pill_label: *mut Object,
    is_hidden: bool,
    last_frame: Option<(f64, f64, f64, f64)>,
    last_avatar_rect: Option<LocalRectPx>,
    last_avatar_hit: Option<LocalRectPx>,
    last_pill_rect: Option<LocalRectPx>,
    last_rendered_pill_rect: Option<LocalRectPx>,
    last_image_sig: Option<(u64, u32, u32)>,
    last_image_upload_at: Option<Instant>,
    ns_image_cache: HashMap<(u64, u32, u32), (*mut Object, u64)>,
    ns_image_cache_clock: u64,
    last_initials: Option<(String, u32)>,
    last_pill_style: Option<BotDockPillStyle>,
    initials_hidden: bool,
    pill_hidden: bool,
}

impl MacOsFullViewBotDockOverlay {
    /// Attaches a new hidden `GPUIBotDockOverlayView` to `window`'s native AppKit `NSView`.
    pub fn attach_to_window(window: &Window) -> Option<(Self, UnboundedReceiver<()>)> {
        let parent_addr = EmbeddedWkWebView::window_parent_ns_view_addr(window)?;
        let parent_ns_view = parent_addr as *mut Object;
        if parent_ns_view.is_null() {
            return None;
        }
        let overlay_cls = get_or_register_overlay_view_class()?;
        let (tx, rx) = mpsc::unbounded_channel();
        let shared = Arc::new(SharedBotDockState::new(tx));

        let handles = autoreleasepool(|| unsafe {
            let zero = CgRect::default();
            let overlay_alloc: *mut Object = msg_send![overlay_cls, alloc];
            let overlay_view: *mut Object = msg_send![overlay_alloc, initWithFrame: zero];
            if overlay_view.is_null() {
                return None;
            }
            let raw_shared = Arc::into_raw(Arc::clone(&shared)) as *mut c_void;
            (*overlay_view).set_ivar(SHARED_IVAR_NAME, raw_shared);
            let _: () = msg_send![overlay_view, setWantsLayer: YES];
            let layer: *mut Object = msg_send![overlay_view, layer];
            if !layer.is_null() {
                let _: () = msg_send![layer, setMasksToBounds: NO];
                let z: f64 = 10_000.0;
                let _: () = msg_send![layer, setZPosition: z];
            }
            let _: () = msg_send![overlay_view, setHidden: YES];

            // Child 1: Avatar NSImageView
            let av_alloc: *mut Object = msg_send![class!(NSImageView), alloc];
            let avatar_image_view: *mut Object = msg_send![av_alloc, initWithFrame: zero];
            if !avatar_image_view.is_null() {
                let _: () = msg_send![avatar_image_view, setWantsLayer: YES];
                let _: () = msg_send![
                    avatar_image_view,
                    setImageScaling: NS_IMAGE_SCALE_AXES_INDEPENDENTLY
                ];
                let _: () = msg_send![avatar_image_view, setEditable: NO];
                let _: () = msg_send![avatar_image_view, setAnimates: NO];
                let _: () = msg_send![overlay_view, addSubview: avatar_image_view];
            }

            // Child 1b: Optional centered initials label (non-bot human peers without avatar photo)
            let init_alloc: *mut Object = msg_send![class!(NSTextField), alloc];
            let initials_label: *mut Object = msg_send![init_alloc, initWithFrame: zero];
            if !initials_label.is_null() {
                let _: () = msg_send![initials_label, setBezeled: NO];
                let _: () = msg_send![initials_label, setBordered: NO];
                let _: () = msg_send![initials_label, setDrawsBackground: NO];
                let _: () = msg_send![initials_label, setEditable: NO];
                let _: () = msg_send![initials_label, setSelectable: NO];
                let _: () = msg_send![initials_label, setFocusRingType: NS_FOCUS_RING_TYPE_NONE];
                let _: () = msg_send![initials_label, setAlignment: NS_TEXT_ALIGNMENT_CENTER];
                let _: () = msg_send![initials_label, setMaximumNumberOfLines: 1isize];
                let white = ns_color_rgb_u32(0xFFFFFF, 1.0);
                let _: () = msg_send![initials_label, setTextColor: white];
                let _: () = msg_send![initials_label, setHidden: YES];
                let _: () = msg_send![overlay_view, addSubview: initials_label];
            }

            // Child 2: Optional Activity Status Pill (NSView + 6px dot + truncated NSTextField)
            let pill_alloc: *mut Object = msg_send![class!(NSView), alloc];
            let pill_view: *mut Object = msg_send![pill_alloc, initWithFrame: zero];
            let mut pill_dot_view: *mut Object = ptr::null_mut();
            let mut pill_label: *mut Object = ptr::null_mut();
            if !pill_view.is_null() {
                let _: () = msg_send![pill_view, setWantsLayer: YES];
                let _: () = msg_send![pill_view, setHidden: YES];
                let dot_alloc: *mut Object = msg_send![class!(NSView), alloc];
                pill_dot_view = msg_send![dot_alloc, initWithFrame: zero];
                if !pill_dot_view.is_null() {
                    let _: () = msg_send![pill_dot_view, setWantsLayer: YES];
                    let _: () = msg_send![pill_view, addSubview: pill_dot_view];
                }
                let lbl_alloc: *mut Object = msg_send![class!(NSTextField), alloc];
                pill_label = msg_send![lbl_alloc, initWithFrame: zero];
                if !pill_label.is_null() {
                    let _: () = msg_send![pill_label, setBezeled: NO];
                    let _: () = msg_send![pill_label, setBordered: NO];
                    let _: () = msg_send![pill_label, setDrawsBackground: NO];
                    let _: () = msg_send![pill_label, setEditable: NO];
                    let _: () = msg_send![pill_label, setSelectable: NO];
                    let _: () = msg_send![pill_label, setFocusRingType: NS_FOCUS_RING_TYPE_NONE];
                    let _: () = msg_send![pill_label, setUsesSingleLineMode: YES];
                    let has_max_lines: BOOL = msg_send![
                        pill_label,
                        respondsToSelector: sel!(setMaximumNumberOfLines:)
                    ];
                    if has_max_lines != NO {
                        let _: () = msg_send![pill_label, setMaximumNumberOfLines: 1isize];
                    }
                    let has_lbm: BOOL = msg_send![
                        pill_label,
                        respondsToSelector: sel!(setLineBreakMode:)
                    ];
                    if has_lbm != NO {
                        let _: () = msg_send![
                            pill_label,
                            setLineBreakMode: NS_LINE_BREAK_BY_TRUNCATING_TAIL
                        ];
                    }
                    let font: *mut Object =
                        msg_send![class!(NSFont), systemFontOfSize: 12.0_f64 weight: 0.23_f64];
                    if !font.is_null() {
                        let _: () = msg_send![pill_label, setFont: font];
                    }
                    let _: () = msg_send![pill_view, addSubview: pill_label];
                }
                let _: () = msg_send![overlay_view, addSubview: pill_view];
            }

            let _: () = msg_send![
                parent_ns_view,
                addSubview: overlay_view
                positioned: NS_WINDOW_ABOVE
                relativeTo: ptr::null_mut::<Object>()
            ];
            ACTIVE_BOT_DOCK_OVERLAY_BY_PARENT.with(|map| {
                map.borrow_mut().insert(parent_addr, overlay_view);
            });

            Some((
                overlay_view,
                avatar_image_view,
                initials_label,
                pill_view,
                pill_dot_view,
                pill_label,
            ))
        })?;

        Some((
            Self {
                shared,
                parent_ns_view,
                overlay_view: handles.0,
                avatar_image_view: handles.1,
                initials_label: handles.2,
                pill_view: handles.3,
                pill_dot_view: handles.4,
                pill_label: handles.5,
                is_hidden: true,
                last_frame: None,
                last_avatar_rect: None,
                last_avatar_hit: None,
                last_pill_rect: None,
                last_rendered_pill_rect: None,
                last_image_sig: None,
                last_image_upload_at: None,
                ns_image_cache: HashMap::with_capacity(MAX_NS_IMAGE_CACHE_ENTRIES),
                ns_image_cache_clock: 0,
                last_initials: None,
                last_pill_style: None,
                initials_hidden: true,
                pill_hidden: true,
            },
            rx,
        ))
    }

    pub fn matches_window(&self, window: &Window) -> bool {
        EmbeddedWkWebView::window_parent_ns_view_addr(window)
            .is_some_and(|addr| addr == self.parent_ns_view as usize)
    }

    pub fn is_hidden(&self) -> bool {
        self.is_hidden
    }

    /// Returns true when the overlay already holds a cached `NSImage` for `(image_sig, pw, ph)`
    /// or when an active animation update falls within the `>= 80ms` throttle window, allowing
    /// callers to skip `premultiply_bgra8_for_cg` completely.
    pub fn can_skip_bitmap_prep(
        &self,
        image_sig: u64,
        pw: u32,
        ph: u32,
        allow_throttle: bool,
    ) -> bool {
        let sig_key = (image_sig, pw, ph);
        if self.last_image_sig == Some(sig_key) || self.ns_image_cache.contains_key(&sig_key) {
            return true;
        }
        allow_throttle
            && !self.is_hidden
            && self.last_image_sig.is_some()
            && self.last_image_upload_at.is_some_and(|t| {
                t.elapsed() < Duration::from_millis(MIN_OVERLAY_IMAGE_UPDATE_INTERVAL_MS)
            })
    }

    pub fn take_clicked(&self) -> bool {
        self.shared.clicked.swap(false, Ordering::AcqRel)
    }

    pub fn take_hover_change(&self) -> Option<bool> {
        if self.shared.hover_changed.swap(false, Ordering::AcqRel) {
            Some(self.shared.hovered.load(Ordering::Acquire))
        } else {
            None
        }
    }

    pub fn set_hidden(&mut self, hidden: bool) {
        if self.overlay_view.is_null() {
            return;
        }
        if hidden {
            self.shared.ignore_hit_test.store(true, Ordering::Release);
            if self.shared.hovered.swap(false, Ordering::AcqRel) {
                self.shared.hover_changed.store(true, Ordering::Release);
            }
            if self.is_hidden {
                return;
            }
            self.is_hidden = true;
            unsafe {
                let _: () = msg_send![self.overlay_view, setHidden: YES];
                let win: *mut Object = msg_send![self.overlay_view, window];
                if !win.is_null() {
                    let _: () = msg_send![win, invalidateCursorRectsForView: self.overlay_view];
                }
            }
            return;
        }
        self.shared.ignore_hit_test.store(false, Ordering::Release);
        if self.is_hidden {
            self.is_hidden = false;
            unsafe {
                let _: () = msg_send![self.overlay_view, setHidden: NO];
            }
        }
    }

    /// Synchronizes geometry, premultiplied BGRA8 avatar bitmap, optional peer initials, and
    /// optional activity status pill onto the topmost AppKit overlay view.
    ///
    /// Returns `true` when the requested `(image_sig, width, height)` is committed on the overlay
    /// (either already active, served from the bounded `NSImage` cache, or newly uploaded), and
    /// `false` if the image swap was deferred by the `>= 80ms` animation throttle or invalid bounds.
    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &mut self,
        geom: BotDockOverlayGeometry,
        image_sig: u64,
        image_dims: Option<(u32, u32)>,
        premul_bgra: Option<(&[u8], u32, u32)>,
        allow_image_throttle: bool,
        peer_initials: Option<(&str, f32)>,
        pill_style: Option<&BotDockPillStyle>,
    ) -> bool {
        if self.overlay_view.is_null() || self.parent_ns_view.is_null() {
            return false;
        }
        autoreleasepool(|| unsafe {
            let parent_bounds: CgRect = msg_send![self.parent_ns_view, bounds];
            let wr = geom.overlay_window_rect;
            let w = f64::from(wr.width);
            let h = f64::from(wr.height);
            if w < 2.0 || h < 2.0 {
                self.set_hidden(true);
                return false;
            }
            let was_hidden = self.is_hidden;
            let x = parent_bounds.origin.x + f64::from(wr.x);
            let y = (parent_bounds.origin.y + parent_bounds.size.height - f64::from(wr.y) - h)
                .max(0.0);
            let frame_tuple = (x, y, w, h);
            let frame_changed = self.last_frame != Some(frame_tuple);
            if frame_changed {
                let rect = CgRect {
                    origin: CgPoint { x, y },
                    size: CgSize {
                        width: w,
                        height: h,
                    },
                };
                let _: () = msg_send![self.overlay_view, setFrame: rect];
                self.last_frame = Some(frame_tuple);
            }

            let hit_changed = self.last_avatar_hit != Some(geom.avatar_hit_local_rect)
                || self.last_pill_rect != geom.pill_local_rect;
            if hit_changed {
                let mut hr = self.shared.hit_rects.lock();
                hr.avatar_hit = Some(geom.avatar_hit_local_rect);
                hr.pill_hit = geom.pill_local_rect;
                drop(hr);
                self.last_avatar_hit = Some(geom.avatar_hit_local_rect);
                self.last_pill_rect = geom.pill_local_rect;
            }

            // Update avatar sprite image & frame with bounded `NSImage` cache + >=80ms throttle
            let av_rect_changed = self.last_avatar_rect != Some(geom.avatar_sprite_local_rect);
            let mut image_applied = false;
            if !self.avatar_image_view.is_null() {
                if av_rect_changed {
                    let av_cg = cg_rect_from_local(geom.avatar_sprite_local_rect);
                    let _: () = msg_send![self.avatar_image_view, setFrame: av_cg];
                    self.last_avatar_rect = Some(geom.avatar_sprite_local_rect);
                }
                let dims_opt = premul_bgra.map(|(_, pw, ph)| (pw, ph)).or(image_dims);
                if let Some((pw, ph)) = dims_opt {
                    let sig_key = (image_sig, pw, ph);
                    if self.last_image_sig == Some(sig_key) {
                        image_applied = true;
                    } else {
                        let throttled = allow_image_throttle
                            && !was_hidden
                            && self.last_image_sig.is_some()
                            && self.last_image_upload_at.is_some_and(|t| {
                                t.elapsed()
                                    < Duration::from_millis(MIN_OVERLAY_IMAGE_UPDATE_INTERVAL_MS)
                            });
                        if !throttled {
                            if let Some((cached_ns_img, stamp)) =
                                self.ns_image_cache.get_mut(&sig_key)
                            {
                                self.ns_image_cache_clock =
                                    self.ns_image_cache_clock.wrapping_add(1);
                                *stamp = self.ns_image_cache_clock;
                                let ns_img = *cached_ns_img;
                                let _: () = msg_send![self.avatar_image_view, setImage: ns_img];
                                self.last_image_sig = Some(sig_key);
                                self.last_image_upload_at = Some(Instant::now());
                                image_applied = true;
                            } else if let Some((pixels, pw, ph)) = premul_bgra {
                                let cg_img = create_cg_image_from_premul_bgra8(pixels, pw, ph);
                                if !cg_img.is_null() {
                                    let img_alloc: *mut Object = msg_send![class!(NSImage), alloc];
                                    let img_size = CgSize {
                                        width: f64::from(
                                            geom.avatar_sprite_local_rect.width.max(1.0),
                                        ),
                                        height: f64::from(
                                            geom.avatar_sprite_local_rect.height.max(1.0),
                                        ),
                                    };
                                    let ns_img: *mut Object =
                                        msg_send![img_alloc, initWithCGImage: cg_img size: img_size];
                                    CGImageRelease(cg_img);
                                    if !ns_img.is_null() {
                                        let _: () =
                                            msg_send![self.avatar_image_view, setImage: ns_img];
                                        self.ns_image_cache_clock =
                                            self.ns_image_cache_clock.wrapping_add(1);
                                        if let Some((prev_img, _)) = self
                                            .ns_image_cache
                                            .insert(sig_key, (ns_img, self.ns_image_cache_clock))
                                        {
                                            if !prev_img.is_null() && prev_img != ns_img {
                                                let _: () = msg_send![prev_img, release];
                                            }
                                        }
                                        while self.ns_image_cache.len() > MAX_NS_IMAGE_CACHE_ENTRIES
                                        {
                                            let oldest = self
                                                .ns_image_cache
                                                .iter()
                                                .filter(|(k, _)| **k != sig_key)
                                                .min_by_key(|(_, (_, ts))| *ts)
                                                .map(|(k, _)| *k);
                                            if let Some(old_key) = oldest {
                                                if let Some((old_img, _)) =
                                                    self.ns_image_cache.remove(&old_key)
                                                {
                                                    if !old_img.is_null() {
                                                        let _: () = msg_send![old_img, release];
                                                    }
                                                }
                                            } else {
                                                break;
                                            }
                                        }
                                        self.last_image_sig = Some(sig_key);
                                        self.last_image_upload_at = Some(Instant::now());
                                        image_applied = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Update optional centered initials for non-bot human peers
            if !self.initials_label.is_null() {
                if let Some((initials, font_sz)) = peer_initials.filter(|(s, _)| !s.is_empty()) {
                    let key = (initials.to_string(), (font_sz * 10.0).round() as u32);
                    let initials_changed = self.last_initials.as_ref() != Some(&key);
                    if av_rect_changed || initials_changed || self.initials_hidden {
                        let text_h =
                            (font_sz * 1.35).clamp(14.0, geom.avatar_sprite_local_rect.height);
                        let lbl_rect = CgRect {
                            origin: CgPoint {
                                x: f64::from(geom.avatar_sprite_local_rect.x),
                                y: f64::from(
                                    geom.avatar_sprite_local_rect.y
                                        + (geom.avatar_sprite_local_rect.height - text_h) * 0.5,
                                ),
                            },
                            size: CgSize {
                                width: f64::from(geom.avatar_sprite_local_rect.width),
                                height: f64::from(text_h),
                            },
                        };
                        let _: () = msg_send![self.initials_label, setFrame: lbl_rect];
                    }
                    if initials_changed {
                        let font: *mut Object =
                            msg_send![class!(NSFont), boldSystemFontOfSize: f64::from(font_sz)];
                        if !font.is_null() {
                            let _: () = msg_send![self.initials_label, setFont: font];
                        }
                        let ns_str = alloc_nsstring(initials);
                        let _: () = msg_send![self.initials_label, setStringValue: ns_str];
                        let _: () = msg_send![ns_str, release];
                        self.last_initials = Some(key);
                    }
                    if self.initials_hidden {
                        let _: () = msg_send![self.initials_label, setHidden: NO];
                        self.initials_hidden = false;
                    }
                } else {
                    if !self.initials_hidden {
                        let _: () = msg_send![self.initials_label, setHidden: YES];
                        self.initials_hidden = true;
                    }
                    self.last_initials = None;
                }
            }

            // Update optional live activity status pill
            if !self.pill_view.is_null() {
                if let (Some(pr), Some(style)) = (geom.pill_local_rect, pill_style) {
                    let pill_rect_changed = self.last_rendered_pill_rect != Some(pr);
                    let style_changed = self.last_pill_style.as_ref() != Some(style);
                    if pill_rect_changed {
                        let pill_cg = cg_rect_from_local(pr);
                        let _: () = msg_send![self.pill_view, setFrame: pill_cg];
                        self.last_rendered_pill_rect = Some(pr);
                    }
                    if pill_rect_changed || style_changed {
                        let layer: *mut Object = msg_send![self.pill_view, layer];
                        if !layer.is_null() {
                            if pill_rect_changed {
                                let radius = f64::from(pr.height) * 0.5;
                                let _: () = msg_send![layer, setCornerRadius: radius];
                            }
                            if style_changed {
                                let bg_ns = ns_color_rgba(
                                    style.bg_rgba[0],
                                    style.bg_rgba[1],
                                    style.bg_rgba[2],
                                    style.bg_rgba[3],
                                );
                                let bg_cg: *mut c_void = msg_send![bg_ns, CGColor];
                                let _: () = msg_send![layer, setBackgroundColor: bg_cg];
                                let bd_ns = ns_color_rgba(
                                    style.border_rgba[0],
                                    style.border_rgba[1],
                                    style.border_rgba[2],
                                    style.border_rgba[3],
                                );
                                let bd_cg: *mut c_void = msg_send![bd_ns, CGColor];
                                let _: () = msg_send![layer, setBorderColor: bd_cg];
                                let bw: f64 = 1.0;
                                let _: () = msg_send![layer, setBorderWidth: bw];
                                let sh_op: f32 = 0.24;
                                let sh_rad: f64 = 8.0;
                                let sh_off = CgSize {
                                    width: 0.0,
                                    height: -2.0,
                                };
                                let _: () = msg_send![layer, setShadowOpacity: sh_op];
                                let _: () = msg_send![layer, setShadowRadius: sh_rad];
                                let _: () = msg_send![layer, setShadowOffset: sh_off];
                            }
                        }
                        if !self.pill_dot_view.is_null() {
                            if pill_rect_changed {
                                let dot_rect = CgRect {
                                    origin: CgPoint {
                                        x: 11.0,
                                        y: ((f64::from(pr.height) - 6.0) * 0.5).max(0.0),
                                    },
                                    size: CgSize {
                                        width: 6.0,
                                        height: 6.0,
                                    },
                                };
                                let _: () = msg_send![self.pill_dot_view, setFrame: dot_rect];
                            }
                            if style_changed {
                                let dot_layer: *mut Object = msg_send![self.pill_dot_view, layer];
                                if !dot_layer.is_null() {
                                    let _: () = msg_send![dot_layer, setCornerRadius: 3.0_f64];
                                    let dot_ns = ns_color_rgb_u32(style.dot_rgb, 1.0);
                                    let dot_cg: *mut c_void = msg_send![dot_ns, CGColor];
                                    let _: () = msg_send![dot_layer, setBackgroundColor: dot_cg];
                                }
                            }
                        }
                        if !self.pill_label.is_null() {
                            if pill_rect_changed {
                                let text_x = 23.0;
                                let text_w = (f64::from(pr.width) - text_x - 10.0).max(8.0);
                                let text_h = 16.0_f64.min(f64::from(pr.height));
                                let lbl_rect = CgRect {
                                    origin: CgPoint {
                                        x: text_x,
                                        y: ((f64::from(pr.height) - text_h) * 0.5).max(0.0),
                                    },
                                    size: CgSize {
                                        width: text_w,
                                        height: text_h,
                                    },
                                };
                                let _: () = msg_send![self.pill_label, setFrame: lbl_rect];
                            }
                            if style_changed {
                                let txt_ns = ns_color_rgba(
                                    style.text_rgba[0],
                                    style.text_rgba[1],
                                    style.text_rgba[2],
                                    style.text_rgba[3],
                                );
                                let _: () = msg_send![self.pill_label, setTextColor: txt_ns];
                                let ns_str = alloc_nsstring(&style.label);
                                let _: () = msg_send![self.pill_label, setStringValue: ns_str];
                                let _: () = msg_send![ns_str, release];
                            }
                        }
                    }
                    if style_changed {
                        self.last_pill_style = Some(style.clone());
                    }
                    if self.pill_hidden {
                        let _: () = msg_send![self.pill_view, setHidden: NO];
                        self.pill_hidden = false;
                    }
                } else {
                    if !self.pill_hidden {
                        let _: () = msg_send![self.pill_view, setHidden: YES];
                        self.pill_hidden = true;
                    }
                    self.last_pill_style = None;
                    self.last_rendered_pill_rect = None;
                }
            }

            self.set_hidden(false);
            // Only re-raise z-order on hidden -> visible transitions (WKWebView additions and
            // tab switches already invoke `raise_bot_dock_overlay_above_subviews` directly).
            if was_hidden {
                raise_bot_dock_overlay_above_subviews(self.parent_ns_view);
            }
            if frame_changed || hit_changed || was_hidden {
                let _: () = msg_send![self.overlay_view, updateTrackingAreas];
                let win: *mut Object = msg_send![self.overlay_view, window];
                if !win.is_null() {
                    let _: () = msg_send![win, invalidateCursorRectsForView: self.overlay_view];
                }
            }
            image_applied
        })
    }

    pub fn destroy(&mut self) {
        self.shared.alive.store(false, Ordering::Release);
        self.shared.ignore_hit_test.store(true, Ordering::Release);
        *self.shared.wakeup_tx.lock() = None;
        if !self.parent_ns_view.is_null() {
            let parent_addr = self.parent_ns_view as usize;
            let expected = self.overlay_view;
            ACTIVE_BOT_DOCK_OVERLAY_BY_PARENT.with(|map| {
                let mut m = map.borrow_mut();
                if m.get(&parent_addr).copied() == Some(expected) {
                    m.remove(&parent_addr);
                }
            });
        }
        autoreleasepool(|| unsafe {
            for (_, (ns_img, _)) in self.ns_image_cache.drain() {
                if !ns_img.is_null() {
                    let _: () = msg_send![ns_img, release];
                }
            }
            if !self.overlay_view.is_null() {
                let _: () = msg_send![self.overlay_view, setHidden: YES];
                let _: () = msg_send![self.overlay_view, removeFromSuperview];
            }
            for child in [
                self.pill_label,
                self.pill_dot_view,
                self.pill_view,
                self.initials_label,
                self.avatar_image_view,
                self.overlay_view,
            ] {
                if !child.is_null() {
                    let _: () = msg_send![child, release];
                }
            }
        });
        self.pill_label = ptr::null_mut();
        self.pill_dot_view = ptr::null_mut();
        self.pill_view = ptr::null_mut();
        self.initials_label = ptr::null_mut();
        self.avatar_image_view = ptr::null_mut();
        self.overlay_view = ptr::null_mut();
        self.parent_ns_view = ptr::null_mut();
        self.is_hidden = true;
        self.last_image_sig = None;
        self.last_image_upload_at = None;
        self.last_rendered_pill_rect = None;
        self.initials_hidden = true;
        self.pill_hidden = true;
    }
}

impl Drop for MacOsFullViewBotDockOverlay {
    fn drop(&mut self) {
        self.destroy();
    }
}
