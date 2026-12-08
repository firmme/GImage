#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <CoreServices/CoreServices.h>
#import <ImageIO/ImageIO.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#import <objc/runtime.h>
#include <stdbool.h>

static NSURL *url(const char *path) {
    return [NSURL fileURLWithFileSystemRepresentation:path isDirectory:NO relativeToURL:nil];
}

int gi_library_volume(const char *path) {
    @autoreleasepool {
        NSDictionary *volume = [url(path) resourceValuesForKeys:@[
            NSURLVolumeIsLocalKey, NSURLVolumeIsInternalKey, NSURLVolumeIsRemovableKey
        ] error:NULL];
        if ([volume[NSURLVolumeIsLocalKey] isEqual:@NO]) return 1;
        if ([volume[NSURLVolumeIsInternalKey] isEqual:@NO]) {
            return [volume[NSURLVolumeIsRemovableKey] boolValue] ? 2 : 3;
        }
        return 0;
    }
}

void gi_search_properties(const char *path, void (*receive)(void *, const char *, const char *, int), void *ctx) {
    @autoreleasepool {
        NSURL *file = url(path);
        NSArray *finderTags = [file resourceValuesForKeys:@[NSURLTagNamesKey] error:NULL][NSURLTagNamesKey];
        NSMutableArray *tags = [NSMutableArray array];
        if ([finderTags isKindOfClass:NSArray.class]) [tags addObjectsFromArray:finderTags];
        NSMutableArray *notes = [NSMutableArray array];
        int rating = 0;
        MDItemRef item = MDItemCreateWithURL(kCFAllocatorDefault, (__bridge CFURLRef)file);
        if (item) {
            id keywords = CFBridgingRelease(MDItemCopyAttribute(item, CFSTR("kMDItemKeywords")));
            if ([keywords isKindOfClass:NSArray.class]) [tags addObjectsFromArray:keywords];
            for (NSString *key in @[@"kMDItemComment", @"kMDItemFinderComment"]) {
                id note = CFBridgingRelease(MDItemCopyAttribute(item, (__bridge CFStringRef)key));
                if ([note isKindOfClass:NSString.class] && [note length]) [notes addObject:note];
            }
            id stars = CFBridgingRelease(MDItemCopyAttribute(item, CFSTR("kMDItemStarRating")));
            if ([stars isKindOfClass:NSNumber.class]) rating = [stars intValue];
            CFRelease(item);
        }
        receive(ctx, [tags componentsJoinedByString:@"; "].UTF8String,
            [notes componentsJoinedByString:@"\n"].UTF8String, rating);
    }
}

static NSAlert *alert(NSString *title, NSString *detail) {
    NSAlert *dialog = [NSAlert new];
    dialog.messageText = title;
    dialog.informativeText = detail ?: @"";
    return dialog;
}

bool gi_color(const float *initial, float *selected) {
    NSAlert *dialog = alert(@"自定义颜色", @"点击色块以打开系统颜色面板。");
    NSColorWell *well = [[NSColorWell alloc] initWithFrame:NSMakeRect(0, 0, 80, 30)];
    well.color = [NSColor colorWithSRGBRed:initial[0] green:initial[1] blue:initial[2] alpha:initial[3]];
    dialog.accessoryView = well;
    NSColorPanel.sharedColorPanel.worksWhenModal = YES;
    [dialog addButtonWithTitle:@"确定"];
    [dialog addButtonWithTitle:@"取消"];
    BOOL accepted = [dialog runModal] == NSAlertFirstButtonReturn;
    [well deactivate];
    [NSColorPanel.sharedColorPanel orderOut:nil];
    NSColor *color = [well.color colorUsingColorSpace:NSColorSpace.sRGBColorSpace];
    if (!accepted || !color) return false;
    selected[0] = color.redComponent;
    selected[1] = color.greenComponent;
    selected[2] = color.blueComponent;
    selected[3] = color.alphaComponent;
    return true;
}

void gi_properties(const char *path) {
    NSURL *file = url(path);
    NSError *error = nil;
    NSDictionary *info = [file resourceValuesForKeys:@[NSURLLocalizedNameKey, NSURLLocalizedTypeDescriptionKey,
        NSURLFileSizeKey, NSURLCreationDateKey, NSURLContentModificationDateKey] error:&error];
    NSString *detail = info ? [NSString stringWithFormat:
        @"名称：%@\n类型：%@\n位置：%@\n大小：%@\n创建时间：%@\n修改时间：%@",
        info[NSURLLocalizedNameKey], info[NSURLLocalizedTypeDescriptionKey], file.path,
        [NSByteCountFormatter stringFromByteCount:[info[NSURLFileSizeKey] longLongValue] countStyle:NSByteCountFormatterCountStyleFile],
        [info[NSURLCreationDateKey] descriptionWithLocale:NSLocale.currentLocale],
        [info[NSURLContentModificationDateKey] descriptionWithLocale:NSLocale.currentLocale]]
        : error.localizedDescription;
    [alert(@"文件属性", detail) runModal];
}

bool gi_open_with(const char *path) {
    NSURL *file = url(path);
    NSArray<NSURL *> *apps = [NSWorkspace.sharedWorkspace URLsForApplicationsToOpenURL:file];
    if (!apps.count) return false;
    NSAlert *dialog = alert(@"打开方式", file.lastPathComponent);
    NSPopUpButton *chooser = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(0, 0, 260, 28) pullsDown:NO];
    for (NSURL *app in apps) {
        [chooser addItemWithTitle:[NSFileManager.defaultManager displayNameAtPath:app.path]];
    }
    dialog.accessoryView = chooser;
    [dialog addButtonWithTitle:@"打开"];
    [dialog addButtonWithTitle:@"取消"];
    if ([dialog runModal] != NSAlertFirstButtonReturn) return true;
    [NSWorkspace.sharedWorkspace openURLs:@[file] withApplicationAtURL:apps[chooser.indexOfSelectedItem]
        configuration:NSWorkspaceOpenConfiguration.configuration
        completionHandler:^(__unused NSRunningApplication *application, NSError *error) {
            if (error) dispatch_async(dispatch_get_main_queue(), ^{ [alert(@"无法打开文件", error.localizedDescription) runModal]; });
        }];
    return true;
}

bool gi_associate(void) {
    if (@available(macOS 12.0, *)) {
        NSURL *bundle = NSBundle.mainBundle.bundleURL;
        if (![bundle.pathExtension isEqualToString:@"app"]) return false;
        NSArray<NSString *> *extensions = @[@"jpg", @"png", @"webp", @"gif", @"bmp", @"tiff", @"ico", @"mp4", @"mov"];
        NSAlert *dialog = alert(@"文件关联", @"将 GImage 设为所选格式的默认打开应用。macOS 可能要求确认。");
        NSPopUpButton *chooser = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(0, 0, 220, 28) pullsDown:NO];
        [chooser addItemsWithTitles:extensions];
        dialog.accessoryView = chooser;
        [dialog addButtonWithTitle:@"设为默认"];
        [dialog addButtonWithTitle:@"取消"];
        if ([dialog runModal] != NSAlertFirstButtonReturn) return true;
        UTType *type = [UTType typeWithFilenameExtension:chooser.titleOfSelectedItem];
        if (!type) return false;
        [NSWorkspace.sharedWorkspace setDefaultApplicationAtURL:bundle toOpenContentType:type completionHandler:^(NSError *error) {
            if (error) dispatch_async(dispatch_get_main_queue(), ^{ [alert(@"无法设置文件关联", error.localizedDescription) runModal]; });
        }];
        return true;
    }
    return false;
}

@interface GIFileOpen : NSObject
@property NSMutableArray<NSURL *> *pending;
@property NSMutableArray<NSArray *> *services;
@end
@implementation GIFileOpen
- (void)service:(NSPasteboard *)pasteboard userData:(NSString *)action error:(NSString **)error {
    NSArray<NSURL *> *files = [pasteboard readObjectsForClasses:@[NSURL.class]
        options:@{NSPasteboardURLReadingFileURLsOnlyKey: @YES}];
    if (files.count) [self.services addObject:@[action, files]];
    else if (error) *error = @"没有可用的文件或文件夹。";
}
@end
static GIFileOpen *opener;

static void open_urls(__unused id delegate, __unused SEL command, __unused NSApplication *app, NSArray<NSURL *> *urls) {
    for (NSURL *file in urls) {
        if (file.isFileURL) [opener.pending addObject:file];
    }
}

static void attach_file_open(NSApplication *app) {
    Class delegate = object_getClass(app.delegate);
    if (delegate) {
        // Winit owns the application delegate. Add just the open-document callback.
        class_addMethod(delegate, @selector(application:openURLs:), (IMP)open_urls, "v@:@@");
    }
    app.servicesProvider = opener;
}

void gi_register_file_open(void) {
    opener = [GIFileOpen new];
    opener.pending = [NSMutableArray new];
    opener.services = [NSMutableArray new];
    attach_file_open(NSApp);
    [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationWillFinishLaunchingNotification
        object:nil queue:nil usingBlock:^(NSNotification *notification) {
            attach_file_open(notification.object);
        }];
}
void gi_take_open_files(void (*append)(void *, int, const char *), void *context) {
    @autoreleasepool {
        if (opener.pending.count) {
            for (NSURL *file in opener.pending) append(context, 0, file.fileSystemRepresentation);
            [opener.pending removeAllObjects];
        } else if (opener.services.count) {
            NSArray *request = opener.services.firstObject;
            [opener.services removeObjectAtIndex:0];
            for (NSURL *file in request[1]) append(context, [request[0] intValue], file.fileSystemRepresentation);
        }
    }
}

static NSBitmapImageRep *bitmap(const unsigned char *pixels, int width, int height) {
    NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
        pixelsWide:width pixelsHigh:height bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES
        isPlanar:NO colorSpaceName:NSCalibratedRGBColorSpace bitmapFormat:NSBitmapFormatAlphaNonpremultiplied
        bytesPerRow:(NSInteger)width * 4 bitsPerPixel:32];
    if (rep.bitmapData) memcpy(rep.bitmapData, pixels, (size_t)width * height * 4);
    return rep.bitmapData ? rep : nil;
}

int gi_print(const unsigned char *pixels, int width, int height, const char *title) {
    @autoreleasepool {
        NSBitmapImageRep *rep = bitmap(pixels, width, height);
        if (!rep) return -1;
        __block BOOL printed = NO;
        dispatch_sync(dispatch_get_main_queue(), ^{
            NSPrintInfo *info = [NSPrintInfo.sharedPrintInfo copy];
            NSSize page = NSMakeSize(info.paperSize.width - info.leftMargin - info.rightMargin,
                                   info.paperSize.height - info.topMargin - info.bottomMargin);
            NSImage *image = [[NSImage alloc] initWithSize:NSMakeSize(width, height)];
            [image addRepresentation:rep];
            NSImageView *view = [[NSImageView alloc] initWithFrame:(NSRect){NSZeroPoint, page}];
            view.image = image;
            view.imageScaling = NSImageScaleProportionallyUpOrDown;
            NSPrintOperation *operation = [NSPrintOperation printOperationWithView:view printInfo:info];
            operation.jobTitle = [NSString stringWithUTF8String:title] ?: @"GImage";
            printed = [operation runOperation];
        });
        return printed ? 1 : 0;
    }
}

bool gi_wallpaper(const unsigned char *pixels, int width, int height, const char *path) {
    @autoreleasepool {
        NSData *png = [bitmap(pixels, width, height) representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
        NSURL *file = url(path);
        if (![png writeToURL:file atomically:YES]) return false;
        __block BOOL success = NO;
        dispatch_sync(dispatch_get_main_queue(), ^{
            NSScreen *screen = NSScreen.mainScreen;
            success = screen && [NSWorkspace.sharedWorkspace setDesktopImageURL:file forScreen:screen options:@{} error:NULL];
        });
        return success;
    }
}

@interface GIDragSource : NSObject <NSDraggingSource>
@end
@implementation GIDragSource
- (NSDragOperation)draggingSession:(NSDraggingSession *)session sourceOperationMaskForDraggingContext:(NSDraggingContext)context {
    return context == NSDraggingContextOutsideApplication ? NSDragOperationCopy : NSDragOperationNone;
}
@end
bool gi_drag(void *native, const char *const *paths, size_t count) {
    NSView *view = (__bridge NSView *)native;
    if (!(NSEvent.pressedMouseButtons & 1)) return false;
    NSWindow *window = view.window;
    NSPoint location = [window mouseLocationOutsideOfEventStream];
    NSEvent *event = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDragged location:location
        modifierFlags:NSEvent.modifierFlags timestamp:NSProcessInfo.processInfo.systemUptime
        windowNumber:window.windowNumber context:nil eventNumber:0 clickCount:1 pressure:1];
    NSMutableArray<NSDraggingItem *> *items = [NSMutableArray new];
    for (size_t i = 0; i < count; ++i) {
        NSURL *file = url(paths[i]);
        NSDraggingItem *item = [[NSDraggingItem alloc] initWithPasteboardWriter:file];
        NSPoint point = [view convertPoint:location fromView:nil];
        [item setDraggingFrame:NSMakeRect(point.x - 20, point.y - 20, 40, 40)
            contents:[NSWorkspace.sharedWorkspace iconForFile:file.path]];
        [items addObject:item];
    }
    static GIDragSource *source;
    if (!source) source = [GIDragSource new];
    return [view beginDraggingSessionWithItems:items event:event source:source] != nil;
}

@interface GIVideoView : NSView
@property AVPlayer *player;
@end
@implementation GIVideoView
- (NSView *)hitTest:(NSPoint)point { return nil; }
- (CALayer *)makeBackingLayer {
    AVPlayerLayer *layer = [AVPlayerLayer playerLayerWithPlayer:self.player];
    layer.videoGravity = AVLayerVideoGravityResizeAspect;
    return layer;
}
@end

void *gi_video_open(void *native, const char *path) {
    NSView *parent = (__bridge NSView *)native;
    GIVideoView *view = [[GIVideoView alloc] initWithFrame:NSZeroRect];
    view.player = [AVPlayer playerWithURL:url(path)];
    view.wantsLayer = YES;
    view.hidden = YES;
    [parent addSubview:view];
    [view.player play];
    return (__bridge_retained void *)view;
}

void gi_video_close(void *handle) {
    GIVideoView *view = (__bridge_transfer GIVideoView *)handle;
    [view.player pause];
    [view removeFromSuperview];
}

int gi_video_update(void *handle, const float *rect, bool hidden, float *duration, float *time, bool *playing) {
    GIVideoView *view = (__bridge GIVideoView *)handle;
    AVPlayerItem *item = view.player.currentItem;
    if (item.status == AVPlayerItemStatusFailed || view.player.status == AVPlayerStatusFailed) return -1;
    if (item.status != AVPlayerItemStatusReadyToPlay) return 0;
    NSView *parent = view.superview;
    CGFloat y = parent.isFlipped ? rect[1] : NSHeight(parent.bounds) - rect[1] - rect[3];
    view.frame = NSMakeRect(rect[0], y, rect[2], rect[3]);
    view.hidden = hidden;
    double length = CMTimeGetSeconds(item.duration);
    double position = CMTimeGetSeconds(view.player.currentTime);
    *duration = isfinite(length) ? length : 0;
    *time = isfinite(position) ? position : 0;
    *playing = view.player.rate != 0;
    return 1;
}

void gi_video_toggle(void *handle) {
    GIVideoView *view = (__bridge GIVideoView *)handle;
    if (view.player.rate != 0) {
        [view.player pause];
    } else {
        CMTime duration = view.player.currentItem.duration;
        if (CMTIME_IS_NUMERIC(duration) && CMTimeCompare(view.player.currentTime, duration) >= 0) {
            [view.player seekToTime:kCMTimeZero completionHandler:^(BOOL finished) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    if (finished && view.superview) [view.player play];
                });
            }];
        } else {
            [view.player play];
        }
    }
}

void gi_video_seek(void *handle, float time) {
    GIVideoView *view = (__bridge GIVideoView *)handle;
    [view.player seekToTime:CMTimeMakeWithSeconds(time, 600)
        toleranceBefore:kCMTimeZero toleranceAfter:kCMTimeZero];
}

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
// These synchronous AVFoundation calls run on the existing probe/thumbnail workers.
void gi_video_metadata(const char *path, void (*receive)(void *, const char *, const char *, unsigned int, unsigned int, double), void *ctx) {
    @autoreleasepool {
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:url(path) options:nil];
        AVAssetTrack *track = [asset tracksWithMediaType:AVMediaTypeVideo].firstObject;
        if (!track) return;
        CGSize size = CGSizeApplyAffineTransform(track.naturalSize, track.preferredTransform);
        CMFormatDescriptionRef format = (__bridge CMFormatDescriptionRef)track.formatDescriptions.firstObject;
        FourCharCode code = format ? CMFormatDescriptionGetMediaSubType(format) : 0;
        NSString *encoding = code == kCMVideoCodecType_H264 ? @"H.264 / AVC" :
            code == kCMVideoCodecType_HEVC ? @"H.265 / HEVC" :
            code ? [NSString stringWithFormat:@"%c%c%c%c", (int)(code >> 24), (int)((code >> 16) & 255),
                (int)((code >> 8) & 255), (int)(code & 255)] : @"视频";
        AVAssetTrack *audio = [asset tracksWithMediaType:AVMediaTypeAudio].firstObject;
        CMFormatDescriptionRef audioFormat = (__bridge CMFormatDescriptionRef)audio.formatDescriptions.firstObject;
        const AudioStreamBasicDescription *audioInfo = audioFormat ? CMAudioFormatDescriptionGetStreamBasicDescription(audioFormat) : NULL;
        NSString *audioDetail = audioInfo ? [NSString stringWithFormat:@" · %@ · %.0f Hz · %u ch",
            audioInfo->mFormatID == kAudioFormatMPEG4AAC ? @"AAC" : @"音频",
            audioInfo->mSampleRate, (unsigned)audioInfo->mChannelsPerFrame] : @"";
        double duration = CMTimeGetSeconds(asset.duration);
        NSString *summary = [NSString stringWithFormat:@"%@ · %.0f × %.0f · %.2f fps%@",
            @(strrchr(path, '.') ? strrchr(path, '.') + 1 : "video").uppercaseString,
            fabs(size.width), fabs(size.height), track.nominalFrameRate, audioDetail];
        if (isfinite(duration)) summary = [summary stringByAppendingFormat:@" · %.2f s", duration];
        receive(ctx, encoding.UTF8String, summary.UTF8String,
            (unsigned int)round(fabs(size.width)), (unsigned int)round(fabs(size.height)), duration);
    }
}

void gi_video_thumbnail(const char *path, unsigned int edge,
    void (*receive)(void *, unsigned int, unsigned int, const unsigned char *), void *ctx) {
    @autoreleasepool {
        if (!edge) return;
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:url(path) options:nil];
        AVAssetImageGenerator *generator = [AVAssetImageGenerator assetImageGeneratorWithAsset:asset];
        generator.appliesPreferredTrackTransform = YES;
        generator.maximumSize = CGSizeMake(edge, edge);
        NSError *error = nil;
        CGImageRef image = [generator copyCGImageAtTime:kCMTimeZero actualTime:NULL error:&error];
        if (!image) {
            NSLog(@"GImage video thumbnail: %@", error);
            return;
        }
        size_t width = CGImageGetWidth(image), height = CGImageGetHeight(image);
        CGColorSpaceRef rgb = CGColorSpaceCreateDeviceRGB();
        CGContextRef context = CGBitmapContextCreate(NULL, width, height, 8, width * 4, rgb,
            kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
        if (context) {
            CGContextDrawImage(context, CGRectMake(0, 0, width, height), image);
            receive(ctx, (unsigned int)width, (unsigned int)height, CGBitmapContextGetData(context));
            CGContextRelease(context);
        }
        CGColorSpaceRelease(rgb);
        CGImageRelease(image);
    }
}
#pragma clang diagnostic pop

long gi_clipboard_change(void) {
    return NSPasteboard.generalPasteboard.changeCount;
}
