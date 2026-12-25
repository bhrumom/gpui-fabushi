// Native macOS Speech.framework (SFSpeechRecognizer) audio-file transcription bridge.
// Compiled with ARC (-fobjc-arc) on macOS via build.rs.
//
// Safety invariant: always checks `NSSpeechRecognitionUsageDescription` in Info.plist
// before calling any Speech TCC API so unbundled `cargo run` / test binaries never abort.

#import <Foundation/Foundation.h>
#import <Speech/Speech.h>
#include <stdint.h>

typedef void (*FabushiSpeechCallback)(
    const char *transcript_utf8,
    const char *error_utf8,
    void *ctx
);

static BOOL fabushi_has_speech_usage_description(void) {
    id desc = [[NSBundle mainBundle]
        objectForInfoDictionaryKey:@"NSSpeechRecognitionUsageDescription"];
    return [desc isKindOfClass:[NSString class]] && [(NSString *)desc length] > 0;
}

static SFSpeechRecognizer *fabushi_select_recognizer(NSString *localeHint) {
    NSMutableArray<NSString *> *candidates = [NSMutableArray array];
    if (localeHint != nil && localeHint.length > 0) {
        [candidates addObject:localeHint];
    }
    NSString *sysLocale = [[NSLocale currentLocale] localeIdentifier];
    if (sysLocale != nil && sysLocale.length > 0) {
        [candidates addObject:sysLocale];
    }
    [candidates addObject:@"zh-CN"];
    [candidates addObject:@"en-US"];

    for (NSString *ident in candidates) {
        NSLocale *loc = [NSLocale localeWithLocaleIdentifier:ident];
        if (loc == nil) {
            continue;
        }
        SFSpeechRecognizer *rec = [[SFSpeechRecognizer alloc] initWithLocale:loc];
        if (rec != nil && rec.isAvailable) {
            return rec;
        }
    }
    SFSpeechRecognizer *fallback = [[SFSpeechRecognizer alloc] init];
    if (fallback != nil && fallback.isAvailable) {
        return fallback;
    }
    return nil;
}

/// Transcribes a local WAV/M4A/MP3 audio file using macOS `SFSpeechRecognizer`.
/// Guarantees `callback` is invoked exactly once within `timeout_ms`.
void fabushi_macos_transcribe_audio_file(
    const char *audio_path_utf8,
    const char *locale_hint_utf8,
    int32_t timeout_ms,
    FabushiSpeechCallback callback,
    void *ctx
) {
    @autoreleasepool {
        if (callback == NULL) {
            return;
        }
        if (audio_path_utf8 == NULL || audio_path_utf8[0] == '\0') {
            callback(NULL, "invalid_audio_path", ctx);
            return;
        }
        if (!fabushi_has_speech_usage_description()) {
            callback(NULL, "missing_info_plist_usage_description", ctx);
            return;
        }

        NSString *pathStr = [NSString stringWithUTF8String:audio_path_utf8];
        if (pathStr == nil || ![[NSFileManager defaultManager] fileExistsAtPath:pathStr]) {
            callback(NULL, "audio_file_not_found", ctx);
            return;
        }
        NSString *localeHint = (locale_hint_utf8 != NULL && locale_hint_utf8[0] != '\0')
            ? [NSString stringWithUTF8String:locale_hint_utf8]
            : nil;

        int32_t clampedTimeout = timeout_ms;
        if (clampedTimeout < 2000) {
            clampedTimeout = 2000;
        } else if (clampedTimeout > 15000) {
            clampedTimeout = 15000;
        }

        NSLock *stateLock = [[NSLock alloc] init];
        __block BOOL completed = NO;
        __block NSString *latestPartial = nil;
        __block SFSpeechRecognitionTask *activeTask = nil;
        __block SFSpeechRecognizer *retainedRecognizer = nil;

        void (^finishOnce)(NSString *, NSString *) = ^(NSString *transcript, NSString *errMsg) {
            SFSpeechRecognitionTask *taskToCancel = nil;
            [stateLock lock];
            if (completed) {
                [stateLock unlock];
                return;
            }
            completed = YES;
            taskToCancel = activeTask;
            activeTask = nil;
            retainedRecognizer = nil;
            [stateLock unlock];

            if (taskToCancel != nil) {
                [taskToCancel cancel];
            }
            NSString *trimmed = transcript != nil
                ? [transcript stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]]
                : nil;
            if (trimmed != nil && trimmed.length > 0) {
                callback([trimmed UTF8String], NULL, ctx);
            } else {
                const char *errStr = (errMsg != nil && errMsg.length > 0)
                    ? [errMsg UTF8String]
                    : "speech_empty_transcript";
                callback(NULL, errStr, ctx);
            }
        };

        void (^startRecognition)(void) = ^{
            SFSpeechRecognizer *recognizer = fabushi_select_recognizer(localeHint);
            if (recognizer == nil) {
                finishOnce(nil, @"speech_recognizer_unavailable");
                return;
            }
            NSURL *fileUrl = [NSURL fileURLWithPath:pathStr];
            SFSpeechURLRecognitionRequest *request =
                [[SFSpeechURLRecognitionRequest alloc] initWithURL:fileUrl];
            request.shouldReportPartialResults = YES;

            [stateLock lock];
            if (completed) {
                [stateLock unlock];
                return;
            }
            retainedRecognizer = recognizer;
            [stateLock unlock];

            SFSpeechRecognitionTask *task =
                [recognizer recognitionTaskWithRequest:request
                                         resultHandler:^(SFSpeechRecognitionResult * _Nullable result,
                                                         NSError * _Nullable error) {
                if (result != nil) {
                    NSString *formatted = result.bestTranscription.formattedString;
                    if (formatted != nil && formatted.length > 0) {
                        [stateLock lock];
                        latestPartial = [formatted copy];
                        [stateLock unlock];
                    }
                    if (result.isFinal) {
                        finishOnce(formatted, nil);
                        return;
                    }
                }
                if (error != nil) {
                    NSString *partialCopy = nil;
                    [stateLock lock];
                    partialCopy = [latestPartial copy];
                    [stateLock unlock];
                    if (partialCopy != nil && partialCopy.length > 0) {
                        finishOnce(partialCopy, nil);
                    } else {
                        finishOnce(nil, error.localizedDescription ?: @"speech_recognition_error");
                    }
                }
            }];

            BOOL cancelNow = NO;
            [stateLock lock];
            if (completed) {
                cancelNow = YES;
            } else {
                activeTask = task;
            }
            [stateLock unlock];
            if (cancelNow && task != nil) {
                [task cancel];
            }
        };

        dispatch_after(
            dispatch_time(DISPATCH_TIME_NOW, (int64_t)clampedTimeout * NSEC_PER_MSEC),
            dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0),
            ^{
                NSString *partialCopy = nil;
                [stateLock lock];
                partialCopy = [latestPartial copy];
                [stateLock unlock];
                if (partialCopy != nil && partialCopy.length > 0) {
                    finishOnce(partialCopy, nil);
                } else {
                    finishOnce(nil, @"speech_timeout");
                }
            }
        );

        SFSpeechRecognizerAuthorizationStatus status = [SFSpeechRecognizer authorizationStatus];
        if (status == SFSpeechRecognizerAuthorizationStatusAuthorized) {
            startRecognition();
        } else if (status == SFSpeechRecognizerAuthorizationStatusNotDetermined) {
            [SFSpeechRecognizer requestAuthorization:^(SFSpeechRecognizerAuthorizationStatus nextStatus) {
                if (nextStatus == SFSpeechRecognizerAuthorizationStatusAuthorized) {
                    startRecognition();
                } else {
                    finishOnce(nil, @"speech_permission_denied");
                }
            }];
        } else {
            finishOnce(nil, @"speech_permission_denied");
        }
    }
}
