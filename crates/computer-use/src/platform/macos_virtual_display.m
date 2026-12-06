// macOS CGVirtualDisplay shim compiled only on target_os = "macos".
// Wraps Apple's private CGVirtualDisplay KVC API inside @try/@catch so
// OS version differences degrade cleanly instead of crashing the host process.

#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>

@protocol DCVirtualDisplayMode <NSObject>
- (instancetype)initWithWidth:(NSUInteger)width
                       height:(NSUInteger)height
                  refreshRate:(double)refreshRate;
@end

@protocol DCVirtualDisplay <NSObject>
- (instancetype)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
@end

int dc_virtual_display_is_supported(void) {
    return NSClassFromString(@"CGVirtualDisplayDescriptor") != nil &&
           NSClassFromString(@"CGVirtualDisplay") != nil &&
           NSClassFromString(@"CGVirtualDisplaySettings") != nil &&
           NSClassFromString(@"CGVirtualDisplayMode") != nil;
}

uint32_t dc_virtual_display_create(
    const char *name,
    uint32_t width,
    uint32_t height,
    double refresh_rate,
    void **handle_out
) {
    if (handle_out == NULL || !dc_virtual_display_is_supported()) {
        return 0;
    }
    *handle_out = NULL;

    @try {
        @autoreleasepool {
            Class descriptorClass = NSClassFromString(@"CGVirtualDisplayDescriptor");
            Class displayClass = NSClassFromString(@"CGVirtualDisplay");
            Class settingsClass = NSClassFromString(@"CGVirtualDisplaySettings");
            Class modeClass = NSClassFromString(@"CGVirtualDisplayMode");

            NSObject *descriptor = [[descriptorClass alloc] init];
            [descriptor setValue:[NSString stringWithUTF8String:name ?: "DeepSeek Code Desktop"]
                          forKey:@"name"];
            [descriptor setValue:@(width) forKey:@"maxPixelsWide"];
            [descriptor setValue:@(height) forKey:@"maxPixelsHigh"];
            [descriptor setValue:[NSValue valueWithSize:NSMakeSize(width * 0.26, height * 0.26)]
                          forKey:@"sizeInMillimeters"];
            [descriptor setValue:@(0x0DCE) forKey:@"productID"];
            [descriptor setValue:@(0x0DCE) forKey:@"vendorID"];
            [descriptor setValue:@(1) forKey:@"serialNum"];
            [descriptor setValue:dispatch_get_main_queue() forKey:@"queue"];

            id<DCVirtualDisplay> display = [[displayClass alloc] initWithDescriptor:descriptor];
            if (display == nil) {
                return 0;
            }

            id<DCVirtualDisplayMode> mode =
                [[modeClass alloc] initWithWidth:width height:height refreshRate:refresh_rate];
            NSObject *settings = [[settingsClass alloc] init];
            [settings setValue:@(1) forKey:@"hiDPI"];
            [settings setValue:@[ mode ] forKey:@"modes"];
            if (![display applySettings:settings]) {
                return 0;
            }

            uint32_t displayID = [[(NSObject *)display valueForKey:@"displayID"] unsignedIntValue];
            if (displayID == 0) {
                return 0;
            }
            *handle_out = (void *)CFBridgingRetain(display);
            return displayID;
        }
    } @catch (NSException *exception) {
        (void)exception;
        return 0;
    }
}

void dc_virtual_display_destroy(void *handle) {
    if (handle == NULL) {
        return;
    }
    @try {
        @autoreleasepool {
            id display = CFBridgingRelease(handle);
            display = nil;
        }
    } @catch (NSException *exception) {
        (void)exception;
    }
}
