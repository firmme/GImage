#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <CoreServices/CoreServices.h>
#import <ImageIO/ImageIO.h>
#import <NetFS/NetFS.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#import <objc/runtime.h>
#include <netdb.h>
#include <stdbool.h>

static NSURL *url(const char *path) {
    return [NSURL fileURLWithFileSystemRepresentation:path isDirectory:NO relativeToURL:nil];
}

static NSSet<NSString *> *smb_host_addresses(NSString *host) {
    if ([host hasPrefix:@"["] && [host hasSuffix:@"]"]) {
        host = [host substringWithRange:NSMakeRange(1, host.length - 2)];
    }
    struct addrinfo hints = { .ai_family = AF_UNSPEC, .ai_socktype = SOCK_STREAM };
    struct addrinfo *addresses = NULL;
    if (getaddrinfo(host.UTF8String, NULL, &hints, &addresses) != 0) return [NSSet set];

    NSMutableSet<NSString *> *result = [NSMutableSet set];
    for (struct addrinfo *entry = addresses; entry; entry = entry->ai_next) {
        char address[NI_MAXHOST];
        if (getnameinfo(entry->ai_addr, entry->ai_addrlen, address, sizeof(address),
                        NULL, 0, NI_NUMERICHOST) == 0) {
            [result addObject:[NSString stringWithUTF8String:address]];
        }
    }
    freeaddrinfo(addresses);
    return result;
}

static NSString *mounted_smb_path(NSURL *share, NSString *name, bool resolve_aliases) {
    NSMutableArray<NSURL *> *aliases = [NSMutableArray array];
    NSMutableArray<NSString *> *aliasPaths = [NSMutableArray array];
    for (NSURL *volume in [NSFileManager.defaultManager mountedVolumeURLsIncludingResourceValuesForKeys:
        @[NSURLVolumeURLForRemountingKey] options:0]) {
        NSURL *remote = [volume resourceValuesForKeys:@[NSURLVolumeURLForRemountingKey]
            error:NULL][NSURLVolumeURLForRemountingKey];
        if (![remote isKindOfClass:NSURL.class] || ![remote.scheme.lowercaseString isEqualToString:@"smb"] ||
            !remote.host || (remote.port ?: @445).intValue != (share.port ?: @445).intValue ||
            remote.pathComponents.count < 2 ||
            [remote.pathComponents[1] caseInsensitiveCompare:name] != NSOrderedSame) continue;

        if ([remote.host caseInsensitiveCompare:share.host] == NSOrderedSame) return volume.path;
        [aliases addObject:remote];
        [aliasPaths addObject:volume.path];
    }

    if (!resolve_aliases || aliases.count == 0) return nil;
    NSSet<NSString *> *requested = smb_host_addresses(share.host);
    if (requested.count == 0) return nil;

    NSString *matched = nil;
    for (NSUInteger index = 0; index < aliases.count; ++index) {
        if (![requested intersectsSet:smb_host_addresses(aliases[index].host)]) continue;
        // Leave account selection to NetFS when several mounted sessions match an alias.
        if (matched) return nil;
        matched = aliasPaths[index];
    }
    return matched;
}

int gi_mount_smb(const char *address, bool allow_mount, void (*receive)(void *, const char *), void *context) {
    @autoreleasepool {
        NSString *text = [NSString stringWithUTF8String:address];
        NSMutableCharacterSet *allowed = [NSCharacterSet.URLFragmentAllowedCharacterSet mutableCopy];
        [allowed addCharactersInString:@"%[]"];
        NSURLComponents *components = [NSURLComponents componentsWithString:
            [text stringByAddingPercentEncodingWithAllowedCharacters:allowed]];
        if (![components.scheme.lowercaseString isEqualToString:@"smb"] ||
            components.host.length == 0 || components.user || components.password ||
            components.query || components.fragment) return -EINVAL;

        NSMutableArray<NSString *> *parts = [NSMutableArray array];
        for (NSString *encoded in [components.percentEncodedPath componentsSeparatedByString:@"/"]) {
            if (encoded.length == 0) continue;
            NSString *part = encoded.stringByRemovingPercentEncoding;
            if (!part || [part isEqualToString:@"."] || [part isEqualToString:@".."] ||
                !part.fileSystemRepresentation ||
                [part rangeOfCharacterFromSet:[NSCharacterSet characterSetWithCharactersInString:@"/\\"]].location != NSNotFound ||
                [part rangeOfCharacterFromSet:NSCharacterSet.controlCharacterSet].location != NSNotFound) return -EINVAL;
            [parts addObject:part];
        }
        if (parts.count == 0) return -EINVAL;
        components.path = [@"/" stringByAppendingString:parts.firstObject];
        NSURL *share = components.URL;
        if (!share) return -EINVAL;

        NSString *mounted = mounted_smb_path(share, parts.firstObject, allow_mount);
        if (!mounted) {
            if (!allow_mount) return ENOENT;
            CFArrayRef mountpoints = NULL;
            NSMutableDictionary *options = [@{(__bridge NSString *)kNAUIOptionKey:
                (__bridge NSString *)kNAUIOptionAllowUI} mutableCopy];
            int status = NetFSMountURLSync((__bridge CFURLRef)share, NULL, NULL, NULL,
                (__bridge CFMutableDictionaryRef)options, NULL, &mountpoints);
            NSArray<NSString *> *paths = CFBridgingRelease(mountpoints);
            if (status != 0 && status != EEXIST) return status;
            mounted = paths.firstObject ?: mounted_smb_path(share, parts.firstObject, true);
            if (!mounted) return status ?: ENOENT;
        }
        for (NSUInteger i = 1; i < parts.count; ++i) {
            mounted = [mounted stringByAppendingPathComponent:parts[i]];
        }
        const char *path = mounted.fileSystemRepresentation;
        if (!path) return -EINVAL;
        receive(context, path);
        return 0;
    }
}

bool gi_drop_point(void *native_view, float *x, float *y) {
    NSView *view = (__bridge NSView *)native_view;
    NSWindow *window = view.window;
    if (!window) return false;
    NSPoint point = [view convertPoint:window.mouseLocationOutsideOfEventStream fromView:nil];
    NSRect bounds = view.bounds;
    if (!NSPointInRect(point, bounds)) return false;
    *x = point.x - NSMinX(bounds);
    *y = view.isFlipped ? point.y - NSMinY(bounds) : NSMaxY(bounds) - point.y;
    return true;
}

int gi_library_volume(const char *path) {
    @autoreleasepool {
        NSDictionary *volume = [url(path) resourceValuesForKeys:@[
            NSURLVolumeIsLocalKey, NSURLVolumeIsInternalKey, NSURLVolumeIsRemovableKey
        ] error:NULL];
        if ([volume[NSURLVolumeIsLocalKey] isEqual:@NO]) return 1;
        if (!volume[NSURLVolumeIsLocalKey] || !volume[NSURLVolumeIsInternalKey]) return -1;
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
        info[NSURLLocalizedNameKey] ?: file.lastPathComponent ?: @"—",
        info[NSURLLocalizedTypeDescriptionKey] ?: @"—",
        file.path ?: @"—",
        info[NSURLFileSizeKey] ? [NSByteCountFormatter stringFromByteCount:[info[NSURLFileSizeKey] longLongValue] countStyle:NSByteCountFormatterCountStyleFile] : @"—",
        [info[NSURLCreationDateKey] descriptionWithLocale:NSLocale.currentLocale] ?: @"—",
        [info[NSURLContentModificationDateKey] descriptionWithLocale:NSLocale.currentLocale] ?: @"—"]
        : (error.localizedDescription ?: @"无法读取属性");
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
        NSArray<NSString *> *extensions = @[
            @"jpg", @"jpeg", @"png", @"webp", @"gif", @"bmp", @"tiff", @"tif", @"ico",
            @"heic", @"heif", @"avif", @"svg", @"psd", @"ai", @"dng", @"cr2", @"cr3",
            @"nef", @"arw", @"raf", @"orf", @"rw2", @"mp4", @"m4v", @"mov", @"webm", @"mkv"
        ];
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
    if (files.count) [self.services addObject:@[action ?: @"0", files]];
    else if (error) *error = @"没有可用的文件或文件夹。";
}
@end
static GIFileOpen *opener;

static void open_urls(__unused id delegate, __unused SEL command, __unused NSApplication *app, NSArray<NSURL *> *urls) {
    for (NSURL *file in urls) {
        if (file.isFileURL) [opener.pending addObject:file];
    }
}

static __weak NSWindow *browserWindow;
static unsigned navigationMask;
static NSEvent *lastLeftMouseEvent;

void gi_navigation(void *view, unsigned mask) {
    browserWindow = ((__bridge NSView *)view).window;
    navigationMask = mask;
}

static bool canNavigate(NSInteger tag) {
    return browserWindow && browserWindow.isKeyWindow && (navigationMask & (1u << (tag - 20)));
}

@interface GIMenuTarget : NSObject <NSMenuItemValidation>
@property NSMutableArray<NSNumber *> *pending;
- (void)menuAction:(NSMenuItem *)sender;
@end
@implementation GIMenuTarget
- (BOOL)validateMenuItem:(NSMenuItem *)item {
    return item.tag < 20 || item.tag > 22 || canNavigate(item.tag);
}
- (void)menuAction:(NSMenuItem *)sender {
    [self.pending addObject:@(sender.tag)];
}
@end
static GIMenuTarget *menu_target;

static NSMenuItem *add_menu_action(NSMenu *menu, NSString *title, NSInteger tag,
                                   NSString *key, NSEventModifierFlags mask) {
    NSMenuItem *item = [menu addItemWithTitle:title
                                       action:@selector(menuAction:)
                                keyEquivalent:key];
    item.target = menu_target;
    item.tag = tag;
    if (key.length > 0 && mask != 0) {
        item.keyEquivalentModifierMask = mask;
    }
    return item;
}

static void install_main_menu(NSApplication *app) {
    if (!app || !menu_target) return;
    NSMenu *bar = [[NSMenu alloc] initWithTitle:@""];

    // App menu
    NSMenuItem *appItem = [bar addItemWithTitle:@"GImage" action:nil keyEquivalent:@""];
    NSMenu *appMenu = [[NSMenu alloc] initWithTitle:@"GImage"];
    add_menu_action(appMenu, @"设置", 1, @",", NSEventModifierFlagCommand);
    add_menu_action(appMenu, @"检查更新", 16, @"", 0);
    [appMenu addItem:[NSMenuItem separatorItem]];
    NSMenuItem *hideItem = [appMenu addItemWithTitle:@"隐藏 GImage" action:@selector(hide:) keyEquivalent:@"h"];
    hideItem.target = app;
    NSMenuItem *hideOthers = [appMenu addItemWithTitle:@"隐藏其他" action:@selector(hideOtherApplications:) keyEquivalent:@"h"];
    hideOthers.target = app;
    hideOthers.keyEquivalentModifierMask = NSEventModifierFlagCommand | NSEventModifierFlagOption;
    NSMenuItem *showAll = [appMenu addItemWithTitle:@"全部显示" action:@selector(unhideAllApplications:) keyEquivalent:@""];
    showAll.target = app;
    [appMenu addItem:[NSMenuItem separatorItem]];
    add_menu_action(appMenu, @"退出 GImage", 2, @"q", NSEventModifierFlagCommand);
    appItem.submenu = appMenu;

    // File menu
    NSMenuItem *fileItem = [bar addItemWithTitle:@"文件" action:nil keyEquivalent:@""];
    NSMenu *fileMenu = [[NSMenu alloc] initWithTitle:@"文件"];
    add_menu_action(fileMenu, @"打开素材", 3, @"o", NSEventModifierFlagCommand);
    add_menu_action(fileMenu, @"打开目录", 4, @"o", NSEventModifierFlagCommand | NSEventModifierFlagShift);
    [fileMenu addItem:[NSMenuItem separatorItem]];
    add_menu_action(fileMenu, @"刷新", 5, @"r", NSEventModifierFlagCommand | NSEventModifierFlagShift);
    [fileMenu addItem:[NSMenuItem separatorItem]];
    [fileMenu addItemWithTitle:@"关闭窗口" action:@selector(performClose:) keyEquivalent:@"w"];
    fileItem.submenu = fileMenu;

    // Edit menu (leave keyEquivalent empty so Slint TextInput and grid shortcuts keep working natively)
    NSMenuItem *editItem = [bar addItemWithTitle:@"编辑" action:nil keyEquivalent:@""];
    NSMenu *editMenu = [[NSMenu alloc] initWithTitle:@"编辑"];
    add_menu_action(editMenu, @"撤销", 6, @"", 0);
    add_menu_action(editMenu, @"重做", 7, @"", 0);
    [editMenu addItem:[NSMenuItem separatorItem]];
    add_menu_action(editMenu, @"剪切", 8, @"", 0);
    add_menu_action(editMenu, @"复制", 9, @"", 0);
    add_menu_action(editMenu, @"粘贴", 10, @"", 0);
    add_menu_action(editMenu, @"全选", 11, @"", 0);
    editItem.submenu = editMenu;

    // View menu
    NSMenuItem *viewItem = [bar addItemWithTitle:@"显示" action:nil keyEquivalent:@""];
    NSMenu *viewMenu = [[NSMenu alloc] initWithTitle:@"显示"];
    add_menu_action(viewMenu, @"切换左侧边栏", 12, @"s", NSEventModifierFlagCommand | NSEventModifierFlagOption);
    add_menu_action(viewMenu, @"切换右侧信息栏", 13, @"i", NSEventModifierFlagCommand | NSEventModifierFlagOption);
    [viewMenu addItem:[NSMenuItem separatorItem]];
    add_menu_action(viewMenu, @"切换深色/浅色主题", 14, @"", 0);
    [viewMenu addItem:[NSMenuItem separatorItem]];
    add_menu_action(viewMenu, @"切换全屏", 15, @"f", NSEventModifierFlagCommand | NSEventModifierFlagControl);
    viewItem.submenu = viewMenu;

    NSMenuItem *go = [bar addItemWithTitle:@"前往" action:nil keyEquivalent:@""];
    NSMenu *navigation = [[NSMenu alloc] initWithTitle:@"前往"];
    add_menu_action(navigation, @"后退", 20, @"[", NSEventModifierFlagCommand);
    add_menu_action(navigation, @"前进", 21, @"]", NSEventModifierFlagCommand);
    add_menu_action(navigation, @"上一级", 22, @"\uF700", NSEventModifierFlagCommand);
    go.submenu = navigation;

    // Window menu
    NSMenuItem *winItem = [bar addItemWithTitle:@"窗口" action:nil keyEquivalent:@""];
    NSMenu *winMenu = [[NSMenu alloc] initWithTitle:@"窗口"];
    [winMenu addItemWithTitle:@"最小化" action:@selector(performMiniaturize:) keyEquivalent:@"m"];
    [winMenu addItemWithTitle:@"缩放" action:@selector(performZoom:) keyEquivalent:@""];
    [winMenu addItem:[NSMenuItem separatorItem]];
    NSMenuItem *frontItem = [winMenu addItemWithTitle:@"前置全部窗口" action:@selector(arrangeInFront:) keyEquivalent:@""];
    frontItem.target = app;
    winItem.submenu = winMenu;

    app.mainMenu = bar;
    app.windowsMenu = winMenu;
}

static void attach_file_open(NSApplication *app) {
    Class delegate = object_getClass(app.delegate);
    if (delegate) {
        // Winit owns the application delegate. Add just the open-document callback.
        class_addMethod(delegate, @selector(application:openURLs:), (IMP)open_urls, "v@:@@");
    }
    app.servicesProvider = opener;
    install_main_menu(app);
}

void gi_register_file_open(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
    opener = [GIFileOpen new];
    opener.pending = [NSMutableArray new];
    opener.services = [NSMutableArray new];
    menu_target = [GIMenuTarget new];
    menu_target.pending = [NSMutableArray new];
    attach_file_open(NSApp);
    [NSEvent addLocalMonitorForEventsMatchingMask:
        NSEventMaskLeftMouseDown | NSEventMaskLeftMouseDragged | NSEventMaskLeftMouseUp
        handler:^NSEvent *(NSEvent *event) {
            if (event.type == NSEventTypeLeftMouseUp) {
                lastLeftMouseEvent = nil;
            } else {
                lastLeftMouseEvent = event;
            }
            return event;
        }];
    // Winit merges touch and momentum phases. Inspect them separately so a
    // single flick cannot consume two history entries.
    __block CGFloat dx = 0, dy = 0;
    __block BOOL horizontal = NO, vertical = NO, fired = NO;
    __block NSTimeInterval last = 0;
    [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskScrollWheel | NSEventMaskSwipe
        handler:^NSEvent *(NSEvent *event) {
            if (!browserWindow || event.window != browserWindow || !browserWindow.isKeyWindow ||
                (event.modifierFlags & (NSEventModifierFlagShift | NSEventModifierFlagControl |
                    NSEventModifierFlagOption | NSEventModifierFlagCommand)) || NSEvent.pressedMouseButtons) {
                return event;
            }
            if (event.type == NSEventTypeSwipe) {
                if (fabs(event.deltaX) <= fabs(event.deltaY)) return event;
                NSInteger tag = event.deltaX > 0 ? 20 : 21;
                if (!canNavigate(tag)) return event;
                [menu_target.pending addObject:@(tag)];
                return nil;
            }
            if (!event.hasPreciseScrollingDeltas) return event;
            if (event.momentumPhase != NSEventPhaseNone) return horizontal ? nil : event;
            if (event.phase == NSEventPhaseBegan || event.phase == NSEventPhaseMayBegin ||
                event.timestamp - last > 0.25) {
                dx = dy = 0;
                horizontal = vertical = fired = NO;
            }
            last = event.timestamp;
            if (event.phase == NSEventPhaseEnded || event.phase == NSEventPhaseCancelled)
                return horizontal ? nil : event;
            if (vertical || (!horizontal && !(navigationMask & 3))) return event;
            dx += event.scrollingDeltaX;
            dy += fabs(event.scrollingDeltaY);
            if (!horizontal) {
                if (dy >= 6 && fabs(dx) < dy * 1.6) vertical = YES;
                if (fabs(dx) < 6 || fabs(dx) < dy * 1.6)
                    return fabs(dx) > dy ? nil : event;
                horizontal = YES;
            }
            if (!fired && fabs(dx) >= 64) {
                fired = YES;
                NSInteger tag = dx > 0 ? 20 : 21;
                if (canNavigate(tag)) [menu_target.pending addObject:@(tag)];
            }
            return nil;
        }];
    [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationWillFinishLaunchingNotification
        object:nil queue:nil usingBlock:^(NSNotification *notification) {
            attach_file_open(notification.object);
        }];
    [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationDidFinishLaunchingNotification
        object:nil queue:nil usingBlock:^(NSNotification *notification) {
            install_main_menu(notification.object);
        }];
    });
}
void gi_take_menu_actions(void (*append)(void *, int), void *context) {
    @autoreleasepool {
        if (!menu_target.pending.count) return;
        for (NSNumber *tag in menu_target.pending) {
            append(context, tag.intValue);
        }
        [menu_target.pending removeAllObjects];
    }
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
    if (!pixels || width <= 0 || height <= 0) return nil;
    size_t rowBytes = (size_t)width * 4;
    NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
        pixelsWide:width pixelsHigh:height bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES
        isPlanar:NO colorSpaceName:NSCalibratedRGBColorSpace bitmapFormat:NSBitmapFormatAlphaNonpremultiplied
        bytesPerRow:(NSInteger)rowBytes bitsPerPixel:32];
    if (!rep || !rep.bitmapData || rep.bytesPerRow < (NSInteger)rowBytes) return nil;
    if ((size_t)rep.bytesPerRow == rowBytes) {
        memcpy(rep.bitmapData, pixels, rowBytes * (size_t)height);
    } else {
        for (int row = 0; row < height; ++row) {
            memcpy(rep.bitmapData + (size_t)row * (size_t)rep.bytesPerRow,
                   pixels + (size_t)row * rowBytes, rowBytes);
        }
    }
    return rep;
}

static void run_on_main_sync(dispatch_block_t block) {
    if ([NSThread isMainThread]) block();
    else dispatch_sync(dispatch_get_main_queue(), block);
}

int gi_print(const unsigned char *pixels, int width, int height, const char *title) {
    @autoreleasepool {
        NSBitmapImageRep *rep = bitmap(pixels, width, height);
        if (!rep) return -1;
        __block BOOL printed = NO;
        run_on_main_sync(^{
            NSPrintInfo *info = [NSPrintInfo.sharedPrintInfo copy];
            NSSize page = NSMakeSize(info.paperSize.width - info.leftMargin - info.rightMargin,
                                   info.paperSize.height - info.topMargin - info.bottomMargin);
            NSImage *image = [[NSImage alloc] initWithSize:NSMakeSize(width, height)];
            [image addRepresentation:rep];
            NSImageView *view = [[NSImageView alloc] initWithFrame:(NSRect){NSZeroPoint, page}];
            view.image = image;
            view.imageScaling = NSImageScaleProportionallyUpOrDown;
            NSPrintOperation *operation = [NSPrintOperation printOperationWithView:view printInfo:info];
            operation.jobTitle = (title ? [NSString stringWithUTF8String:title] : nil) ?: @"GImage";
            printed = [operation runOperation];
        });
        return printed ? 1 : 0;
    }
}

bool gi_wallpaper(const unsigned char *pixels, int width, int height, const char *path) {
    @autoreleasepool {
        if (!path) return false;
        NSData *png = [bitmap(pixels, width, height) representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
        NSURL *file = url(path);
        if (!png || !file || ![png writeToURL:file atomically:YES]) return false;
        __block BOOL success = NO;
        run_on_main_sync(^{
            NSScreen *screen = NSScreen.mainScreen;
            success = screen && [NSWorkspace.sharedWorkspace setDesktopImageURL:file forScreen:screen options:@{} error:NULL];
        });
        return success;
    }
}

bool gi_left_mouse_pressed(void) {
    return (NSEvent.pressedMouseButtons & 1) != 0;
}

@interface GIDragSource : NSObject <NSDraggingSource>
@end
@implementation GIDragSource
- (NSDragOperation)draggingSession:(NSDraggingSession *)session sourceOperationMaskForDraggingContext:(NSDraggingContext)context {
    return context == NSDraggingContextOutsideApplication
        ? (NSDragOperationCopy | NSDragOperationLink | NSDragOperationGeneric)
        : NSDragOperationNone;
}
@end
bool gi_drag(void *native, const char *const *paths, size_t count) {
    @autoreleasepool {
        if (!native || !paths || count == 0) return false;
        NSView *view = (__bridge NSView *)native;
        if (!(NSEvent.pressedMouseButtons & 1)) return false;
        NSWindow *window = view.window;
        if (!window) return false;
        NSEvent *current = NSApp.currentEvent;
        NSEvent *event = nil;
        if (current && current.window == window &&
            (current.type == NSEventTypeLeftMouseDragged || current.type == NSEventTypeLeftMouseDown)) {
            event = current;
        } else if (lastLeftMouseEvent && lastLeftMouseEvent.window == window) {
            event = lastLeftMouseEvent;
        } else {
            NSPoint location = [window mouseLocationOutsideOfEventStream];
            event = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDragged location:location
                modifierFlags:NSEvent.modifierFlags timestamp:NSProcessInfo.processInfo.systemUptime
                windowNumber:window.windowNumber context:nil eventNumber:0 clickCount:1 pressure:1];
        }
        if (!event) return false;
        NSMutableArray<NSDraggingItem *> *items = [NSMutableArray new];
        NSPoint point = [view convertPoint:event.locationInWindow fromView:nil];
        NSFileManager *fm = NSFileManager.defaultManager;
        for (size_t i = 0; i < count; ++i) {
            if (!paths[i]) continue;
            NSString *nsPath = [fm stringWithFileSystemRepresentation:paths[i] length:strlen(paths[i])];
            BOOL isDir = NO;
            if (nsPath) [fm fileExistsAtPath:nsPath isDirectory:&isDir];
            NSURL *file = [NSURL fileURLWithFileSystemRepresentation:paths[i] isDirectory:isDir relativeToURL:nil];
            if (!file) continue;
            NSDraggingItem *item = [[NSDraggingItem alloc] initWithPasteboardWriter:file];
            if (!item) continue;
            NSImage *icon = [NSWorkspace.sharedWorkspace iconForFile:file.path];
            [item setDraggingFrame:NSMakeRect(point.x - 20, point.y - 20, 40, 40) contents:icon];
            [items addObject:item];
        }
        if (items.count == 0) return false;
        static GIDragSource *source;
        if (!source) source = [GIDragSource new];
        NSDraggingSession *session = [view beginDraggingSessionWithItems:items event:event source:source];
        if (session) {
            lastLeftMouseEvent = nil;
            return true;
        }
        return false;
    }
}

@interface GIVideoView : NSView
@property AVPlayer *player;
@property CAShapeLayer *playGlyph;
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
    // It must be drawn in the native video layer tree, above AVPlayerLayer's picture.
    CAShapeLayer *button = [CAShapeLayer layer];
    button.bounds = CGRectMake(0, 0, 56, 56);
    button.cornerRadius = 28;
    button.backgroundColor = [NSColor colorWithWhite:0.07 alpha:0.78].CGColor;
    button.fillColor = NSColor.whiteColor.CGColor;
    CGMutablePathRef triangle = CGPathCreateMutable();
    CGPathMoveToPoint(triangle, NULL, 23, 17);
    CGPathAddLineToPoint(triangle, NULL, 39, 28);
    CGPathAddLineToPoint(triangle, NULL, 23, 39);
    CGPathCloseSubpath(triangle);
    button.path = triangle;
    CGPathRelease(triangle);
    button.hidden = YES;
    view.playGlyph = button;
    [view.layer addSublayer:button];
    [parent addSubview:view];
    [view.player play];
    return (__bridge_retained void *)view;
}

void gi_video_close(void *handle) {
    GIVideoView *view = (__bridge_transfer GIVideoView *)handle;
    [view.player pause];
    [view removeFromSuperview];
}

int gi_video_update(void *handle, const float *rect, bool hidden, bool show_play, float *duration, float *time, bool *playing) {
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
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    view.playGlyph.position = CGPointMake(CGRectGetMidX(view.bounds), CGRectGetMidY(view.bounds));
    view.playGlyph.hidden = hidden || !show_play || *playing;
    [CATransaction commit];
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
        if (!path || !receive) return;
        NSURL *file = url(path);
        if (!file) return;
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:file options:nil];
        AVAssetTrack *track = [asset tracksWithMediaType:AVMediaTypeVideo].firstObject;
        if (!track) return;
        CGSize size = CGSizeApplyAffineTransform(track.naturalSize, track.preferredTransform);
        double w = fabs(size.width), h = fabs(size.height);
        unsigned int outW = (isfinite(w) && w > 0.0 && w <= (double)UINT_MAX) ? (unsigned int)round(w) : 0;
        unsigned int outH = (isfinite(h) && h > 0.0 && h <= (double)UINT_MAX) ? (unsigned int)round(h) : 0;
        CMFormatDescriptionRef format = (__bridge CMFormatDescriptionRef)track.formatDescriptions.firstObject;
        FourCharCode code = format ? CMFormatDescriptionGetMediaSubType(format) : 0;
        unsigned char bytes[4] = {
            (unsigned char)(code >> 24), (unsigned char)((code >> 16) & 255),
            (unsigned char)((code >> 8) & 255), (unsigned char)(code & 255)
        };
        bool printable = code != 0 &&
            bytes[0] >= 0x20 && bytes[0] <= 0x7E && bytes[1] >= 0x20 && bytes[1] <= 0x7E &&
            bytes[2] >= 0x20 && bytes[2] <= 0x7E && bytes[3] >= 0x20 && bytes[3] <= 0x7E;
        NSString *encoding = code == kCMVideoCodecType_H264 ? @"H.264 / AVC" :
            code == kCMVideoCodecType_HEVC ? @"H.265 / HEVC" :
            printable ? [[NSString alloc] initWithBytes:bytes length:4 encoding:NSASCIIStringEncoding] : @"视频";
        AVAssetTrack *audio = [asset tracksWithMediaType:AVMediaTypeAudio].firstObject;
        CMFormatDescriptionRef audioFormat = (__bridge CMFormatDescriptionRef)audio.formatDescriptions.firstObject;
        const AudioStreamBasicDescription *audioInfo = audioFormat ? CMAudioFormatDescriptionGetStreamBasicDescription(audioFormat) : NULL;
        NSString *audioDetail = audioInfo ? [NSString stringWithFormat:@" · %@ · %.0f Hz · %u ch",
            audioInfo->mFormatID == kAudioFormatMPEG4AAC ? @"AAC" : @"音频",
            audioInfo->mSampleRate, (unsigned)audioInfo->mChannelsPerFrame] : @"";
        double duration = CMTimeGetSeconds(asset.duration);
        NSString *ext = file.pathExtension.length > 0 ? file.pathExtension.uppercaseString : @"VIDEO";
        NSString *summary = [NSString stringWithFormat:@"%@ · %u × %u · %.2f fps%@",
            ext, outW, outH, track.nominalFrameRate, audioDetail];
        if (isfinite(duration)) summary = [summary stringByAppendingFormat:@" · %.2f s", duration];
        receive(ctx, encoding.UTF8String, summary.UTF8String, outW, outH, duration);
    }
}

void gi_video_thumbnail(const char *path, unsigned int edge,
    void (*receive)(void *, unsigned int, unsigned int, const unsigned char *), void *ctx) {
    @autoreleasepool {
        if (!path || !edge || !receive) return;
        NSURL *file = url(path);
        if (!file) return;
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:file options:nil];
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
        if (rgb && width > 0 && height > 0 && width <= UINT_MAX && height <= UINT_MAX) {
            CGContextRef context = CGBitmapContextCreate(NULL, width, height, 8, width * 4, rgb,
                kCGImageAlphaNoneSkipLast | kCGBitmapByteOrder32Big);
            if (context) {
                CGContextDrawImage(context, CGRectMake(0, 0, width, height), image);
                unsigned char *data = CGBitmapContextGetData(context);
                if (data) {
                    // Force alpha byte to 255 for straight RGBA consumers.
                    size_t pixels = width * height;
                    for (size_t i = 0; i < pixels; ++i) data[i * 4 + 3] = 255;
                    receive(ctx, (unsigned int)width, (unsigned int)height, data);
                }
                CGContextRelease(context);
            }
        }
        if (rgb) CGColorSpaceRelease(rgb);
        CGImageRelease(image);
    }
}
#pragma clang diagnostic pop

long gi_clipboard_change(void) {
    return NSPasteboard.generalPasteboard.changeCount;
}
