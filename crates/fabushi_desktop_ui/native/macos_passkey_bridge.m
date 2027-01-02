// Native macOS AuthenticationServices (Apple Passkeys / Touch ID / iCloud Keychain / Security Keys)
// bridge for Fabushi's built-in CEF 156 browser.
// Compiled with ARC (-fobjc-arc) on macOS via build.rs.

#import <AppKit/AppKit.h>
#import <AuthenticationServices/AuthenticationServices.h>
#import <Foundation/Foundation.h>
#import <LocalAuthentication/LocalAuthentication.h>
#import <Security/Security.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef void (*FabushiPasskeyCallback)(
    void *userdata,
    int32_t ok,
    const char *credential_json_utf8,
    const char *error_name_utf8,
    const char *error_message_utf8
);

// Private/SPI-free Security.framework declaration for checking our own process entitlements
// (standard macOS API in <Security/SecTask.h> available since macOS 10.7).
typedef struct __SecTask *SecTaskRef;
extern SecTaskRef SecTaskCreateFromSelf(CFAllocatorRef allocator);
extern CFTypeRef SecTaskCopyValueForEntitlement(SecTaskRef task, CFStringRef entitlement, CFErrorRef *error);

/// Returns 1 if the running process holds Apple's `com.apple.developer.web-browser.public-key-credential`
/// managed entitlement (granting iCloud Keychain / Touch ID passkey requests for arbitrary third-party
/// websites via `ASPublicKeyCredentialClientData`), or 0 otherwise. Never shows UI or crashes.
int32_t fabushi_macos_has_web_browser_passkey_entitlement(void) {
    @autoreleasepool {
        SecTaskRef task = SecTaskCreateFromSelf(NULL);
        if (task == NULL) {
            return 0;
        }
        CFErrorRef err = NULL;
        CFTypeRef val = SecTaskCopyValueForEntitlement(
            task,
            CFSTR("com.apple.developer.web-browser.public-key-credential"),
            &err
        );
        CFRelease(task);
        if (err != NULL) {
            CFRelease(err);
        }
        if (val == NULL) {
            return 0;
        }
        int32_t granted = 0;
        if (CFGetTypeID(val) == CFBooleanGetTypeID() && CFBooleanGetValue((CFBooleanRef)val)) {
            granted = 1;
        }
        CFRelease(val);
        return granted;
    }
}

static NSData *fabushi_base64url_decode(NSString *input) {
    if (input == nil || [input length] == 0) {
        return [NSData data];
    }
    NSMutableString *b64 = [[input stringByReplacingOccurrencesOfString:@"-" withString:@"+"] mutableCopy];
    [b64 replaceOccurrencesOfString:@"_" withString:@"/" options:0 range:NSMakeRange(0, [b64 length])];
    while (([b64 length] % 4) != 0) {
        [b64 appendString:@"="];
    }
    NSData *decoded = [[NSData alloc] initWithBase64EncodedString:b64 options:NSDataBase64DecodingIgnoreUnknownCharacters];
    return decoded ?: [NSData data];
}

static NSString *fabushi_base64url_encode(NSData *data) {
    if (data == nil || [data length] == 0) {
        return @"";
    }
    NSString *b64 = [data base64EncodedStringWithOptions:0];
    b64 = [b64 stringByReplacingOccurrencesOfString:@"+" withString:@"-"];
    b64 = [b64 stringByReplacingOccurrencesOfString:@"/" withString:@"_"];
    b64 = [b64 stringByReplacingOccurrencesOfString:@"=" withString:@""];
    return b64;
}

static ASAuthorizationPublicKeyCredentialUserVerificationPreference fabushi_map_uv(NSString *uv) {
    if ([uv isEqualToString:@"required"]) {
        return ASAuthorizationPublicKeyCredentialUserVerificationPreferenceRequired;
    }
    if ([uv isEqualToString:@"discouraged"]) {
        return ASAuthorizationPublicKeyCredentialUserVerificationPreferenceDiscouraged;
    }
    return ASAuthorizationPublicKeyCredentialUserVerificationPreferencePreferred;
}

static ASAuthorizationPublicKeyCredentialAttestationKind fabushi_map_attestation(NSString *att) {
    if ([att isEqualToString:@"direct"]) {
        return ASAuthorizationPublicKeyCredentialAttestationKindDirect;
    }
    if ([att isEqualToString:@"indirect"]) {
        return ASAuthorizationPublicKeyCredentialAttestationKindIndirect;
    }
    if ([att isEqualToString:@"enterprise"]) {
        return ASAuthorizationPublicKeyCredentialAttestationKindEnterprise;
    }
    return ASAuthorizationPublicKeyCredentialAttestationKindNone;
}

@interface FabushiPasskeySession : NSObject <
    ASAuthorizationControllerDelegate,
    ASAuthorizationControllerPresentationContextProviding
>
@property (nonatomic, strong) ASAuthorizationController *controller;
@property (nonatomic, copy) NSString *kind;
@property (nonatomic, assign) FabushiPasskeyCallback callback;
@property (nonatomic, assign) void *userdata;
@property (nonatomic, assign) BOOL completed;
@end

// Retains active passkey sessions until delegate completion so ARC never releases them prematurely.
static NSMutableSet<FabushiPasskeySession *> *g_active_passkey_sessions = nil;

@implementation FabushiPasskeySession

- (void)finishWithOk:(BOOL)ok
          credential:(NSString *)credJson
           errorName:(NSString *)errName
        errorMessage:(NSString *)errMsg {
    if (self.completed) {
        return;
    }
    self.completed = YES;
    FabushiPasskeyCallback cb = self.callback;
    void *ud = self.userdata;
    self.callback = NULL;
    self.userdata = NULL;
    self.controller = nil;
    if (g_active_passkey_sessions != nil) {
        [g_active_passkey_sessions removeObject:self];
    }
    if (cb != NULL) {
        cb(
            ud,
            ok ? 1 : 0,
            credJson ? [credJson UTF8String] : NULL,
            errName ? [errName UTF8String] : NULL,
            errMsg ? [errMsg UTF8String] : NULL
        );
    }
}

- (ASPresentationAnchor)presentationAnchorForAuthorizationController:(ASAuthorizationController *)controller {
    (void)controller;
    NSWindow *win = [NSApp keyWindow];
    if (win == nil) {
        win = [NSApp mainWindow];
    }
    if (win == nil) {
        for (NSWindow *cand in [NSApp windows]) {
            if ([cand isVisible]) {
                win = cand;
                break;
            }
        }
    }
    if (win == nil) {
        win = [NSApp windows].firstObject;
    }
    return win;
}

- (void)authorizationController:(ASAuthorizationController *)controller
   didCompleteWithAuthorization:(ASAuthorization *)authorization {
    (void)controller;
    id cred = authorization.credential;
    NSMutableDictionary *result = [NSMutableDictionary dictionary];

    if ([cred conformsToProtocol:@protocol(ASAuthorizationPublicKeyCredentialAssertion)]) {
        id<ASAuthorizationPublicKeyCredentialAssertion> assertion = cred;
        NSString *credId = fabushi_base64url_encode(assertion.credentialID);
        NSString *attachment = @"platform";
        if ([cred isKindOfClass:[ASAuthorizationSecurityKeyPublicKeyCredentialAssertion class]]) {
            attachment = @"cross-platform";
        } else if (@available(macOS 13.5, *)) {
            if ([cred isKindOfClass:[ASAuthorizationPlatformPublicKeyCredentialAssertion class]]) {
                ASAuthorizationPlatformPublicKeyCredentialAssertion *plat = cred;
                if (plat.attachment == ASAuthorizationPublicKeyCredentialAttachmentCrossPlatform) {
                    attachment = @"cross-platform";
                }
            }
        }
        NSMutableDictionary *resp = [NSMutableDictionary dictionary];
        resp[@"clientDataJSON"] = fabushi_base64url_encode(assertion.rawClientDataJSON);
        resp[@"authenticatorData"] = fabushi_base64url_encode(assertion.rawAuthenticatorData);
        resp[@"signature"] = fabushi_base64url_encode(assertion.signature);
        if (assertion.userID != nil && [assertion.userID length] > 0) {
            resp[@"userHandle"] = fabushi_base64url_encode(assertion.userID);
        }
        result[@"id"] = credId;
        result[@"rawId"] = credId;
        result[@"type"] = @"public-key";
        result[@"authenticatorAttachment"] = attachment;
        result[@"response"] = resp;
    } else if ([cred conformsToProtocol:@protocol(ASAuthorizationPublicKeyCredentialRegistration)]) {
        id<ASAuthorizationPublicKeyCredentialRegistration> reg = cred;
        NSString *credId = fabushi_base64url_encode(reg.credentialID);
        NSString *attachment = @"platform";
        NSArray<NSString *> *transports = @[@"internal", @"hybrid"];
        if ([cred isKindOfClass:[ASAuthorizationSecurityKeyPublicKeyCredentialRegistration class]]) {
            attachment = @"cross-platform";
            transports = @[@"usb", @"nfc"];
        } else if (@available(macOS 13.5, *)) {
            if ([cred isKindOfClass:[ASAuthorizationPlatformPublicKeyCredentialRegistration class]]) {
                ASAuthorizationPlatformPublicKeyCredentialRegistration *plat = cred;
                if (plat.attachment == ASAuthorizationPublicKeyCredentialAttachmentCrossPlatform) {
                    attachment = @"cross-platform";
                    transports = @[@"hybrid"];
                }
            }
        }
        NSMutableDictionary *resp = [NSMutableDictionary dictionary];
        resp[@"clientDataJSON"] = fabushi_base64url_encode(reg.rawClientDataJSON);
        if (reg.rawAttestationObject != nil) {
            resp[@"attestationObject"] = fabushi_base64url_encode(reg.rawAttestationObject);
        }
        result[@"id"] = credId;
        result[@"rawId"] = credId;
        result[@"type"] = @"public-key";
        result[@"authenticatorAttachment"] = attachment;
        result[@"transports"] = transports;
        result[@"response"] = resp;
    } else {
        [self finishWithOk:NO
                credential:nil
                 errorName:@"NotAllowedError"
              errorMessage:@"Unsupported Apple Passkey credential response."];
        return;
    }

    NSError *jsonErr = nil;
    NSData *jsonData = [NSJSONSerialization dataWithJSONObject:result options:0 error:&jsonErr];
    if (jsonData == nil || jsonErr != nil) {
        [self finishWithOk:NO
                credential:nil
                 errorName:@"UnknownError"
              errorMessage:@"Failed to serialize Apple Passkey credential."];
        return;
    }
    NSString *jsonStr = [[NSString alloc] initWithData:jsonData encoding:NSUTF8StringEncoding];
    [self finishWithOk:YES credential:jsonStr errorName:nil errorMessage:nil];
}

- (void)authorizationController:(ASAuthorizationController *)controller
           didCompleteWithError:(NSError *)error {
    (void)controller;
    NSString *errName = @"NotAllowedError";
    NSString *errMsg = error.localizedDescription ?: @"Passkey authentication was cancelled or failed.";
    if ([error.domain isEqualToString:ASAuthorizationErrorDomain]) {
        if (error.code == ASAuthorizationErrorCanceled) {
            errName = @"NotAllowedError";
        } else if (error.code == ASAuthorizationErrorInvalidResponse) {
            errName = @"InvalidStateError";
        }
    }
    [self finishWithOk:NO credential:nil errorName:errName errorMessage:errMsg];
}

@end

static void fabushi_run_passkey_on_main(
    NSDictionary *payload,
    FabushiPasskeyCallback callback,
    void *userdata
) {
    if (@available(macOS 13.5, *)) {
        NSString *kind = [payload[@"kind"] isKindOfClass:[NSString class]] ? payload[@"kind"] : @"get";
        NSString *origin = [payload[@"origin"] isKindOfClass:[NSString class]] ? payload[@"origin"] : @"";
        NSDictionary *opts = [payload[@"options"] isKindOfClass:[NSDictionary class]] ? payload[@"options"] : @{};
        NSString *rpId = [opts[@"rpId"] isKindOfClass:[NSString class]] ? opts[@"rpId"] : @"";
        NSString *challengeB64 = [opts[@"challenge"] isKindOfClass:[NSString class]] ? opts[@"challenge"] : @"";
        NSString *uvStr = [opts[@"userVerification"] isKindOfClass:[NSString class]] ? opts[@"userVerification"] : @"preferred";

        if ([origin length] == 0 || [rpId length] == 0 || [challengeB64 length] == 0) {
            if (callback != NULL) {
                callback(userdata, 0, NULL, "NotAllowedError", "Missing WebAuthn origin, rpId, or challenge.");
            }
            return;
        }

        NSData *challengeData = fabushi_base64url_decode(challengeB64);
        ASPublicKeyCredentialClientData *clientData =
            [[ASPublicKeyCredentialClientData alloc] initWithChallenge:challengeData origin:origin];

        ASAuthorizationPlatformPublicKeyCredentialProvider *platformProvider =
            [[ASAuthorizationPlatformPublicKeyCredentialProvider alloc] initWithRelyingPartyIdentifier:rpId];
        NSMutableArray<ASAuthorizationRequest *> *requests = [NSMutableArray array];

        if ([kind isEqualToString:@"create"]) {
            NSDictionary *userObj = [opts[@"user"] isKindOfClass:[NSDictionary class]] ? opts[@"user"] : @{};
            NSString *userName = [userObj[@"name"] isKindOfClass:[NSString class]] ? userObj[@"name"] : @"";
            NSString *displayName = [userObj[@"displayName"] isKindOfClass:[NSString class]] ? userObj[@"displayName"] : userName;
            NSString *userIdB64 = [userObj[@"id"] isKindOfClass:[NSString class]] ? userObj[@"id"] : @"";
            NSData *userIdData = fabushi_base64url_decode(userIdB64);

            ASAuthorizationPlatformPublicKeyCredentialRegistrationRequest *platReq =
                [platformProvider createCredentialRegistrationRequestWithClientData:clientData
                                                                               name:userName
                                                                             userID:userIdData];
            platReq.userVerificationPreference = fabushi_map_uv(uvStr);
            if ([opts[@"attestation"] isKindOfClass:[NSString class]]) {
                platReq.attestationPreference = fabushi_map_attestation(opts[@"attestation"]);
            }
            platReq.shouldShowHybridTransport = YES;
            if ([opts[@"excludeCredentials"] isKindOfClass:[NSArray class]]) {
                NSMutableArray<ASAuthorizationPlatformPublicKeyCredentialDescriptor *> *excluded = [NSMutableArray array];
                for (id item in (NSArray *)opts[@"excludeCredentials"]) {
                    if ([item isKindOfClass:[NSDictionary class]] && [item[@"id"] isKindOfClass:[NSString class]]) {
                        NSData *cid = fabushi_base64url_decode(item[@"id"]);
                        if ([cid length] > 0) {
                            [excluded addObject:[[ASAuthorizationPlatformPublicKeyCredentialDescriptor alloc] initWithCredentialID:cid]];
                        }
                    }
                }
                if ([excluded count] > 0) {
                    platReq.excludedCredentials = excluded;
                }
            }
            [requests addObject:platReq];

            if (@available(macOS 14.4, *)) {
                ASAuthorizationSecurityKeyPublicKeyCredentialProvider *secProvider =
                    [[ASAuthorizationSecurityKeyPublicKeyCredentialProvider alloc] initWithRelyingPartyIdentifier:rpId];
                ASAuthorizationSecurityKeyPublicKeyCredentialRegistrationRequest *secReq =
                    [secProvider createCredentialRegistrationRequestWithClientData:clientData
                                                                       displayName:displayName
                                                                              name:userName
                                                                            userID:userIdData];
                secReq.userVerificationPreference = fabushi_map_uv(uvStr);
                if ([opts[@"attestation"] isKindOfClass:[NSString class]]) {
                    secReq.attestationPreference = fabushi_map_attestation(opts[@"attestation"]);
                }
                [requests addObject:secReq];
            }
        } else {
            ASAuthorizationPlatformPublicKeyCredentialAssertionRequest *platReq =
                [platformProvider createCredentialAssertionRequestWithClientData:clientData];
            platReq.userVerificationPreference = fabushi_map_uv(uvStr);
            platReq.shouldShowHybridTransport = YES;
            if ([opts[@"allowCredentials"] isKindOfClass:[NSArray class]]) {
                NSMutableArray<ASAuthorizationPlatformPublicKeyCredentialDescriptor *> *allowed = [NSMutableArray array];
                for (id item in (NSArray *)opts[@"allowCredentials"]) {
                    if ([item isKindOfClass:[NSDictionary class]] && [item[@"id"] isKindOfClass:[NSString class]]) {
                        NSData *cid = fabushi_base64url_decode(item[@"id"]);
                        if ([cid length] > 0) {
                            [allowed addObject:[[ASAuthorizationPlatformPublicKeyCredentialDescriptor alloc] initWithCredentialID:cid]];
                        }
                    }
                }
                if ([allowed count] > 0) {
                    platReq.allowedCredentials = allowed;
                }
            }
            [requests addObject:platReq];

            if (@available(macOS 14.4, *)) {
                ASAuthorizationSecurityKeyPublicKeyCredentialProvider *secProvider =
                    [[ASAuthorizationSecurityKeyPublicKeyCredentialProvider alloc] initWithRelyingPartyIdentifier:rpId];
                ASAuthorizationSecurityKeyPublicKeyCredentialAssertionRequest *secReq =
                    [secProvider createCredentialAssertionRequestWithClientData:clientData];
                secReq.userVerificationPreference = fabushi_map_uv(uvStr);
                if ([opts[@"allowCredentials"] isKindOfClass:[NSArray class]]) {
                    NSMutableArray<ASAuthorizationSecurityKeyPublicKeyCredentialDescriptor *> *allowedSec = [NSMutableArray array];
                    for (id item in (NSArray *)opts[@"allowCredentials"]) {
                        if ([item isKindOfClass:[NSDictionary class]] && [item[@"id"] isKindOfClass:[NSString class]]) {
                            NSData *cid = fabushi_base64url_decode(item[@"id"]);
                            if ([cid length] > 0) {
                                [allowedSec addObject:[[ASAuthorizationSecurityKeyPublicKeyCredentialDescriptor alloc]
                                    initWithCredentialID:cid
                                              transports:@[
                                                  ASAuthorizationSecurityKeyPublicKeyCredentialDescriptorTransportUSB,
                                                  ASAuthorizationSecurityKeyPublicKeyCredentialDescriptorTransportNFC,
                                                  ASAuthorizationSecurityKeyPublicKeyCredentialDescriptorTransportBluetooth,
                                              ]]];
                            }
                        }
                    }
                    if ([allowedSec count] > 0) {
                        secReq.allowedCredentials = allowedSec;
                    }
                }
                [requests addObject:secReq];
            }
        }

        void (^startController)(void) = ^{
            if (g_active_passkey_sessions == nil) {
                g_active_passkey_sessions = [NSMutableSet set];
            }
            FabushiPasskeySession *session = [[FabushiPasskeySession alloc] init];
            session.kind = kind;
            session.callback = callback;
            session.userdata = userdata;
            ASAuthorizationController *controller =
                [[ASAuthorizationController alloc] initWithAuthorizationRequests:requests];
            controller.delegate = session;
            controller.presentationContextProvider = session;
            session.controller = controller;
            [g_active_passkey_sessions addObject:session];
            [NSApp activateIgnoringOtherApps:YES];
            [controller performRequests];
        };

        ASAuthorizationWebBrowserPublicKeyCredentialManager *mgr =
            [[ASAuthorizationWebBrowserPublicKeyCredentialManager alloc] init];
        if (mgr.authorizationStateForPlatformCredentials ==
            ASAuthorizationWebBrowserPublicKeyCredentialManagerAuthorizationStateNotDetermined) {
            [mgr requestAuthorizationForPublicKeyCredentials:^(ASAuthorizationWebBrowserPublicKeyCredentialManagerAuthorizationState state) {
                (void)state;
                dispatch_async(dispatch_get_main_queue(), startController);
            }];
        } else {
            startController();
        }
    } else {
        if (callback != NULL) {
            callback(userdata, 0, NULL, "NotSupportedError", "Apple Passkeys require macOS 13.5 or later.");
        }
    }
}

/// Starts a native macOS `AuthenticationServices` Passkey / Security Key ceremony asynchronously
/// on the main thread and invokes `callback(userdata, ok, credential_json, error_name, error_message)`.
void fabushi_macos_perform_webauthn(
    const char *request_json_utf8,
    FabushiPasskeyCallback callback,
    void *userdata
) {
    if (request_json_utf8 == NULL || callback == NULL) {
        return;
    }
    @autoreleasepool {
        NSData *raw = [NSData dataWithBytes:request_json_utf8 length:strlen(request_json_utf8)];
        NSError *parseErr = nil;
        id parsed = [NSJSONSerialization JSONObjectWithData:raw options:0 error:&parseErr];
        if (![parsed isKindOfClass:[NSDictionary class]] || parseErr != nil) {
            callback(userdata, 0, NULL, "NotAllowedError", "Invalid WebAuthn request JSON.");
            return;
        }
        NSDictionary *payload = (NSDictionary *)parsed;
        dispatch_async(dispatch_get_main_queue(), ^{
            fabushi_run_passkey_on_main(payload, callback, userdata);
        });
    }
}

// ---------------------------------------------------------------------------
// Native macOS LocalAuthentication (Touch ID / Apple Watch / System Password)
// Used for Fabushi Passkey User Verification (WebAuthn UP + UV) without
// requiring Apple's restricted web-browser entitlement.
// ---------------------------------------------------------------------------

typedef void (*FabushiLocalAuthCallback)(
    void *userdata,
    int32_t status_code,
    const char *error_message_utf8
);

/// Probes macOS LocalAuthentication capability without prompting UI.
/// Return codes:
/// - 0: Unavailable
/// - 1: Touch ID (with macOS password fallback)
/// - 2: Face ID (with macOS password fallback)
/// - 3: Other Biometrics (with macOS password fallback)
/// - 4: macOS Device Password / Apple Watch (no enrolled biometrics)
int32_t fabushi_macos_local_auth_capability(void) {
    @autoreleasepool {
        LAContext *ctx = [[LAContext alloc] init];
        if (ctx == nil) {
            return 0;
        }
        NSError *bioErr = nil;
        if ([ctx canEvaluatePolicy:LAPolicyDeviceOwnerAuthenticationWithBiometrics error:&bioErr]) {
            if (@available(macOS 10.13.2, *)) {
                NSInteger bioType = (NSInteger)ctx.biometryType;
                if (bioType == (NSInteger)LABiometryTypeTouchID) {
                    return 1;
                }
                if (bioType == (NSInteger)LABiometryTypeFaceID) {
                    return 2;
                }
                if (bioType != (NSInteger)LABiometryTypeNone) {
                    return 3;
                }
            }
            return 1;
        }
        NSError *devErr = nil;
        if ([ctx canEvaluatePolicy:LAPolicyDeviceOwnerAuthentication error:&devErr]) {
            return 4;
        }
        return 0;
    }
}

/// Evaluates macOS LocalAuthentication (`LAPolicyDeviceOwnerAuthentication` or biometrics-only)
/// asynchronously and invokes `callback(userdata, status_code, error_message_utf8)` exactly once.
/// Status codes:
/// - 1: Verified
/// - 2: Cancelled by user / system
/// - 3: Unavailable / not configured
/// - 4: Verification failed
void fabushi_macos_verify_device_owner(
    const char *reason_utf8,
    int32_t biometrics_only,
    FabushiLocalAuthCallback callback,
    void *userdata
) {
    if (callback == NULL) {
        return;
    }
    @autoreleasepool {
        NSString *reason = nil;
        if (reason_utf8 != NULL && strlen(reason_utf8) > 0) {
            reason = [NSString stringWithUTF8String:reason_utf8];
        }
        if (reason == nil || [reason length] == 0) {
            reason = @"Verify your identity to use your Fabushi Passkey";
        }
        LAPolicy policy = (biometrics_only != 0)
            ? LAPolicyDeviceOwnerAuthenticationWithBiometrics
            : LAPolicyDeviceOwnerAuthentication;

        dispatch_async(dispatch_get_main_queue(), ^{
            [NSApp activateIgnoringOtherApps:YES];
            LAContext *ctx = [[LAContext alloc] init];
            if (ctx == nil) {
                callback(userdata, 3, "LocalAuthentication context unavailable.");
                return;
            }
            NSError *canErr = nil;
            if (![ctx canEvaluatePolicy:policy error:&canErr]) {
                NSString *msg = canErr.localizedDescription
                    ?: @"macOS user verification is unavailable on this device.";
                callback(userdata, 3, [msg UTF8String]);
                return;
            }
            [ctx evaluatePolicy:policy
                localizedReason:reason
                          reply:^(BOOL success, NSError *evalErr) {
                (void)ctx;
                if (success) {
                    callback(userdata, 1, NULL);
                    return;
                }
                int32_t code = 4;
                NSString *msg = evalErr.localizedDescription ?: @"User verification failed.";
                if (evalErr != nil && [evalErr.domain isEqualToString:LAErrorDomain]) {
                    switch (evalErr.code) {
                        case LAErrorUserCancel:
                        case LAErrorAppCancel:
                        case LAErrorSystemCancel:
                            code = 2;
                            break;
                        case LAErrorPasscodeNotSet:
                        case LAErrorBiometryNotAvailable:
                        case LAErrorBiometryNotEnrolled:
                            code = 3;
                            break;
                        default:
                            code = 4;
                            break;
                    }
                }
                callback(userdata, code, [msg UTF8String]);
            }];
        });
    }
}