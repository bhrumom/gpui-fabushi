// Native macOS Keep-Awake & App Nap Suppression Bridge.
// Compiled with ARC (-fobjc-arc) on macOS via build.rs and linked against Foundation + IOKit.
//
// Prevents macOS idle system sleep and App Nap throttling while explicitly allowing
// the display to turn off and the screen to lock normally (omits NSActivityIdleDisplaySleepDisabled).

#import <CoreFoundation/CoreFoundation.h>
#import <Foundation/Foundation.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
#include <pthread.h>
#include <stdint.h>

static pthread_mutex_t g_keep_awake_mutex = PTHREAD_MUTEX_INITIALIZER;
static id<NSObject> g_activity_token = nil;
static IOPMAssertionID g_iopm_assertion_id = kIOPMNullAssertionID;
static int32_t g_iopm_active = 0;

/// Enables (`enabled != 0`) or disables (`enabled == 0`) macOS keep-awake assertions:
/// 1. `NSProcessInfo` user-initiated + latency-critical activity token (disables App Nap and
///    idle system sleep while intentionally omitting `NSActivityIdleDisplaySleepDisabled` so
///    the display can still sleep and the screen can still lock).
/// 2. IOKit `kIOPMAssertionTypePreventUserIdleSystemSleep` power assertion.
///
/// Mutex-guarded and idempotent. Returns `1` when active (or cleanly disabled), or `0` if
/// acquiring both macOS keep-awake assertions failed.
int32_t fabushi_macos_set_keep_awake(int32_t enabled) {
    int32_t result = 0;
    @autoreleasepool {
        pthread_mutex_lock(&g_keep_awake_mutex);
        if (enabled != 0) {
            if (g_activity_token == nil) {
                NSActivityOptions options =
                    NSActivityUserInitiated |
                    NSActivityLatencyCritical |
                    NSActivitySuddenTerminationDisabled |
                    NSActivityAutomaticTerminationDisabled;
                g_activity_token = [[NSProcessInfo processInfo]
                    beginActivityWithOptions:options
                                      reason:@"Fabushi keep-awake for continuous app and mini-app execution"];
            }
            if (g_iopm_active == 0) {
                IOPMAssertionID assertionId = kIOPMNullAssertionID;
                IOReturn status = IOPMAssertionCreateWithName(
                    kIOPMAssertionTypePreventUserIdleSystemSleep,
                    kIOPMAssertionLevelOn,
                    CFSTR("Fabushi continuous background and mini-app runtime"),
                    &assertionId
                );
                if (status == kIOReturnSuccess) {
                    g_iopm_assertion_id = assertionId;
                    g_iopm_active = 1;
                }
            }
            result = (g_activity_token != nil || g_iopm_active != 0) ? 1 : 0;
        } else {
            if (g_activity_token != nil) {
                [[NSProcessInfo processInfo] endActivity:g_activity_token];
                g_activity_token = nil;
            }
            if (g_iopm_active != 0) {
                (void)IOPMAssertionRelease(g_iopm_assertion_id);
                g_iopm_assertion_id = kIOPMNullAssertionID;
                g_iopm_active = 0;
            }
            result = 1;
        }
        pthread_mutex_unlock(&g_keep_awake_mutex);
    }
    return result;
}
