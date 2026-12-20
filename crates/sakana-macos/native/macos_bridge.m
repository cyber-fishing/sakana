// sakana-macos 原生桥接（ARC Objective-C）：
// 1. 强切英文输入法（Carbon TextInputSources）
// 2. NSPasteboard 变更计数、敏感项过滤、多模态捕获（大图直落盘）与写入
// 3. 粘贴回前一个前台应用（CGEvent Cmd+V，受 AXIsProcessTrusted 守卫）

#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Carbon/Carbon.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <Sparkle/Sparkle.h>
#import <errno.h>
#import <fcntl.h>
#import <stdlib.h>
#import <string.h>
#import <unistd.h>

// ---------------------------------------------------------------------------
// 0. Sparkle 2 安全更新（标准原生 UI；EdDSA 校验，由正式 app bundle 配置启用）
// ---------------------------------------------------------------------------

static SPUStandardUpdaterController *sakana_updater_controller = nil;
static BOOL sakana_updater_started = NO;

static SPUStandardUpdaterController *sakana_updater_ensure(void) {
    if (![NSThread isMainThread]) {
        return nil;
    }
    NSString *feed = [NSBundle.mainBundle objectForInfoDictionaryKey:@"SUFeedURL"];
    NSString *public_key = [NSBundle.mainBundle objectForInfoDictionaryKey:@"SUPublicEDKey"];
    if (![feed isKindOfClass:NSString.class] || feed.length == 0 ||
        ![public_key isKindOfClass:NSString.class] || public_key.length == 0 ||
        [public_key hasPrefix:@"SPARKLE_PUBLIC_KEY_PENDING"]) {
        return nil;
    }
    if (sakana_updater_controller == nil) {
        sakana_updater_controller = [[SPUStandardUpdaterController alloc]
            initWithStartingUpdater:NO updaterDelegate:nil userDriverDelegate:nil];
        // 在启动调度器前禁止自动下载；用户的自动检查偏好也在 startUpdater 前同步。
        sakana_updater_controller.updater.automaticallyDownloadsUpdates = NO;
    }
    return sakana_updater_controller;
}

static SPUStandardUpdaterController *sakana_updater_start(void) {
    SPUStandardUpdaterController *controller = sakana_updater_ensure();
    if (controller != nil && !sakana_updater_started) {
        [controller startUpdater];
        sakana_updater_started = YES;
    }
    return controller;
}

// 0 = 非正式包或配置缺失；1 = 已同步。
int sakana_updater_configure(int automatically_checks) {
    @autoreleasepool {
        SPUStandardUpdaterController *controller = sakana_updater_ensure();
        if (controller == nil) {
            return 0;
        }
        BOOL enabled = automatically_checks != 0;
        if (controller.updater.automaticallyChecksForUpdates != enabled) {
            controller.updater.automaticallyChecksForUpdates = enabled;
        }
        if (sakana_updater_start() == nil) {
            return 0;
        }
        return 1;
    }
}

// 0 = 非正式包或配置缺失；1 = 已发起；2 = 上一次更新会话尚未结束。
int sakana_updater_check_now(void) {
    @autoreleasepool {
        SPUStandardUpdaterController *controller = sakana_updater_start();
        if (controller == nil) {
            return 0;
        }
        if (!controller.updater.canCheckForUpdates) {
            return 2;
        }
        [controller checkForUpdates:nil];
        return 1;
    }
}

// ---------------------------------------------------------------------------
// 1. 强制切换英文输入法（Carbon HIToolbox TIS）
// ---------------------------------------------------------------------------

void *sakana_ime_switch_to_english(void) {
    if (![NSThread isMainThread]) {
        return NULL;
    }
    TISInputSourceRef current = TISCopyCurrentKeyboardInputSource();
    if (current == NULL) {
        return NULL;
    }
    TISInputSourceRef ascii = TISCopyCurrentASCIICapableKeyboardInputSource();
    if (ascii == NULL) {
        CFRelease(current);
        return NULL;
    }
    if (CFEqual(current, ascii)) {
        CFRelease(ascii);
        CFRelease(current);
        return NULL;
    }
    OSStatus status = TISSelectInputSource(ascii);
    CFRelease(ascii);
    if (status != noErr) {
        CFRelease(current);
        return NULL;
    }
    // 将旧输入源句柄交由 Rust RAII 持有，隐藏时恢复并 CFRelease。
    return (void *)current;
}

void sakana_ime_restore(void *saved_source) {
    if (saved_source == NULL) {
        return;
    }
    TISInputSourceRef src = (TISInputSourceRef)saved_source;
    if ([NSThread isMainThread]) {
        (void)TISSelectInputSource(src);
    }
    CFRelease(src);
}

void sakana_ime_release(void *saved_source) {
    if (saved_source != NULL) {
        CFRelease((CFTypeRef)saved_source);
    }
}

// ---------------------------------------------------------------------------
// 2. NSPasteboard 多模态读取 / 大图直落盘 / 写入
// ---------------------------------------------------------------------------

int64_t sakana_pasteboard_change_count(void) {
    @autoreleasepool {
        return (int64_t)[[NSPasteboard generalPasteboard] changeCount];
    }
}

// 社区剪贴板隐私约定（http://nspasteboard.org/）与常见密码管理器标记。
int sakana_pasteboard_is_concealed(void) {
    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        NSArray<NSPasteboardType> *types = [pb types];
        if (types == nil) {
            return 0;
        }
        static NSSet<NSString *> *blocked = nil;
        static dispatch_once_t onceToken;
        dispatch_once(&onceToken, ^{
            blocked = [NSSet setWithArray:@[
                @"org.nspasteboard.ConcealedType",
                @"org.nspasteboard.TransientType",
                @"org.nspasteboard.AutoGeneratedType",
                @"com.agilebits.onepassword",
                @"de.petermaurer.TransientPasteboardType",
                @"com.typeit4me.clipping",
            ]];
        });
        for (NSString *ty in types) {
            if ([blocked containsObject:ty]) {
                return 1;
            }
        }
        return 0;
    }
}

// 返回值: 0=空/不支持, 1=文本, 2=图片, 3=文件列表
int sakana_pasteboard_kind(void) {
    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        if ([pb availableTypeFromArray:@[NSPasteboardTypeFileURL]] != nil) {
            return 3;
        }
        NSArray<NSPasteboardType> *imageTypes = @[
            NSPasteboardTypePNG,
            NSPasteboardTypeTIFF,
            @"public.jpeg",
            @"com.compuserve.gif",
            @"org.webmproject.webp",
        ];
        if ([pb availableTypeFromArray:imageTypes] != nil) {
            return 2;
        }
        if ([pb availableTypeFromArray:@[NSPasteboardTypeString]] != nil) {
            return 1;
        }
        return 0;
    }
}

char *sakana_pasteboard_read_text(void) {
    @autoreleasepool {
        @try {
            NSString *s = [[NSPasteboard generalPasteboard] stringForType:NSPasteboardTypeString];
            if (s == nil) {
                return NULL;
            }
            const char *utf8 = [s UTF8String];
            return utf8 != NULL ? strdup(utf8) : NULL;
        } @catch (NSException *ex) {
            (void)ex;
            return NULL;
        }
    }
}

char *sakana_pasteboard_read_files(void) {
    @autoreleasepool {
        @try {
            NSPasteboard *pb = [NSPasteboard generalPasteboard];
            if ([pb availableTypeFromArray:@[NSPasteboardTypeFileURL]] == nil) {
                return NULL;
            }
            NSDictionary *opts = @{NSPasteboardURLReadingFileURLsOnlyKey: @YES};
            NSArray *urls = [pb readObjectsForClasses:@[[NSURL class]] options:opts];
            if (urls == nil || [urls count] == 0) {
                return NULL;
            }
            NSMutableString *joined = [NSMutableString string];
            for (NSURL *u in urls) {
                NSString *p = [u path];
                if (p != nil && [p length] > 0) {
                    [joined appendString:p];
                    [joined appendString:@"\n"];
                }
            }
            if ([joined length] == 0) {
                return NULL;
            }
            const char *utf8 = [joined UTF8String];
            return utf8 != NULL ? strdup(utf8) : NULL;
        } @catch (NSException *ex) {
            (void)ex;
            return NULL;
        }
    }
}

static int write_all_fd(int fd, const uint8_t *ptr, size_t len) {
    while (len > 0) {
        ssize_t n = write(fd, ptr, len);
        if (n < 0) {
            if (errno == EINTR) continue;
            return 0;
        }
        ptr += (size_t)n;
        len -= (size_t)n;
    }
    return 1;
}

// 捕获剪贴板图片（PNG/TIFF/JPEG/GIF/WebP）：
// - 优先将非 PNG 的 TIFF 经 ImageIO/AppKit 转为标准 PNG（无需主进程解码大图）；
// - 字节数 >= spill_threshold 时直接流式落盘到 stage_path，主进程零堆拷贝。
int sakana_pasteboard_capture_image(
    const char *stage_path,
    size_t spill_threshold,
    uint8_t **out_data,
    size_t *out_len,
    int *out_staged,
    int *out_width,
    int *out_height
) {
    if (out_data) *out_data = NULL;
    if (out_len) *out_len = 0;
    if (out_staged) *out_staged = 0;
    if (out_width) *out_width = 0;
    if (out_height) *out_height = 0;

    @autoreleasepool {
        @try {
            NSPasteboard *pb = [NSPasteboard generalPasteboard];
            NSData *raw = [pb dataForType:NSPasteboardTypePNG];
            BOOL needs_png_convert = NO;
            if (raw == nil) {
                raw = [pb dataForType:@"public.jpeg"];
            }
            if (raw == nil) {
                raw = [pb dataForType:@"org.webmproject.webp"];
            }
            if (raw == nil) {
                raw = [pb dataForType:@"com.compuserve.gif"];
            }
            if (raw == nil) {
                raw = [pb dataForType:NSPasteboardTypeTIFF];
                needs_png_convert = (raw != nil);
            }
            if (raw == nil || [raw length] == 0) {
                return 0;
            }

            // 用 ImageIO 只读图像头取尺寸，不解码整张位图。
            CGImageSourceRef src = CGImageSourceCreateWithData((__bridge CFDataRef)raw, NULL);
            if (src != NULL) {
                CFDictionaryRef props = CGImageSourceCopyPropertiesAtIndex(src, 0, NULL);
                if (props != NULL) {
                    NSNumber *w = ((__bridge NSDictionary *)props)[(__bridge NSString *)kCGImagePropertyPixelWidth];
                    NSNumber *h = ((__bridge NSDictionary *)props)[(__bridge NSString *)kCGImagePropertyPixelHeight];
                    if (out_width && w != nil) *out_width = [w intValue];
                    if (out_height && h != nil) *out_height = [h intValue];
                    CFRelease(props);
                }
                CFRelease(src);
            }

            NSData *payload = raw;
            if (needs_png_convert) {
                NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:raw];
                NSData *png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                if (png != nil && [png length] > 0) {
                    payload = png;
                }
            }

            size_t len = [payload length];
            if (len == 0 || [payload bytes] == NULL) {
                return 0;
            }
            if (stage_path != NULL && len >= spill_threshold) {
                int fd = open(stage_path, O_WRONLY | O_CREAT | O_TRUNC, 0600);
                if (fd >= 0) {
                    int ok = write_all_fd(fd, (const uint8_t *)[payload bytes], len);
                    if (close(fd) != 0) ok = 0;
                    if (ok) {
                        if (out_len) *out_len = len;
                        if (out_staged) *out_staged = 1;
                        return 1;
                    }
                    unlink(stage_path);
                }
            }

            uint8_t *buf = (uint8_t *)malloc(len);
            if (buf == NULL) {
                return 0;
            }
            memcpy(buf, [payload bytes], len);
            if (out_data) *out_data = buf; else free(buf);
            if (out_len) *out_len = len;
            return 1;
        } @catch (NSException *ex) {
            (void)ex;
            return 0;
        }
    }
}

void sakana_pasteboard_write_text(const char *text) {
    if (text == NULL) return;
    @autoreleasepool {
        NSString *s = [NSString stringWithUTF8String:text];
        if (s == nil) return;
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        [pb clearContents];
        [pb setString:s forType:NSPasteboardTypeString];
    }
}

void sakana_pasteboard_write_files(const char **paths, int count) {
    if (paths == NULL || count <= 0) return;
    @autoreleasepool {
        NSMutableArray<NSURL *> *urls = [NSMutableArray arrayWithCapacity:(NSUInteger)count];
        for (int i = 0; i < count; i++) {
            if (paths[i] == NULL) continue;
            NSString *p = [NSString stringWithUTF8String:paths[i]];
            if (p != nil && [p length] > 0) {
                NSURL *u = [NSURL fileURLWithPath:p];
                if (u != nil) [urls addObject:u];
            }
        }
        if ([urls count] == 0) return;
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        [pb clearContents];
        [pb writeObjects:urls];
    }
}

void sakana_pasteboard_write_image_png(const uint8_t *data, size_t len) {
    if (data == NULL || len == 0) return;
    @autoreleasepool {
        NSData *nsData = [NSData dataWithBytes:data length:len];
        NSPasteboardItem *item = [[NSPasteboardItem alloc] init];
        [item setData:nsData forType:NSPasteboardTypePNG];
        NSImage *img = [[NSImage alloc] initWithData:nsData];
        if (img != nil) {
            NSData *tiff = [img TIFFRepresentation];
            if (tiff != nil) {
                [item setData:tiff forType:NSPasteboardTypeTIFF];
            }
        }
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        [pb clearContents];
        [pb writeObjects:@[item]];
    }
}

void sakana_free_bytes(void *ptr) {
    free(ptr);
}

// ---------------------------------------------------------------------------
// 3. 粘贴到前一个前台应用（CGEvent Cmd+V）
// ---------------------------------------------------------------------------

int sakana_is_accessibility_trusted(void) {
    return AXIsProcessTrusted() ? 1 : 0;
}

int sakana_send_cmd_v(void) {
    if (!AXIsProcessTrusted()) {
        return 0;
    }
    // kVK_ANSI_V = 0x09
    CGEventRef down = CGEventCreateKeyboardEvent(NULL, (CGKeyCode)0x09, true);
    CGEventRef up = CGEventCreateKeyboardEvent(NULL, (CGKeyCode)0x09, false);
    if (down == NULL || up == NULL) {
        if (down != NULL) CFRelease(down);
        if (up != NULL) CFRelease(up);
        return 0;
    }
    CGEventSetFlags(down, kCGEventFlagMaskCommand);
    CGEventSetFlags(up, kCGEventFlagMaskCommand);
    CGEventPost(kCGHIDEventTap, down);
    CGEventPost(kCGHIDEventTap, up);
    CFRelease(down);
    CFRelease(up);
    return 1;
}

// ---------------------------------------------------------------------------
// 4. NSWorkspace 原生应用/文件图标提取（线程安全 CoreGraphics + 非空白校验）
// ---------------------------------------------------------------------------

static int rgba_buffer_has_visible_pixels(const uint8_t *rgba, size_t byte_len) {
    if (rgba == NULL || byte_len < 4) {
        return 0;
    }
    for (size_t i = 3; i < byte_len; i += 4) {
        if (rgba[i] > 0) {
            return 1;
        }
    }
    return 0;
}

static NSData *encode_cgimage_as_png(CGImageRef cgImage) {
    if (cgImage == NULL) {
        return nil;
    }
    NSMutableData *pngData = [NSMutableData data];
    CGImageDestinationRef dest =
        CGImageDestinationCreateWithData((__bridge CFMutableDataRef)pngData, CFSTR("public.png"), 1, NULL);
    if (dest == NULL) {
        return nil;
    }
    CGImageDestinationAddImage(dest, cgImage, NULL);
    BOOL ok = CGImageDestinationFinalize(dest);
    CFRelease(dest);
    if (!ok || [pngData length] == 0) {
        return nil;
    }
    return pngData;
}

static NSData *render_cgimage_to_png(CGImageRef src, int px) {
    if (src == NULL || px <= 0) {
        return nil;
    }
    CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (cs == NULL) {
        cs = CGColorSpaceCreateDeviceRGB();
    }
    if (cs == NULL) {
        return nil;
    }
    size_t rowBytes = (size_t)px * 4;
    size_t totalBytes = rowBytes * (size_t)px;
    uint8_t *pixels = (uint8_t *)calloc(1, totalBytes);
    if (pixels == NULL) {
        CGColorSpaceRelease(cs);
        return nil;
    }
    CGBitmapInfo info = (CGBitmapInfo)kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big;
    CGContextRef ctx = CGBitmapContextCreate(pixels, (size_t)px, (size_t)px, 8, rowBytes, cs, info);
    CGColorSpaceRelease(cs);
    if (ctx == NULL) {
        free(pixels);
        return nil;
    }
    CGContextSetInterpolationQuality(ctx, kCGInterpolationHigh);
    CGContextDrawImage(ctx, CGRectMake(0, 0, (CGFloat)px, (CGFloat)px), src);
    NSData *png = nil;
    if (rgba_buffer_has_visible_pixels(pixels, totalBytes)) {
        CGImageRef rendered = CGBitmapContextCreateImage(ctx);
        if (rendered != NULL) {
            png = encode_cgimage_as_png(rendered);
            CGImageRelease(rendered);
        }
    }
    CGContextRelease(ctx);
    free(pixels);
    return png;
}

int sakana_workspace_icon_png(
    const char *file_path,
    int target_px,
    uint8_t **out_data,
    size_t *out_len
) {
    if (file_path == NULL || target_px <= 0 || out_data == NULL || out_len == NULL) {
        return 0;
    }
    *out_data = NULL;
    *out_len = 0;

    @autoreleasepool {
        @try {
            NSString *path = [NSString stringWithUTF8String:file_path];
            if (path == nil || [path length] == 0) {
                return 0;
            }
            NSImage *icon = [[NSWorkspace sharedWorkspace] iconForFile:path];
            if (icon == nil) {
                return 0;
            }
            int px = target_px > 512 ? 512 : target_px;
            NSData *png = nil;

            // 优先走线程安全的 CGImageForProposedRect + CGBitmapContext（避免后台线程
            // NSGraphicsContext 绘制 ISIconImageRep 时产出全透明空白图）。
            NSRect proposed = NSMakeRect(0, 0, (CGFloat)px, (CGFloat)px);
            CGImageRef cg = [icon CGImageForProposedRect:&proposed context:NULL hints:nil];
            if (cg != NULL) {
                png = render_cgimage_to_png(cg, px);
            }

            // 兜底：若 CGImageForProposedRect 为空或全透明，尝试显式 bestRepresentation / NSBitmapImageRep
            // 并严格校验非全透明后才返回，否则返回 0 交由 Rust `.icns` 解析兜底。
            if (png == nil) {
                NSBitmapImageRep *rep = [[NSBitmapImageRep alloc]
                    initWithBitmapDataPlanes:NULL
                                  pixelsWide:px
                                  pixelsHigh:px
                               bitsPerSample:8
                             samplesPerPixel:4
                                    hasAlpha:YES
                                    isPlanar:NO
                              colorSpaceName:NSCalibratedRGBColorSpace
                                 bytesPerRow:px * 4
                                bitsPerPixel:32];
                if (rep != nil) {
                    rep.size = NSMakeSize((CGFloat)px, (CGFloat)px);
                    [NSGraphicsContext saveGraphicsState];
                    NSGraphicsContext *ctx = [NSGraphicsContext graphicsContextWithBitmapImageRep:rep];
                    if (ctx != nil) {
                        [NSGraphicsContext setCurrentContext:ctx];
                        [ctx setImageInterpolation:NSImageInterpolationHigh];
                        [icon drawInRect:NSMakeRect(0, 0, (CGFloat)px, (CGFloat)px)
                                fromRect:NSZeroRect
                               operation:NSCompositingOperationSourceOver
                                fraction:1.0];
                        [ctx flushGraphics];
                    }
                    [NSGraphicsContext restoreGraphicsState];
                    if (rgba_buffer_has_visible_pixels([rep bitmapData], (size_t)px * (size_t)px * 4)) {
                        png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                    }
                }
            }

            if (png == nil || [png length] == 0) {
                return 0;
            }
            size_t len = [png length];
            uint8_t *buf = (uint8_t *)malloc(len);
            if (buf == NULL) {
                return 0;
            }
            memcpy(buf, [png bytes], len);
            *out_data = buf;
            *out_len = len;
            return 1;
        } @catch (NSException *ex) {
            (void)ex;
            return 0;
        }
    }
}

// ---------------------------------------------------------------------------
// 5. 前台应用与运行中应用查询 / 优雅退出（NSWorkspace / NSRunningApplication）
// ---------------------------------------------------------------------------

// 主快捷键唤起时读取当前应用声明的系统显示模式，不扫描窗口或请求额外权限。
int sakana_frontmost_is_fullscreen(void) {
    if (![NSThread isMainThread] || NSApp == nil) {
        return 0;
    }
    return (NSApp.currentSystemPresentationOptions & NSApplicationPresentationFullScreen) != 0;
}

char *sakana_frontmost_app_info(void) {
    @autoreleasepool {
        @try {
            NSRunningApplication *app = [[NSWorkspace sharedWorkspace] frontmostApplication];
            if (app == nil) {
                return NULL;
            }
            NSString *name = [app localizedName];
            NSString *bid = [app bundleIdentifier];
            if (name == nil) name = @"";
            if (bid == nil) bid = @"";
            if ([name length] == 0 && [bid length] == 0) {
                return NULL;
            }
            NSString *joined = [NSString stringWithFormat:@"%@\t%@", name, bid];
            const char *utf8 = [joined UTF8String];
            return utf8 != NULL ? strdup(utf8) : NULL;
        } @catch (NSException *ex) {
            (void)ex;
            return NULL;
        }
    }
}

char *sakana_running_app_bundle_ids(void) {
    @autoreleasepool {
        @try {
            NSArray<NSRunningApplication *> *apps = [[NSWorkspace sharedWorkspace] runningApplications];
            if (apps == nil || [apps count] == 0) {
                return NULL;
            }
            NSMutableString *joined = [NSMutableString string];
            for (NSRunningApplication *app in apps) {
                if ([app activationPolicy] != NSApplicationActivationPolicyRegular) {
                    continue;
                }
                NSString *bid = [app bundleIdentifier];
                if (bid != nil && [bid length] > 0) {
                    [joined appendString:[bid lowercaseString]];
                    [joined appendString:@"\n"];
                }
            }
            if ([joined length] == 0) {
                return NULL;
            }
            const char *utf8 = [joined UTF8String];
            return utf8 != NULL ? strdup(utf8) : NULL;
        } @catch (NSException *ex) {
            (void)ex;
            return NULL;
        }
    }
}

int sakana_quit_app_by_bundle_id(const char *bundle_id) {
    if (bundle_id == NULL) {
        return 0;
    }
    @autoreleasepool {
        @try {
            NSString *bid = [NSString stringWithUTF8String:bundle_id];
            if (bid == nil || [bid length] == 0) {
                return 0;
            }
            NSArray<NSRunningApplication *> *apps =
                [NSRunningApplication runningApplicationsWithBundleIdentifier:bid];
            int count = 0;
            for (NSRunningApplication *app in apps) {
                if ([app terminate]) {
                    count += 1;
                }
            }
            return count;
        } @catch (NSException *ex) {
            (void)ex;
            return 0;
        }
    }
}
