// Native macOS NSPasteboard image & Finder file-URL reader for Fabushi Composer.
// Compiled with ARC (-fobjc-arc) on macOS via build.rs.
//
// Solves GPUI 0.2.2's macOS clipboard limitation where `public.utf8-plain-text`
// takes precedence over `public.png`, `public.tiff`, and `public.file-url`,
// and converts macOS TIFF clipboard images to PNG via `NSBitmapImageRep`.

#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static int fabushi_copy_nsdata(NSData *data, uint8_t **out_ptr, size_t *out_len) {
    if (data == nil || [data length] == 0 || out_ptr == NULL || out_len == NULL) {
        return 0;
    }
    size_t len = (size_t)[data length];
    uint8_t *buf = (uint8_t *)malloc(len);
    if (buf == NULL) {
        return 0;
    }
    memcpy(buf, [data bytes], len);
    *out_ptr = buf;
    *out_len = len;
    return 1;
}

static BOOL fabushi_is_plain_text_substantive(NSString *txt) {
    if (txt == nil) {
        return NO;
    }
    NSMutableCharacterSet *ignoreSet = [[NSCharacterSet whitespaceAndNewlineCharacterSet] mutableCopy];
    // Apple Notes / Mail / WeChat sometimes place U+FFFC (NSAttachmentCharacter) as plain text for copied images.
    [ignoreSet addCharactersInString:@"\uFFFC"];
    NSString *trimmed = [txt stringByTrimmingCharactersInSet:ignoreSet];
    if ([trimmed length] == 0) {
        return NO;
    }
    return YES;
}

static BOOL fabushi_looks_like_single_url_or_filename(NSString *txt) {
    if (txt == nil) {
        return YES;
    }
    NSMutableCharacterSet *ignoreSet = [[NSCharacterSet whitespaceAndNewlineCharacterSet] mutableCopy];
    [ignoreSet addCharactersInString:@"\uFFFC"];
    NSString *trimmed = [txt stringByTrimmingCharactersInSet:ignoreSet];
    if ([trimmed length] == 0) {
        return YES;
    }
    if ([trimmed rangeOfCharacterFromSet:[NSCharacterSet newlineCharacterSet]].location != NSNotFound) {
        return NO;
    }
    NSString *lower = [trimmed lowercaseString];
    if ([lower hasPrefix:@"http://"] || [lower hasPrefix:@"https://"] || [lower hasPrefix:@"file://"]) {
        return YES;
    }
    NSArray<NSString *> *exts = @[@".png", @".jpg", @".jpeg", @".webp", @".gif", @".bmp", @".heic", @".tiff", @".tif"];
    for (NSString *ext in exts) {
        if ([lower hasSuffix:ext]) {
            return YES;
        }
    }
    return NO;
}

/// Reads Finder-copied file URLs from NSPasteboard as newline-separated UTF-8 paths.
/// Returns 1 if at least one existing file path was found, 0 otherwise.
int32_t fabushi_macos_clipboard_read_file_urls(char **out_utf8, size_t *out_len) {
    if (out_utf8 == NULL || out_len == NULL) {
        return 0;
    }
    *out_utf8 = NULL;
    *out_len = 0;

    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        if (pb == nil) {
            return 0;
        }
        NSDictionary *options = @{NSPasteboardURLReadingFileURLsOnlyKey: @YES};
        NSArray *urls = [pb readObjectsForClasses:@[[NSURL class]] options:options];
        if (urls == nil || [urls count] == 0) {
            return 0;
        }
        NSMutableArray<NSString *> *paths = [NSMutableArray array];
        NSFileManager *fm = [NSFileManager defaultManager];
        for (id obj in urls) {
            if (![obj isKindOfClass:[NSURL class]]) {
                continue;
            }
            NSURL *url = (NSURL *)obj;
            if (![url isFileURL]) {
                continue;
            }
            NSString *path = [url path];
            BOOL isDir = NO;
            if (path != nil && [path length] > 0 && [fm fileExistsAtPath:path isDirectory:&isDir] && !isDir) {
                [paths addObject:path];
            }
        }
        if ([paths count] == 0) {
            return 0;
        }
        NSString *joined = [paths componentsJoinedByString:@"\n"];
        NSData *utf8 = [joined dataUsingEncoding:NSUTF8StringEncoding];
        if (utf8 == nil || [utf8 length] == 0) {
            return 0;
        }
        size_t len = (size_t)[utf8 length];
        char *buf = (char *)malloc(len + 1);
        if (buf == NULL) {
            return 0;
        }
        memcpy(buf, [utf8 bytes], len);
        buf[len] = '\0';
        *out_utf8 = buf;
        *out_len = len;
        return 1;
    }
}

/// Reads an image from NSPasteboard.
/// Return code: 0 = none, 1 = PNG, 2 = JPEG, 3 = WEBP, 4 = GIF.
/// TIFF clipboard representations (macOS screenshots, Safari, WeChat) are converted to PNG.
int32_t fabushi_macos_clipboard_read_image(uint8_t **out_ptr, size_t *out_len) {
    if (out_ptr == NULL || out_len == NULL) {
        return 0;
    }
    *out_ptr = NULL;
    *out_len = 0;

    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        if (pb == nil) {
            return 0;
        }

        NSString *plainText = [pb stringForType:NSPasteboardTypeString];
        BOOL hasSubstantiveText = fabushi_is_plain_text_substantive(plainText)
            && !fabushi_looks_like_single_url_or_filename(plainText);

        // 1. Prefer direct raster formats (PNG / JPEG / WEBP / GIF) unless the user copied
        //    substantive text alongside an incidental preview.
        if (!hasSubstantiveText) {
            NSData *png = [pb dataForType:NSPasteboardTypePNG];
            if (png != nil && [png length] > 0) {
                return fabushi_copy_nsdata(png, out_ptr, out_len) ? 1 : 0;
            }
            NSData *jpeg = [pb dataForType:(NSPasteboardType)@"public.jpeg"];
            if (jpeg != nil && [jpeg length] > 0) {
                return fabushi_copy_nsdata(jpeg, out_ptr, out_len) ? 2 : 0;
            }
            NSData *webp = [pb dataForType:(NSPasteboardType)@"org.webmproject.webp"];
            if (webp != nil && [webp length] > 0) {
                return fabushi_copy_nsdata(webp, out_ptr, out_len) ? 3 : 0;
            }
            NSData *gif = [pb dataForType:(NSPasteboardType)@"com.compuserve.gif"];
            if (gif != nil && [gif length] > 0) {
                return fabushi_copy_nsdata(gif, out_ptr, out_len) ? 4 : 0;
            }

            // 2. macOS screenshots / Preview / Safari / WeChat / Apple Notes often place
            //    public.tiff (sometimes alongside an `<img ...>` HTML wrapper). Convert to PNG.
            NSData *tiff = [pb dataForType:NSPasteboardTypeTIFF];
            if (tiff != nil && [tiff length] > 0) {
                NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:tiff];
                if (rep != nil) {
                    NSData *converted = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                    if (converted != nil && [converted length] > 0) {
                        return fabushi_copy_nsdata(converted, out_ptr, out_len) ? 1 : 0;
                    }
                }
            }
        }

        return 0;
    }
}

void fabushi_macos_clipboard_free(void *ptr) {
    if (ptr != NULL) {
        free(ptr);
    }
}
