#import <AppKit/AppKit.h>
#import <ServiceManagement/ServiceManagement.h>
#import <UserNotifications/UserNotifications.h>

typedef void (*MenuAction)(int);
static const CGFloat Width = 336;

@interface MenuCanvas : NSView
@end
@implementation MenuCanvas
- (BOOL)isFlipped { return YES; }
@end

static void label(NSView *parent, NSString *text, NSRect frame, CGFloat size,
                  BOOL bold, BOOL right, NSColor *color) {
    NSTextField *field = [NSTextField labelWithString:text ?: @""];
    field.frame = frame;
    field.font = [NSFont systemFontOfSize:size weight:bold ? NSFontWeightSemibold : NSFontWeightRegular];
    field.textColor = color;
    field.alignment = right ? NSTextAlignmentRight : NSTextAlignmentLeft;
    field.lineBreakMode = NSLineBreakByTruncatingTail;
    field.toolTip = text;
    [parent addSubview:field];
}

static void line(NSView *parent, CGFloat y) {
    NSBox *rule = [NSBox new];
    rule.boxType = NSBoxSeparator;
    rule.frame = NSMakeRect(16, y, Width - 32, 1);
    [parent addSubview:rule];
}

@interface AgentMenu : NSObject <UNUserNotificationCenterDelegate>
@property(nonatomic, strong) NSStatusItem *item;
@property(nonatomic, strong) NSPopover *panel;
@property(nonatomic, copy) NSDictionary *data;
@property(nonatomic, weak) NSScrollView *scroll;
@property(nonatomic) MenuAction action;
@end

@implementation AgentMenu
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
      willPresentNotification:(UNNotification *)notification
        withCompletionHandler:(void (^)(UNNotificationPresentationOptions))completion API_AVAILABLE(macos(10.14)) {
    if (@available(macOS 11.0, *)) {
        completion(UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionList);
    } else {
        completion(UNNotificationPresentationOptionNone);
    }
}

- (void)wake:(NSNotification *)note {
    self.action(5);
}

- (void)pressed:(NSButton *)sender {
    if (sender.tag != 3) [self.panel close];
    self.action((int)sender.tag);
}

- (NSButton *)button:(NSString *)title tag:(NSInteger)tag x:(CGFloat)x y:(CGFloat)y
               width:(CGFloat)width in:(NSView *)parent {
    NSButton *button = [NSButton buttonWithTitle:title target:self action:@selector(pressed:)];
    button.tag = tag;
    button.frame = NSMakeRect(x, y, width, 28);
    button.bordered = NO;
    button.font = [NSFont systemFontOfSize:12 weight:NSFontWeightMedium];
    [parent addSubview:button];
    return button;
}

- (void)render {
    MenuCanvas *body = [MenuCanvas new];
    NSColor *primary = NSColor.labelColor;
    NSColor *secondary = NSColor.secondaryLabelColor;
    CGFloat y = 0;
    for (NSDictionary *group in self.data[@"groups"]) {
        if (y > 0) line(body, y);
        y += 12;
        label(body, group[@"name"], NSMakeRect(16, y, 145, 20), 14, YES, NO, primary);
        label(body, group[@"note"], NSMakeRect(160, y + 1, 160, 18), 11, NO, YES, secondary);
        y += 25;
        for (NSDictionary *row in group[@"rows"]) {
            label(body, row[@"name"], NSMakeRect(16, y, row[@"reset"] ? 135 : 146, 18), 12, NO, NO, primary);
            label(body, row[@"reset"], NSMakeRect(151, y, 100, 18), 11, NO, YES, secondary);
            label(body, row[@"value"], row[@"reset"] ? NSMakeRect(251, y - 1, 69, 19) : NSMakeRect(164, y - 1, 156, 19), 13, YES, YES, primary);
            y += 20;
            NSNumber *pct = row[@"percent"];
            if ([pct isKindOfClass:NSNumber.class]) {
                NSView *track = [[NSView alloc] initWithFrame:NSMakeRect(16, y, Width - 32, 4)];
                track.wantsLayer = YES;
                track.layer.cornerRadius = 2;
                track.layer.backgroundColor = [NSColor.grayColor colorWithAlphaComponent:0.22].CGColor;
                CGFloat fraction = MAX(0, MIN(1, pct.doubleValue / 100));
                NSView *fill = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, track.frame.size.width * fraction, 4)];
                fill.wantsLayer = YES;
                fill.layer.cornerRadius = 2;
                NSColor *tint = [row[@"tone"] isEqual:@"danger"] ? NSColor.systemRedColor :
                    [row[@"tone"] isEqual:@"warn"] ? NSColor.systemOrangeColor : NSColor.systemGreenColor;
                fill.layer.backgroundColor = tint.CGColor;
                [track addSubview:fill];
                [body addSubview:track];
                y += 12;
            }
        }
        y += 5;
    }
    if (!y) {
        label(body, @"在设置中选择要显示的平台", NSMakeRect(16, 16, 300, 20), 13, NO, NO, secondary);
        y = 50;
    }
    body.frame = NSMakeRect(0, 0, Width, y);
    CGFloat cap = MIN(406, (self.item.button.window.screen ?: NSScreen.mainScreen).visibleFrame.size.height - 192);
    CGFloat height = MIN(y, MAX(96, cap));
    MenuCanvas *root = [[MenuCanvas alloc] initWithFrame:NSMakeRect(0, 0, Width, height + 152)];
    label(root, @"Agent Use", NSMakeRect(16, 14, 140, 22), 16, YES, NO, primary);
    BOOL busy = [self.data[@"busy"] boolValue];
    NSButton *refresh = [self button:busy ? @"刷新中…" : @"刷新" tag:3 x:211 y:10 width:62 in:root];
    refresh.enabled = !busy;
    [self button:@"设置" tag:2 x:275 y:10 width:52 in:root];
    line(root, 45);
    NSScrollView *scroll = [[NSScrollView alloc] initWithFrame:NSMakeRect(0, 46, Width, height)];
    scroll.drawsBackground = NO;
    scroll.hasVerticalScroller = YES;
    scroll.autohidesScrollers = YES;
    scroll.scrollerStyle = NSScrollerStyleOverlay;
    scroll.documentView = body;
    [root addSubview:scroll];
    y = height + 46;
    line(root, y);
    label(root, @"今日 Token", NSMakeRect(16, y + 10, 140, 17), 11, NO, NO, secondary);
    label(root, @"本月 Token", NSMakeRect(174, y + 10, 140, 17), 11, NO, NO, secondary);
    label(root, self.data[@"today"] ?: @"—", NSMakeRect(16, y + 27, 145, 24), 18, YES, NO, primary);
    label(root, self.data[@"month"] ?: @"—", NSMakeRect(174, y + 27, 145, 24), 18, YES, NO, primary);
    line(root, y + 59);
    [self button:@"打开主窗口" tag:0 x:8 y:y + 68 width:86 in:root];
    [self button:@"历史明细" tag:1 x:99 y:y + 68 width:73 in:root];
    [self button:@"退出 ⌘Q" tag:4 x:248 y:y + 68 width:80 in:root];
    CGFloat offset = self.scroll.contentView.bounds.origin.y;
    self.scroll = scroll;
    NSView *container = self.panel.contentViewController.view;
    container.subviews = @[root];
    self.panel.contentSize = root.frame.size;
    [body scrollPoint:NSMakePoint(0, MIN(offset, body.frame.size.height - height))];
}

- (void)toggle:(id)sender {
    if (self.panel.shown) {
        [self.panel close];
    } else {
        [self render];
        [self.panel showRelativeToRect:self.item.button.bounds ofView:self.item.button preferredEdge:NSRectEdgeMinY];
    }
}
@end

static AgentMenu *menu;

void au_install(MenuAction action) {
    menu = [AgentMenu new];
    menu.action = action;
    menu.item = [NSStatusBar.systemStatusBar statusItemWithLength:NSVariableStatusItemLength];
    NSStatusBarButton *button = menu.item.button;
    button.target = menu;
    button.action = @selector(toggle:);
    button.toolTip = @"Agent Use";
    if (@available(macOS 11.0, *)) {
        button.image = [NSImage imageWithSystemSymbolName:@"chart.bar.fill" accessibilityDescription:@"Agent Use"];
        button.imagePosition = NSImageLeading;
    }
    button.title = @" Agent Use";
    menu.panel = [NSPopover new];
    menu.panel.behavior = NSPopoverBehaviorTransient;
    menu.panel.contentViewController = [NSViewController new];
    menu.panel.contentViewController.view = [MenuCanvas new];
    [NSWorkspace.sharedWorkspace.notificationCenter addObserver:menu selector:@selector(wake:)
        name:NSWorkspaceDidWakeNotification object:nil];
}

void au_update(const char *payload) {
    NSData *data = [NSData dataWithBytes:payload length:strlen(payload)];
    NSDictionary *snapshot = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
    if (![snapshot isKindOfClass:NSDictionary.class]) return;
    menu.data = snapshot;
    NSString *title = snapshot[@"title"];
    NSStatusBarButton *button = menu.item.button;
    button.toolTip = title.length ? title : @"Agent Use";
    // Leave room for other menu extras and the camera housing on small displays.
    CGFloat limit = MIN(320, NSScreen.mainScreen.frame.size.width * 0.22);
    while ([title sizeWithAttributes:@{NSFontAttributeName: button.font ?: [NSFont menuBarFontOfSize:0]}].width > limit) {
        NSRange split = [title rangeOfString:@"  ·  " options:NSBackwardsSearch];
        if (split.location == NSNotFound) {
            title = @"Agent Use";
            break;
        }
        title = [[title substringToIndex:split.location] stringByAppendingString:@" …"];
    }
    button.title = title.length ? [@" " stringByAppendingString:title] : (button.image ? @"" : @"AU");
    if (menu.panel.shown) [menu render];
}

int au_login_item(int mode) {
    @autoreleasepool {
        if (@available(macOS 13.0, *)) {
            SMAppService *service = SMAppService.mainAppService;
            NSError *error = nil;
            if (mode == 1 && service.status != SMAppServiceStatusEnabled &&
                service.status != SMAppServiceStatusRequiresApproval &&
                ![service registerAndReturnError:&error]) return -2;
            if (mode == 0 && service.status != SMAppServiceStatusNotRegistered &&
                ![service unregisterAndReturnError:&error]) return -2;
            return (int)service.status;
        }
        return -1;
    }
}

// Called on a blocking worker. An empty body requests permission only on explicit opt-in.
int au_notification(const char *body) {
    @autoreleasepool {
        if (!NSBundle.mainBundle.bundleIdentifier) return -1;
        if (@available(macOS 10.14, *)) {
            UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
            center.delegate = menu;
            dispatch_semaphore_t done = dispatch_semaphore_create(0);
            __block int result = -1;
            if (!*body) {
                [center requestAuthorizationWithOptions:UNAuthorizationOptionAlert
                    completionHandler:^(BOOL granted, NSError *err) {
                        result = err ? -1 : (granted ? 1 : 0);
                        dispatch_semaphore_signal(done);
                    }];
            } else {
                UNMutableNotificationContent *content = [UNMutableNotificationContent new];
                content.title = @"Agent Use";
                content.body = [NSString stringWithUTF8String:body];
                UNNotificationRequest *request = [UNNotificationRequest
                    requestWithIdentifier:NSUUID.UUID.UUIDString content:content trigger:nil];
                [center addNotificationRequest:request withCompletionHandler:^(NSError *err) {
                    result = err ? -1 : 1;
                    dispatch_semaphore_signal(done);
                }];
            }
            if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 60 * NSEC_PER_SEC))) return -1;
            return result;
        }
        return -1;
    }
}
