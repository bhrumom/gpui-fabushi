// Native macOS Clipped Hardware CoreAnimation Scene Deck (`FabushiSceneDeckView`).
// Compiled with ARC (-fobjc-arc) on macOS via build.rs and linked against
// AppKit, Foundation, CoreGraphics, QuartzCore, ImageIO, and WebKit.
//
// Hosts pooled Swipe Feed `WKWebView` slots inside a single opaque, hardware-clipped
// (`masksToBounds = YES`) `NSView` container so:
// 1. Prewarming slots sit cleanly occluded at `zPosition = -10` behind opaque Active (`z = 0`)
//    or opaque `coverLayer` (`z = 10`) with `alphaValue = 1.0` (zero translucent blending over
//    GPUI's `CAMetalLayer`, while keeping non-empty `visibleRect` so WebKit `rAF` warms Frame 1).
// 2. Slide transitions execute via locked 120Hz WindowServer `CASpringAnimation` (`position.y`)
//    on both outgoing and incoming layers simultaneously with ZERO GPUI `cx.notify()` frames,
//    ZERO `AppShell` re-layouts, and ZERO hiding of warm `WKWebView`s.
// 3. Cold-boot poster/loading covers render inside an opaque native `CALayer` and crossfade
//    out smoothly in hardware (`CABasicAnimation`) the instant `FirstFrameReady` fires.

#import <Cocoa/Cocoa.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ImageIO/ImageIO.h>
#import <QuartzCore/QuartzCore.h>
#import <WebKit/WebKit.h>
#include <math.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

static const int32_t kFabushiSlotActive = 0;
static const int32_t kFabushiSlotPrewarming = 1;
static const int32_t kFabushiSlotParked = 2;

static NSString *const kFabushiSwipeAnimKey = @"fabushiSwipe";
static NSString *const kFabushiCoverFadeAnimKey = @"fabushiCoverFade";
static NSString *const kFabushiShimmerAnimKey = @"fabushiCoverShimmer";
static const uint32_t kFabushiDefaultSwipeDurationMs = 195;

static inline CGColorRef fabushi_srgb_cgcolor(CGFloat r, CGFloat g, CGFloat b, CGFloat a) {
    return [NSColor colorWithSRGBRed:r green:g blue:b alpha:a].CGColor;
}

static inline void fabushi_apply_trilinear_upscaling(CALayer *layer) {
    if (!layer) {
        return;
    }
    layer.magnificationFilter = kCAFilterTrilinear;
    layer.minificationFilter = kCAFilterTrilinear;
}

static inline void fabushi_opt_in_120hz_promotion(CAAnimation *anim) {
    if (!anim) {
        return;
    }
#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 120000
    if (@available(macOS 12.0, *)) {
        anim.preferredFrameRateRange = CAFrameRateRangeMake(60.0, 120.0, 120.0);
    }
#endif
}

static void fabushi_set_inactive_policy(NSView *view, NSInteger policy) {
    if (!view || ![view isKindOfClass:[WKWebView class]]) {
        return;
    }
    WKWebView *wv = (WKWebView *)view;
    WKPreferences *prefs = wv.configuration.preferences;
    if (!prefs) {
        return;
    }
    SEL sel = NSSelectorFromString(@"setInactiveSchedulingPolicy:");
    if ([prefs respondsToSelector:sel]) {
        void (*fn)(id, SEL, NSInteger) = (void (*)(id, SEL, NSInteger))[prefs methodForSelector:sel];
        if (fn != NULL) {
            fn(prefs, sel, policy);
        }
    }
}

static void fabushi_apply_layer_props(NSView *view, CGFloat zPos, BOOL opaque, BOOL drawsAsync) {
    if (!view) {
        return;
    }
    if (!view.wantsLayer) {
        view.wantsLayer = YES;
    }
    CALayer *layer = view.layer;
    if (!layer) {
        return;
    }
    layer.zPosition = zPos;
    layer.opaque = opaque;
    layer.drawsAsynchronously = drawsAsync;
    fabushi_apply_trilinear_upscaling(layer);
}

static void fabushi_apply_slot_role_locked(NSView *view, NSRect deckBounds, int32_t role) {
    if (!view) {
        return;
    }
    if (role == kFabushiSlotActive) {
        fabushi_set_inactive_policy(view, 2); // WKInactiveSchedulingPolicyNone
        if (!NSEqualRects(view.frame, deckBounds)) {
            view.frame = deckBounds;
        }
        if (view.isHidden) {
            view.hidden = NO;
        }
        view.alphaValue = 1.0;
        fabushi_apply_layer_props(view, 0.0, YES, NO);
    } else if (role == kFabushiSlotPrewarming) {
        fabushi_set_inactive_policy(view, 2); // WKInactiveSchedulingPolicyNone
        if (!NSEqualRects(view.frame, deckBounds)) {
            view.frame = deckBounds;
        }
        if (view.isHidden) {
            view.hidden = NO;
        }
        view.alphaValue = 1.0;
        fabushi_apply_layer_props(view, -10.0, YES, NO);
    } else {
        view.hidden = YES;
        view.alphaValue = 0.0;
        fabushi_apply_layer_props(view, -20.0, NO, NO);
        fabushi_set_inactive_policy(view, 0); // WKInactiveSchedulingPolicySuspend
    }
}

static CGImageRef fabushi_decode_cgimage_from_bytes(const uint8_t *bytes, size_t len) {
    if (bytes == NULL || len == 0) {
        return NULL;
    }
    NSData *data = [NSData dataWithBytes:bytes length:len];
    if (!data) {
        return NULL;
    }
    CGImageSourceRef src = CGImageSourceCreateWithData((__bridge CFDataRef)data, NULL);
    if (src == NULL) {
        return NULL;
    }
    CGImageRef img = CGImageSourceCreateImageAtIndex(src, 0, NULL);
    CFRelease(src);
    return img;
}

@interface FabushiSceneDeckView : NSView
@property (nonatomic, strong) CALayer *coverLayer;
@property (nonatomic, strong) CATextLayer *titleLayer;
@property (nonatomic, strong) CATextLayer *subtitleLayer;
@property (nonatomic, strong) CALayer *progressTrackLayer;
@property (nonatomic, strong) CALayer *progressBarLayer;
@property (nonatomic, weak) NSView *animatingOutgoingView;
@property (nonatomic, assign) uint64_t coverGeneration;
@property (nonatomic, assign) uint64_t swipeGeneration;
@property (nonatomic, assign) BOOL hasLastRect;
@property (nonatomic, assign) NSRect lastFrameRect;
@property (nonatomic, assign) BOOL lastVisible;
@property (nonatomic, assign) BOOL coverHasPosterImage;
- (void)ensureCoverLayerAttached;
- (void)layoutCoverSublayers;
- (void)stopCoverShimmer;
- (void)startCoverShimmerIfNeeded;
- (void)finalizePendingOutgoingIfDifferentFrom:(NSView *)keepA andView:(NSView *)keepB;
- (void)teardown;
@end

@implementation FabushiSceneDeckView

- (instancetype)initWithFrame:(NSRect)frameRect {
    self = [super initWithFrame:frameRect];
    if (self) {
        self.wantsLayer = YES;
        self.autoresizingMask = NSViewNotSizable;
        self.hidden = YES;

        CALayer *root = self.layer;
        if (root) {
            root.masksToBounds = YES;
            root.opaque = YES;
            root.backgroundColor = fabushi_srgb_cgcolor(5.0 / 255.0, 6.0 / 255.0, 11.0 / 255.0, 1.0);
        }

        CALayer *cover = [CALayer layer];
        cover.zPosition = 10.0;
        cover.opaque = YES;
        cover.masksToBounds = YES;
        cover.contentsGravity = kCAGravityResizeAspectFill;
        fabushi_apply_trilinear_upscaling(cover);
        cover.backgroundColor = fabushi_srgb_cgcolor(5.0 / 255.0, 6.0 / 255.0, 11.0 / 255.0, 1.0);
        cover.hidden = YES;
        cover.opacity = 1.0f;

        CATextLayer *title = [CATextLayer layer];
        title.alignmentMode = kCAAlignmentCenter;
        title.truncationMode = kCATruncationEnd;
        title.wrapped = NO;
        title.font = (__bridge CFTypeRef)[NSFont systemFontOfSize:19.0 weight:NSFontWeightBold];
        title.fontSize = 19.0;
        title.foregroundColor = fabushi_srgb_cgcolor(1.0, 1.0, 1.0, 1.0);

        CATextLayer *subtitle = [CATextLayer layer];
        subtitle.alignmentMode = kCAAlignmentCenter;
        subtitle.truncationMode = kCATruncationEnd;
        subtitle.wrapped = NO;
        subtitle.font = (__bridge CFTypeRef)[NSFont systemFontOfSize:13.0 weight:NSFontWeightMedium];
        subtitle.fontSize = 13.0;
        subtitle.foregroundColor = fabushi_srgb_cgcolor(203.0 / 255.0, 213.0 / 255.0, 225.0 / 255.0, 1.0);

        CALayer *track = [CALayer layer];
        track.cornerRadius = 2.0;
        track.masksToBounds = YES;
        track.backgroundColor = fabushi_srgb_cgcolor(1.0, 1.0, 1.0, 0.14);

        CALayer *bar = [CALayer layer];
        bar.cornerRadius = 2.0;
        bar.backgroundColor = fabushi_srgb_cgcolor(37.0 / 255.0, 244.0 / 255.0, 238.0 / 255.0, 0.92);
        [track addSublayer:bar];

        [cover addSublayer:title];
        [cover addSublayer:track];
        [cover addSublayer:subtitle];

        if (root) {
            [root addSublayer:cover];
        }

        _coverLayer = cover;
        _titleLayer = title;
        _subtitleLayer = subtitle;
        _progressTrackLayer = track;
        _progressBarLayer = bar;
        _coverGeneration = 0;
        _swipeGeneration = 0;
        _hasLastRect = NO;
        _lastFrameRect = NSZeroRect;
        _lastVisible = NO;
        _coverHasPosterImage = NO;
    }
    return self;
}

- (void)ensureCoverLayerAttached {
    if (!self.wantsLayer) {
        self.wantsLayer = YES;
    }
    CALayer *root = self.layer;
    if (!root) {
        return;
    }
    root.masksToBounds = YES;
    root.opaque = YES;
    if (!root.backgroundColor) {
        root.backgroundColor = fabushi_srgb_cgcolor(5.0 / 255.0, 6.0 / 255.0, 11.0 / 255.0, 1.0);
    }
    if (self.coverLayer) {
        fabushi_apply_trilinear_upscaling(self.coverLayer);
        if (self.coverLayer.superlayer != root) {
            [root addSublayer:self.coverLayer];
        }
    }
}

- (void)viewDidMoveToSuperview {
    [super viewDidMoveToSuperview];
    if (self.superview != nil) {
        [self ensureCoverLayerAttached];
    }
}

- (BOOL)isFlipped {
    return NO;
}

- (BOOL)acceptsFirstResponder {
    return NO;
}

- (NSView *)hitTest:(NSPoint)point {
    if (self.isHidden || self.alphaValue <= 0.01) {
        return nil;
    }
    NSPoint localPoint = [self convertPoint:point fromView:self.superview];
    if (!NSPointInRect(localPoint, self.bounds)) {
        return nil;
    }
    // While the cold-boot cover/poster layer is visible, let scroll-wheel and clicks pass
    // straight through to GPUIView so the user can immediately scroll past loading slides
    // and interact with popovers cleanly.
    if (self.coverLayer && !self.coverLayer.hidden && self.coverLayer.opacity > 0.5f) {
        return nil;
    }
    for (NSView *sub in [self.subviews reverseObjectEnumerator]) {
        if (sub.isHidden) {
            continue;
        }
        NSView *hit = [sub hitTest:localPoint];
        if (hit != nil) {
            return hit;
        }
    }
    return nil;
}

- (CGFloat)resolvedBackingScale {
    CGFloat scale = self.window.backingScaleFactor;
    if (scale <= 0.5) {
        scale = [NSScreen mainScreen].backingScaleFactor;
    }
    return scale > 0.5 ? scale : 2.0;
}

- (void)layoutCoverSublayers {
    [self ensureCoverLayerAttached];
    NSRect b = self.bounds;
    if (b.size.width < 2.0 || b.size.height < 2.0 || !self.coverLayer) {
        return;
    }
    CGFloat scale = [self resolvedBackingScale];
    if (!NSEqualRects(self.coverLayer.frame, b)) {
        self.coverLayer.frame = b;
    }
    self.coverLayer.contentsScale = scale;

    CGFloat w = b.size.width;
    CGFloat h = b.size.height;
    CGFloat centerY = h * 0.5;
    CGFloat textW = fmin(520.0, fmax(120.0, w - 48.0));
    CGFloat textX = floor((w - textW) * 0.5);

    // Unflipped CoreAnimation coordinates (+Y is upward): title above bar above subtitle.
    self.titleLayer.contentsScale = scale;
    self.titleLayer.frame = CGRectMake(textX, floor(centerY + 14.0), textW, 28.0);

    CGFloat trackW = fmin(220.0, fmax(80.0, w - 64.0));
    CGFloat trackX = floor((w - trackW) * 0.5);
    self.progressTrackLayer.frame = CGRectMake(trackX, floor(centerY - 2.0), trackW, 4.0);
    self.progressBarLayer.frame = CGRectMake(0.0, 0.0, floor(trackW * 0.42), 4.0);

    self.subtitleLayer.contentsScale = scale;
    self.subtitleLayer.frame = CGRectMake(textX, floor(centerY - 34.0), textW, 22.0);
}

- (void)stopCoverShimmer {
    if (self.progressBarLayer) {
        [self.progressBarLayer removeAnimationForKey:kFabushiShimmerAnimKey];
    }
}

- (void)startCoverShimmerIfNeeded {
    if (!self.progressTrackLayer || !self.progressBarLayer || self.coverHasPosterImage) {
        [self stopCoverShimmer];
        return;
    }
    if (!self.coverLayer || self.coverLayer.hidden) {
        [self stopCoverShimmer];
        return;
    }
    CGFloat trackW = self.progressTrackLayer.bounds.size.width;
    CGFloat barW = self.progressBarLayer.bounds.size.width;
    if (trackW <= barW + 2.0) {
        return;
    }
    if ([self.progressBarLayer animationForKey:kFabushiShimmerAnimKey] != nil) {
        return;
    }
    CGFloat halfBar = barW * 0.5;
    CABasicAnimation *anim = [CABasicAnimation animationWithKeyPath:@"position.x"];
    anim.fromValue = @(halfBar);
    anim.toValue = @(trackW - halfBar);
    anim.duration = 1.05;
    anim.autoreverses = YES;
    anim.repeatCount = HUGE_VALF;
    anim.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseInEaseOut];
    fabushi_opt_in_120hz_promotion(anim);
    [self.progressBarLayer addAnimation:anim forKey:kFabushiShimmerAnimKey];
}

- (void)finalizePendingOutgoingIfDifferentFrom:(NSView *)keepA andView:(NSView *)keepB {
    NSView *prevOut = self.animatingOutgoingView;
    self.animatingOutgoingView = nil;
    if (prevOut && prevOut != keepA && prevOut != keepB) {
        if (prevOut.layer) {
            [prevOut.layer removeAnimationForKey:kFabushiSwipeAnimKey];
        }
        fabushi_apply_slot_role_locked(prevOut, self.bounds, kFabushiSlotParked);
    }
}

- (void)teardown {
    self.coverGeneration += 1;
    self.swipeGeneration += 1;
    [self stopCoverShimmer];
    if (self.coverLayer) {
        [self.coverLayer removeAllAnimations];
        self.coverLayer.contents = nil;
        self.coverLayer.hidden = YES;
    }
    for (NSView *sub in [self.subviews copy]) {
        if (sub.layer) {
            [sub.layer removeAnimationForKey:kFabushiSwipeAnimKey];
        }
    }
    self.animatingOutgoingView = nil;
    [self removeFromSuperview];
}

@end

static CASpringAnimation *fabushi_make_swipe_spring(CGFloat fromY, CGFloat toY, uint32_t duration_ms) {
    CASpringAnimation *spring = [CASpringAnimation animationWithKeyPath:@"position.y"];
    spring.stiffness = 460.0;
    spring.damping = 40.0;
    spring.mass = 1.0;
    spring.initialVelocity = 0.0;
    spring.fromValue = @(fromY);
    spring.toValue = @(toY);
    CFTimeInterval dur = (duration_ms > 0)
        ? ((CFTimeInterval)duration_ms / 1000.0)
        : ((CFTimeInterval)kFabushiDefaultSwipeDurationMs / 1000.0);
    if (dur < 0.14) {
        dur = 0.14;
    } else if (dur > 0.45) {
        dur = 0.45;
    }
    spring.duration = dur;
    fabushi_opt_in_120hz_promotion(spring);
    return spring;
}

static void fabushi_populate_cover_locked(
    FabushiSceneDeckView *deck,
    const uint8_t *poster_bytes,
    size_t poster_len,
    const char *title_utf8,
    const char *subtitle_utf8
) {
    CGImageRef cgImg = fabushi_decode_cgimage_from_bytes(poster_bytes, poster_len);
    if (cgImg != NULL) {
        deck.coverLayer.contents = (__bridge id)cgImg;
        CGImageRelease(cgImg);
        deck.coverHasPosterImage = YES;
        deck.titleLayer.hidden = YES;
        deck.subtitleLayer.hidden = YES;
        deck.progressTrackLayer.hidden = YES;
        [deck stopCoverShimmer];
    } else {
        deck.coverLayer.contents = nil;
        deck.coverHasPosterImage = NO;
        NSString *title = (title_utf8 && title_utf8[0] != '\0')
            ? [NSString stringWithUTF8String:title_utf8]
            : @"";
        NSString *subtitle = (subtitle_utf8 && subtitle_utf8[0] != '\0')
            ? [NSString stringWithUTF8String:subtitle_utf8]
            : @"";
        deck.titleLayer.string = title ?: @"";
        deck.subtitleLayer.string = subtitle ?: @"";
        deck.titleLayer.hidden = (title.length == 0);
        deck.subtitleLayer.hidden = (subtitle.length == 0);
        deck.progressTrackLayer.hidden = NO;
    }
    [deck layoutCoverSublayers];
}

// ============================================================================
// C FFI Entrypoints (called on macOS main thread from macos_wkwebview.rs)
// ============================================================================

void *fabushi_scene_deck_create(void *parent_ns_view_ptr) {
    if (parent_ns_view_ptr == NULL) {
        return NULL;
    }
    @autoreleasepool {
        NSView *parent = (__bridge NSView *)parent_ns_view_ptr;
        if (![parent isKindOfClass:[NSView class]]) {
            return NULL;
        }
        FabushiSceneDeckView *deck = [[FabushiSceneDeckView alloc] initWithFrame:NSZeroRect];
        if (!deck) {
            return NULL;
        }
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        [parent addSubview:deck positioned:NSWindowBelow relativeTo:nil];
        [CATransaction commit];
        return (__bridge_retained void *)deck;
    }
}

void fabushi_scene_deck_destroy(void *deck_ptr) {
    if (deck_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        FabushiSceneDeckView *deck = (__bridge_transfer FabushiSceneDeckView *)deck_ptr;
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        [deck teardown];
        [CATransaction commit];
    }
}

void fabushi_scene_deck_sync_frame(
    void *deck_ptr,
    double x,
    double y,
    double width,
    double height,
    int32_t visible
) {
    if (deck_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        FabushiSceneDeckView *deck = (__bridge FabushiSceneDeckView *)deck_ptr;
        NSView *parent = deck.superview;
        if (!parent) {
            return;
        }
        BOOL wantVisible = (visible != 0) && (width >= 2.0) && (height >= 2.0);
        NSRect parentBounds = parent.bounds;
        CGFloat appkitX = parentBounds.origin.x + (CGFloat)x;
        CGFloat appkitY = parent.isFlipped
            ? (parentBounds.origin.y + (CGFloat)y)
            : fmax(0.0, parentBounds.origin.y + parentBounds.size.height - (CGFloat)y - (CGFloat)height);
        NSRect targetRect = NSMakeRect(appkitX, appkitY, fmax(0.0, (CGFloat)width), fmax(0.0, (CGFloat)height));

        BOOL frameChanged = !deck.hasLastRect
            || fabs(deck.lastFrameRect.origin.x - targetRect.origin.x) >= 0.5
            || fabs(deck.lastFrameRect.origin.y - targetRect.origin.y) >= 0.5
            || fabs(deck.lastFrameRect.size.width - targetRect.size.width) >= 0.5
            || fabs(deck.lastFrameRect.size.height - targetRect.size.height) >= 0.5;
        BOOL visChanged = !deck.hasLastRect || (deck.lastVisible != wantVisible);
        if (!frameChanged && !visChanged) {
            return;
        }

        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        if (frameChanged && width >= 2.0 && height >= 2.0) {
            deck.frame = targetRect;
            deck.lastFrameRect = targetRect;
            NSRect localBounds = deck.bounds;
            for (NSView *sub in deck.subviews) {
                if (!NSEqualRects(sub.frame, localBounds)) {
                    sub.frame = localBounds;
                }
            }
            [deck layoutCoverSublayers];
        }
        deck.hidden = !wantVisible;
        if (wantVisible) {
            [deck startCoverShimmerIfNeeded];
        } else {
            [deck stopCoverShimmer];
        }
        deck.lastVisible = wantVisible;
        deck.hasLastRect = YES;
        [CATransaction commit];
    }
}

void fabushi_scene_apply_trilinear_filter(void *webview_ptr) {
    if (webview_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        NSView *wv = (__bridge NSView *)webview_ptr;
        if (![wv isKindOfClass:[NSView class]]) {
            return;
        }
        if (!wv.wantsLayer) {
            wv.wantsLayer = YES;
        }
        fabushi_apply_trilinear_upscaling(wv.layer);
    }
}

void fabushi_scene_deck_attach_webview(void *deck_ptr, void *webview_ptr) {
    if (deck_ptr == NULL || webview_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        FabushiSceneDeckView *deck = (__bridge FabushiSceneDeckView *)deck_ptr;
        NSView *wv = (__bridge NSView *)webview_ptr;
        if (![wv isKindOfClass:[NSView class]]) {
            return;
        }
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        if (wv.superview != deck) {
            if (wv.superview != nil) {
                [wv removeFromSuperview];
            }
            wv.wantsLayer = YES;
            wv.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
            if (deck.bounds.size.width >= 2.0 && deck.bounds.size.height >= 2.0) {
                wv.frame = deck.bounds;
            }
            fabushi_apply_slot_role_locked(wv, deck.bounds, kFabushiSlotParked);
            [deck addSubview:wv positioned:NSWindowBelow relativeTo:nil];
        } else {
            wv.wantsLayer = YES;
            fabushi_apply_trilinear_upscaling(wv.layer);
            if (deck.bounds.size.width >= 2.0 && deck.bounds.size.height >= 2.0) {
                wv.frame = deck.bounds;
            }
        }
        [CATransaction commit];
    }
}

void fabushi_scene_deck_set_slot_presentation(
    void *deck_ptr,
    void *webview_ptr,
    int32_t role
) {
    if (deck_ptr == NULL || webview_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        FabushiSceneDeckView *deck = (__bridge FabushiSceneDeckView *)deck_ptr;
        NSView *wv = (__bridge NSView *)webview_ptr;
        if (![wv isKindOfClass:[NSView class]]) {
            return;
        }
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        if (wv.superview != deck) {
            if (wv.superview != nil) {
                [wv removeFromSuperview];
            }
            wv.wantsLayer = YES;
            [deck addSubview:wv positioned:NSWindowBelow relativeTo:nil];
        }
        if (wv.layer) {
            [wv.layer removeAnimationForKey:kFabushiSwipeAnimKey];
        }
        if (deck.animatingOutgoingView == wv) {
            deck.animatingOutgoingView = nil;
        }
        fabushi_apply_slot_role_locked(wv, deck.bounds, role);
        [CATransaction commit];
    }
}

void fabushi_scene_deck_set_cover_state(
    void *deck_ptr,
    const uint8_t *poster_bytes,
    size_t poster_len,
    const char *title_utf8,
    const char *subtitle_utf8,
    int32_t visible
) {
    if (deck_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        FabushiSceneDeckView *deck = (__bridge FabushiSceneDeckView *)deck_ptr;
        // Never abruptly cancel an active 90ms crossfade reveal when sync_native_wkwebview
        // asks to hide the cover layer on the next frame.
        if (visible == 0
            && deck.coverLayer != nil
            && [deck.coverLayer animationForKey:kFabushiCoverFadeAnimKey] != nil) {
            return;
        }
        BOOL swipeInFlightOnCover = (deck.coverLayer != nil)
            && ([deck.coverLayer animationForKey:kFabushiSwipeAnimKey] != nil);
        deck.coverGeneration += 1;
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        [deck.coverLayer removeAnimationForKey:kFabushiCoverFadeAnimKey];
        if (visible == 0 || !swipeInFlightOnCover) {
            [deck.coverLayer removeAnimationForKey:kFabushiSwipeAnimKey];
        }
        if (visible != 0) {
            fabushi_populate_cover_locked(deck, poster_bytes, poster_len, title_utf8, subtitle_utf8);
            deck.coverLayer.zPosition = 10.0;
            deck.coverLayer.opacity = 1.0f;
            deck.coverLayer.hidden = NO;
            [deck startCoverShimmerIfNeeded];
        } else {
            deck.coverLayer.hidden = YES;
            deck.coverLayer.opacity = 0.0f;
            deck.coverLayer.contents = nil;
            deck.coverHasPosterImage = NO;
            [deck stopCoverShimmer];
        }
        [CATransaction commit];
    }
}

void fabushi_scene_deck_reveal_active_crossfade(
    void *deck_ptr,
    uint32_t duration_ms
) {
    if (deck_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        FabushiSceneDeckView *deck = (__bridge FabushiSceneDeckView *)deck_ptr;
        CALayer *cover = deck.coverLayer;
        if (!cover || cover.hidden) {
            return;
        }
        uint64_t expectedGen = deck.coverGeneration + 1;
        deck.coverGeneration = expectedGen;
        CFTimeInterval dur = (duration_ms > 0) ? ((CFTimeInterval)duration_ms / 1000.0) : 0.09;
        if (dur < 0.03) {
            dur = 0.03;
        } else if (dur > 0.35) {
            dur = 0.35;
        }

        __weak FabushiSceneDeckView *weakDeck = deck;
        [CATransaction begin];
        [CATransaction setCompletionBlock:^{
            FabushiSceneDeckView *strongDeck = weakDeck;
            if (!strongDeck || strongDeck.coverGeneration != expectedGen) {
                return;
            }
            [CATransaction begin];
            [CATransaction setDisableActions:YES];
            strongDeck.coverLayer.hidden = YES;
            strongDeck.coverLayer.opacity = 0.0f;
            strongDeck.coverLayer.contents = nil;
            strongDeck.coverHasPosterImage = NO;
            [strongDeck stopCoverShimmer];
            [CATransaction commit];
        }];

        CALayer *pres = (CALayer *)cover.presentationLayer;
        float startOpacity = pres ? pres.opacity : cover.opacity;
        CABasicAnimation *fade = [CABasicAnimation animationWithKeyPath:@"opacity"];
        fade.fromValue = @(startOpacity);
        fade.toValue = @(0.0f);
        fade.duration = dur;
        fade.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseOut];
        fade.removedOnCompletion = YES;
        fabushi_opt_in_120hz_promotion(fade);

        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        cover.opacity = 0.0f;
        [CATransaction commit];

        [cover addAnimation:fade forKey:kFabushiCoverFadeAnimKey];
        [CATransaction commit];
    }
}

void fabushi_scene_deck_animate_swipe(
    void *deck_ptr,
    void *outgoing_webview_ptr,
    void *incoming_webview_ptr,
    int32_t direction,
    const uint8_t *incoming_poster_bytes,
    size_t incoming_poster_len,
    const char *fallback_title_utf8,
    const char *fallback_subtitle_utf8,
    uint32_t duration_ms
) {
    if (deck_ptr == NULL) {
        return;
    }
    @autoreleasepool {
        FabushiSceneDeckView *deck = (__bridge FabushiSceneDeckView *)deck_ptr;
        NSView *outgoing = outgoing_webview_ptr ? (__bridge NSView *)outgoing_webview_ptr : nil;
        NSView *incoming = incoming_webview_ptr ? (__bridge NSView *)incoming_webview_ptr : nil;
        if (outgoing && ![outgoing isKindOfClass:[NSView class]]) {
            outgoing = nil;
        }
        if (incoming && ![incoming isKindOfClass:[NSView class]]) {
            incoming = nil;
        }
        if (outgoing == incoming) {
            outgoing = nil;
        }

        NSRect b = deck.bounds;
        CGFloat H = b.size.height;
        int32_t dirSign = (direction < 0) ? -1 : 1;

        uint64_t expectedSwipeGen = deck.swipeGeneration + 1;
        deck.swipeGeneration = expectedSwipeGen;

        // If deck has no measurable height yet or direction is 0, apply resting state atomically.
        if (H < 4.0 || direction == 0) {
            [CATransaction begin];
            [CATransaction setDisableActions:YES];
            [deck finalizePendingOutgoingIfDifferentFrom:outgoing andView:incoming];
            if (outgoing) {
                if (outgoing.layer) {
                    [outgoing.layer removeAnimationForKey:kFabushiSwipeAnimKey];
                }
                fabushi_apply_slot_role_locked(outgoing, b, kFabushiSlotParked);
            }
            if (incoming) {
                if (incoming.layer) {
                    [incoming.layer removeAnimationForKey:kFabushiSwipeAnimKey];
                }
                fabushi_apply_slot_role_locked(incoming, b, kFabushiSlotActive);
                deck.coverGeneration += 1;
                deck.coverLayer.hidden = YES;
                deck.coverLayer.opacity = 0.0f;
                [deck stopCoverShimmer];
            } else {
                deck.coverGeneration += 1;
                fabushi_populate_cover_locked(
                    deck,
                    incoming_poster_bytes,
                    incoming_poster_len,
                    fallback_title_utf8,
                    fallback_subtitle_utf8
                );
                deck.coverLayer.zPosition = 10.0;
                deck.coverLayer.opacity = 1.0f;
                deck.coverLayer.hidden = NO;
                [deck startCoverShimmerIfNeeded];
            }
            [CATransaction commit];
            return;
        }

        // Determine CoreAnimation Y axis orientation (`geometryFlipped == YES` => +Y is downward).
        CGFloat yAxisSign = (deck.layer && deck.layer.geometryFlipped) ? 1.0 : -1.0;
        CGFloat travelY = (CGFloat)dirSign * yAxisSign * H;

        CALayer *incomingLayer = nil;
        CALayer *outgoingLayer = nil;

        [CATransaction begin];
        [CATransaction setDisableActions:YES];

        // Finalize any earlier mid-flight outgoing view so rapid swipes never leave orphans.
        [deck finalizePendingOutgoingIfDifferentFrom:outgoing andView:incoming];

        if (outgoing) {
            if (outgoing.superview != deck) {
                if (outgoing.superview != nil) {
                    [outgoing removeFromSuperview];
                }
                outgoing.wantsLayer = YES;
                [deck addSubview:outgoing positioned:NSWindowBelow relativeTo:nil];
            }
            outgoing.wantsLayer = YES;
            outgoingLayer = outgoing.layer;
            if (outgoingLayer) {
                [outgoingLayer removeAnimationForKey:kFabushiSwipeAnimKey];
            }
            outgoing.frame = b;
            outgoing.hidden = NO;
            outgoing.alphaValue = 1.0;
            fabushi_apply_layer_props(outgoing, 0.0, YES, NO);
            deck.animatingOutgoingView = outgoing;
        }

        if (incoming) {
            // Warm live WKWebView: hide coverLayer immediately and glide incoming live 3D view!
            deck.coverGeneration += 1;
            [deck.coverLayer removeAnimationForKey:kFabushiCoverFadeAnimKey];
            [deck.coverLayer removeAnimationForKey:kFabushiSwipeAnimKey];
            deck.coverLayer.hidden = YES;
            deck.coverLayer.opacity = 0.0f;
            deck.coverLayer.contents = nil;
            deck.coverHasPosterImage = NO;
            [deck stopCoverShimmer];

            if (incoming.superview != deck) {
                if (incoming.superview != nil) {
                    [incoming removeFromSuperview];
                }
                incoming.wantsLayer = YES;
                [deck addSubview:incoming positioned:NSWindowBelow relativeTo:nil];
            }
            incoming.wantsLayer = YES;
            incomingLayer = incoming.layer;
            if (incomingLayer) {
                [incomingLayer removeAnimationForKey:kFabushiSwipeAnimKey];
            }
            fabushi_apply_slot_role_locked(incoming, b, kFabushiSlotActive);
            // Keep incoming strictly above outgoing during the glide.
            fabushi_apply_layer_props(incoming, 1.0, YES, NO);
        } else {
            // Cold incoming slide: glide crisp hardware poster or dark loading card into view.
            deck.coverGeneration += 1;
            [deck.coverLayer removeAnimationForKey:kFabushiCoverFadeAnimKey];
            [deck.coverLayer removeAnimationForKey:kFabushiSwipeAnimKey];
            fabushi_populate_cover_locked(
                deck,
                incoming_poster_bytes,
                incoming_poster_len,
                fallback_title_utf8,
                fallback_subtitle_utf8
            );
            deck.coverLayer.zPosition = 10.0;
            deck.coverLayer.opacity = 1.0f;
            deck.coverLayer.hidden = NO;
            [deck startCoverShimmerIfNeeded];
            incomingLayer = deck.coverLayer;
        }
        [CATransaction commit];

        __weak FabushiSceneDeckView *weakDeck = deck;
        __weak NSView *weakOutgoing = outgoing;
        __weak NSView *weakIncoming = incoming;

        [CATransaction begin];
        [CATransaction setCompletionBlock:^{
            FabushiSceneDeckView *strongDeck = weakDeck;
            if (!strongDeck || strongDeck.swipeGeneration != expectedSwipeGen) {
                return;
            }
            NSView *strongOut = weakOutgoing;
            NSView *strongIn = weakIncoming;
            [CATransaction begin];
            [CATransaction setDisableActions:YES];
            if (strongOut) {
                if (strongOut.layer) {
                    [strongOut.layer removeAnimationForKey:kFabushiSwipeAnimKey];
                }
                fabushi_apply_slot_role_locked(strongOut, strongDeck.bounds, kFabushiSlotParked);
                if (strongDeck.animatingOutgoingView == strongOut) {
                    strongDeck.animatingOutgoingView = nil;
                }
            }
            if (strongIn) {
                if (strongIn.layer) {
                    [strongIn.layer removeAnimationForKey:kFabushiSwipeAnimKey];
                }
                strongIn.frame = strongDeck.bounds;
                fabushi_apply_layer_props(strongIn, 0.0, YES, NO);
            }
            [CATransaction commit];
        }];

        if (outgoingLayer) {
            CGFloat baseY = outgoingLayer.position.y;
            CASpringAnimation *outAnim = fabushi_make_swipe_spring(baseY, baseY - travelY, duration_ms);
            outAnim.fillMode = kCAFillModeForwards;
            outAnim.removedOnCompletion = NO;
            [outgoingLayer addAnimation:outAnim forKey:kFabushiSwipeAnimKey];
        }
        if (incomingLayer) {
            CGFloat baseY = incomingLayer.position.y;
            CASpringAnimation *inAnim = fabushi_make_swipe_spring(baseY + travelY, baseY, duration_ms);
            inAnim.fillMode = kCAFillModeBackwards;
            inAnim.removedOnCompletion = YES;
            [incomingLayer addAnimation:inAnim forKey:kFabushiSwipeAnimKey];
        }

        [CATransaction commit];
    }
}
