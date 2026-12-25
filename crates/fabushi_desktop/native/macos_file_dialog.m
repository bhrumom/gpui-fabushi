// Native macOS asynchronous NSOpenPanel / NSSavePanel sheet bridge for Fabushi's built-in browser
// (both CEF 156 host-bridged file dialogs and macOS Native WKWebView `runOpenPanelWithParameters`).
// Compiled with ARC (-fobjc-arc) on macOS via build.rs.
//
// Performance & responsiveness invariants:
// 1. Runs strictly inside the foreground Fabushi.app (`[NSApplication run]`) rather than the
//    windowless `LSUIElement` CEF sidecar (`external_message_pump = 1`), eliminating WindowServer
//    SPOD (spinning wait cursor) and Powerbox XPC starvation during folder navigation.
// 2. Always presents asynchronously via `beginSheetModalForWindow:completionHandler:` (falling
//    back to `beginWithCompletionHandler:` when no anchor window is eligible) — NEVER calls
//    blocking `[panel runModal]`.
// 3. Uses `allowedContentTypes` (`UTType`) evaluated natively inside macOS's out-of-process
//    `com.apple.appkit.xpc.openAndSavePanelService` with ZERO `NSOpenSavePanelDelegate`
//    `panel:shouldEnableURL:` per-file XPC round-trips.
// 4. Resolves optional initial `directory` existence off the main queue so slow/stale paths
//    never block AppKit's main run loop.

#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef void (*FabushiFileDialogCallback)(
    void *userdata,
    int32_t accepted,
    const char *paths_json_utf8
);

// Keeps in-flight NSSavePanel/NSOpenPanel instances retained until their completion handler fires.
static NSMutableSet<NSSavePanel *> *g_active_file_dialogs = nil;

static NSWindow *fabushi_find_file_dialog_anchor_window(void) {
    NSWindow *key = [NSApp keyWindow];
    if (key != nil && ![key isKindOfClass:[NSPanel class]] &&
        [key isVisible] && ![key isMiniaturized] &&
        [key attachedSheet] == nil) {
        return key;
    }
    NSWindow *main = [NSApp mainWindow];
    if (main != nil && ![main isKindOfClass:[NSPanel class]] &&
        [main isVisible] && ![main isMiniaturized] &&
        [main attachedSheet] == nil) {
        return main;
    }
    for (NSWindow *win in [NSApp orderedWindows]) {
        if (win != nil && ![win isKindOfClass:[NSPanel class]] &&
            [win isVisible] && ![win isMiniaturized] &&
            [win attachedSheet] == nil &&
            ([win styleMask] & NSWindowStyleMaskTitled) != 0) {
            return win;
        }
    }
    return nil;
}

static NSArray<UTType *> *fabushi_build_allowed_content_types(
    NSArray<NSString *> *mimeTypes,
    NSArray<NSString *> *extensions,
    BOOL allowAllFiles
) API_AVAILABLE(macos(11.0)) {
    if (allowAllFiles) {
        return nil;
    }
    NSMutableOrderedSet<UTType *> *resolved = [NSMutableOrderedSet orderedSet];
    for (id rawMime in mimeTypes) {
        if (![rawMime isKindOfClass:[NSString class]]) {
            continue;
        }
        NSString *mime = [(NSString *)rawMime lowercaseString];
        if ([mime length] == 0) {
            continue;
        }
        if ([mime isEqualToString:@"*/*"] || [mime isEqualToString:@"*"]) {
            return nil;
        }
        if ([mime isEqualToString:@"image/*"]) {
            [resolved addObject:UTTypeImage];
            continue;
        }
        if ([mime isEqualToString:@"video/*"]) {
            [resolved addObject:UTTypeMovie];
            [resolved addObject:UTTypeVideo];
            continue;
        }
        if ([mime isEqualToString:@"audio/*"]) {
            [resolved addObject:UTTypeAudio];
            continue;
        }
        if ([mime isEqualToString:@"text/*"]) {
            [resolved addObject:UTTypeText];
            continue;
        }
        UTType *ut = [UTType typeWithMIMEType:mime];
        if (ut != nil) {
            [resolved addObject:ut];
        }
    }
    for (id rawExt in extensions) {
        if (![rawExt isKindOfClass:[NSString class]]) {
            continue;
        }
        NSString *ext = [(NSString *)rawExt lowercaseString];
        if ([ext length] == 0) {
            continue;
        }
        if ([ext isEqualToString:@"*"]) {
            return nil;
        }
        UTType *ut = [UTType typeWithFilenameExtension:ext];
        if (ut != nil) {
            [resolved addObject:ut];
        }
    }
    if ([resolved count] == 0) {
        return nil;
    }
    return [resolved array];
}

static void fabushi_present_file_dialog_on_main(
    NSDictionary *req,
    NSURL *initialDirURL,
    FabushiFileDialogCallback callback,
    void *userdata
) {
    NSString *mode = [req[@"mode"] isKindOfClass:[NSString class]] ? req[@"mode"] : @"open";
    NSString *title = [req[@"title"] isKindOfClass:[NSString class]] ? req[@"title"] : @"";
    NSString *suggestedName = [req[@"suggested_name"] isKindOfClass:[NSString class]] ? req[@"suggested_name"] : @"";
    BOOL canChooseFiles = [req[@"can_choose_files"] respondsToSelector:@selector(boolValue)]
        ? [req[@"can_choose_files"] boolValue]
        : YES;
    BOOL canChooseDirs = [req[@"can_choose_directories"] respondsToSelector:@selector(boolValue)]
        ? [req[@"can_choose_directories"] boolValue]
        : NO;
    BOOL allowsMultiple = [req[@"allows_multiple"] respondsToSelector:@selector(boolValue)]
        ? [req[@"allows_multiple"] boolValue]
        : NO;
    BOOL allowAllFiles = [req[@"allow_all_files"] respondsToSelector:@selector(boolValue)]
        ? [req[@"allow_all_files"] boolValue]
        : NO;
    NSArray<NSString *> *mimeTypes = [req[@"mime_types"] isKindOfClass:[NSArray class]]
        ? req[@"mime_types"]
        : @[];
    NSArray<NSString *> *extensions = [req[@"extensions"] isKindOfClass:[NSArray class]]
        ? req[@"extensions"]
        : @[];

    BOOL isSave = [mode isEqualToString:@"save"];
    NSSavePanel *panel = nil;
    if (isSave) {
        NSSavePanel *savePanel = [NSSavePanel savePanel];
        savePanel.canCreateDirectories = YES;
        savePanel.allowsOtherFileTypes = YES;
        if ([suggestedName length] > 0) {
            savePanel.nameFieldStringValue = suggestedName;
        }
        panel = savePanel;
    } else {
        NSOpenPanel *openPanel = [NSOpenPanel openPanel];
        openPanel.canChooseFiles = canChooseFiles;
        openPanel.canChooseDirectories = canChooseDirs;
        openPanel.allowsMultipleSelection = allowsMultiple;
        openPanel.canCreateDirectories = canChooseDirs;
        openPanel.resolvesAliases = YES;
        openPanel.treatsFilePackagesAsDirectories = NO;
        panel = openPanel;
    }

    if (panel == nil) {
        if (callback != NULL) {
            callback(userdata, 0, NULL);
        }
        return;
    }

    if ([title length] > 0) {
        panel.title = title;
    }
    if (initialDirURL != nil) {
        panel.directoryURL = initialDirURL;
    }

    if ((isSave || canChooseFiles) && !allowAllFiles) {
        if (@available(macOS 11.0, *)) {
            NSArray<UTType *> *types = fabushi_build_allowed_content_types(mimeTypes, extensions, allowAllFiles);
            if (types != nil && [types count] > 0) {
                panel.allowedContentTypes = types;
            }
        }
    }

    if (g_active_file_dialogs == nil) {
        g_active_file_dialogs = [NSMutableSet set];
    }
    [g_active_file_dialogs addObject:panel];

    __block BOOL finished = NO;
    __weak NSSavePanel *weakPanel = panel;
    void (^completion)(NSModalResponse) = ^(NSModalResponse response) {
        if (finished) {
            return;
        }
        finished = YES;

        NSSavePanel *strongPanel = weakPanel;
        NSMutableArray<NSString *> *paths = [NSMutableArray array];
        if (response == NSModalResponseOK && strongPanel != nil) {
            if (!isSave && [strongPanel isKindOfClass:[NSOpenPanel class]]) {
                NSOpenPanel *openPanel = (NSOpenPanel *)strongPanel;
                for (NSURL *url in openPanel.URLs) {
                    if ([url isFileURL] && [url.path length] > 0) {
                        [paths addObject:url.path];
                    }
                }
            } else {
                NSURL *url = strongPanel.URL;
                if (url != nil && [url isFileURL] && [url.path length] > 0) {
                    [paths addObject:url.path];
                }
            }
        }

        if (strongPanel != nil && g_active_file_dialogs != nil) {
            [g_active_file_dialogs removeObject:strongPanel];
        }

        if (callback == NULL) {
            return;
        }
        if ([paths count] == 0) {
            callback(userdata, 0, NULL);
            return;
        }
        NSError *jsonErr = nil;
        NSData *jsonData = [NSJSONSerialization dataWithJSONObject:paths options:0 error:&jsonErr];
        if (jsonData == nil || jsonErr != nil) {
            callback(userdata, 0, NULL);
            return;
        }
        NSString *jsonStr = [[NSString alloc] initWithData:jsonData encoding:NSUTF8StringEncoding];
        callback(userdata, 1, jsonStr != nil ? [jsonStr UTF8String] : NULL);
    };

    NSWindow *anchor = fabushi_find_file_dialog_anchor_window();
    if (anchor != nil) {
        [panel beginSheetModalForWindow:anchor completionHandler:completion];
    } else {
        [panel beginWithCompletionHandler:completion];
    }
}

void fabushi_macos_present_file_dialog(
    const char *request_json_utf8,
    FabushiFileDialogCallback callback,
    void *userdata
) {
    if (callback == NULL) {
        return;
    }
    @autoreleasepool {
        if (request_json_utf8 == NULL || request_json_utf8[0] == '\0') {
            callback(userdata, 0, NULL);
            return;
        }
        NSData *data = [NSData dataWithBytes:request_json_utf8 length:strlen(request_json_utf8)];
        NSError *err = nil;
        id parsed = [NSJSONSerialization JSONObjectWithData:data options:0 error:&err];
        if (![parsed isKindOfClass:[NSDictionary class]] || err != nil) {
            callback(userdata, 0, NULL);
            return;
        }
        NSDictionary *req = (NSDictionary *)parsed;
        NSString *dirPath = [req[@"directory"] isKindOfClass:[NSString class]] ? req[@"directory"] : @"";
        if ([dirPath length] > 0) {
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                @autoreleasepool {
                    NSURL *dirURL = nil;
                    BOOL isDir = NO;
                    if ([[NSFileManager defaultManager] fileExistsAtPath:dirPath isDirectory:&isDir] && isDir) {
                        dirURL = [NSURL fileURLWithPath:dirPath isDirectory:YES];
                    }
                    dispatch_async(dispatch_get_main_queue(), ^{
                        fabushi_present_file_dialog_on_main(req, dirURL, callback, userdata);
                    });
                }
            });
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                fabushi_present_file_dialog_on_main(req, nil, callback, userdata);
            });
        }
    }
}
