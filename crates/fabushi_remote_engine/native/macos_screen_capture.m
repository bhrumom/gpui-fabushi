#import <Foundation/Foundation.h>
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ImageIO/ImageIO.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Security/Security.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Vision/Vision.h>
#import <Carbon/Carbon.h>
#import <mach-o/dyld.h>
#include <dlfcn.h>
#include <errno.h>
#include <libproc.h>
#include <math.h>
#include <pthread.h>
#include <stdint.h>
#include <stdbool.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#include <sys/sysctl.h>
#include <time.h>
#include <unistd.h>

static const int64_t FABUSHI_EVENT_TAG_VALUE = 0x05C7D1FELL;
static bool fabushi_sck_draw_visible_flag(void);
static NSSet<NSNumber *> *fabushi_active_draw_overlay_window_numbers(void);
static NSSet<NSNumber *> *fabushi_self_auxiliary_modal_window_numbers(void);
bool fabushi_is_self_auxiliary_modal_window(uint32_t window_id);

@interface FabushiSckShotBox : NSObject
@property (nonatomic, assign) BOOL timedOut;
@property (nonatomic, assign) CGImageRef capturedImage;
@property (nonatomic, strong) NSError *shotErr;
@end

@implementation FabushiSckShotBox
@end

// Status codes returned by fabushi_sck_capture_display, fabushi_sck_probe_access,
// persistent SCStream window stream helpers, and Vision OCR.
enum {
    FABUSHI_SCK_OK = 0,
    FABUSHI_SCK_PERMISSION_DENIED = 1,
    FABUSHI_SCK_UNAVAILABLE = 2,
    FABUSHI_SCK_NOT_FOUND = 3,
    FABUSHI_SCK_ERROR = 4,
    FABUSHI_SCK_NO_NEW_FRAME = 5,
};

// Format enum matching Rust CaptureFormat (plus internal straight-alpha RGBA8)
enum {
    FABUSHI_FMT_PNG = 0,
    FABUSHI_FMT_JPEG = 1,
    FABUSHI_FMT_BGRA8 = 2,
    FABUSHI_FMT_RGBA8 = 3,
};

typedef struct {
    int32_t status;
    uint32_t width;
    uint32_t height;
    uint8_t *data;
    size_t data_len;
    char error_msg[512];
} FabushiSckCaptureResultC;

typedef struct {
    bool is_adhoc;
    bool is_app_bundle;
    char cdhash_hex[128];
    char bundle_id[256];
    char bundle_path[1024];
    char executable_path[1024];
    char team_id[128];
} FabushiMacSigningInfoC;

static void fabushi_copy_cstr(char *dst, size_t dst_size, NSString *src) {
    if (!dst || dst_size == 0) {
        return;
    }
    dst[0] = '\0';
    if (!src) {
        return;
    }
    const char *utf8 = [src UTF8String];
    if (!utf8) {
        return;
    }
    strlcpy(dst, utf8, dst_size);
}

static bool fabushi_is_tcc_denied_error(NSError *error) {
    if (!error) {
        return false;
    }
    // SCStreamErrorUserDeclined == -3801, SCStreamErrorFailedToStart == -3804,
    // SCStreamErrorMissingEntitlements == -3803
    if ([error.domain isEqualToString:@"com.apple.ScreenCaptureKit.SCStreamErrorDomain"] ||
        [error.domain containsString:@"SCStreamErrorDomain"]) {
        if (error.code == -3801 || error.code == -3803) {
            return true;
        }
    }
    NSString *desc = [[error localizedDescription] lowercaseString] ?: @"";
    if ([desc containsString:@"declined"] ||
        [desc containsString:@"tcc"] ||
        [desc containsString:@"permission"] ||
        [desc containsString:@"not authorized"] ||
        [desc containsString:@"拒绝"]) {
        return true;
    }
    return false;
}

static bool fabushi_encode_cgimage(
    CGImageRef image,
    int32_t format,
    uint8_t jpeg_quality,
    uint8_t **out_data,
    size_t *out_len,
    uint32_t *out_width,
    uint32_t *out_height,
    char *err_buf,
    size_t err_buf_len
) {
    if (!image) {
        strlcpy(err_buf, "CGImageRef was NULL", err_buf_len);
        return false;
    }
    size_t width = CGImageGetWidth(image);
    size_t height = CGImageGetHeight(image);
    if (width == 0 || height == 0) {
        strlcpy(err_buf, "Captured CGImage has zero dimensions", err_buf_len);
        return false;
    }
    *out_width = (uint32_t)width;
    *out_height = (uint32_t)height;

    if (format == FABUSHI_FMT_BGRA8) {
        size_t bytes_per_row = width * 4;
        size_t total_bytes = bytes_per_row * height;
        uint8_t *buf = (uint8_t *)malloc(total_bytes);
        if (!buf) {
            strlcpy(err_buf, "Out of memory allocating BGRA8 buffer", err_buf_len);
            return false;
        }
        CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
        CGBitmapInfo bitmapInfo = kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little;
        CGContextRef ctx = CGBitmapContextCreate(buf, width, height, 8, bytes_per_row, cs, bitmapInfo);
        CGColorSpaceRelease(cs);
        if (!ctx) {
            free(buf);
            strlcpy(err_buf, "Failed to create BGRA8 CGBitmapContext", err_buf_len);
            return false;
        }
        CGContextDrawImage(ctx, CGRectMake(0, 0, (CGFloat)width, (CGFloat)height), image);
        CGContextRelease(ctx);
        *out_data = buf;
        *out_len = total_bytes;
        return true;
    }

    CFMutableDataRef mutableData = CFDataCreateMutable(kCFAllocatorDefault, 0);
    if (!mutableData) {
        strlcpy(err_buf, "CFDataCreateMutable failed", err_buf_len);
        return false;
    }

    CFStringRef uti = (format == FABUSHI_FMT_PNG) ? CFSTR("public.png") : CFSTR("public.jpeg");
    CGImageDestinationRef dest = CGImageDestinationCreateWithData(mutableData, uti, 1, NULL);
    if (!dest) {
        CFRelease(mutableData);
        strlcpy(err_buf, "CGImageDestinationCreateWithData failed", err_buf_len);
        return false;
    }

    NSDictionary *props = nil;
    if (format == FABUSHI_FMT_JPEG) {
        double q = ((double)(jpeg_quality < 10 ? 10 : (jpeg_quality > 100 ? 100 : jpeg_quality))) / 100.0;
        props = @{ (__bridge NSString *)kCGImageDestinationLossyCompressionQuality: @(q) };
    }

    CGImageDestinationAddImage(dest, image, (__bridge CFDictionaryRef)props);
    bool finalized = CGImageDestinationFinalize(dest);
    CFRelease(dest);
    if (!finalized) {
        CFRelease(mutableData);
        strlcpy(err_buf, "CGImageDestinationFinalize failed", err_buf_len);
        return false;
    }

    CFIndex len = CFDataGetLength(mutableData);
    if (len <= 0) {
        CFRelease(mutableData);
        strlcpy(err_buf, "Encoded image buffer is empty", err_buf_len);
        return false;
    }

    uint8_t *copy = (uint8_t *)malloc((size_t)len);
    if (!copy) {
        CFRelease(mutableData);
        strlcpy(err_buf, "Out of memory copying encoded image bytes", err_buf_len);
        return false;
    }
    memcpy(copy, CFDataGetBytePtr(mutableData), (size_t)len);
    CFRelease(mutableData);

    *out_data = copy;
    *out_len = (size_t)len;
    return true;
}

void fabushi_sck_free_buffer(uint8_t *ptr) {
    if (ptr) {
        free(ptr);
    }
}

int32_t fabushi_sck_probe_access(char *err_buf, size_t err_buf_len) {
    if (err_buf && err_buf_len > 0) {
        err_buf[0] = '\0';
    }
    @autoreleasepool {
        // Never invoke SCShareableContent when TCC preflight is denied: on macOS 15+/27,
        // replayd escalates to a non-preflight TCCAccessRequest and pops up the OS consent
        // dialog even when our own permission modal is open.
        if (!CGPreflightScreenCaptureAccess()) {
            if (err_buf && err_buf_len > 0) {
                strlcpy(
                    err_buf,
                    "Screen Recording permission not granted (CGPreflightScreenCaptureAccess=false)",
                    err_buf_len
                );
            }
            return FABUSHI_SCK_PERMISSION_DENIED;
        }
        if (@available(macOS 12.3, *)) {
            Class scContentCls = NSClassFromString(@"SCShareableContent");
            if (!scContentCls) {
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "SCShareableContent unavailable at runtime", err_buf_len);
                }
                return FABUSHI_SCK_UNAVAILABLE;
            }

            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            __block int32_t result = FABUSHI_SCK_ERROR;
            __block NSString *errStr = nil;

            [SCShareableContent getShareableContentExcludingDesktopWindows:YES
                                                       onScreenWindowsOnly:YES
                                                         completionHandler:^(SCShareableContent * _Nullable content, NSError * _Nullable error) {
                if (error) {
                    errStr = [NSString stringWithFormat:@"%@ (%ld): %@",
                              error.domain ?: @"SCStreamErrorDomain",
                              (long)error.code,
                              error.localizedDescription ?: @"unknown error"];
                    result = fabushi_is_tcc_denied_error(error)
                        ? FABUSHI_SCK_PERMISSION_DENIED
                        : FABUSHI_SCK_ERROR;
                } else if (content && content.displays.count > 0) {
                    result = FABUSHI_SCK_OK;
                } else {
                    errStr = @"SCShareableContent returned no displays";
                    result = FABUSHI_SCK_NOT_FOUND;
                }
                dispatch_semaphore_signal(sem);
            }];

            long wait_rc = dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(1800 * NSEC_PER_MSEC)));
            if (wait_rc != 0) {
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "SCShareableContent probe timed out", err_buf_len);
                }
                return FABUSHI_SCK_ERROR;
            }
            if (errStr && err_buf && err_buf_len > 0) {
                fabushi_copy_cstr(err_buf, err_buf_len, errStr);
            }
            return result;
        }
        if (err_buf && err_buf_len > 0) {
            strlcpy(err_buf, "ScreenCaptureKit requires macOS 12.3+", err_buf_len);
        }
        return FABUSHI_SCK_UNAVAILABLE;
    }
}

FabushiSckCaptureResultC fabushi_sck_capture_display_ex(
    uint32_t target_display_id,
    uint32_t display_index,
    int32_t format,
    uint8_t jpeg_quality,
    uint32_t max_width,
    uint32_t max_height,
    bool include_cursor
) {
    FabushiSckCaptureResultC out;
    memset(&out, 0, sizeof(out));
    out.status = FABUSHI_SCK_UNAVAILABLE;

    @autoreleasepool {
        // Guard before calling SCShareableContent so missing Screen Recording permission
        // returns PermissionDenied cleanly instead of triggering macOS's intrusive OS popup.
        if (!CGPreflightScreenCaptureAccess()) {
            strlcpy(
                out.error_msg,
                "Screen Recording permission not granted (CGPreflightScreenCaptureAccess=false)",
                sizeof(out.error_msg)
            );
            out.status = FABUSHI_SCK_PERMISSION_DENIED;
            return out;
        }
        if (@available(macOS 14.0, *)) {
            Class scContentCls = NSClassFromString(@"SCShareableContent");
            Class scShotCls = NSClassFromString(@"SCScreenshotManager");
            if (!scContentCls || !scShotCls) {
                strlcpy(out.error_msg, "ScreenCaptureKit SCScreenshotManager unavailable", sizeof(out.error_msg));
                out.status = FABUSHI_SCK_UNAVAILABLE;
                return out;
            }

            dispatch_semaphore_t contentSem = dispatch_semaphore_create(0);
            __block SCShareableContent *capturedContent = nil;
            __block NSError *contentErr = nil;

            [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                       onScreenWindowsOnly:YES
                                                         completionHandler:^(SCShareableContent * _Nullable content, NSError * _Nullable error) {
                capturedContent = content;
                contentErr = error;
                dispatch_semaphore_signal(contentSem);
            }];

            if (dispatch_semaphore_wait(contentSem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3000 * NSEC_PER_MSEC))) != 0) {
                strlcpy(out.error_msg, "Timed out querying SCShareableContent", sizeof(out.error_msg));
                out.status = FABUSHI_SCK_ERROR;
                return out;
            }

            if (contentErr) {
                NSString *msg = [NSString stringWithFormat:@"ScreenCaptureKit shareable content error [%@ %ld]: %@",
                                 contentErr.domain ?: @"unknown",
                                 (long)contentErr.code,
                                 contentErr.localizedDescription ?: @"unknown"];
                fabushi_copy_cstr(out.error_msg, sizeof(out.error_msg), msg);
                out.status = fabushi_is_tcc_denied_error(contentErr)
                    ? FABUSHI_SCK_PERMISSION_DENIED
                    : FABUSHI_SCK_ERROR;
                return out;
            }

            NSArray<SCDisplay *> *displays = capturedContent.displays;
            if (!displays || displays.count == 0) {
                strlcpy(out.error_msg, "ScreenCaptureKit returned zero displays", sizeof(out.error_msg));
                out.status = FABUSHI_SCK_NOT_FOUND;
                return out;
            }

            SCDisplay *selected = nil;
            if (target_display_id != 0) {
                for (SCDisplay *d in displays) {
                    if (d.displayID == target_display_id) {
                        selected = d;
                        break;
                    }
                }
                if (!selected) {
                    snprintf(
                        out.error_msg,
                        sizeof(out.error_msg),
                        "Requested display ID %u not found among %lu active displays",
                        target_display_id,
                        (unsigned long)displays.count
                    );
                    out.status = FABUSHI_SCK_NOT_FOUND;
                    return out;
                }
            } else if ((NSUInteger)display_index < displays.count) {
                selected = displays[display_index];
            } else {
                snprintf(
                    out.error_msg,
                    sizeof(out.error_msg),
                    "Requested display index %u out of range (%lu displays)",
                    display_index,
                    (unsigned long)displays.count
                );
                out.status = FABUSHI_SCK_NOT_FOUND;
                return out;
            }

            pid_t selfPid = getpid();
            SCRunningApplication *selfApp = nil;
            for (SCRunningApplication *app in capturedContent.applications) {
                if (app.processID == selfPid) {
                    selfApp = app;
                    break;
                }
            }
            SCContentFilter *filter = nil;
            if (selfApp) {
                NSMutableArray<SCWindow *> *exceptingWins = [NSMutableArray array];
                NSSet<NSNumber *> *drawWinNums = fabushi_sck_draw_visible_flag()
                    ? fabushi_active_draw_overlay_window_numbers()
                    : nil;
                NSSet<NSNumber *> *modalWinNums = fabushi_self_auxiliary_modal_window_numbers();
                if ((drawWinNums && drawWinNums.count > 0) || (modalWinNums && modalWinNums.count > 0)) {
                    for (SCWindow *w in capturedContent.windows) {
                        NSNumber *widKey = @(w.windowID);
                        if ((drawWinNums && [drawWinNums containsObject:widKey])
                            || (modalWinNums && [modalWinNums containsObject:widKey])) {
                            [exceptingWins addObject:w];
                        }
                    }
                }
                filter = [[SCContentFilter alloc] initWithDisplay:selected
                                            excludingApplications:@[selfApp]
                                                 exceptingWindows:exceptingWins];
            } else {
                filter = [[SCContentFilter alloc] initWithDisplay:selected excludingWindows:@[]];
            }
            SCStreamConfiguration *config = [[SCStreamConfiguration alloc] init];

            CGDisplayModeRef mode = CGDisplayCopyDisplayMode(selected.displayID);
            size_t pixelW = mode ? CGDisplayModeGetPixelWidth(mode) : (size_t)selected.width;
            size_t pixelH = mode ? CGDisplayModeGetPixelHeight(mode) : (size_t)selected.height;
            if (mode) {
                CGDisplayModeRelease(mode);
            }
            if (pixelW == 0) pixelW = (size_t)selected.width;
            if (pixelH == 0) pixelH = (size_t)selected.height;

            if (pixelW == 0 || pixelH == 0) {
                strlcpy(out.error_msg, "Selected display reported zero pixel dimensions", sizeof(out.error_msg));
                out.status = FABUSHI_SCK_ERROR;
                return out;
            }

            // Respect requested max_width / max_height bounds (or default 2560px retina cap)
            // while preserving exact display aspect ratio.
            size_t limitW = (max_width > 0) ? (size_t)max_width : 2560;
            double scale = 1.0;
            if (pixelW > limitW) {
                scale = (double)limitW / (double)pixelW;
            }
            if (max_height > 0 && ((double)pixelH * scale) > (double)max_height) {
                scale = (double)max_height / (double)pixelH;
            }
            if (scale < 1.0) {
                pixelW = (size_t)((double)pixelW * scale);
                pixelH = (size_t)((double)pixelH * scale);
                if (pixelW < 1) pixelW = 1;
                if (pixelH < 1) pixelH = 1;
            }

            config.width = pixelW;
            config.height = pixelH;
            config.showsCursor = include_cursor ? YES : NO;
            config.scalesToFit = YES;

            dispatch_semaphore_t shotSem = dispatch_semaphore_create(0);
            FabushiSckShotBox *shotBox = [[FabushiSckShotBox alloc] init];

            [SCScreenshotManager captureImageWithFilter:filter
                                          configuration:config
                                      completionHandler:^(CGImageRef _Nullable image, NSError * _Nullable error) {
                @synchronized(shotBox) {
                    if (!shotBox.timedOut) {
                        if (image) {
                            shotBox.capturedImage = CGImageRetain(image);
                        }
                        shotBox.shotErr = error;
                    }
                }
                dispatch_semaphore_signal(shotSem);
            }];

            if (dispatch_semaphore_wait(shotSem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(4000 * NSEC_PER_MSEC))) != 0) {
                CGImageRef staleImage = NULL;
                @synchronized(shotBox) {
                    shotBox.timedOut = YES;
                    staleImage = shotBox.capturedImage;
                    shotBox.capturedImage = NULL;
                }
                if (staleImage) {
                    CGImageRelease(staleImage);
                }
                strlcpy(out.error_msg, "Timed out capturing screenshot via SCScreenshotManager", sizeof(out.error_msg));
                out.status = FABUSHI_SCK_ERROR;
                return out;
            }

            CGImageRef capturedImage = NULL;
            NSError *shotErr = nil;
            @synchronized(shotBox) {
                capturedImage = shotBox.capturedImage;
                shotBox.capturedImage = NULL;
                shotErr = shotBox.shotErr;
            }

            if (shotErr || !capturedImage) {
                if (capturedImage) {
                    CGImageRelease(capturedImage);
                }
                if (shotErr) {
                    NSString *msg = [NSString stringWithFormat:@"SCScreenshotManager failed [%@ %ld]: %@",
                                     shotErr.domain ?: @"unknown",
                                     (long)shotErr.code,
                                     shotErr.localizedDescription ?: @"unknown"];
                    fabushi_copy_cstr(out.error_msg, sizeof(out.error_msg), msg);
                    out.status = fabushi_is_tcc_denied_error(shotErr)
                        ? FABUSHI_SCK_PERMISSION_DENIED
                        : FABUSHI_SCK_ERROR;
                } else {
                    strlcpy(out.error_msg, "SCScreenshotManager returned NULL image", sizeof(out.error_msg));
                    out.status = FABUSHI_SCK_ERROR;
                }
                return out;
            }

            bool ok = fabushi_encode_cgimage(
                capturedImage,
                format,
                jpeg_quality,
                &out.data,
                &out.data_len,
                &out.width,
                &out.height,
                out.error_msg,
                sizeof(out.error_msg)
            );
            CGImageRelease(capturedImage);

            out.status = ok ? FABUSHI_SCK_OK : FABUSHI_SCK_ERROR;
            return out;
        }

        strlcpy(out.error_msg, "SCScreenshotManager requires macOS 14.0+", sizeof(out.error_msg));
        out.status = FABUSHI_SCK_UNAVAILABLE;
        return out;
    }
}

FabushiSckCaptureResultC fabushi_sck_capture_display(
    uint32_t target_display_id,
    uint32_t display_index,
    int32_t format,
    uint8_t jpeg_quality
) {
    return fabushi_sck_capture_display_ex(
        target_display_id,
        display_index,
        format,
        jpeg_quality,
        2560,
        0,
        true
    );
}

bool fabushi_cg_can_read_other_window_names(void) {
    @autoreleasepool {
        CFArrayRef windowList = CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID
        );
        if (!windowList) {
            return false;
        }
        pid_t selfPid = getpid();
        bool foundNamedOtherWindow = false;
        NSArray *windows = CFBridgingRelease(windowList);
        for (NSDictionary *win in windows) {
            NSNumber *pidNum = win[(__bridge NSString *)kCGWindowOwnerPID];
            NSNumber *layerNum = win[(__bridge NSString *)kCGWindowLayer];
            if (!pidNum || pidNum.intValue == selfPid) {
                continue;
            }
            if (layerNum && layerNum.intValue != 0) {
                continue;
            }
            NSString *owner = win[(__bridge NSString *)kCGWindowOwnerName];
            if ([owner isEqualToString:@"Window Server"] ||
                [owner isEqualToString:@"WindowServer"] ||
                [owner isEqualToString:@"Dock"] ||
                [owner isEqualToString:@"程序坞"]) {
                continue;
            }
            NSString *name = win[(__bridge NSString *)kCGWindowName];
            if (name && name.length > 0) {
                foundNamedOtherWindow = true;
                break;
            }
        }
        return foundNamedOtherWindow;
    }
}

static void fabushi_fill_basic_bundle_info(FabushiMacSigningInfoC *info) {
    if (!info) {
        return;
    }
    // Resolve executable path
    uint32_t pathSize = (uint32_t)sizeof(info->executable_path);
    char rawExec[1024];
    memset(rawExec, 0, sizeof(rawExec));
    if (_NSGetExecutablePath(rawExec, &pathSize) == 0) {
        char resolved[PATH_MAX];
        if (realpath(rawExec, resolved)) {
            strlcpy(info->executable_path, resolved, sizeof(info->executable_path));
        } else {
            strlcpy(info->executable_path, rawExec, sizeof(info->executable_path));
        }
    }

    // Resolve .app bundle path & bundle ID without calling Security.framework (safe on main thread)
    NSBundle *mainBundle = [NSBundle mainBundle];
    NSString *bundlePath = mainBundle.bundleURL.path;
    NSString *bundleId = mainBundle.bundleIdentifier;
    if (bundlePath && [[bundlePath pathExtension] caseInsensitiveCompare:@"app"] == NSOrderedSame) {
        info->is_app_bundle = true;
        fabushi_copy_cstr(info->bundle_path, sizeof(info->bundle_path), bundlePath);
    } else {
        // Walk up executable_path in case we're inside foo.app/Contents/MacOS/...
        NSString *execStr = [NSString stringWithUTF8String:info->executable_path];
        NSString *cursor = execStr;
        while (cursor.length > 1) {
            if ([[cursor pathExtension] caseInsensitiveCompare:@"app"] == NSOrderedSame) {
                info->is_app_bundle = true;
                fabushi_copy_cstr(info->bundle_path, sizeof(info->bundle_path), cursor);
                NSBundle *b = [NSBundle bundleWithPath:cursor];
                if (b.bundleIdentifier.length > 0 && bundleId.length == 0) {
                    bundleId = b.bundleIdentifier;
                }
                break;
            }
            NSString *parent = [cursor stringByDeletingLastPathComponent];
            if ([parent isEqualToString:cursor]) {
                break;
            }
            cursor = parent;
        }
        if (!info->is_app_bundle) {
            strlcpy(info->bundle_path, info->executable_path, sizeof(info->bundle_path));
        }
    }
    if (bundleId.length > 0) {
        fabushi_copy_cstr(info->bundle_id, sizeof(info->bundle_id), bundleId);
    }
}

FabushiMacSigningInfoC fabushi_copy_basic_bundle_info(void) {
    FabushiMacSigningInfoC info;
    memset(&info, 0, sizeof(info));
    @autoreleasepool {
        fabushi_fill_basic_bundle_info(&info);
    }
    return info;
}

FabushiMacSigningInfoC fabushi_copy_signing_info(void) {
    FabushiMacSigningInfoC info;
    memset(&info, 0, sizeof(info));

    @autoreleasepool {
        fabushi_fill_basic_bundle_info(&info);

        // Inspect dynamic & static code signature via Security.framework (call off main thread)
        SecCodeRef selfCode = NULL;
        OSStatus status = SecCodeCopySelf(kSecCSDefaultFlags, &selfCode);
        if (status == errSecSuccess && selfCode) {
            CFDictionaryRef signingDict = NULL;
            status = SecCodeCopySigningInformation(
                selfCode,
                (SecCSFlags)(kSecCSDynamicInformation | kSecCSSigningInformation),
                &signingDict
            );
            if (status == errSecSuccess && signingDict) {
                NSDictionary *dict = CFBridgingRelease(signingDict);

                NSNumber *flagsNum = dict[(__bridge NSString *)kSecCodeInfoFlags];
                if (flagsNum) {
                    uint32_t flags = flagsNum.unsignedIntValue;
                    // kSecCodeSignatureAdhoc == 0x0002
                    info.is_adhoc = ((flags & 0x0002u) != 0);
                }

                NSString *teamId = dict[(__bridge NSString *)kSecCodeInfoTeamIdentifier];
                if (teamId.length > 0) {
                    fabushi_copy_cstr(info.team_id, sizeof(info.team_id), teamId);
                }

                if (info.bundle_id[0] == '\0') {
                    NSString *ident = dict[(__bridge NSString *)kSecCodeInfoIdentifier];
                    if (ident.length > 0) {
                        fabushi_copy_cstr(info.bundle_id, sizeof(info.bundle_id), ident);
                    }
                }

                NSData *cdhash = dict[(__bridge NSString *)kSecCodeInfoUnique];
                if ([cdhash isKindOfClass:[NSData class]] && cdhash.length > 0) {
                    const uint8_t *bytes = (const uint8_t *)cdhash.bytes;
                    size_t n = cdhash.length;
                    if (n * 2 >= sizeof(info.cdhash_hex)) {
                        n = (sizeof(info.cdhash_hex) - 1) / 2;
                    }
                    static const char hex[] = "0123456789abcdef";
                    for (size_t i = 0; i < n; i++) {
                        info.cdhash_hex[i * 2] = hex[(bytes[i] >> 4) & 0xF];
                        info.cdhash_hex[i * 2 + 1] = hex[bytes[i] & 0xF];
                    }
                    info.cdhash_hex[n * 2] = '\0';
                }
            }
            CFRelease(selfCode);
        }
    }

    return info;
}

// ============================================================================
// CUA 2.0 Single-Window Offscreen Capture (SCK + SkyLight CGImage + CG Fallback)
// ============================================================================

static bool fabushi_encode_cgimage_window_impl(
    CGImageRef image,
    int32_t format,
    uint8_t jpeg_quality,
    uint32_t max_width,
    uint8_t **out_data,
    size_t *out_len,
    uint32_t *out_width,
    uint32_t *out_height,
    char *err_buf,
    size_t err_buf_len
) {
    if (!image) {
        strlcpy(err_buf, "Window CGImageRef was NULL", err_buf_len);
        return false;
    }
    const size_t kMaxDim = 16384;
    size_t width = CGImageGetWidth(image);
    size_t height = CGImageGetHeight(image);
    if (width == 0 || height == 0 || width > kMaxDim || height > kMaxDim) {
        snprintf(
            err_buf,
            err_buf_len,
            "Captured window CGImage has invalid dimensions %zux%zu",
            width,
            height
        );
        return false;
    }

    size_t dst_w = width;
    size_t dst_h = height;
    if (max_width > 0 && dst_w > (size_t)max_width) {
        double scale = (double)max_width / (double)dst_w;
        dst_w = (size_t)max_width;
        dst_h = (size_t)((double)dst_h * scale + 0.5);
        if (dst_h < 1) {
            dst_h = 1;
        }
    }

    size_t bytes_per_row = dst_w * 4;
    size_t total_bytes = bytes_per_row * dst_h;
    uint8_t *buf = (uint8_t *)calloc(dst_h, bytes_per_row);
    if (!buf) {
        strlcpy(err_buf, "Out of memory allocating window capture buffer", err_buf_len);
        return false;
    }

    CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
    CGBitmapInfo bitmapInfo = (CGBitmapInfo)(kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
    CGContextRef ctx = CGBitmapContextCreate(buf, dst_w, dst_h, 8, bytes_per_row, cs, bitmapInfo);
    CGColorSpaceRelease(cs);
    if (!ctx) {
        free(buf);
        strlcpy(err_buf, "Failed to create CGBitmapContext for window capture", err_buf_len);
        return false;
    }

    CGContextSetInterpolationQuality(ctx, kCGInterpolationHigh);
    CGContextDrawImage(ctx, CGRectMake(0, 0, (CGFloat)dst_w, (CGFloat)dst_h), image);

    // Reject fully transparent images (WindowServer returns blank backing stores for
    // windows with no rendered content).
    bool has_visible = false;
    for (size_t i = 3; i < total_bytes; i += 4) {
        if (buf[i] != 0) {
            has_visible = true;
            break;
        }
    }
    if (!has_visible) {
        CGContextRelease(ctx);
        free(buf);
        strlcpy(
            err_buf,
            "Captured window image is fully transparent (no window content)",
            err_buf_len
        );
        return false;
    }

    if (format == FABUSHI_FMT_RGBA8) {
        CGContextRelease(ctx);
        // Unpremultiply alpha in place to straight RGBA8.
        for (size_t i = 0; i < total_bytes; i += 4) {
            uint32_t a = buf[i + 3];
            if (a > 0 && a < 255) {
                uint32_t r = ((uint32_t)buf[i + 0] * 255u + (a / 2u)) / a;
                uint32_t g = ((uint32_t)buf[i + 1] * 255u + (a / 2u)) / a;
                uint32_t b = ((uint32_t)buf[i + 2] * 255u + (a / 2u)) / a;
                buf[i + 0] = (uint8_t)(r > 255u ? 255u : r);
                buf[i + 1] = (uint8_t)(g > 255u ? 255u : g);
                buf[i + 2] = (uint8_t)(b > 255u ? 255u : b);
            }
        }
        *out_width = (uint32_t)dst_w;
        *out_height = (uint32_t)dst_h;
        *out_data = buf;
        *out_len = total_bytes;
        return true;
    }

    if (format == FABUSHI_FMT_BGRA8) {
        CGContextRelease(ctx);
        for (size_t i = 0; i < total_bytes; i += 4) {
            uint8_t tmp = buf[i + 0];
            buf[i + 0] = buf[i + 2];
            buf[i + 2] = tmp;
        }
        *out_width = (uint32_t)dst_w;
        *out_height = (uint32_t)dst_h;
        *out_data = buf;
        *out_len = total_bytes;
        return true;
    }

    // Keep `ctx` and `buf` alive until AFTER `finalImg` is encoded and released.
    CGImageRef finalImg = CGBitmapContextCreateImage(ctx);
    bool ok = false;
    if (finalImg) {
        ok = fabushi_encode_cgimage(
            finalImg,
            format,
            jpeg_quality,
            out_data,
            out_len,
            out_width,
            out_height,
            err_buf,
            err_buf_len
        );
        CGImageRelease(finalImg);
    } else {
        strlcpy(err_buf, "CGBitmapContextCreateImage failed", err_buf_len);
    }
    CGContextRelease(ctx);
    free(buf);
    return ok;
}

FabushiSckCaptureResultC fabushi_sck_capture_window(
    uint32_t window_id,
    int32_t format,
    uint8_t jpeg_quality,
    uint32_t max_width
) {
    FabushiSckCaptureResultC out;
    memset(&out, 0, sizeof(out));
    out.status = FABUSHI_SCK_UNAVAILABLE;

    @autoreleasepool {
        if (!CGPreflightScreenCaptureAccess()) {
            strlcpy(
                out.error_msg,
                "Screen Recording permission not granted (CGPreflightScreenCaptureAccess=false)",
                sizeof(out.error_msg)
            );
            out.status = FABUSHI_SCK_PERMISSION_DENIED;
            return out;
        }

        if (@available(macOS 14.0, *)) {
            Class scContentCls = NSClassFromString(@"SCShareableContent");
            Class scShotCls = NSClassFromString(@"SCScreenshotManager");
            if (!scContentCls || !scShotCls) {
                strlcpy(out.error_msg, "ScreenCaptureKit SCScreenshotManager unavailable", sizeof(out.error_msg));
                out.status = FABUSHI_SCK_UNAVAILABLE;
                return out;
            }

            dispatch_semaphore_t contentSem = dispatch_semaphore_create(0);
            __block SCShareableContent *capturedContent = nil;
            __block NSError *contentErr = nil;

            // `onScreenWindowsOnly:NO` so occluded or background windows remain capturable.
            [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                       onScreenWindowsOnly:NO
                                                         completionHandler:^(SCShareableContent * _Nullable content, NSError * _Nullable error) {
                capturedContent = content;
                contentErr = error;
                dispatch_semaphore_signal(contentSem);
            }];

            if (dispatch_semaphore_wait(contentSem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3000 * NSEC_PER_MSEC))) != 0) {
                strlcpy(out.error_msg, "Timed out querying SCShareableContent for window capture", sizeof(out.error_msg));
                out.status = FABUSHI_SCK_ERROR;
                return out;
            }

            if (contentErr) {
                NSString *msg = [NSString stringWithFormat:@"ScreenCaptureKit window shareable content error [%@ %ld]: %@",
                                 contentErr.domain ?: @"unknown",
                                 (long)contentErr.code,
                                 contentErr.localizedDescription ?: @"unknown"];
                fabushi_copy_cstr(out.error_msg, sizeof(out.error_msg), msg);
                out.status = fabushi_is_tcc_denied_error(contentErr)
                    ? FABUSHI_SCK_PERMISSION_DENIED
                    : FABUSHI_SCK_ERROR;
                return out;
            }

            SCWindow *targetWin = nil;
            for (SCWindow *w in capturedContent.windows) {
                if ((uint32_t)w.windowID == window_id) {
                    targetWin = w;
                    break;
                }
            }
            if (!targetWin) {
                snprintf(
                    out.error_msg,
                    sizeof(out.error_msg),
                    "Window %u not found in SCShareableContent",
                    window_id
                );
                out.status = FABUSHI_SCK_NOT_FOUND;
                return out;
            }

            SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:targetWin];
            if (!filter) {
                strlcpy(out.error_msg, "SCContentFilter initWithDesktopIndependentWindow returned nil", sizeof(out.error_msg));
                out.status = FABUSHI_SCK_ERROR;
                return out;
            }

            CGRect rect = filter.contentRect;
            if (!(isfinite(rect.size.width) && isfinite(rect.size.height) &&
                  rect.size.width > 0.0 && rect.size.height > 0.0)) {
                rect = targetWin.frame;
            }
            double scale = (double)filter.pointPixelScale;
            if (!isfinite(scale) || scale < 1.0) {
                scale = 2.0;
            }
            size_t pixelW = (size_t)(rect.size.width * scale + 0.5);
            size_t pixelH = (size_t)(rect.size.height * scale + 0.5);
            if (pixelW == 0 || pixelH == 0 || pixelW > 16384 || pixelH > 16384) {
                snprintf(
                    out.error_msg,
                    sizeof(out.error_msg),
                    "Window %u reported invalid pixel dimensions %zux%zu",
                    window_id,
                    pixelW,
                    pixelH
                );
                out.status = FABUSHI_SCK_ERROR;
                return out;
            }

            if (max_width > 0 && pixelW > (size_t)max_width) {
                double down = (double)max_width / (double)pixelW;
                pixelW = (size_t)max_width;
                pixelH = (size_t)((double)pixelH * down + 0.5);
                if (pixelH < 1) {
                    pixelH = 1;
                }
            }

            SCStreamConfiguration *config = [[SCStreamConfiguration alloc] init];
            config.width = pixelW;
            config.height = pixelH;
            // CRITICAL: keep cursor excluded so an outside pointer never shrinks/offsets the window frame.
            config.showsCursor = NO;
            config.scalesToFit = YES;

            dispatch_semaphore_t shotSem = dispatch_semaphore_create(0);
            FabushiSckShotBox *shotBox = [[FabushiSckShotBox alloc] init];

            [SCScreenshotManager captureImageWithFilter:filter
                                          configuration:config
                                      completionHandler:^(CGImageRef _Nullable image, NSError * _Nullable error) {
                @synchronized(shotBox) {
                    if (!shotBox.timedOut) {
                        if (image) {
                            shotBox.capturedImage = CGImageRetain(image);
                        }
                        shotBox.shotErr = error;
                    }
                }
                dispatch_semaphore_signal(shotSem);
            }];

            if (dispatch_semaphore_wait(shotSem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3500 * NSEC_PER_MSEC))) != 0) {
                CGImageRef staleImage = NULL;
                @synchronized(shotBox) {
                    shotBox.timedOut = YES;
                    staleImage = shotBox.capturedImage;
                    shotBox.capturedImage = NULL;
                }
                if (staleImage) {
                    CGImageRelease(staleImage);
                }
                strlcpy(out.error_msg, "Timed out capturing window screenshot via SCScreenshotManager", sizeof(out.error_msg));
                out.status = FABUSHI_SCK_ERROR;
                return out;
            }

            CGImageRef capturedImage = NULL;
            NSError *shotErr = nil;
            @synchronized(shotBox) {
                capturedImage = shotBox.capturedImage;
                shotBox.capturedImage = NULL;
                shotErr = shotBox.shotErr;
            }

            if (shotErr || !capturedImage) {
                if (capturedImage) {
                    CGImageRelease(capturedImage);
                }
                if (shotErr) {
                    NSString *msg = [NSString stringWithFormat:@"SCScreenshotManager window capture failed [%@ %ld]: %@",
                                     shotErr.domain ?: @"unknown",
                                     (long)shotErr.code,
                                     shotErr.localizedDescription ?: @"unknown"];
                    fabushi_copy_cstr(out.error_msg, sizeof(out.error_msg), msg);
                    out.status = fabushi_is_tcc_denied_error(shotErr)
                        ? FABUSHI_SCK_PERMISSION_DENIED
                        : FABUSHI_SCK_ERROR;
                } else {
                    strlcpy(out.error_msg, "SCScreenshotManager returned NULL window image", sizeof(out.error_msg));
                    out.status = FABUSHI_SCK_ERROR;
                }
                return out;
            }

            bool ok = fabushi_encode_cgimage_window_impl(
                capturedImage,
                format,
                jpeg_quality,
                max_width,
                &out.data,
                &out.data_len,
                &out.width,
                &out.height,
                out.error_msg,
                sizeof(out.error_msg)
            );
            CGImageRelease(capturedImage);

            out.status = ok ? FABUSHI_SCK_OK : FABUSHI_SCK_ERROR;
            return out;
        }

        strlcpy(out.error_msg, "SCScreenshotManager requires macOS 14.0+", sizeof(out.error_msg));
        out.status = FABUSHI_SCK_UNAVAILABLE;
        return out;
    }
}

FabushiSckCaptureResultC fabushi_encode_cgimage_window(
    const void *cg_image_ptr,
    int32_t format,
    uint8_t jpeg_quality,
    uint32_t max_width
) {
    FabushiSckCaptureResultC out;
    memset(&out, 0, sizeof(out));
    out.status = FABUSHI_SCK_ERROR;

    @autoreleasepool {
        if (!cg_image_ptr) {
            strlcpy(out.error_msg, "CGImageRef pointer was NULL", sizeof(out.error_msg));
            return out;
        }
        bool ok = fabushi_encode_cgimage_window_impl(
            (CGImageRef)cg_image_ptr,
            format,
            jpeg_quality,
            max_width,
            &out.data,
            &out.data_len,
            &out.width,
            &out.height,
            out.error_msg,
            sizeof(out.error_msg)
        );
        out.status = ok ? FABUSHI_SCK_OK : FABUSHI_SCK_ERROR;
        return out;
    }
}

typedef CGImageRef (*FabushiCGWindowListCreateImageFn)(
    CGRect screenBounds,
    uint32_t listOption,
    uint32_t windowID,
    uint32_t imageOption
);

static FabushiCGWindowListCreateImageFn fabushi_resolve_cg_window_list_create_image(void) {
    static dispatch_once_t onceToken = 0;
    static FabushiCGWindowListCreateImageFn fn = NULL;
    dispatch_once(&onceToken, ^{
        fn = (FabushiCGWindowListCreateImageFn)dlsym(RTLD_DEFAULT, "CGWindowListCreateImage");
    });
    return fn;
}

FabushiSckCaptureResultC fabushi_cg_capture_window_fallback(
    uint32_t window_id,
    int32_t format,
    uint8_t jpeg_quality,
    uint32_t max_width
) {
    FabushiSckCaptureResultC out;
    memset(&out, 0, sizeof(out));
    out.status = FABUSHI_SCK_ERROR;

    @autoreleasepool {
        if (!CGPreflightScreenCaptureAccess()) {
            strlcpy(
                out.error_msg,
                "Screen Recording permission not granted (CGPreflightScreenCaptureAccess=false)",
                sizeof(out.error_msg)
            );
            out.status = FABUSHI_SCK_PERMISSION_DENIED;
            return out;
        }

        FabushiCGWindowListCreateImageFn createImg = fabushi_resolve_cg_window_list_create_image();
        if (!createImg) {
            strlcpy(
                out.error_msg,
                "CGWindowListCreateImage symbol unavailable on this macOS version",
                sizeof(out.error_msg)
            );
            out.status = FABUSHI_SCK_UNAVAILABLE;
            return out;
        }

        // Raw CoreGraphics bitflags (avoids macOS 15 SDK API_UNAVAILABLE compile errors):
        // kCGWindowListOptionIncludingWindow = (1u << 3)
        // kCGWindowImageBoundsIgnoreFraming | kCGWindowImageBestResolution = (1u << 0) | (1u << 4)
        CGImageRef img = createImg(
            CGRectNull,
            (uint32_t)(1u << 3),
            window_id,
            (uint32_t)((1u << 0) | (1u << 4))
        );
        if (!img) {
            snprintf(
                out.error_msg,
                sizeof(out.error_msg),
                "CGWindowListCreateImage returned NULL for window %u",
                window_id
            );
            out.status = FABUSHI_SCK_NOT_FOUND;
            return out;
        }

        bool ok = fabushi_encode_cgimage_window_impl(
            img,
            format,
            jpeg_quality,
            max_width,
            &out.data,
            &out.data_len,
            &out.width,
            &out.height,
            out.error_msg,
            sizeof(out.error_msg)
        );
        CGImageRelease(img);
        out.status = ok ? FABUSHI_SCK_OK : FABUSHI_SCK_ERROR;
        return out;
    }
}

// ============================================================================
// AppKit Focus-Steal Guard (Private Serial Background NSOperationQueue)
// ============================================================================

#define FABUSHI_MAX_FOCUS_GUARDS 64

typedef struct {
    bool active;
    uint64_t lease_id;
    int32_t target_pid;   // >0 matches specific pid; 0 = wildcard (any pid != restore_pid)
    int32_t restore_pid;
    uint64_t deadline_ns;
    bool restored;
} FabushiFocusGuardSlot;

static pthread_mutex_t g_focus_guard_mutex = PTHREAD_MUTEX_INITIALIZER;
static FabushiFocusGuardSlot g_focus_guard_slots[FABUSHI_MAX_FOCUS_GUARDS];
static uint64_t g_focus_guard_next_id = 1;
static dispatch_once_t g_focus_observer_once = 0;
static NSOperationQueue *g_focus_observer_queue = nil;
static id g_focus_observer_token = nil;

static uint64_t fabushi_monotonic_ns(void) {
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
}

static bool fabushi_user_switched_recently(void) {
    const double kUserSwitchWindowSec = 1.0;
    const CGEventType kTypes[3] = {
        kCGEventLeftMouseDown,
        kCGEventRightMouseDown,
        kCGEventFlagsChanged,
    };
    for (int i = 0; i < 3; i++) {
        CFTimeInterval since = CGEventSourceSecondsSinceLastEventType(
            kCGEventSourceStateHIDSystemState,
            kTypes[i]
        );
        if (isfinite(since) && since >= 0.0 && since < kUserSwitchWindowSec) {
            return true;
        }
    }
    return false;
}

static void fabushi_ensure_focus_observer_installed(void) {
    dispatch_once(&g_focus_observer_once, ^{
        @autoreleasepool {
            // Private background serial queue (NEVER mainQueue or nil) so notifications
            // fire reliably even when no AppKit main run loop is pumping.
            NSOperationQueue *queue = [[NSOperationQueue alloc] init];
            queue.name = @"com.fabushi.cua.focus-steal-guard";
            queue.maxConcurrentOperationCount = 1;
            g_focus_observer_queue = queue;

            NSNotificationCenter *center = [[NSWorkspace sharedWorkspace] notificationCenter];
            g_focus_observer_token = [center
                addObserverForName:NSWorkspaceDidActivateApplicationNotification
                            object:nil
                             queue:queue
                        usingBlock:^(NSNotification *note) {
                @autoreleasepool {
                    NSDictionary *info = note.userInfo;
                    NSRunningApplication *app = info ? info[NSWorkspaceApplicationKey] : nil;
                    if (!app) {
                        return;
                    }
                    int32_t activated_pid = (int32_t)app.processIdentifier;
                    if (activated_pid <= 0) {
                        return;
                    }

                    // Do not fight an intentional human app switch (physical click or Cmd+Tab).
                    if (fabushi_user_switched_recently()) {
                        return;
                    }

                    int32_t restore_pids[FABUSHI_MAX_FOCUS_GUARDS];
                    size_t restore_count = 0;
                    uint64_t now_ns = fabushi_monotonic_ns();

                    pthread_mutex_lock(&g_focus_guard_mutex);
                    for (size_t i = 0; i < FABUSHI_MAX_FOCUS_GUARDS; i++) {
                        FabushiFocusGuardSlot *slot = &g_focus_guard_slots[i];
                        if (!slot->active) {
                            continue;
                        }
                        if (now_ns >= slot->deadline_ns) {
                            slot->active = false;
                            continue;
                        }
                        bool matched = (slot->target_pid > 0)
                            ? (slot->target_pid == activated_pid)
                            : (activated_pid != slot->restore_pid);
                        if (matched && slot->restore_pid > 0 && slot->restore_pid != activated_pid) {
                            slot->restored = true;
                            bool dup = false;
                            for (size_t j = 0; j < restore_count; j++) {
                                if (restore_pids[j] == slot->restore_pid) {
                                    dup = true;
                                    break;
                                }
                            }
                            if (!dup && restore_count < FABUSHI_MAX_FOCUS_GUARDS) {
                                restore_pids[restore_count++] = slot->restore_pid;
                            }
                        }
                    }
                    pthread_mutex_unlock(&g_focus_guard_mutex);

                    for (size_t i = 0; i < restore_count; i++) {
                        NSRunningApplication *prev =
                            [NSRunningApplication runningApplicationWithProcessIdentifier:(pid_t)restore_pids[i]];
                        if (prev && !prev.terminated) {
                            [prev activateWithOptions:(NSApplicationActivationOptions)0];
                        }
                    }
                }
            }];
        }
    });
}

uint64_t fabushi_focus_steal_guard_begin(
    int32_t target_pid,
    int32_t restore_pid,
    uint64_t timeout_ms
) {
    if (restore_pid <= 0 || (target_pid > 0 && target_pid == restore_pid)) {
        return 0;
    }
    fabushi_ensure_focus_observer_installed();

    uint64_t clamped_ms = timeout_ms;
    if (clamped_ms < 200) {
        clamped_ms = 200;
    } else if (clamped_ms > 15000) {
        clamped_ms = 15000;
    }
    uint64_t now_ns = fabushi_monotonic_ns();
    uint64_t deadline_ns = now_ns + clamped_ms * 1000000ULL;
    uint64_t assigned_id = 0;

    pthread_mutex_lock(&g_focus_guard_mutex);
    for (size_t i = 0; i < FABUSHI_MAX_FOCUS_GUARDS; i++) {
        if (g_focus_guard_slots[i].active && now_ns >= g_focus_guard_slots[i].deadline_ns) {
            g_focus_guard_slots[i].active = false;
        }
    }
    for (size_t i = 0; i < FABUSHI_MAX_FOCUS_GUARDS; i++) {
        if (!g_focus_guard_slots[i].active) {
            assigned_id = g_focus_guard_next_id++;
            if (assigned_id == 0) {
                assigned_id = g_focus_guard_next_id++;
            }
            g_focus_guard_slots[i].active = true;
            g_focus_guard_slots[i].lease_id = assigned_id;
            g_focus_guard_slots[i].target_pid = target_pid;
            g_focus_guard_slots[i].restore_pid = restore_pid;
            g_focus_guard_slots[i].deadline_ns = deadline_ns;
            g_focus_guard_slots[i].restored = false;
            break;
        }
    }
    pthread_mutex_unlock(&g_focus_guard_mutex);
    return assigned_id;
}

bool fabushi_focus_steal_guard_did_restore(uint64_t lease_id) {
    if (lease_id == 0) {
        return false;
    }
    bool restored = false;
    pthread_mutex_lock(&g_focus_guard_mutex);
    for (size_t i = 0; i < FABUSHI_MAX_FOCUS_GUARDS; i++) {
        if (g_focus_guard_slots[i].active && g_focus_guard_slots[i].lease_id == lease_id) {
            restored = g_focus_guard_slots[i].restored;
            break;
        }
    }
    pthread_mutex_unlock(&g_focus_guard_mutex);
    return restored;
}

bool fabushi_focus_steal_guard_end(uint64_t lease_id) {
    if (lease_id == 0) {
        return false;
    }
    bool restored = false;
    pthread_mutex_lock(&g_focus_guard_mutex);
    for (size_t i = 0; i < FABUSHI_MAX_FOCUS_GUARDS; i++) {
        if (g_focus_guard_slots[i].active && g_focus_guard_slots[i].lease_id == lease_id) {
            restored = g_focus_guard_slots[i].restored;
            g_focus_guard_slots[i].active = false;
            break;
        }
    }
    pthread_mutex_unlock(&g_focus_guard_mutex);
    return restored;
}

bool fabushi_ns_activate_pid(int32_t pid) {
    if (pid <= 0) {
        return false;
    }
    @autoreleasepool {
        NSRunningApplication *app =
            [NSRunningApplication runningApplicationWithProcessIdentifier:(pid_t)pid];
        if (!app || app.terminated) {
            return false;
        }
        // macOS 14+ cooperative activation: when Fabushi itself is frontmost, WindowServer
        // silently ignores [app activateWithOptions:0] unless NSApp yields activation first.
        if (pid != (int32_t)getpid()) {
            if (@available(macOS 14.0, *)) {
                if (NSApp != nil && [NSApp respondsToSelector:@selector(yieldActivationToApplication:)]) {
                    if ([NSThread isMainThread]) {
                        [NSApp yieldActivationToApplication:app];
                    } else {
                        dispatch_semaphore_t yieldSem = dispatch_semaphore_create(0);
                        dispatch_async(dispatch_get_main_queue(), ^{
                            @autoreleasepool {
                                [NSApp yieldActivationToApplication:app];
                            }
                            dispatch_semaphore_signal(yieldSem);
                        });
                        dispatch_semaphore_wait(
                            yieldSem,
                            dispatch_time(DISPATCH_TIME_NOW, (int64_t)(150 * NSEC_PER_MSEC))
                        );
                    }
                }
            }
        }
        // NSApplicationActivateIgnoringOtherApps = (1ULL << 1); raw cast avoids deprecation warning.
        return [app activateWithOptions:(NSApplicationActivationOptions)(1ULL << 1)] ? true : false;
    }
}

int32_t fabushi_ns_frontmost_pid(void) {
    @autoreleasepool {
        NSRunningApplication *front = [[NSWorkspace sharedWorkspace] frontmostApplication];
        return front ? (int32_t)front.processIdentifier : 0;
    }
}

// ============================================================================
// AppKit NSEvent Helpers for GTK3 Quartz Background Activation & Mouse Events
// ============================================================================

typedef void (*FabushiSetWindowLocationFn)(CGEventRef, CGPoint);

static FabushiSetWindowLocationFn fabushi_resolve_set_window_location(void) {
    static dispatch_once_t onceToken = 0;
    static FabushiSetWindowLocationFn fn = NULL;
    dispatch_once(&onceToken, ^{
        dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_LAZY | RTLD_GLOBAL);
        fn = (FabushiSetWindowLocationFn)dlsym(RTLD_DEFAULT, "CGEventSetWindowLocation");
    });
    return fn;
}

bool fabushi_post_appkit_defined_event(int32_t pid, uint32_t window_id, int16_t subtype) {
    if (pid <= 0) {
        return false;
    }
    @autoreleasepool {
        NSEvent *ev = [NSEvent otherEventWithType:NSEventTypeAppKitDefined
                                         location:NSZeroPoint
                                    modifierFlags:0
                                        timestamp:0.0
                                     windowNumber:(NSInteger)window_id
                                          context:nil
                                          subtype:subtype
                                            data1:0
                                            data2:0];
        if (!ev) {
            return false;
        }
        CGEventRef cg = ev.CGEvent;
        if (!cg) {
            return false;
        }
        CGEventSetIntegerValueField(cg, kCGEventSourceUserData, FABUSHI_EVENT_TAG_VALUE);
        CGEventPostToPid((pid_t)pid, cg);
        return true;
    }
}

// kind: 0 = MouseMoved, 1 = LeftMouseDown, 2 = LeftMouseUp
bool fabushi_post_ns_mouse_event(
    int32_t pid,
    uint32_t window_id,
    int32_t kind,
    double screen_x,
    double screen_y,
    double local_x,
    double local_y,
    double window_height,
    int64_t click_count,
    float pressure
) {
    if (pid <= 0) {
        return false;
    }
    @autoreleasepool {
        NSEventType nsType = NSEventTypeMouseMoved;
        if (kind == 1) {
            nsType = NSEventTypeLeftMouseDown;
        } else if (kind == 2) {
            nsType = NSEventTypeLeftMouseUp;
        }
        NSTimeInterval uptime = [[NSProcessInfo processInfo] systemUptime];
        NSPoint winPt = NSMakePoint(local_x, window_height - local_y);
        NSEvent *ev = [NSEvent mouseEventWithType:nsType
                                         location:winPt
                                    modifierFlags:0
                                        timestamp:uptime
                                     windowNumber:(NSInteger)window_id
                                          context:nil
                                      eventNumber:0
                                       clickCount:(NSInteger)click_count
                                         pressure:pressure];
        if (!ev) {
            return false;
        }
        CGEventRef cg = ev.CGEvent;
        if (!cg) {
            return false;
        }
        CGEventSetLocation(cg, CGPointMake(screen_x, screen_y));
        FabushiSetWindowLocationFn setWinLoc = fabushi_resolve_set_window_location();
        if (setWinLoc) {
            setWinLoc(cg, CGPointMake(local_x, local_y));
        }
        CGEventSetIntegerValueField(cg, kCGEventSourceUserData, FABUSHI_EVENT_TAG_VALUE);
        CGEventSetIntegerValueField(cg, (CGEventField)91, (int64_t)window_id);
        CGEventSetIntegerValueField(cg, (CGEventField)92, (int64_t)window_id);
        CGEventPostToPid((pid_t)pid, cg);
        return true;
    }
}

// ============================================================================
// Process Introspection (sysctl KERN_PROC_PID + libproc + NSRunningApplication)
// ============================================================================

#ifndef PROC_PIDREGIONPATHINFO2
#define PROC_PIDREGIONPATHINFO2 22
#endif

bool fabushi_proc_start_time(int32_t pid, uint64_t *out_sec, uint64_t *out_usec) {
    if (pid <= 0 || !out_sec || !out_usec) {
        return false;
    }
    int mib[4] = { CTL_KERN, KERN_PROC, KERN_PROC_PID, pid };
    struct kinfo_proc kp;
    memset(&kp, 0, sizeof(kp));
    size_t len = sizeof(kp);
    if (sysctl(mib, 4, &kp, &len, NULL, 0) == 0 && len == sizeof(kp) && kp.kp_proc.p_pid == pid) {
        *out_sec = (uint64_t)kp.kp_proc.p_starttime.tv_sec;
        *out_usec = (uint64_t)kp.kp_proc.p_starttime.tv_usec;
        return true;
    }
    struct proc_bsdinfo info;
    memset(&info, 0, sizeof(info));
    int filled = proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, (int)sizeof(info));
    if (filled != (int)sizeof(info)) {
        return false;
    }
    *out_sec = info.pbi_start_tvsec;
    *out_usec = info.pbi_start_tvusec;
    return true;
}

// Return codes: 0 = none, 1 = Tk, 2 = LibreOffice VCL, 3 = GTK3 Quartz, 4 = Canvas/Game (Blender/Unity/Unreal/Godot)
static int32_t fabushi_classify_mapped_path(const char *path) {
    if (!path || path[0] == '\0') {
        return 0;
    }
    if (strstr(path, "/Tk.framework/") != NULL) {
        return 1;
    }
    if (strstr(path, "/Blender.app/") != NULL ||
        strstr(path, "/UnityPlayer.dylib") != NULL ||
        strstr(path, "/Unity.app/") != NULL ||
        strstr(path, "/UnrealEditor.app/") != NULL ||
        strstr(path, "/Godot.app/") != NULL) {
        return 4;
    }
    const char *slash = strrchr(path, '/');
    const char *file = slash ? (slash + 1) : path;
    size_t len = strlen(file);
    if (len == 0 || len >= 256) {
        return 0;
    }
    char lower[256];
    for (size_t i = 0; i < len; i++) {
        char c = file[i];
        lower[i] = (c >= 'A' && c <= 'Z') ? (char)(c + ('a' - 'A')) : c;
    }
    lower[len] = '\0';

    if (strncmp(lower, "libvclplug_osx", 14) == 0 && len > 6 && strcmp(lower + len - 6, ".dylib") == 0) {
        return 2;
    }
    if (strncmp(lower, "libgdk-3", 8) == 0 && len > 6 && strcmp(lower + len - 6, ".dylib") == 0) {
        return 3;
    }
    if (strncmp(lower, "_tkinter", 8) == 0 && len > 3 && strcmp(lower + len - 3, ".so") == 0) {
        return 1;
    }
    if (strcmp(lower, "blender") == 0 || strcmp(lower, "unityplayer.dylib") == 0) {
        return 4;
    }
    if (len > 6 && strcmp(lower + len - 6, ".dylib") == 0 && strncmp(lower, "lib", 3) == 0) {
        const char *rest = lower + 3;
        if (strncmp(rest, "tcl", 3) == 0) {
            const char *after_tcl = rest + 3;
            size_t digits = 0;
            while (after_tcl[digits] >= '0' && after_tcl[digits] <= '9') {
                digits++;
            }
            if (digits > 0) {
                rest = after_tcl + digits;
            }
        }
        if (strncmp(rest, "tk", 2) == 0 && rest[2] >= '0' && rest[2] <= '9') {
            return 1;
        }
    }
    return 0;
}

static int32_t fabushi_walk_proc_regions(int32_t pid, int flavor, bool *out_read_any) {
    uint64_t address = 0;
    *out_read_any = false;
    for (size_t i = 0; i < 65536; i++) {
        struct proc_regionwithpathinfo info;
        memset(&info, 0, sizeof(info));
        int written = proc_pidinfo(pid, flavor, address, &info, (int)sizeof(info));
        if (written <= 0 || (size_t)written < sizeof(info)) {
            break;
        }
        *out_read_any = true;
        int32_t cls = fabushi_classify_mapped_path(info.prp_vip.vip_path);
        if (cls != 0) {
            return cls;
        }
        uint64_t next = info.prp_prinfo.pri_address + info.prp_prinfo.pri_size;
        if (next <= address) {
            break;
        }
        address = next;
    }
    return 0;
}

int32_t fabushi_detect_pointer_toolkit(int32_t pid) {
    if (pid <= 0) {
        return 0;
    }
    char exec_buf[PROC_PIDPATHINFO_MAXSIZE];
    memset(exec_buf, 0, sizeof(exec_buf));
    if (proc_pidpath(pid, exec_buf, (uint32_t)sizeof(exec_buf)) > 0) {
        int32_t exec_cls = fabushi_classify_mapped_path(exec_buf);
        if (exec_cls != 0) {
            return exec_cls;
        }
    }
    bool read_any = false;
    int32_t found = fabushi_walk_proc_regions(pid, PROC_PIDREGIONPATHINFO2, &read_any);
    if (found != 0 || read_any) {
        return found;
    }
    return fabushi_walk_proc_regions(pid, PROC_PIDREGIONPATHINFO, &read_any);
}

bool fabushi_pid_app_metadata(
    int32_t pid,
    char *bundle_id_out,
    size_t bundle_id_len,
    char *exec_path_out,
    size_t exec_path_len,
    bool *out_is_electron
) {
    if (bundle_id_out && bundle_id_len > 0) {
        bundle_id_out[0] = '\0';
    }
    if (exec_path_out && exec_path_len > 0) {
        exec_path_out[0] = '\0';
    }
    if (out_is_electron) {
        *out_is_electron = false;
    }
    if (pid <= 0) {
        return false;
    }
    @autoreleasepool {
        NSRunningApplication *app =
            [NSRunningApplication runningApplicationWithProcessIdentifier:(pid_t)pid];
        NSString *bundleId = app ? app.bundleIdentifier : nil;
        NSString *execPath = app ? app.executableURL.path : nil;
        NSString *bundlePath = app ? app.bundleURL.path : nil;

        if (!execPath || execPath.length == 0) {
            char buf[PROC_PIDPATHINFO_MAXSIZE];
            memset(buf, 0, sizeof(buf));
            if (proc_pidpath(pid, buf, (uint32_t)sizeof(buf)) > 0) {
                execPath = [NSString stringWithUTF8String:buf];
            }
        }
        if (bundleId.length > 0 && bundle_id_out && bundle_id_len > 0) {
            fabushi_copy_cstr(bundle_id_out, bundle_id_len, bundleId);
        }
        if (execPath.length > 0 && exec_path_out && exec_path_len > 0) {
            fabushi_copy_cstr(exec_path_out, exec_path_len, execPath);
        }

        if (out_is_electron) {
            NSString *appRoot = bundlePath;
            if ((!appRoot || appRoot.length == 0) && execPath.length > 0) {
                NSString *cursor = execPath;
                while (cursor.length > 1) {
                    if ([[cursor pathExtension] caseInsensitiveCompare:@"app"] == NSOrderedSame) {
                        appRoot = cursor;
                        break;
                    }
                    NSString *parent = [cursor stringByDeletingLastPathComponent];
                    if ([parent isEqualToString:cursor]) {
                        break;
                    }
                    cursor = parent;
                }
            }
            if (appRoot.length > 0) {
                NSFileManager *fm = [NSFileManager defaultManager];
                NSString *electronFw = [appRoot stringByAppendingPathComponent:@"Contents/Frameworks/Electron Framework.framework"];
                NSString *cefFw = [appRoot stringByAppendingPathComponent:@"Contents/Frameworks/Chromium Embedded Framework.framework"];
                if ([fm fileExistsAtPath:electronFw] || [fm fileExistsAtPath:cefFw]) {
                    *out_is_electron = true;
                }
            }
        }
        return (bundleId.length > 0 || execPath.length > 0);
    }
}

// ============================================================================
// CUA 2.0 Persistent SCStream Single-Window Continuous Streaming
// ============================================================================

typedef struct {
    int32_t status;
    uint64_t seq;
    uint64_t frame_hash;
    int64_t timestamp_ms;
    uint32_t width;
    uint32_t height;
    uint8_t *data;
    size_t data_len;
    char error_msg[512];
} FabushiSckStreamPollResultC;

static uint64_t fabushi_fnv1a_64(const uint8_t *bytes, size_t len) {
    const uint64_t kOffset = 0xcbf29ce484222325ULL;
    const uint64_t kPrime = 0x00000100000001b3ULL;
    uint64_t hash = kOffset ^ (uint64_t)len;
    size_t i = 0;
    while (i + 8 <= len) {
        uint64_t word = 0;
        memcpy(&word, bytes + i, 8);
        hash ^= word;
        hash *= kPrime;
        i += 8;
    }
    while (i < len) {
        hash ^= (uint64_t)bytes[i];
        hash *= kPrime;
        i += 1;
    }
    return hash;
}

static int64_t fabushi_now_epoch_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return (int64_t)ts.tv_sec * 1000LL + (int64_t)(ts.tv_nsec / 1000000LL);
}

#define FABUSHI_MAX_WINDOW_STREAMS 32

API_AVAILABLE(macos(12.3))
@interface FabushiSckWindowStreamSession : NSObject <SCStreamOutput, SCStreamDelegate> {
@public
    pthread_mutex_t _frameLock;
    pthread_cond_t _frameCond;
    uint8_t *_latestBgra;
    size_t _latestLen;
    uint32_t _latestWidth;
    uint32_t _latestHeight;
    uint64_t _latestSeq;
    uint64_t _latestHash;
    int64_t _latestTimestampMs;
    bool _hasUnreadFrame;
    bool _stopped;
    int32_t _lastErrorStatus;
    char _lastErrorMsg[512];
}
@property (nonatomic, assign) uint64_t handleId;
@property (nonatomic, assign) uint32_t windowId;
@property (nonatomic, assign) uint32_t targetFps;
@property (nonatomic, assign) uint32_t maxDimension;
@property (nonatomic, assign) size_t basePixelWidth;
@property (nonatomic, assign) size_t basePixelHeight;
@property (nonatomic, strong) SCStream *stream;
@property (nonatomic, strong) dispatch_queue_t sampleQueue;
@end

@implementation FabushiSckWindowStreamSession

- (instancetype)initWithHandle:(uint64_t)handleId
                      windowId:(uint32_t)windowId
                     targetFps:(uint32_t)targetFps
                  maxDimension:(uint32_t)maxDimension {
    self = [super init];
    if (self) {
        pthread_mutex_init(&_frameLock, NULL);
        pthread_cond_init(&_frameCond, NULL);
        _latestBgra = NULL;
        _latestLen = 0;
        _latestWidth = 0;
        _latestHeight = 0;
        _latestSeq = 0;
        _latestHash = 0;
        _latestTimestampMs = 0;
        _hasUnreadFrame = false;
        _stopped = false;
        _lastErrorStatus = FABUSHI_SCK_OK;
        _lastErrorMsg[0] = '\0';
        _handleId = handleId;
        _windowId = windowId;
        _targetFps = targetFps;
        _maxDimension = maxDimension;
    }
    return self;
}

- (void)dealloc {
    pthread_mutex_lock(&_frameLock);
    _stopped = true;
    if (_latestBgra) {
        free(_latestBgra);
        _latestBgra = NULL;
    }
    _latestLen = 0;
    pthread_cond_broadcast(&_frameCond);
    pthread_mutex_unlock(&_frameLock);
    pthread_cond_destroy(&_frameCond);
    pthread_mutex_destroy(&_frameLock);
}

- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
                   ofType:(SCStreamOutputType)type API_AVAILABLE(macos(12.3)) {
    (void)stream;
    if (type != SCStreamOutputTypeScreen || !sampleBuffer || !CMSampleBufferIsValid(sampleBuffer)) {
        return;
    }

    // Only accept complete frames; ignore idle/blank/suspended frames so we never emit fake gray frames.
    CFArrayRef attachmentsArray = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    if (attachmentsArray && CFArrayGetCount(attachmentsArray) > 0) {
        CFDictionaryRef attachments = (CFDictionaryRef)CFArrayGetValueAtIndex(attachmentsArray, 0);
        if (attachments) {
            NSNumber *statusNum = ((__bridge NSDictionary *)attachments)[SCStreamFrameInfoStatus];
            if (statusNum && (SCFrameStatus)statusNum.integerValue != SCFrameStatusComplete) {
                return;
            }
        }
    }

    CVImageBufferRef pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pixelBuffer) {
        return;
    }

    if (CVPixelBufferLockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return;
    }

    size_t width = CVPixelBufferGetWidth(pixelBuffer);
    size_t height = CVPixelBufferGetHeight(pixelBuffer);
    size_t bytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer);
    const uint8_t *baseAddr = (const uint8_t *)CVPixelBufferGetBaseAddress(pixelBuffer);

    const size_t kMaxDim = 16384;
    if (!baseAddr || width == 0 || height == 0 || width > kMaxDim || height > kMaxDim || bytesPerRow < width * 4) {
        CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
        return;
    }

    size_t rowBytes = width * 4;
    size_t totalBytes = rowBytes * height;
    uint8_t *packed = (uint8_t *)malloc(totalBytes);
    if (!packed) {
        CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
        return;
    }

    if (bytesPerRow == rowBytes) {
        memcpy(packed, baseAddr, totalBytes);
    } else {
        for (size_t row = 0; row < height; row++) {
            memcpy(packed + row * rowBytes, baseAddr + row * bytesPerRow, rowBytes);
        }
    }
    CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);

    // Reject completely transparent frames (empty WindowServer surface).
    bool hasVisible = false;
    for (size_t i = 3; i < totalBytes; i += 4) {
        if (packed[i] != 0) {
            hasVisible = true;
            break;
        }
    }
    if (!hasVisible) {
        free(packed);
        return;
    }

    uint64_t hash = fabushi_fnv1a_64(packed, totalBytes);
    int64_t nowMs = fabushi_now_epoch_ms();

    pthread_mutex_lock(&_frameLock);
    if (_stopped) {
        pthread_mutex_unlock(&_frameLock);
        free(packed);
        return;
    }
    if (_latestSeq > 0 && _latestHash == hash && _latestWidth == (uint32_t)width && _latestHeight == (uint32_t)height) {
        pthread_mutex_unlock(&_frameLock);
        free(packed);
        return;
    }
    if (_latestBgra) {
        free(_latestBgra);
    }
    _latestBgra = packed;
    _latestLen = totalBytes;
    _latestWidth = (uint32_t)width;
    _latestHeight = (uint32_t)height;
    _latestHash = hash;
    _latestSeq += 1;
    _latestTimestampMs = nowMs;
    _hasUnreadFrame = true;
    pthread_cond_broadcast(&_frameCond);
    pthread_mutex_unlock(&_frameLock);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error API_AVAILABLE(macos(12.3)) {
    (void)stream;
    pthread_mutex_lock(&_frameLock);
    _stopped = true;
    if (error) {
        _lastErrorStatus = fabushi_is_tcc_denied_error(error)
            ? FABUSHI_SCK_PERMISSION_DENIED
            : FABUSHI_SCK_ERROR;
        NSString *msg = [NSString stringWithFormat:@"SCStream stopped [%@ %ld]: %@",
                         error.domain ?: @"SCStreamErrorDomain",
                         (long)error.code,
                         error.localizedDescription ?: @"unknown error"];
        fabushi_copy_cstr(_lastErrorMsg, sizeof(_lastErrorMsg), msg);
    } else {
        _lastErrorStatus = FABUSHI_SCK_ERROR;
        strlcpy(_lastErrorMsg, "SCStream stopped unexpectedly", sizeof(_lastErrorMsg));
    }
    pthread_cond_broadcast(&_frameCond);
    pthread_mutex_unlock(&_frameLock);
}

@end

static pthread_mutex_t g_window_streams_mutex = PTHREAD_MUTEX_INITIALIZER;
static NSMutableDictionary<NSNumber *, id> *g_window_streams = nil;
static uint64_t g_window_stream_next_handle = 1;

static void fabushi_compute_clamped_dims(
    size_t src_w,
    size_t src_h,
    uint32_t max_dimension,
    size_t *out_w,
    size_t *out_h
) {
    size_t w = src_w;
    size_t h = src_h;
    if (max_dimension > 0) {
        size_t max_side = (w > h) ? w : h;
        if (max_side > (size_t)max_dimension) {
            double scale = (double)max_dimension / (double)max_side;
            w = (size_t)((double)w * scale + 0.5);
            h = (size_t)((double)h * scale + 0.5);
        }
    }
    if (w < 2) w = 2;
    if (h < 2) h = 2;
    *out_w = w;
    *out_h = h;
}

uint64_t fabushi_sck_window_stream_start(
    uint32_t window_id,
    uint32_t target_fps,
    uint32_t max_dimension,
    int32_t *out_status,
    char *err_buf,
    size_t err_buf_len
) {
    if (out_status) {
        *out_status = FABUSHI_SCK_UNAVAILABLE;
    }
    if (err_buf && err_buf_len > 0) {
        err_buf[0] = '\0';
    }
    if (window_id == 0) {
        if (out_status) *out_status = FABUSHI_SCK_NOT_FOUND;
        if (err_buf && err_buf_len > 0) {
            strlcpy(err_buf, "window_id 0 is not a valid CGWindowID", err_buf_len);
        }
        return 0;
    }

    @autoreleasepool {
        if (!CGPreflightScreenCaptureAccess()) {
            if (out_status) *out_status = FABUSHI_SCK_PERMISSION_DENIED;
            if (err_buf && err_buf_len > 0) {
                strlcpy(
                    err_buf,
                    "Screen Recording permission not granted (CGPreflightScreenCaptureAccess=false)",
                    err_buf_len
                );
            }
            return 0;
        }

        if (@available(macOS 12.3, *)) {
            Class scContentCls = NSClassFromString(@"SCShareableContent");
            Class scStreamCls = NSClassFromString(@"SCStream");
            if (!scContentCls || !scStreamCls) {
                if (out_status) *out_status = FABUSHI_SCK_UNAVAILABLE;
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "ScreenCaptureKit SCStream unavailable at runtime", err_buf_len);
                }
                return 0;
            }

            uint32_t clampedFps = target_fps < 1 ? 15 : (target_fps > 60 ? 60 : target_fps);
            uint32_t clampedMaxDim = max_dimension == 0 ? 1280 : (max_dimension < 240 ? 240 : (max_dimension > 2560 ? 2560 : max_dimension));

            dispatch_semaphore_t contentSem = dispatch_semaphore_create(0);
            __block SCShareableContent *capturedContent = nil;
            __block NSError *contentErr = nil;

            [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                       onScreenWindowsOnly:NO
                                                         completionHandler:^(SCShareableContent * _Nullable content, NSError * _Nullable error) {
                capturedContent = content;
                contentErr = error;
                dispatch_semaphore_signal(contentSem);
            }];

            if (dispatch_semaphore_wait(contentSem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3000 * NSEC_PER_MSEC))) != 0) {
                if (out_status) *out_status = FABUSHI_SCK_ERROR;
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "Timed out querying SCShareableContent for SCStream window session", err_buf_len);
                }
                return 0;
            }

            if (contentErr) {
                if (out_status) {
                    *out_status = fabushi_is_tcc_denied_error(contentErr)
                        ? FABUSHI_SCK_PERMISSION_DENIED
                        : FABUSHI_SCK_ERROR;
                }
                if (err_buf && err_buf_len > 0) {
                    NSString *msg = [NSString stringWithFormat:@"SCShareableContent failed [%@ %ld]: %@",
                                     contentErr.domain ?: @"SCStreamErrorDomain",
                                     (long)contentErr.code,
                                     contentErr.localizedDescription ?: @"unknown"];
                    fabushi_copy_cstr(err_buf, err_buf_len, msg);
                }
                return 0;
            }

            SCWindow *targetWin = nil;
            for (SCWindow *w in capturedContent.windows) {
                if ((uint32_t)w.windowID == window_id) {
                    targetWin = w;
                    break;
                }
            }
            if (!targetWin) {
                if (out_status) *out_status = FABUSHI_SCK_NOT_FOUND;
                if (err_buf && err_buf_len > 0) {
                    snprintf(err_buf, err_buf_len, "Window %u not found in SCShareableContent", window_id);
                }
                return 0;
            }

            SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:targetWin];
            if (!filter) {
                if (out_status) *out_status = FABUSHI_SCK_ERROR;
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "SCContentFilter initWithDesktopIndependentWindow returned nil", err_buf_len);
                }
                return 0;
            }

            CGRect rect = targetWin.frame;
            double scale = 2.0;
            if (@available(macOS 14.0, *)) {
                CGRect contentRect = filter.contentRect;
                if (isfinite(contentRect.size.width) && isfinite(contentRect.size.height) &&
                    contentRect.size.width > 0.0 && contentRect.size.height > 0.0) {
                    rect = contentRect;
                }
                double pps = (double)filter.pointPixelScale;
                if (isfinite(pps) && pps >= 1.0) {
                    scale = pps;
                }
            }
            size_t baseW = (size_t)(rect.size.width * scale + 0.5);
            size_t baseH = (size_t)(rect.size.height * scale + 0.5);
            if (baseW == 0 || baseH == 0 || baseW > 16384 || baseH > 16384) {
                if (out_status) *out_status = FABUSHI_SCK_ERROR;
                if (err_buf && err_buf_len > 0) {
                    snprintf(err_buf, err_buf_len, "Window %u has invalid stream pixel dimensions %zux%zu", window_id, baseW, baseH);
                }
                return 0;
            }

            size_t pixelW = baseW;
            size_t pixelH = baseH;
            fabushi_compute_clamped_dims(baseW, baseH, clampedMaxDim, &pixelW, &pixelH);

            SCStreamConfiguration *config = [[SCStreamConfiguration alloc] init];
            config.width = pixelW;
            config.height = pixelH;
            config.showsCursor = NO;
            config.scalesToFit = YES;
            config.pixelFormat = kCVPixelFormatType_32BGRA;
            config.minimumFrameInterval = CMTimeMake(1, (int32_t)clampedFps);
            config.queueDepth = 3;

            pthread_mutex_lock(&g_window_streams_mutex);
            if (!g_window_streams) {
                g_window_streams = [[NSMutableDictionary alloc] init];
            }
            if (g_window_streams.count >= FABUSHI_MAX_WINDOW_STREAMS) {
                pthread_mutex_unlock(&g_window_streams_mutex);
                if (out_status) *out_status = FABUSHI_SCK_ERROR;
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "Maximum concurrent macOS SCStream window sessions reached", err_buf_len);
                }
                return 0;
            }
            uint64_t handleId = g_window_stream_next_handle++;
            if (handleId == 0) {
                handleId = g_window_stream_next_handle++;
            }
            pthread_mutex_unlock(&g_window_streams_mutex);

            FabushiSckWindowStreamSession *session =
                [[FabushiSckWindowStreamSession alloc] initWithHandle:handleId
                                                             windowId:window_id
                                                            targetFps:clampedFps
                                                         maxDimension:clampedMaxDim];
            session.basePixelWidth = baseW;
            session.basePixelHeight = baseH;
            session.sampleQueue = dispatch_queue_create("com.fabushi.sck.window-stream", DISPATCH_QUEUE_SERIAL);

            SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:config delegate:session];
            if (!stream) {
                if (out_status) *out_status = FABUSHI_SCK_ERROR;
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "SCStream initWithFilter returned nil", err_buf_len);
                }
                return 0;
            }

            NSError *addErr = nil;
            BOOL added = [stream addStreamOutput:session
                                            type:SCStreamOutputTypeScreen
                              sampleHandlerQueue:session.sampleQueue
                                           error:&addErr];
            if (!added || addErr) {
                if (out_status) *out_status = FABUSHI_SCK_ERROR;
                if (err_buf && err_buf_len > 0) {
                    NSString *msg = addErr
                        ? [NSString stringWithFormat:@"SCStream addStreamOutput failed: %@", addErr.localizedDescription]
                        : @"SCStream addStreamOutput returned NO";
                    fabushi_copy_cstr(err_buf, err_buf_len, msg);
                }
                return 0;
            }

            session.stream = stream;

            dispatch_semaphore_t startSem = dispatch_semaphore_create(0);
            __block NSError *startErr = nil;
            [stream startCaptureWithCompletionHandler:^(NSError * _Nullable error) {
                startErr = error;
                dispatch_semaphore_signal(startSem);
            }];

            if (dispatch_semaphore_wait(startSem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3000 * NSEC_PER_MSEC))) != 0) {
                [stream stopCaptureWithCompletionHandler:^(NSError * _Nullable _ignore) { (void)_ignore; }];
                if (out_status) *out_status = FABUSHI_SCK_ERROR;
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "Timed out starting SCStream single-window capture", err_buf_len);
                }
                return 0;
            }

            if (startErr) {
                if (out_status) {
                    *out_status = fabushi_is_tcc_denied_error(startErr)
                        ? FABUSHI_SCK_PERMISSION_DENIED
                        : FABUSHI_SCK_ERROR;
                }
                if (err_buf && err_buf_len > 0) {
                    NSString *msg = [NSString stringWithFormat:@"SCStream startCapture failed [%@ %ld]: %@",
                                     startErr.domain ?: @"SCStreamErrorDomain",
                                     (long)startErr.code,
                                     startErr.localizedDescription ?: @"unknown"];
                    fabushi_copy_cstr(err_buf, err_buf_len, msg);
                }
                return 0;
            }

            pthread_mutex_lock(&g_window_streams_mutex);
            g_window_streams[@(handleId)] = session;
            pthread_mutex_unlock(&g_window_streams_mutex);

            if (out_status) *out_status = FABUSHI_SCK_OK;
            return handleId;
        }

        if (out_status) *out_status = FABUSHI_SCK_UNAVAILABLE;
        if (err_buf && err_buf_len > 0) {
            strlcpy(err_buf, "ScreenCaptureKit persistent SCStream requires macOS 12.3+", err_buf_len);
        }
        return 0;
    }
}

bool fabushi_sck_window_stream_wait(
    uint64_t handle_id,
    uint64_t last_seen_seq,
    uint32_t timeout_ms
) {
    if (handle_id == 0) {
        return false;
    }
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            FabushiSckWindowStreamSession *session = nil;
            pthread_mutex_lock(&g_window_streams_mutex);
            if (g_window_streams) {
                session = (FabushiSckWindowStreamSession *)g_window_streams[@(handle_id)];
            }
            pthread_mutex_unlock(&g_window_streams_mutex);

            if (!session) {
                return false;
            }

            uint32_t clamped_ms = timeout_ms < 1 ? 1 : (timeout_ms > 2000 ? 2000 : timeout_ms);
            uint64_t deadline_ns = fabushi_monotonic_ns() + (uint64_t)clamped_ms * 1000000ULL;

            pthread_mutex_lock(&session->_frameLock);
            while (!session->_stopped &&
                   !(session->_hasUnreadFrame && session->_latestSeq > last_seen_seq && session->_latestBgra != NULL)) {
                uint64_t now_ns = fabushi_monotonic_ns();
                if (now_ns >= deadline_ns) {
                    break;
                }
                uint64_t rem_ns = deadline_ns - now_ns;
                struct timespec rel;
                rel.tv_sec = (time_t)(rem_ns / 1000000000ULL);
                rel.tv_nsec = (long)(rem_ns % 1000000000ULL);
                int rc = pthread_cond_timedwait_relative_np(&session->_frameCond, &session->_frameLock, &rel);
                if (rc == ETIMEDOUT || (rc != 0 && rc != EINTR)) {
                    break;
                }
            }
            bool ready = (!session->_stopped &&
                          session->_hasUnreadFrame &&
                          session->_latestSeq > last_seen_seq &&
                          session->_latestBgra != NULL);
            pthread_mutex_unlock(&session->_frameLock);
            return ready;
        }
        return false;
    }
}

FabushiSckStreamPollResultC fabushi_sck_window_stream_poll(
    uint64_t handle_id,
    uint64_t last_seen_seq,
    int32_t format,
    uint8_t jpeg_quality
) {
    FabushiSckStreamPollResultC out;
    memset(&out, 0, sizeof(out));
    out.status = FABUSHI_SCK_UNAVAILABLE;

    @autoreleasepool {
        if (!CGPreflightScreenCaptureAccess()) {
            out.status = FABUSHI_SCK_PERMISSION_DENIED;
            strlcpy(
                out.error_msg,
                "Screen Recording permission not granted (CGPreflightScreenCaptureAccess=false)",
                sizeof(out.error_msg)
            );
            return out;
        }

        if (@available(macOS 12.3, *)) {
            FabushiSckWindowStreamSession *session = nil;
            pthread_mutex_lock(&g_window_streams_mutex);
            if (g_window_streams) {
                session = (FabushiSckWindowStreamSession *)g_window_streams[@(handle_id)];
            }
            pthread_mutex_unlock(&g_window_streams_mutex);

            if (!session) {
                out.status = FABUSHI_SCK_NOT_FOUND;
                snprintf(out.error_msg, sizeof(out.error_msg), "SCStream session %llu not found", (unsigned long long)handle_id);
                return out;
            }

            uint8_t *bgraCopy = NULL;
            size_t bgraLen = 0;
            uint32_t width = 0;
            uint32_t height = 0;
            uint64_t seq = 0;
            uint64_t hash = 0;
            int64_t tsMs = 0;

            pthread_mutex_lock(&session->_frameLock);
            if (session->_stopped) {
                out.status = session->_lastErrorStatus != FABUSHI_SCK_OK
                    ? session->_lastErrorStatus
                    : FABUSHI_SCK_ERROR;
                strlcpy(
                    out.error_msg,
                    session->_lastErrorMsg[0] != '\0' ? session->_lastErrorMsg : "SCStream session stopped",
                    sizeof(out.error_msg)
                );
                pthread_mutex_unlock(&session->_frameLock);
                return out;
            }
            if (!session->_hasUnreadFrame ||
                session->_latestSeq == 0 ||
                session->_latestSeq <= last_seen_seq ||
                !session->_latestBgra ||
                session->_latestLen == 0) {
                out.status = FABUSHI_SCK_NO_NEW_FRAME;
                out.seq = session->_latestSeq;
                out.frame_hash = session->_latestHash;
                out.timestamp_ms = session->_latestTimestampMs;
                pthread_mutex_unlock(&session->_frameLock);
                return out;
            }
            // Move ownership of _latestBgra directly out under O(1) lock, eliminating
            // a ~4MB malloc + memcpy per frame while _hasUnreadFrame = false prevents re-reads.
            bgraCopy = session->_latestBgra;
            bgraLen = session->_latestLen;
            width = session->_latestWidth;
            height = session->_latestHeight;
            seq = session->_latestSeq;
            hash = session->_latestHash;
            tsMs = session->_latestTimestampMs;
            session->_latestBgra = NULL;
            session->_latestLen = 0;
            session->_hasUnreadFrame = false;
            pthread_mutex_unlock(&session->_frameLock);

            if (!bgraCopy || bgraLen == 0) {
                out.status = FABUSHI_SCK_NO_NEW_FRAME;
                return out;
            }

            out.seq = seq;
            out.frame_hash = hash;
            out.timestamp_ms = tsMs;
            out.width = width;
            out.height = height;

            if (format == FABUSHI_FMT_BGRA8) {
                out.data = bgraCopy;
                out.data_len = bgraLen;
                out.status = FABUSHI_SCK_OK;
                return out;
            }

            if (format == FABUSHI_FMT_RGBA8) {
                for (size_t i = 0; i < bgraLen; i += 4) {
                    uint8_t b = bgraCopy[i + 0];
                    uint8_t g = bgraCopy[i + 1];
                    uint8_t r = bgraCopy[i + 2];
                    uint32_t a = bgraCopy[i + 3];
                    if (a > 0 && a < 255) {
                        uint32_t ur = ((uint32_t)r * 255u + (a / 2u)) / a;
                        uint32_t ug = ((uint32_t)g * 255u + (a / 2u)) / a;
                        uint32_t ub = ((uint32_t)b * 255u + (a / 2u)) / a;
                        r = (uint8_t)(ur > 255u ? 255u : ur);
                        g = (uint8_t)(ug > 255u ? 255u : ug);
                        b = (uint8_t)(ub > 255u ? 255u : ub);
                    }
                    bgraCopy[i + 0] = r;
                    bgraCopy[i + 1] = g;
                    bgraCopy[i + 2] = b;
                    bgraCopy[i + 3] = (uint8_t)a;
                }
                out.data = bgraCopy;
                out.data_len = bgraLen;
                out.status = FABUSHI_SCK_OK;
                return out;
            }

            CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
            CGDataProviderRef provider = CGDataProviderCreateWithData(NULL, bgraCopy, bgraLen, NULL);
            CGImageRef img = CGImageCreate(
                (size_t)width,
                (size_t)height,
                8,
                32,
                (size_t)width * 4,
                cs,
                (CGBitmapInfo)(kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little),
                provider,
                NULL,
                false,
                kCGRenderingIntentDefault
            );
            bool ok = false;
            if (img) {
                ok = fabushi_encode_cgimage(
                    img,
                    format,
                    jpeg_quality,
                    &out.data,
                    &out.data_len,
                    &out.width,
                    &out.height,
                    out.error_msg,
                    sizeof(out.error_msg)
                );
                CGImageRelease(img);
            } else {
                strlcpy(out.error_msg, "CGImageCreate failed for SCStream frame", sizeof(out.error_msg));
            }
            if (provider) CGDataProviderRelease(provider);
            if (cs) CGColorSpaceRelease(cs);
            free(bgraCopy);

            out.status = ok ? FABUSHI_SCK_OK : FABUSHI_SCK_ERROR;
            return out;
        }

        strlcpy(out.error_msg, "ScreenCaptureKit persistent SCStream requires macOS 12.3+", sizeof(out.error_msg));
        return out;
    }
}

bool fabushi_sck_window_stream_update_config(
    uint64_t handle_id,
    uint32_t target_fps,
    uint32_t max_dimension
) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            FabushiSckWindowStreamSession *session = nil;
            pthread_mutex_lock(&g_window_streams_mutex);
            if (g_window_streams) {
                session = (FabushiSckWindowStreamSession *)g_window_streams[@(handle_id)];
            }
            pthread_mutex_unlock(&g_window_streams_mutex);
            if (!session || !session.stream) {
                return false;
            }

            uint32_t clampedFps = target_fps < 1 ? 15 : (target_fps > 60 ? 60 : target_fps);
            uint32_t clampedMaxDim = max_dimension == 0 ? 1280 : (max_dimension < 240 ? 240 : (max_dimension > 2560 ? 2560 : max_dimension));

            size_t pixelW = session.basePixelWidth > 0 ? session.basePixelWidth : 1280;
            size_t pixelH = session.basePixelHeight > 0 ? session.basePixelHeight : 720;
            fabushi_compute_clamped_dims(pixelW, pixelH, clampedMaxDim, &pixelW, &pixelH);

            SCStreamConfiguration *config = [[SCStreamConfiguration alloc] init];
            config.width = pixelW;
            config.height = pixelH;
            config.showsCursor = NO;
            config.scalesToFit = YES;
            config.pixelFormat = kCVPixelFormatType_32BGRA;
            config.minimumFrameInterval = CMTimeMake(1, (int32_t)clampedFps);
            config.queueDepth = 3;

            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            __block BOOL ok = NO;
            [session.stream updateConfiguration:config completionHandler:^(NSError * _Nullable error) {
                ok = (error == nil);
                dispatch_semaphore_signal(sem);
            }];
            if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(1500 * NSEC_PER_MSEC))) != 0) {
                return false;
            }
            if (ok) {
                session.targetFps = clampedFps;
                session.maxDimension = clampedMaxDim;
            }
            return ok ? true : false;
        }
        return false;
    }
}

void fabushi_sck_window_stream_stop(uint64_t handle_id) {
    if (handle_id == 0) {
        return;
    }
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            FabushiSckWindowStreamSession *session = nil;
            pthread_mutex_lock(&g_window_streams_mutex);
            if (g_window_streams) {
                session = (FabushiSckWindowStreamSession *)g_window_streams[@(handle_id)];
                [g_window_streams removeObjectForKey:@(handle_id)];
            }
            pthread_mutex_unlock(&g_window_streams_mutex);

            if (!session) {
                return;
            }

            pthread_mutex_lock(&session->_frameLock);
            session->_stopped = true;
            if (session->_latestBgra) {
                free(session->_latestBgra);
                session->_latestBgra = NULL;
            }
            session->_latestLen = 0;
            session->_hasUnreadFrame = false;
            pthread_cond_broadcast(&session->_frameCond);
            pthread_mutex_unlock(&session->_frameLock);

            SCStream *stream = session.stream;
            session.stream = nil;
            if (stream) {
                dispatch_semaphore_t sem = dispatch_semaphore_create(0);
                [stream stopCaptureWithCompletionHandler:^(NSError * _Nullable _error) {
                    (void)_error;
                    dispatch_semaphore_signal(sem);
                }];
                dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(1500 * NSEC_PER_MSEC)));
            }
        }
    }
}

// ============================================================================
// CUA 2.0 Native Click-Through Transparent Agent Cursor Overlay (AppKit)
// + CoreGraphics Window Occlusion Visibility Gate
// ============================================================================

static int64_t g_cursor_overlay_window_number = 0;

static const CGFloat kFabushiOverlayWidth = 168.0;
static const CGFloat kFabushiOverlayHeight = 80.0;
static const CGFloat kFabushiOverlayTipX = 28.0;
static const CGFloat kFabushiOverlayTipY = 54.0;

bool fabushi_is_point_visible_for_window(
    uint32_t window_id,
    double screen_x,
    double screen_y
) {
    if (window_id == 0 || !isfinite(screen_x) || !isfinite(screen_y)) {
        return false;
    }
    @autoreleasepool {
        CFArrayRef windowList = CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID
        );
        if (!windowList) {
            return false;
        }
        NSArray *windows = CFBridgingRelease(windowList);
        int64_t overlayWinNum = __atomic_load_n(&g_cursor_overlay_window_number, __ATOMIC_RELAXED);
        CGPoint pt = CGPointMake((CGFloat)screen_x, (CGFloat)screen_y);

        for (NSDictionary *win in windows) {
            NSNumber *winIdNum = win[(__bridge NSString *)kCGWindowNumber];
            if (!winIdNum) {
                continue;
            }
            int64_t curId = winIdNum.longLongValue;
            if (curId <= 0 || (overlayWinNum > 0 && curId == overlayWinNum)) {
                continue;
            }

            NSNumber *layerNum = win[(__bridge NSString *)kCGWindowLayer];
            if (layerNum && layerNum.intValue != 0) {
                continue;
            }

            NSNumber *alphaNum = win[(__bridge NSString *)kCGWindowAlpha];
            if (alphaNum && alphaNum.doubleValue <= 0.05) {
                continue;
            }

            NSDictionary *boundsDict = win[(__bridge NSString *)kCGWindowBounds];
            CGRect bounds = CGRectZero;
            if (!boundsDict ||
                !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)boundsDict, &bounds)) {
                continue;
            }
            if (bounds.size.width <= 1.0 || bounds.size.height <= 1.0) {
                continue;
            }

            if ((uint64_t)curId == (uint64_t)window_id) {
                // Allow a small 16pt margin around target bounds for edge/titlebar coordinates.
                CGRect expanded = CGRectInset(bounds, -16.0, -16.0);
                return CGRectContainsPoint(expanded, pt) ? true : false;
            }

            // Another opaque normal-layer window (e.g. Fabushi main window) covers (screen_x, screen_y)
            // in front of the target window.
            if (CGRectContainsPoint(bounds, pt)) {
                return false;
            }
        }

        // Target window is not in the on-screen list (minimized, hidden, or on another macOS Space).
        return false;
    }
}

bool fabushi_is_point_covered_by_self_window(
    double screen_x,
    double screen_y
) {
    if (!isfinite(screen_x) || !isfinite(screen_y)) {
        return false;
    }
    @autoreleasepool {
        CFArrayRef windowList = CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID
        );
        if (!windowList) {
            return false;
        }
        NSArray *windows = CFBridgingRelease(windowList);
        int64_t overlayWinNum = __atomic_load_n(&g_cursor_overlay_window_number, __ATOMIC_RELAXED);
        pid_t selfPid = getpid();
        CGPoint pt = CGPointMake((CGFloat)screen_x, (CGFloat)screen_y);

        for (NSDictionary *win in windows) {
            NSNumber *winIdNum = win[(__bridge NSString *)kCGWindowNumber];
            if (!winIdNum) {
                continue;
            }
            int64_t curId = winIdNum.longLongValue;
            if (curId <= 0 || (overlayWinNum > 0 && curId == overlayWinNum)) {
                continue;
            }

            NSNumber *layerNum = win[(__bridge NSString *)kCGWindowLayer];
            if (layerNum && layerNum.intValue != 0) {
                continue;
            }

            NSNumber *alphaNum = win[(__bridge NSString *)kCGWindowAlpha];
            if (alphaNum && alphaNum.doubleValue <= 0.05) {
                continue;
            }

            NSDictionary *boundsDict = win[(__bridge NSString *)kCGWindowBounds];
            CGRect bounds = CGRectZero;
            if (!boundsDict ||
                !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)boundsDict, &bounds)) {
                continue;
            }
            if (bounds.size.width <= 1.0 || bounds.size.height <= 1.0) {
                continue;
            }

            if (CGRectContainsPoint(bounds, pt)) {
                NSNumber *ownerPidNum = win[(__bridge NSString *)kCGWindowOwnerPID];
                return (ownerPidNum && (pid_t)ownerPidNum.intValue == selfPid) ? true : false;
            }
        }

        return false;
    }
}

@interface FabushiCursorOverlayView : NSView
@property (nonatomic, assign) uint32_t argbColor;
@property (nonatomic, assign) int32_t styleCode; // 0=Classic, 1=Magnetic, 2=Adaptive
@property (nonatomic, assign) BOOL showHalo;
@property (nonatomic, assign) double rippleProgress; // 0.0 = inactive, (0..1] = expanding
@property (nonatomic, copy) NSString *labelText;
@end

@implementation FabushiCursorOverlayView

- (BOOL)isOpaque {
    return NO;
}

- (void)drawRect:(NSRect)dirtyRect {
    (void)dirtyRect;
    [[NSColor clearColor] setFill];
    NSRectFill(self.bounds);

    CGFloat r = ((CGFloat)((self.argbColor >> 16) & 0xFF)) / 255.0;
    CGFloat g = ((CGFloat)((self.argbColor >> 8) & 0xFF)) / 255.0;
    CGFloat b = ((CGFloat)(self.argbColor & 0xFF)) / 255.0;
    NSColor *accent = [NSColor colorWithSRGBRed:r green:g blue:b alpha:1.0];

    // Anchor pointer tip at (28, 54) in bottom-left AppKit coordinates inside 168x80 view.
    NSPoint tip = NSMakePoint(kFabushiOverlayTipX, kFabushiOverlayTipY);

    // 1. Subtle soft halo around the tip (11-14pt radius).
    if (self.showHalo) {
        CGFloat haloRadius = (self.styleCode == 1) ? 14.0 : ((self.styleCode == 2) ? 12.5 : 11.0);
        NSRect haloRect = NSMakeRect(tip.x - haloRadius, tip.y - haloRadius, haloRadius * 2.0, haloRadius * 2.0);
        NSBezierPath *haloFill = [NSBezierPath bezierPathWithOvalInRect:haloRect];
        [[accent colorWithAlphaComponent:0.14] setFill];
        [haloFill fill];
        [[accent colorWithAlphaComponent:0.46] setStroke];
        haloFill.lineWidth = (self.styleCode == 1) ? 1.5 : 1.15;
        [haloFill stroke];
    }

    // 2. Expanding click ripple ring.
    if (self.rippleProgress > 0.0 && self.rippleProgress < 1.0) {
        CGFloat radius = 6.0 + (CGFloat)self.rippleProgress * 16.0;
        CGFloat alpha = (1.0 - (CGFloat)self.rippleProgress) * 0.82;
        NSRect rippleRect = NSMakeRect(tip.x - radius, tip.y - radius, radius * 2.0, radius * 2.0);
        NSBezierPath *ripple = [NSBezierPath bezierPathWithOvalInRect:rippleRect];
        [[accent colorWithAlphaComponent:alpha] setStroke];
        ripple.lineWidth = 1.8;
        [ripple stroke];
    }

    // 3. Refined compact vector Agent pointer (~16pt tall) with subtle drop shadow & white outline.
    NSBezierPath *arrow = [NSBezierPath bezierPath];
    [arrow moveToPoint:tip];
    [arrow lineToPoint:NSMakePoint(tip.x + 0.0, tip.y - 13.5)];
    [arrow lineToPoint:NSMakePoint(tip.x + 3.6, tip.y - 10.4)];
    [arrow lineToPoint:NSMakePoint(tip.x + 6.8, tip.y - 16.0)];
    [arrow lineToPoint:NSMakePoint(tip.x + 9.0, tip.y - 14.9)];
    [arrow lineToPoint:NSMakePoint(tip.x + 5.8, tip.y - 9.4)];
    [arrow lineToPoint:NSMakePoint(tip.x + 10.4, tip.y - 9.2)];
    [arrow closePath];
    arrow.lineJoinStyle = NSLineJoinStyleRound;

    [NSGraphicsContext saveGraphicsState];
    NSShadow *arrowShadow = [[NSShadow alloc] init];
    arrowShadow.shadowColor = [[NSColor blackColor] colorWithAlphaComponent:0.28];
    arrowShadow.shadowOffset = NSMakeSize(0.0, -1.0);
    arrowShadow.shadowBlurRadius = 2.5;
    [arrowShadow set];
    [accent setFill];
    [arrow fill];
    [NSGraphicsContext restoreGraphicsState];

    [[NSColor whiteColor] setStroke];
    arrow.lineWidth = 1.35;
    [arrow stroke];

    // 4. Crisp single-line auto-sized capsule label pill (max 116pt, tail-truncated, never wraps).
    NSString *badge = self.labelText.length > 0 ? self.labelText : @"AI";
    if ([badge rangeOfCharacterFromSet:[NSCharacterSet newlineCharacterSet]].location != NSNotFound) {
        badge = [[badge componentsSeparatedByCharactersInSet:[NSCharacterSet newlineCharacterSet]]
            componentsJoinedByString:@" "];
    }
    if (badge.length > 64) {
        badge = [badge substringToIndex:64];
    }

    NSMutableParagraphStyle *para = [[NSMutableParagraphStyle alloc] init];
    para.lineBreakMode = NSLineBreakByTruncatingTail;
    para.alignment = NSTextAlignmentLeft;

    NSFont *font = [NSFont systemFontOfSize:10.0 weight:NSFontWeightSemibold];
    NSDictionary *attrs = @{
        NSFontAttributeName: font,
        NSForegroundColorAttributeName: [NSColor whiteColor],
        NSParagraphStyleAttributeName: para,
    };

    NSSize textSize = [badge sizeWithAttributes:attrs];
    CGFloat horizPad = 7.0;
    CGFloat maxPillW = 116.0;
    CGFloat pillW = fmax(24.0, fmin(ceil(textSize.width) + horizPad * 2.0, maxPillW));
    CGFloat pillH = 17.0;
    NSRect pillRect = NSMakeRect(tip.x + 14.0, tip.y - 29.0, pillW, pillH);
    NSBezierPath *pill = [NSBezierPath bezierPathWithRoundedRect:pillRect
                                                         xRadius:(pillH * 0.5)
                                                         yRadius:(pillH * 0.5)];

    [NSGraphicsContext saveGraphicsState];
    NSShadow *pillShadow = [[NSShadow alloc] init];
    pillShadow.shadowColor = [[NSColor blackColor] colorWithAlphaComponent:0.24];
    pillShadow.shadowOffset = NSMakeSize(0.0, -1.0);
    pillShadow.shadowBlurRadius = 2.5;
    [pillShadow set];
    [[accent colorWithAlphaComponent:0.92] setFill];
    [pill fill];
    [NSGraphicsContext restoreGraphicsState];

    [[[NSColor whiteColor] colorWithAlphaComponent:0.55] setStroke];
    pill.lineWidth = 0.75;
    [pill stroke];

    CGFloat lineH = ceil(textSize.height);
    CGFloat textY = pillRect.origin.y + floor((pillH - lineH) * 0.5);
    NSRect textRect = NSMakeRect(
        pillRect.origin.x + horizPad,
        textY,
        fmax(1.0, pillW - horizPad * 2.0),
        lineH
    );
    [badge drawWithRect:textRect
                options:(NSStringDrawingUsesLineFragmentOrigin | NSStringDrawingTruncatesLastVisibleLine)
             attributes:attrs
                context:nil];
}

@end

@interface FabushiCursorOverlayController : NSObject
@property (nonatomic, strong) NSWindow *window;
@property (nonatomic, strong) FabushiCursorOverlayView *cursorView;
@property (nonatomic, strong) NSTimer *rippleTimer;
@property (nonatomic, strong) NSTimer *idleHideTimer;
@property (nonatomic, assign) NSTimeInterval rippleStartUptime;
@property (nonatomic, assign) BOOL hasRenderedOnce;
@property (nonatomic, assign) uint32_t lastArgb;
@property (nonatomic, assign) int32_t lastStyle;
@property (nonatomic, assign) BOOL lastShowHalo;
@property (nonatomic, copy) NSString *lastLabel;
@property (nonatomic, assign) double lastRippleProgress;
@property (nonatomic, assign) BOOL hasLastOrigin;
@property (nonatomic, assign) NSPoint lastOrigin;
@end

@implementation FabushiCursorOverlayController

+ (instancetype)shared {
    static FabushiCursorOverlayController *inst = nil;
    static dispatch_once_t onceToken = 0;
    dispatch_once(&onceToken, ^{
        inst = [[FabushiCursorOverlayController alloc] init];
    });
    return inst;
}

- (void)ensureWindow {
    if (self.window) {
        return;
    }
    NSRect frame = NSMakeRect(0.0, 0.0, kFabushiOverlayWidth, kFabushiOverlayHeight);
    NSWindow *win = [[NSWindow alloc] initWithContentRect:frame
                                                styleMask:NSWindowStyleMaskBorderless
                                                  backing:NSBackingStoreBuffered
                                                    defer:NO];
    win.ignoresMouseEvents = YES;
    win.opaque = NO;
    win.backgroundColor = [NSColor clearColor];
    win.hasShadow = NO;
    win.level = NSFloatingWindowLevel;
    win.hidesOnDeactivate = NO;
    win.releasedWhenClosed = NO;
    win.collectionBehavior =
        NSWindowCollectionBehaviorCanJoinAllSpaces |
        NSWindowCollectionBehaviorFullScreenAuxiliary |
        NSWindowCollectionBehaviorStationary |
        NSWindowCollectionBehaviorIgnoresCycle;

    FabushiCursorOverlayView *view = [[FabushiCursorOverlayView alloc] initWithFrame:frame];
    view.wantsLayer = YES;
    view.layerContentsRedrawPolicy = NSViewLayerContentsRedrawOnSetNeedsDisplay;
    win.contentView = view;
    self.window = win;
    self.cursorView = view;

    NSInteger winNum = win.windowNumber;
    if (winNum > 0) {
        __atomic_store_n(&g_cursor_overlay_window_number, (int64_t)winNum, __ATOMIC_RELAXED);
    }
}

- (void)tickRipple:(NSTimer *)timer {
    (void)timer;
    NSTimeInterval elapsed = [[NSProcessInfo processInfo] systemUptime] - self.rippleStartUptime;
    double progress = elapsed / 0.32;
    if (progress >= 1.0) {
        self.cursorView.rippleProgress = 0.0;
        self.lastRippleProgress = 0.0;
        [self.rippleTimer invalidate];
        self.rippleTimer = nil;
    } else {
        self.cursorView.rippleProgress = progress;
        self.lastRippleProgress = progress;
    }
    [self.cursorView setNeedsDisplay:YES];
}

- (void)onIdleHideTimer:(NSTimer *)timer {
    (void)timer;
    self.idleHideTimer = nil;
    [self hideOverlay];
}

- (void)updateScreenX:(double)screenX
              screenY:(double)screenY
            argbColor:(uint32_t)argbColor
            styleCode:(int32_t)styleCode
             showHalo:(BOOL)showHalo
        triggerRipple:(BOOL)triggerRipple
                label:(NSString *)label {
    [self ensureWindow];
    if (!self.window || !self.cursorView) {
        return;
    }

    NSInteger winNum = self.window.windowNumber;
    if (winNum > 0) {
        __atomic_store_n(&g_cursor_overlay_window_number, (int64_t)winNum, __ATOMIC_RELAXED);
    }

    NSScreen *primary = [[NSScreen screens] firstObject];
    CGFloat primaryH = primary ? primary.frame.size.height : 1080.0;
    CGFloat appkitY = primaryH - (CGFloat)screenY;

    // Align pointer tip (kFabushiOverlayTipX, kFabushiOverlayTipY) with Quartz (screenX, screenY).
    NSPoint origin = NSMakePoint(
        round((CGFloat)screenX - kFabushiOverlayTipX),
        round(appkitY - kFabushiOverlayTipY)
    );
    if (!self.hasLastOrigin || origin.x != self.lastOrigin.x || origin.y != self.lastOrigin.y) {
        [self.window setFrameOrigin:origin];
        self.lastOrigin = origin;
        self.hasLastOrigin = YES;
    }

    NSString *effectiveLabel = (label && label.length > 0) ? label : @"AI";
    BOOL wasHidden = !self.window.isVisible;
    BOOL labelEqual = (self.lastLabel == effectiveLabel) || [self.lastLabel isEqualToString:effectiveLabel];
    BOOL visualChanged = !self.hasRenderedOnce
        || wasHidden
        || self.lastArgb != argbColor
        || self.lastStyle != styleCode
        || self.lastShowHalo != showHalo
        || !labelEqual;

    if (triggerRipple) {
        self.rippleStartUptime = [[NSProcessInfo processInfo] systemUptime];
        self.cursorView.rippleProgress = 0.05;
        visualChanged = YES;
        if (!self.rippleTimer) {
            self.rippleTimer = [NSTimer scheduledTimerWithTimeInterval:(1.0 / 60.0)
                                                                target:self
                                                              selector:@selector(tickRipple:)
                                                              userInfo:nil
                                                               repeats:YES];
        }
    } else if (self.cursorView.rippleProgress != self.lastRippleProgress) {
        visualChanged = YES;
    }

    // Only redraw the CoreAnimation layer when visual attributes/ripple change or transitioning
    // from hidden to visible — pure coordinate moves only reposition the composited window!
    if (visualChanged) {
        self.cursorView.argbColor = argbColor;
        self.cursorView.styleCode = styleCode;
        self.cursorView.showHalo = showHalo;
        self.cursorView.labelText = effectiveLabel;

        self.lastArgb = argbColor;
        self.lastStyle = styleCode;
        self.lastShowHalo = showHalo;
        self.lastLabel = effectiveLabel;
        self.lastRippleProgress = self.cursorView.rippleProgress;
        self.hasRenderedOnce = YES;

        [self.cursorView setNeedsDisplay:YES];
    }

    // Non-activating orderFrontRegardless ONLY on hidden -> shown transition; never re-order on
    // every coordinate update (repeated z-reordering causes visible WindowServer flicker).
    if (wasHidden) {
        [self.window orderFrontRegardless];
    }

    // Safety auto-hide after 3.0s of inactivity so a stale Agent cursor can never remain
    // glued to the desktop after a turn finishes, fails, or switches back to chat.
    if (self.idleHideTimer) {
        [self.idleHideTimer invalidate];
        self.idleHideTimer = nil;
    }
    self.idleHideTimer = [NSTimer scheduledTimerWithTimeInterval:3.0
                                                          target:self
                                                        selector:@selector(onIdleHideTimer:)
                                                        userInfo:nil
                                                         repeats:NO];
}

- (void)hideOverlay {
    if (self.idleHideTimer) {
        [self.idleHideTimer invalidate];
        self.idleHideTimer = nil;
    }
    if (self.rippleTimer) {
        [self.rippleTimer invalidate];
        self.rippleTimer = nil;
    }
    if (self.cursorView && self.cursorView.rippleProgress != 0.0) {
        self.cursorView.rippleProgress = 0.0;
        self.lastRippleProgress = 0.0;
        [self.cursorView setNeedsDisplay:YES];
    }
    if (self.window && self.window.isVisible) {
        [self.window orderOut:nil];
    }
}

@end

bool fabushi_cursor_overlay_is_available(void) {
    return (NSApp != nil);
}

bool fabushi_cursor_overlay_update(
    double screen_x,
    double screen_y,
    uint32_t argb_color,
    int32_t style_code,
    bool show_halo,
    bool trigger_ripple,
    const char *label_utf8
) {
    if (NSApp == nil) {
        return false;
    }
    @autoreleasepool {
        NSString *label = (label_utf8 && label_utf8[0] != '\0')
            ? [NSString stringWithUTF8String:label_utf8]
            : @"AI";
        dispatch_async(dispatch_get_main_queue(), ^{
            @autoreleasepool {
                [[FabushiCursorOverlayController shared] updateScreenX:screen_x
                                                               screenY:screen_y
                                                             argbColor:argb_color
                                                             styleCode:style_code
                                                              showHalo:(show_halo ? YES : NO)
                                                         triggerRipple:(trigger_ripple ? YES : NO)
                                                                 label:label];
            }
        });
        return true;
    }
}

void fabushi_cursor_overlay_hide(void) {
    if (NSApp == nil) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        @autoreleasepool {
            [[FabushiCursorOverlayController shared] hideOverlay];
        }
    });
}

// ============================================================================
// CUA 2.0 macOS Vision Framework OS-Native OCR (MIT-Clean Visual Grounding)
// ============================================================================

@interface FabushiVisionOcrBox : NSObject
@property (nonatomic, assign) BOOL timedOut;
@property (nonatomic, assign) BOOL ok;
@property (nonatomic, strong) NSError *visionErr;
@property (nonatomic, copy) NSArray *results;
@end

@implementation FabushiVisionOcrBox
@end

int32_t fabushi_vision_ocr_rgba(
    const uint8_t *rgba_bytes,
    size_t rgba_len,
    uint32_t width,
    uint32_t height,
    uint8_t **out_json,
    size_t *out_len,
    char *err_buf,
    size_t err_buf_len
) {
    if (out_json) *out_json = NULL;
    if (out_len) *out_len = 0;
    if (err_buf && err_buf_len > 0) err_buf[0] = '\0';

    if (!rgba_bytes || !out_json || !out_len || width == 0 || height == 0 || width > 16384 || height > 16384) {
        if (err_buf && err_buf_len > 0) {
            strlcpy(err_buf, "Invalid RGBA buffer or dimensions for Vision OCR", err_buf_len);
        }
        return FABUSHI_SCK_ERROR;
    }
    size_t expected = (size_t)width * (size_t)height * 4;
    if (rgba_len != expected) {
        if (err_buf && err_buf_len > 0) {
            strlcpy(err_buf, "RGBA buffer length does not match width*height*4", err_buf_len);
        }
        return FABUSHI_SCK_ERROR;
    }

    @autoreleasepool {
        if (@available(macOS 10.15, *)) {
            Class reqCls = NSClassFromString(@"VNRecognizeTextRequest");
            Class handlerCls = NSClassFromString(@"VNImageRequestHandler");
            if (!reqCls || !handlerCls) {
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "Vision VNRecognizeTextRequest unavailable at runtime", err_buf_len);
                }
                return FABUSHI_SCK_UNAVAILABLE;
            }

            // Copy RGBA bytes into an owned NSData so a timed-out background Vision task can
            // never read freed Rust slice memory.
            NSData *ownedData = [NSData dataWithBytes:rgba_bytes length:rgba_len];
            if (!ownedData) {
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "Out of memory copying RGBA buffer for Vision OCR", err_buf_len);
                }
                return FABUSHI_SCK_ERROR;
            }

            CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
            CGDataProviderRef provider = CGDataProviderCreateWithCFData((__bridge CFDataRef)ownedData);
            CGImageRef cgImg = CGImageCreate(
                (size_t)width,
                (size_t)height,
                8,
                32,
                (size_t)width * 4,
                cs,
                (CGBitmapInfo)(kCGImageAlphaNoneSkipLast | kCGBitmapByteOrder32Big),
                provider,
                NULL,
                false,
                kCGRenderingIntentDefault
            );
            if (provider) CGDataProviderRelease(provider);
            if (cs) CGColorSpaceRelease(cs);
            if (!cgImg) {
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "CGImageCreate failed for Vision OCR input", err_buf_len);
                }
                return FABUSHI_SCK_ERROR;
            }

            dispatch_semaphore_t ocrSem = dispatch_semaphore_create(0);
            FabushiVisionOcrBox *ocrBox = [[FabushiVisionOcrBox alloc] init];

            dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                @autoreleasepool {
                    VNRecognizeTextRequest *request = [[VNRecognizeTextRequest alloc] init];
                    request.recognitionLevel = VNRequestTextRecognitionLevelAccurate;
                    request.usesLanguageCorrection = YES;
                    if (@available(macOS 13.0, *)) {
                        request.automaticallyDetectsLanguage = YES;
                    }

                    VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithCGImage:cgImg options:@{}];
                    NSError *visionErr = nil;
                    BOOL ok = [handler performRequests:@[request] error:&visionErr];
                    CGImageRelease(cgImg);

                    @synchronized(ocrBox) {
                        if (!ocrBox.timedOut) {
                            ocrBox.ok = ok;
                            ocrBox.visionErr = visionErr;
                            ocrBox.results = ok ? [request.results copy] : nil;
                        }
                    }
                    dispatch_semaphore_signal(ocrSem);
                }
            });

            // Hard 2.5s ceiling so a slow or hung Vision/mediaanalysisd call never stalls CUA.
            long wait_rc = dispatch_semaphore_wait(
                ocrSem,
                dispatch_time(DISPATCH_TIME_NOW, (int64_t)(2500 * NSEC_PER_MSEC))
            );
            if (wait_rc != 0) {
                @synchronized(ocrBox) {
                    ocrBox.timedOut = YES;
                }
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "Vision OCR timed out after 2500ms", err_buf_len);
                }
                return FABUSHI_SCK_ERROR;
            }

            BOOL ok = NO;
            NSError *visionErr = nil;
            NSArray<VNRecognizedTextObservation *> *results = nil;
            @synchronized(ocrBox) {
                ok = ocrBox.ok;
                visionErr = ocrBox.visionErr;
                results = ocrBox.results;
            }

            if (!ok || visionErr) {
                if (err_buf && err_buf_len > 0) {
                    NSString *msg = visionErr
                        ? [NSString stringWithFormat:@"Vision OCR failed: %@", visionErr.localizedDescription]
                        : @"Vision OCR performRequests returned NO";
                    fabushi_copy_cstr(err_buf, err_buf_len, msg);
                }
                return FABUSHI_SCK_ERROR;
            }

            NSMutableArray<NSDictionary *> *spans = [NSMutableArray array];
            const NSUInteger kMaxSpans = 512;
            for (VNRecognizedTextObservation *obs in results) {
                if (spans.count >= kMaxSpans) {
                    break;
                }
                NSArray<VNRecognizedText *> *top = [obs topCandidates:1];
                VNRecognizedText *best = top.firstObject;
                if (!best || best.string.length == 0) {
                    continue;
                }
                CGRect box = obs.boundingBox;
                int32_t px = (int32_t)floor(box.origin.x * (double)width);
                int32_t py = (int32_t)floor((1.0 - (box.origin.y + box.size.height)) * (double)height);
                int32_t pw = (int32_t)ceil(box.size.width * (double)width);
                int32_t ph = (int32_t)ceil(box.size.height * (double)height);
                if (px < 0) px = 0;
                if (py < 0) py = 0;
                if (pw < 1) pw = 1;
                if (ph < 1) ph = 1;
                if ((uint32_t)(px + pw) > width) pw = (int32_t)width - px;
                if ((uint32_t)(py + ph) > height) ph = (int32_t)height - py;
                if (pw <= 0 || ph <= 0) {
                    continue;
                }
                [spans addObject:@{
                    @"text": best.string,
                    @"confidence": @(best.confidence),
                    @"bounds": @[@(px), @(py), @(pw), @(ph)],
                }];
            }

            NSError *jsonErr = nil;
            NSData *jsonData = [NSJSONSerialization dataWithJSONObject:spans options:0 error:&jsonErr];
            if (!jsonData || jsonErr) {
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "Failed to serialize Vision OCR spans to JSON", err_buf_len);
                }
                return FABUSHI_SCK_ERROR;
            }

            uint8_t *copy = (uint8_t *)malloc(jsonData.length);
            if (!copy) {
                if (err_buf && err_buf_len > 0) {
                    strlcpy(err_buf, "Out of memory allocating Vision OCR JSON buffer", err_buf_len);
                }
                return FABUSHI_SCK_ERROR;
            }
            memcpy(copy, jsonData.bytes, jsonData.length);
            *out_json = copy;
            *out_len = jsonData.length;
            return FABUSHI_SCK_OK;
        }

        if (err_buf && err_buf_len > 0) {
            strlcpy(err_buf, "macOS Vision OCR requires macOS 10.15+", err_buf_len);
        }
        return FABUSHI_SCK_UNAVAILABLE;
    }
}

// ============================================================================
// Secure Event Input Probe & Draw-Overlay Capture Visibility Toggle
// ============================================================================

static _Atomic bool g_fabushi_draw_visible_to_capture = false;

static bool fabushi_sck_draw_visible_flag(void) {
    return g_fabushi_draw_visible_to_capture;
}

void fabushi_sck_set_draw_visible_to_capture(bool visible) {
    g_fabushi_draw_visible_to_capture = visible;
}

bool fabushi_sck_get_draw_visible_to_capture(void) {
    return g_fabushi_draw_visible_to_capture;
}

bool fabushi_is_secure_event_input_enabled(void) {
    return IsSecureEventInputEnabled() ? true : false;
}

// ============================================================================
// Dynamic macOS Keyboard Layout Resolution (TIS + UCKeyTranslate + ASCII Fallback)
// ============================================================================

static pthread_mutex_t g_fabushi_kb_lock = PTHREAD_MUTEX_INITIALIZER;
static NSData *g_fabushi_cached_layout_primary = nil;
static NSData *g_fabushi_cached_layout_ascii = nil;
static bool g_fabushi_kb_observer_installed = false;

static NSData *fabushi_extract_uchr_data(TISInputSourceRef src) {
    if (!src) {
        return nil;
    }
    CFDataRef layoutRef = (CFDataRef)TISGetInputSourceProperty(src, kTISPropertyUnicodeKeyLayoutData);
    if (!layoutRef) {
        return nil;
    }
    CFIndex len = CFDataGetLength(layoutRef);
    const UInt8 *bytes = CFDataGetBytePtr(layoutRef);
    if (!bytes || len <= 0) {
        return nil;
    }
    return [NSData dataWithBytes:bytes length:(NSUInteger)len];
}

static void fabushi_refresh_keyboard_layout_cache_on_current_thread(void) {
    @autoreleasepool {
        TISInputSourceRef current = TISCopyCurrentKeyboardLayoutInputSource();
        NSData *primaryData = fabushi_extract_uchr_data(current);
        if (current) {
            CFRelease(current);
        }
        TISInputSourceRef ascii = TISCopyCurrentASCIICapableKeyboardLayoutInputSource();
        NSData *asciiData = fabushi_extract_uchr_data(ascii);
        if (ascii) {
            CFRelease(ascii);
        }
        pthread_mutex_lock(&g_fabushi_kb_lock);
        g_fabushi_cached_layout_primary = primaryData;
        g_fabushi_cached_layout_ascii = asciiData;
        pthread_mutex_unlock(&g_fabushi_kb_lock);
    }
}

static void fabushi_on_input_source_changed(
    CFNotificationCenterRef center,
    void *observer,
    CFNotificationName name,
    const void *object,
    CFDictionaryRef userInfo
) {
    (void)center;
    (void)observer;
    (void)name;
    (void)object;
    (void)userInfo;
    fabushi_refresh_keyboard_layout_cache_on_current_thread();
}

static void fabushi_ensure_keyboard_layout_cache(void) {
    bool needsInit = false;
    pthread_mutex_lock(&g_fabushi_kb_lock);
    needsInit = (!g_fabushi_cached_layout_primary && !g_fabushi_cached_layout_ascii);
    bool installObs = (!g_fabushi_kb_observer_installed && NSApp != nil);
    if (installObs) {
        g_fabushi_kb_observer_installed = true;
    }
    pthread_mutex_unlock(&g_fabushi_kb_lock);

    if (installObs) {
        dispatch_async(dispatch_get_main_queue(), ^{
            CFNotificationCenterAddObserver(
                CFNotificationCenterGetDistributedCenter(),
                NULL,
                fabushi_on_input_source_changed,
                kTISNotifySelectedKeyboardInputSourceChanged,
                NULL,
                CFNotificationSuspensionBehaviorDeliverImmediately
            );
            fabushi_refresh_keyboard_layout_cache_on_current_thread();
        });
    }

    if (needsInit) {
        if ([NSThread isMainThread] || NSApp == nil) {
            fabushi_refresh_keyboard_layout_cache_on_current_thread();
        } else {
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            dispatch_async(dispatch_get_main_queue(), ^{
                fabushi_refresh_keyboard_layout_cache_on_current_thread();
                dispatch_semaphore_signal(sem);
            });
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(250 * NSEC_PER_MSEC)));
        }
    }
}

static bool fabushi_scan_uchr_for_char(
    NSData *layoutData,
    uint32_t target_scalar,
    uint16_t *out_keycode,
    uint64_t *out_flags
) {
    if (!layoutData || layoutData.length == 0 || target_scalar > 0xFFFF) {
        return false;
    }
    const UCKeyboardLayout *layout = (const UCKeyboardLayout *)layoutData.bytes;
    UInt32 kbdType = LMGetKbdType();
    static const UInt32 kModLayers[4] = {
        0,
        (shiftKey >> 8) & 0xFF,
        (optionKey >> 8) & 0xFF,
        ((shiftKey | optionKey) >> 8) & 0xFF,
    };
    static const uint64_t kCgFlags[4] = {
        0,
        (uint64_t)kCGEventFlagMaskShift,
        (uint64_t)kCGEventFlagMaskAlternate,
        (uint64_t)(kCGEventFlagMaskShift | kCGEventFlagMaskAlternate),
    };

    // Scan main alphanumeric/ISO keys (0..50, 93, 94) before keypad/auxiliary keys (65..127).
    uint16_t scanOrder[128];
    size_t scanLen = 0;
    for (uint16_t kc = 0; kc <= 50; kc++) {
        scanOrder[scanLen++] = kc;
    }
    scanOrder[scanLen++] = 93;
    scanOrder[scanLen++] = 94;
    for (uint16_t kc = 65; kc < 128; kc++) {
        if (kc != 93 && kc != 94) {
            scanOrder[scanLen++] = kc;
        }
    }

    for (size_t layer = 0; layer < 4; layer++) {
        for (size_t idx = 0; idx < scanLen; idx++) {
            uint16_t kc = scanOrder[idx];
            UInt32 deadKeyState = 0;
            UniChar chars[4] = {0, 0, 0, 0};
            UniCharCount actualLen = 0;
            OSStatus st = UCKeyTranslate(
                layout,
                kc,
                kUCKeyActionDown,
                kModLayers[layer],
                kbdType,
                kUCKeyTranslateNoDeadKeysMask,
                &deadKeyState,
                4,
                &actualLen,
                chars
            );
            if (st == noErr && actualLen == 1 && (uint32_t)chars[0] == target_scalar) {
                if (out_keycode) *out_keycode = kc;
                if (out_flags) *out_flags = kCgFlags[layer];
                return true;
            }
        }
    }
    return false;
}

bool fabushi_resolve_char_keycode(
    uint32_t unicode_scalar,
    uint16_t *out_keycode,
    uint64_t *out_flags
) {
    if (unicode_scalar == 0 || unicode_scalar > 0xFFFF) {
        return false;
    }
    @autoreleasepool {
        fabushi_ensure_keyboard_layout_cache();
        NSData *primary = nil;
        NSData *ascii = nil;
        pthread_mutex_lock(&g_fabushi_kb_lock);
        primary = g_fabushi_cached_layout_primary;
        ascii = g_fabushi_cached_layout_ascii;
        pthread_mutex_unlock(&g_fabushi_kb_lock);

        if (fabushi_scan_uchr_for_char(primary, unicode_scalar, out_keycode, out_flags)) {
            return true;
        }
        if (ascii && ascii != primary) {
            return fabushi_scan_uchr_for_char(ascii, unicode_scalar, out_keycode, out_flags);
        }
        return false;
    }
}

// ============================================================================
// Listen-Only CGEventTap Human-Input Monitor (Auto-Yield & Double-Esc Kill Switch)
// ============================================================================

typedef void (*FabushiHumanInputCallback)(int32_t event_kind, double x, double y, int64_t user_data);

static pthread_mutex_t g_fabushi_tap_lock = PTHREAD_MUTEX_INITIALIZER;
static FabushiHumanInputCallback g_fabushi_tap_cb = NULL;
static CFMachPortRef g_fabushi_tap_port = NULL;
static CFRunLoopRef g_fabushi_tap_runloop = NULL;
static pthread_t g_fabushi_tap_thread;
static bool g_fabushi_tap_thread_active = false;

static CGEventRef fabushi_human_tap_callback(
    CGEventTapProxy proxy,
    CGEventType type,
    CGEventRef event,
    void *refcon
) {
    (void)proxy;
    (void)refcon;

    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        pthread_mutex_lock(&g_fabushi_tap_lock);
        CFMachPortRef port = g_fabushi_tap_port;
        pthread_mutex_unlock(&g_fabushi_tap_lock);
        if (port) {
            CGEventTapEnable(port, true);
        }
        return event;
    }

    if (!event) {
        return event;
    }

    int64_t userData = CGEventGetIntegerValueField(event, kCGEventSourceUserData);
    if (userData == FABUSHI_EVENT_TAG_VALUE) {
        return event;
    }

    int32_t kind = 0;
    double x = 0.0;
    double y = 0.0;
    switch (type) {
        case kCGEventKeyDown: {
            int64_t keycode = CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
            kind = (keycode == 53) ? 1 : 2; // 1 = Escape, 2 = Key
            break;
        }
        case kCGEventLeftMouseDown:
        case kCGEventRightMouseDown:
        case kCGEventOtherMouseDown: {
            CGPoint pt = CGEventGetLocation(event);
            x = pt.x;
            y = pt.y;
            kind = 3; // Click
            break;
        }
        case kCGEventScrollWheel: {
            CGPoint pt = CGEventGetLocation(event);
            x = pt.x;
            y = pt.y;
            kind = 4; // Scroll
            break;
        }
        case kCGEventLeftMouseDragged:
        case kCGEventRightMouseDragged:
        case kCGEventOtherMouseDragged: {
            CGPoint pt = CGEventGetLocation(event);
            x = pt.x;
            y = pt.y;
            kind = 5; // Drag
            break;
        }
        case kCGEventMouseMoved: {
            CGPoint pt = CGEventGetLocation(event);
            x = pt.x;
            y = pt.y;
            kind = 6; // PointerMove
            break;
        }
        default:
            return event;
    }

    pthread_mutex_lock(&g_fabushi_tap_lock);
    FabushiHumanInputCallback cb = g_fabushi_tap_cb;
    pthread_mutex_unlock(&g_fabushi_tap_lock);
    if (cb && kind != 0) {
        cb(kind, x, y, userData);
    }
    return event;
}

@interface FabushiTapStartBox : NSObject
@property (nonatomic, strong) dispatch_semaphore_t readySem;
@property (nonatomic, assign) BOOL startedOk;
@end

@implementation FabushiTapStartBox
@end

static void *fabushi_human_tap_thread_main(void *arg) {
    FabushiTapStartBox *box = (__bridge_transfer FabushiTapStartBox *)arg;
    @autoreleasepool {
        CGEventMask mask =
            CGEventMaskBit(kCGEventKeyDown) |
            CGEventMaskBit(kCGEventLeftMouseDown) |
            CGEventMaskBit(kCGEventRightMouseDown) |
            CGEventMaskBit(kCGEventOtherMouseDown) |
            CGEventMaskBit(kCGEventScrollWheel) |
            CGEventMaskBit(kCGEventLeftMouseDragged) |
            CGEventMaskBit(kCGEventRightMouseDragged) |
            CGEventMaskBit(kCGEventOtherMouseDragged) |
            CGEventMaskBit(kCGEventMouseMoved);

        CFMachPortRef port = CGEventTapCreate(
            kCGSessionEventTap,
            kCGHeadInsertEventTap,
            kCGEventTapOptionListenOnly,
            mask,
            fabushi_human_tap_callback,
            NULL
        );
        if (!port) {
            box.startedOk = NO;
            dispatch_semaphore_signal(box.readySem);
            return NULL;
        }

        CFRunLoopSourceRef source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, port, 0);
        CFRunLoopRef rl = CFRunLoopGetCurrent();
        CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
        CGEventTapEnable(port, true);

        pthread_mutex_lock(&g_fabushi_tap_lock);
        g_fabushi_tap_port = port;
        g_fabushi_tap_runloop = (CFRunLoopRef)CFRetain(rl);
        pthread_mutex_unlock(&g_fabushi_tap_lock);

        box.startedOk = YES;
        dispatch_semaphore_signal(box.readySem);
        box = nil;

        CFRunLoopRun();

        pthread_mutex_lock(&g_fabushi_tap_lock);
        if (g_fabushi_tap_port == port) {
            g_fabushi_tap_port = NULL;
        }
        if (g_fabushi_tap_runloop) {
            CFRelease(g_fabushi_tap_runloop);
            g_fabushi_tap_runloop = NULL;
        }
        g_fabushi_tap_thread_active = false;
        pthread_mutex_unlock(&g_fabushi_tap_lock);

        CGEventTapEnable(port, false);
        CFRunLoopRemoveSource(rl, source, kCFRunLoopCommonModes);
        CFRelease(source);
        CFMachPortInvalidate(port);
        CFRelease(port);
    }
    return NULL;
}

bool fabushi_start_human_input_tap(FabushiHumanInputCallback cb) {
    if (!cb) {
        return false;
    }
    pthread_mutex_lock(&g_fabushi_tap_lock);
    g_fabushi_tap_cb = cb;
    if (g_fabushi_tap_thread_active) {
        pthread_mutex_unlock(&g_fabushi_tap_lock);
        return true;
    }
    g_fabushi_tap_thread_active = true;
    pthread_mutex_unlock(&g_fabushi_tap_lock);

    @autoreleasepool {
        FabushiTapStartBox *box = [[FabushiTapStartBox alloc] init];
        box.readySem = dispatch_semaphore_create(0);
        box.startedOk = NO;

        void *retainedArg = (__bridge_retained void *)box;
        int rc = pthread_create(&g_fabushi_tap_thread, NULL, fabushi_human_tap_thread_main, retainedArg);
        if (rc != 0) {
            FabushiTapStartBox *discard = (__bridge_transfer FabushiTapStartBox *)retainedArg;
            (void)discard;
            pthread_mutex_lock(&g_fabushi_tap_lock);
            g_fabushi_tap_thread_active = false;
            pthread_mutex_unlock(&g_fabushi_tap_lock);
            return false;
        }

        dispatch_semaphore_wait(box.readySem, DISPATCH_TIME_FOREVER);
        if (!box.startedOk) {
            pthread_join(g_fabushi_tap_thread, NULL);
            pthread_mutex_lock(&g_fabushi_tap_lock);
            g_fabushi_tap_thread_active = false;
            pthread_mutex_unlock(&g_fabushi_tap_lock);
            return false;
        }
        return true;
    }
}

void fabushi_stop_human_input_tap(void) {
    CFRunLoopRef rl = NULL;
    bool joinThread = false;
    pthread_t th = NULL;

    pthread_mutex_lock(&g_fabushi_tap_lock);
    g_fabushi_tap_cb = NULL;
    if (g_fabushi_tap_runloop) {
        rl = (CFRunLoopRef)CFRetain(g_fabushi_tap_runloop);
    }
    if (g_fabushi_tap_thread_active) {
        joinThread = true;
        th = g_fabushi_tap_thread;
    }
    pthread_mutex_unlock(&g_fabushi_tap_lock);

    if (rl) {
        CFRunLoopStop(rl);
        CFRelease(rl);
    }
    if (joinThread) {
        pthread_join(th, NULL);
    }
}

bool fabushi_is_human_input_tap_running(void) {
    pthread_mutex_lock(&g_fabushi_tap_lock);
    bool running = (g_fabushi_tap_thread_active && g_fabushi_tap_port != NULL);
    pthread_mutex_unlock(&g_fabushi_tap_lock);
    return running;
}

// ============================================================================
// Multi-Display Click-Through Native Guide / Draw Overlay (FabushiDrawOverlayController)
// ============================================================================

static NSColor *fabushi_draw_color_from_argb(uint32_t argb) {
    CGFloat a = (CGFloat)((argb >> 24) & 0xFF) / 255.0;
    if (a < (CGFloat)0x40 / 255.0) {
        a = (CGFloat)0x40 / 255.0;
    }
    CGFloat r = (CGFloat)((argb >> 16) & 0xFF) / 255.0;
    CGFloat g = (CGFloat)((argb >> 8) & 0xFF) / 255.0;
    CGFloat b = (CGFloat)(argb & 0xFF) / 255.0;
    return [NSColor colorWithSRGBRed:r green:g blue:b alpha:a];
}

@interface FabushiDrawOverlayView : NSView
@property (nonatomic, assign) CGRect screenCgBounds;
@property (nonatomic, strong) NSArray<NSDictionary *> *primitives;
@end

@implementation FabushiDrawOverlayView

- (BOOL)isFlipped {
    return YES;
}

- (BOOL)isOpaque {
    return NO;
}

- (void)drawBrandMarkAtPoint:(NSPoint)pt color:(NSColor *)accent {
    NSRect disc = NSMakeRect(pt.x, pt.y, 16.0, 16.0);
    NSBezierPath *circle = [NSBezierPath bezierPathWithOvalInRect:disc];
    [accent setFill];
    [circle fill];
    NSDictionary *attrs = @{
        NSFontAttributeName: [NSFont systemFontOfSize:10.0 weight:NSFontWeightBold],
        NSForegroundColorAttributeName: [NSColor whiteColor],
    };
    [@"F" drawAtPoint:NSMakePoint(pt.x + 4.8, pt.y + 1.5) withAttributes:attrs];
}

- (void)drawLabelPill:(NSString *)text atPoint:(NSPoint)pt accent:(NSColor *)accent {
    if (!text || text.length == 0) {
        return;
    }
    NSDictionary *attrs = @{
        NSFontAttributeName: [NSFont systemFontOfSize:12.0 weight:NSFontWeightSemibold],
        NSForegroundColorAttributeName: [NSColor whiteColor],
    };
    NSSize textSz = [text sizeWithAttributes:attrs];
    CGFloat padX = 8.0;
    CGFloat w = 16.0 + 5.0 + textSz.width + padX * 2.0;
    CGFloat h = MAX(24.0, textSz.height + 8.0);
    NSRect pill = NSMakeRect(pt.x, pt.y, w, h);
    NSBezierPath *bg = [NSBezierPath bezierPathWithRoundedRect:pill xRadius:h * 0.5 yRadius:h * 0.5];
    [[NSColor colorWithSRGBRed:0.08 green:0.09 blue:0.12 alpha:0.90] setFill];
    [bg fill];
    [accent setStroke];
    bg.lineWidth = 1.25;
    [bg stroke];
    [self drawBrandMarkAtPoint:NSMakePoint(pill.origin.x + 5.0, pill.origin.y + (h - 16.0) * 0.5) color:accent];
    [text drawAtPoint:NSMakePoint(pill.origin.x + 25.0, pill.origin.y + (h - textSz.height) * 0.5) withAttributes:attrs];
}

- (void)drawRect:(NSRect)dirtyRect {
    (void)dirtyRect;
    [[NSColor clearColor] setFill];
    NSRectFill(self.bounds);

    if (!self.primitives || self.primitives.count == 0) {
        return;
    }
    CGFloat ox = self.screenCgBounds.origin.x;
    CGFloat oy = self.screenCgBounds.origin.y;

    for (NSDictionary *item in self.primitives) {
        NSString *kind = item[@"kind"] ?: @"box";
        NSArray *rectArr = item[@"rect"];
        if (![rectArr isKindOfClass:[NSArray class]] || rectArr.count < 4) {
            continue;
        }
        CGFloat rx = [rectArr[0] doubleValue] - ox;
        CGFloat ry = [rectArr[1] doubleValue] - oy;
        CGFloat rw = [rectArr[2] doubleValue];
        CGFloat rh = [rectArr[3] doubleValue];
        NSRect localRect = NSMakeRect(rx, ry, rw, rh);

        uint32_t argb = (uint32_t)[item[@"color_argb"] unsignedIntValue];
        if (argb == 0) argb = 0xFFFF7A1A;
        NSColor *color = fabushi_draw_color_from_argb(argb);
        CGFloat lineW = (CGFloat)[item[@"line_width"] doubleValue];
        if (lineW < 1.0) lineW = 3.0;
        NSString *label = [item[@"label"] isKindOfClass:[NSString class]] ? item[@"label"] : nil;
        NSString *body = [item[@"body"] isKindOfClass:[NSString class]] ? item[@"body"] : nil;
        BOOL straight = [item[@"straight"] boolValue];

        if ([kind isEqualToString:@"box"]) {
            NSBezierPath *path = [NSBezierPath bezierPathWithRoundedRect:localRect xRadius:8.0 yRadius:8.0];
            [[color colorWithAlphaComponent:0.10] setFill];
            [path fill];
            [color setStroke];
            path.lineWidth = lineW;
            [path stroke];
            if (label.length > 0) {
                [self drawLabelPill:label atPoint:NSMakePoint(rx, MAX(4.0, ry - 28.0)) accent:color];
            }
        } else if ([kind isEqualToString:@"circle"] || [kind isEqualToString:@"ellipse"]) {
            NSBezierPath *oval = [NSBezierPath bezierPathWithOvalInRect:localRect];
            [[color colorWithAlphaComponent:0.10] setFill];
            [oval fill];
            [color setStroke];
            oval.lineWidth = lineW;
            [oval stroke];
            if (label.length > 0) {
                [self drawLabelPill:label atPoint:NSMakePoint(rx, MAX(4.0, ry - 28.0)) accent:color];
            }
        } else if ([kind isEqualToString:@"line"] || [kind isEqualToString:@"arrow"]) {
            NSArray *pts = [item[@"points"] isKindOfClass:[NSArray class]] ? item[@"points"] : nil;
            NSPoint p0 = NSMakePoint(rx, ry);
            NSPoint p1 = NSMakePoint(rx + rw, ry + rh);
            if (pts.count >= 2 && [pts[0] isKindOfClass:[NSArray class]] && [pts[1] isKindOfClass:[NSArray class]]) {
                p0 = NSMakePoint([pts[0][0] doubleValue] - ox, [pts[0][1] doubleValue] - oy);
                p1 = NSMakePoint([pts[1][0] doubleValue] - ox, [pts[1][1] doubleValue] - oy);
            }
            NSBezierPath *path = [NSBezierPath bezierPath];
            [path moveToPoint:p0];
            NSPoint ctrl = NSMakePoint((p0.x + p1.x) * 0.5, (p0.y + p1.y) * 0.5);
            if (!straight && [kind isEqualToString:@"arrow"]) {
                CGFloat dist = hypot(p1.x - p0.x, p1.y - p0.y);
                ctrl.y -= MIN(72.0, dist * 0.22);
                NSPoint c1 = NSMakePoint(p0.x + (2.0 / 3.0) * (ctrl.x - p0.x), p0.y + (2.0 / 3.0) * (ctrl.y - p0.y));
                NSPoint c2 = NSMakePoint(p1.x + (2.0 / 3.0) * (ctrl.x - p1.x), p1.y + (2.0 / 3.0) * (ctrl.y - p1.y));
                [path curveToPoint:p1 controlPoint1:c1 controlPoint2:c2];
            } else {
                [path lineToPoint:p1];
            }
            [color setStroke];
            path.lineWidth = lineW;
            path.lineCapStyle = NSLineCapStyleRound;
            [path stroke];

            if ([kind isEqualToString:@"arrow"]) {
                CGFloat angle = atan2(p1.y - ctrl.y, p1.x - ctrl.x);
                CGFloat headLen = MAX(10.0, lineW * 3.5);
                NSBezierPath *head = [NSBezierPath bezierPath];
                [head moveToPoint:p1];
                [head lineToPoint:NSMakePoint(p1.x - headLen * cos(angle - 0.45), p1.y - headLen * sin(angle - 0.45))];
                [head lineToPoint:NSMakePoint(p1.x - headLen * cos(angle + 0.45), p1.y - headLen * sin(angle + 0.45))];
                [head closePath];
                [color setFill];
                [head fill];
            }
            if (label.length > 0) {
                [self drawLabelPill:label atPoint:NSMakePoint(ctrl.x, MAX(4.0, ctrl.y - 26.0)) accent:color];
            }
        } else if ([kind isEqualToString:@"stroke"]) {
            NSArray *pts = [item[@"points"] isKindOfClass:[NSArray class]] ? item[@"points"] : nil;
            if (pts.count >= 2) {
                NSBezierPath *path = [NSBezierPath bezierPath];
                for (NSUInteger i = 0; i < pts.count; i++) {
                    NSArray *pair = pts[i];
                    if (![pair isKindOfClass:[NSArray class]] || pair.count < 2) continue;
                    NSPoint p = NSMakePoint([pair[0] doubleValue] - ox, [pair[1] doubleValue] - oy);
                    if (i == 0) [path moveToPoint:p];
                    else [path lineToPoint:p];
                }
                [color setStroke];
                path.lineWidth = lineW;
                path.lineCapStyle = NSLineCapStyleRound;
                path.lineJoinStyle = NSLineJoinStyleRound;
                [path stroke];
            }
        } else if ([kind isEqualToString:@"step_badge"]) {
            NSInteger stepNum = [item[@"step_number"] integerValue];
            NSRect badge = NSMakeRect(rx, ry, 26.0, 26.0);
            NSBezierPath *circle = [NSBezierPath bezierPathWithOvalInRect:badge];
            [color setFill];
            [circle fill];
            [[NSColor whiteColor] setStroke];
            circle.lineWidth = 1.5;
            [circle stroke];
            NSString *numStr = [NSString stringWithFormat:@"%ld", (long)MAX((NSInteger)1, stepNum)];
            NSDictionary *attrs = @{
                NSFontAttributeName: [NSFont systemFontOfSize:12.0 weight:NSFontWeightBold],
                NSForegroundColorAttributeName: [NSColor whiteColor],
            };
            NSSize nsz = [numStr sizeWithAttributes:attrs];
            [numStr drawAtPoint:NSMakePoint(rx + (26.0 - nsz.width) * 0.5, ry + (26.0 - nsz.height) * 0.5) withAttributes:attrs];
            if (label.length > 0) {
                [self drawLabelPill:label atPoint:NSMakePoint(rx + 32.0, ry + 1.0) accent:color];
            }
        } else if ([kind isEqualToString:@"label"]) {
            [self drawLabelPill:(label ?: body ?: @"Fabushi") atPoint:NSMakePoint(rx, ry) accent:color];
        } else if ([kind isEqualToString:@"card"] || [kind isEqualToString:@"answer_card"]) {
            CGFloat cardW = MAX(200.0, rw);
            CGFloat cardH = MAX(68.0, rh);
            NSRect cardRect = NSMakeRect(rx, ry, cardW, cardH);
            NSBezierPath *bg = [NSBezierPath bezierPathWithRoundedRect:cardRect xRadius:12.0 yRadius:12.0];
            [[NSColor colorWithSRGBRed:0.09 green:0.10 blue:0.14 alpha:0.94] setFill];
            [bg fill];
            [color setStroke];
            bg.lineWidth = 1.5;
            [bg stroke];

            // Mandatory "Fabushi" brand header (anti-spoofing attribution).
            [self drawBrandMarkAtPoint:NSMakePoint(rx + 10.0, ry + 9.0) color:color];
            NSDictionary *hdrAttrs = @{
                NSFontAttributeName: [NSFont systemFontOfSize:11.0 weight:NSFontWeightBold],
                NSForegroundColorAttributeName: [NSColor colorWithSRGBRed:0.92 green:0.94 blue:0.98 alpha:0.95],
            };
            NSString *hdrTitle = label.length > 0
                ? [NSString stringWithFormat:@"Fabushi · %@", label]
                : @"Fabushi";
            [hdrTitle drawInRect:NSMakeRect(rx + 32.0, ry + 9.0, cardW - 42.0, 18.0) withAttributes:hdrAttrs];

            if (body.length > 0) {
                NSDictionary *bodyAttrs = @{
                    NSFontAttributeName: [NSFont systemFontOfSize:12.0 weight:NSFontWeightRegular],
                    NSForegroundColorAttributeName: [NSColor whiteColor],
                };
                [body drawInRect:NSMakeRect(rx + 12.0, ry + 32.0, cardW - 24.0, cardH - 42.0) withAttributes:bodyAttrs];
            }
        }
    }
}

@end

@interface FabushiDrawOverlayController : NSObject
@property (nonatomic, strong) NSMutableArray<NSPanel *> *panels;
@property (nonatomic, strong) NSArray<NSDictionary *> *currentPrimitives;
@property (nonatomic, assign) BOOL visibleToCapture;
@end

static pthread_mutex_t g_fabushi_draw_win_lock = PTHREAD_MUTEX_INITIALIZER;
static NSMutableSet<NSNumber *> *g_fabushi_draw_win_numbers = nil;

static pthread_mutex_t g_fabushi_modal_win_lock = PTHREAD_MUTEX_INITIALIZER;
static NSMutableSet<NSNumber *> *g_fabushi_modal_win_numbers = nil;

static BOOL fabushi_nswindow_is_auxiliary_modal(NSWindow *w) {
    if (!w || w.windowNumber <= 0) {
        return NO;
    }
    if ([w isKindOfClass:[NSSavePanel class]] || w.sheetParent != nil) {
        return YES;
    }
    NSString *clsName = NSStringFromClass([w class]);
    if (clsName && ([clsName containsString:@"OpenPanel"]
        || [clsName containsString:@"SavePanel"]
        || [clsName containsString:@"NSLocalWindowWrappingRemoteWindow"]
        || [clsName containsString:@"RemoteView"])) {
        return YES;
    }
    return NO;
}

static void fabushi_refresh_self_auxiliary_modal_windows_on_main(void) {
    if (![NSThread isMainThread] || NSApp == nil) {
        return;
    }
    NSMutableSet<NSNumber *> *nums = [NSMutableSet set];
    for (NSWindow *w in [NSApp windows]) {
        if (w.isVisible && fabushi_nswindow_is_auxiliary_modal(w)) {
            [nums addObject:@((uint32_t)w.windowNumber)];
        }
    }
    pthread_mutex_lock(&g_fabushi_modal_win_lock);
    g_fabushi_modal_win_numbers = nums;
    pthread_mutex_unlock(&g_fabushi_modal_win_lock);
}

static void fabushi_ensure_modal_window_observers_installed(void) {
    static dispatch_once_t onceToken = 0;
    dispatch_once(&onceToken, ^{
        dispatch_async(dispatch_get_main_queue(), ^{
            NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
            NSArray<NSNotificationName> *names = @[
                NSWindowDidBecomeKeyNotification,
                NSWindowDidResignKeyNotification,
                NSWindowDidExposeNotification,
                NSWindowWillCloseNotification,
                NSWindowWillBeginSheetNotification,
                NSWindowDidEndSheetNotification,
            ];
            for (NSNotificationName name in names) {
                [nc addObserverForName:name
                                object:nil
                                 queue:[NSOperationQueue mainQueue]
                            usingBlock:^(NSNotification * _Nonnull note) {
                    (void)note;
                    fabushi_refresh_self_auxiliary_modal_windows_on_main();
                }];
            }
            fabushi_refresh_self_auxiliary_modal_windows_on_main();
        });
    });
}

static NSSet<NSNumber *> *fabushi_self_auxiliary_modal_window_numbers(void) {
    fabushi_ensure_modal_window_observers_installed();
    if ([NSThread isMainThread]) {
        fabushi_refresh_self_auxiliary_modal_windows_on_main();
    } else {
        pthread_mutex_lock(&g_fabushi_modal_win_lock);
        BOOL needsInitialWarmup = (g_fabushi_modal_win_numbers == nil);
        pthread_mutex_unlock(&g_fabushi_modal_win_lock);
        if (needsInitialWarmup) {
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            dispatch_async(dispatch_get_main_queue(), ^{
                fabushi_refresh_self_auxiliary_modal_windows_on_main();
                dispatch_semaphore_signal(sem);
            });
            dispatch_semaphore_wait(
                sem,
                dispatch_time(DISPATCH_TIME_NOW, (int64_t)(25 * NSEC_PER_MSEC))
            );
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                fabushi_refresh_self_auxiliary_modal_windows_on_main();
            });
        }
    }
    pthread_mutex_lock(&g_fabushi_modal_win_lock);
    NSSet<NSNumber *> *snap = g_fabushi_modal_win_numbers
        ? [NSSet setWithSet:g_fabushi_modal_win_numbers]
        : [NSSet set];
    pthread_mutex_unlock(&g_fabushi_modal_win_lock);
    return snap;
}

bool fabushi_is_self_auxiliary_modal_window(uint32_t window_id) {
    if (window_id == 0) {
        return false;
    }
    NSSet<NSNumber *> *modals = fabushi_self_auxiliary_modal_window_numbers();
    return [modals containsObject:@(window_id)] ? true : false;
}

static NSSet<NSNumber *> *fabushi_active_draw_overlay_window_numbers(void) {
    pthread_mutex_lock(&g_fabushi_draw_win_lock);
    NSSet<NSNumber *> *snap = g_fabushi_draw_win_numbers
        ? [NSSet setWithSet:g_fabushi_draw_win_numbers]
        : [NSSet set];
    pthread_mutex_unlock(&g_fabushi_draw_win_lock);
    return snap;
}

@implementation FabushiDrawOverlayController

+ (instancetype)shared {
    static FabushiDrawOverlayController *instance = nil;
    static dispatch_once_t onceToken = 0;
    dispatch_once(&onceToken, ^{
        instance = [[FabushiDrawOverlayController alloc] init];
    });
    return instance;
}

- (instancetype)init {
    self = [super init];
    if (self) {
        _panels = [NSMutableArray array];
        _currentPrimitives = @[];
        _visibleToCapture = NO;
    }
    return self;
}

- (void)recordPanelWindowNumbers {
    NSMutableSet<NSNumber *> *nums = [NSMutableSet set];
    for (NSPanel *p in self.panels) {
        if (p.windowNumber > 0) {
            [nums addObject:@((uint32_t)p.windowNumber)];
        }
    }
    pthread_mutex_lock(&g_fabushi_draw_win_lock);
    g_fabushi_draw_win_numbers = nums;
    pthread_mutex_unlock(&g_fabushi_draw_win_lock);
}

- (void)rebuildPanelsForActiveScreens {
    for (NSPanel *old in self.panels) {
        [old orderOut:nil];
    }
    [self.panels removeAllObjects];

    NSArray<NSScreen *> *screens = [NSScreen screens];
    if (screens.count == 0) {
        [self recordPanelWindowNumbers];
        return;
    }
    CGFloat primaryH = screens.firstObject.frame.size.height;
    NSWindowSharingType sharing = self.visibleToCapture ? NSWindowSharingReadOnly : NSWindowSharingNone;

    for (NSScreen *scr in screens) {
        NSRect cocoaFrame = scr.frame;
        NSPanel *panel = [[NSPanel alloc]
            initWithContentRect:cocoaFrame
                      styleMask:(NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel)
                        backing:NSBackingStoreBuffered
                          defer:NO];
        panel.opaque = NO;
        panel.backgroundColor = [NSColor clearColor];
        panel.hasShadow = NO;
        panel.ignoresMouseEvents = YES;
        panel.level = NSScreenSaverWindowLevel - 1;
        panel.hidesOnDeactivate = NO;
        panel.releasedWhenClosed = NO;
        panel.sharingType = sharing;
        panel.collectionBehavior =
            NSWindowCollectionBehaviorCanJoinAllSpaces |
            NSWindowCollectionBehaviorStationary |
            NSWindowCollectionBehaviorFullScreenAuxiliary |
            NSWindowCollectionBehaviorIgnoresCycle;

        FabushiDrawOverlayView *view = [[FabushiDrawOverlayView alloc] initWithFrame:NSMakeRect(0, 0, cocoaFrame.size.width, cocoaFrame.size.height)];
        CGFloat cgY = primaryH - (cocoaFrame.origin.y + cocoaFrame.size.height);
        view.screenCgBounds = CGRectMake(cocoaFrame.origin.x, cgY, cocoaFrame.size.width, cocoaFrame.size.height);
        view.primitives = self.currentPrimitives;
        panel.contentView = view;
        [self.panels addObject:panel];
    }
    [self recordPanelWindowNumbers];
}

- (void)applyPrimitives:(NSArray<NSDictionary *> *)items visibleToCapture:(BOOL)visible {
    self.currentPrimitives = items ?: @[];
    self.visibleToCapture = visible;
    fabushi_sck_set_draw_visible_to_capture(visible ? true : false);

    if (self.currentPrimitives.count == 0) {
        [self clearAll];
        return;
    }
    if (self.panels.count != [NSScreen screens].count) {
        [self rebuildPanelsForActiveScreens];
    }
    NSWindowSharingType sharing = visible ? NSWindowSharingReadOnly : NSWindowSharingNone;
    for (NSPanel *panel in self.panels) {
        panel.sharingType = sharing;
        FabushiDrawOverlayView *view = (FabushiDrawOverlayView *)panel.contentView;
        if ([view isKindOfClass:[FabushiDrawOverlayView class]]) {
            view.primitives = self.currentPrimitives;
            [view setNeedsDisplay:YES];
        }
        if (!panel.isVisible) {
            [panel orderFrontRegardless];
        }
    }
    [self recordPanelWindowNumbers];
}

- (void)updateVisibleToCapture:(BOOL)visible {
    self.visibleToCapture = visible;
    fabushi_sck_set_draw_visible_to_capture(visible ? true : false);
    NSWindowSharingType sharing = visible ? NSWindowSharingReadOnly : NSWindowSharingNone;
    for (NSPanel *panel in self.panels) {
        panel.sharingType = sharing;
    }
}

- (void)clearAll {
    self.currentPrimitives = @[];
    for (NSPanel *panel in self.panels) {
        FabushiDrawOverlayView *view = (FabushiDrawOverlayView *)panel.contentView;
        if ([view isKindOfClass:[FabushiDrawOverlayView class]]) {
            view.primitives = @[];
            [view setNeedsDisplay:YES];
        }
        if (panel.isVisible) {
            [panel orderOut:nil];
        }
    }
}

@end

bool fabushi_draw_overlay_is_available(void) {
    return (NSApp != nil);
}

bool fabushi_draw_overlay_sync_json(const char *json_utf8, bool visible_to_capture) {
    if (NSApp == nil || !json_utf8) {
        return false;
    }
    @autoreleasepool {
        NSData *data = [NSData dataWithBytes:json_utf8 length:strlen(json_utf8)];
        NSError *err = nil;
        id parsed = [NSJSONSerialization JSONObjectWithData:data options:0 error:&err];
        if (err || ![parsed isKindOfClass:[NSArray class]]) {
            return false;
        }
        NSArray<NSDictionary *> *items = (NSArray<NSDictionary *> *)parsed;
        dispatch_async(dispatch_get_main_queue(), ^{
            @autoreleasepool {
                [[FabushiDrawOverlayController shared] applyPrimitives:items
                                                      visibleToCapture:(visible_to_capture ? YES : NO)];
            }
        });
        return true;
    }
}

void fabushi_draw_overlay_clear(void) {
    if (NSApp == nil) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        @autoreleasepool {
            [[FabushiDrawOverlayController shared] clearAll];
        }
    });
}

void fabushi_draw_overlay_set_visible_to_capture(bool visible_to_capture) {
    fabushi_sck_set_draw_visible_to_capture(visible_to_capture);
    if (NSApp == nil) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        @autoreleasepool {
            [[FabushiDrawOverlayController shared] updateVisibleToCapture:(visible_to_capture ? YES : NO)];
        }
    });
}

