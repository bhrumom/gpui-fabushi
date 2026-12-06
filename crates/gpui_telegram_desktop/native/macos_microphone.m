// Native macOS AVFoundation Microphone TCC permission check & request bridge.
// Compiled with ARC (-fobjc-arc) on macOS via build.rs.

#import <AVFoundation/AVFoundation.h>
#import <AppKit/AppKit.h>
#include <stdint.h>

/// Returns current macOS microphone authorization status:
///   0 = NotDetermined
///   1 = Restricted
///   2 = Denied
///   3 = Authorized
int32_t fabushi_macos_microphone_auth_status(void) {
    @autoreleasepool {
        AVAuthorizationStatus status =
            [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
        switch (status) {
            case AVAuthorizationStatusNotDetermined:
                return 0;
            case AVAuthorizationStatusRestricted:
                return 1;
            case AVAuthorizationStatusDenied:
                return 2;
            case AVAuthorizationStatusAuthorized:
                return 3;
            default:
                return 0;
        }
    }
}

/// Requests macOS microphone permission asynchronously via AVFoundation.
/// Invokes `callback(granted ? 1 : 0, ctx)` on completion.
void fabushi_macos_request_microphone_access(
    void (*callback)(int32_t granted, void *ctx),
    void *ctx
) {
    @autoreleasepool {
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio
                                 completionHandler:^(BOOL granted) {
            if (callback != NULL) {
                callback(granted ? 1 : 0, ctx);
            }
        }];
    }
}

/// Opens macOS System Settings -> Privacy & Security -> Microphone pane.
void fabushi_macos_open_microphone_settings(void) {
    @autoreleasepool {
        NSURL *url = [NSURL URLWithString:
            @"x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"];
        if (url != nil) {
            [[NSWorkspace sharedWorkspace] openURL:url];
        }
    }
}
