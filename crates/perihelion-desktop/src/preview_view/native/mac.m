// Own the native objects within each operation: no reader or web view is
// attached to the GPUI window and file contents are never sent to a provider.
#import <AppKit/AppKit.h>
#import <AVFoundation/AVFoundation.h>
#import <AVFAudio/AVFAudio.h>
#import <AVKit/AVKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ImageIO/ImageIO.h>
#import <PDFKit/PDFKit.h>
#import <math.h>

// Text is read with PDFKit, from the bytes in memory: nothing is shown in a
// view, so no action, script or link of the document can run.
static PDFDocument *perihelion_pdf_document(const unsigned char *bytes, size_t length,
                                            const char *password) {
    NSData *data = [NSData dataWithBytesNoCopy:(void *)bytes length:length freeWhenDone:NO];
    PDFDocument *doc = [[PDFDocument alloc] initWithData:data];
    if (doc.isLocked && password) {
        [doc unlockWithPassword:[NSString stringWithUTF8String:password] ?: @""];
    }
    return doc.isLocked ? nil : doc;
}

// The text of every page, each ended by a zero byte. Returns 3 past `limit` bytes.
int perihelion_pdf_text(const unsigned char *bytes, size_t length, const char *password,
                        size_t limit, void **output, size_t *outLength) {
    @autoreleasepool {
        @try {
            PDFDocument *doc = perihelion_pdf_document(bytes, length, password);
            if (!doc) return 1;
            NSMutableData *all = [NSMutableData data];
            for (NSUInteger i = 0; i < doc.pageCount; i++) {
                @autoreleasepool {
                    NSString *text = [[doc pageAtIndex:i] string] ?: @"";
                    // A zero byte would end the page early; a space keeps offsets.
                    text = [text stringByReplacingOccurrencesOfString:@"\0" withString:@" "];
                    [all appendData:[text dataUsingEncoding:NSUTF8StringEncoding
                                       allowLossyConversion:YES]];
                    [all appendBytes:"" length:1];
                    if (all.length > limit) return 3;
                }
            }
            void *out = malloc(MAX(all.length, 1));
            if (!out) return 1;
            memcpy(out, all.bytes, all.length);
            *output = out;
            *outLength = all.length;
            return 0;
        } @catch (NSException *exception) {
            return 1;
        }
    }
}

// Paints behind the text at `marks`, pairs of a start and a length in UTF-16
// units of the page's text, over the page already drawn in `ctx`.
static void perihelion_pdf_mark(CGContextRef ctx, PDFDocument *doc, size_t page,
                                const size_t *marks, size_t count) {
    PDFPage *found = [doc pageAtIndex:page - 1];
    const NSUInteger length = found.string.length;
    CGContextSaveGState(ctx);
    CGContextSetBlendMode(ctx, kCGBlendModeMultiply);
    // T3 Code's `--app-theme-search-match-background` for a light page.
    CGContextSetRGBFillColor(ctx, 1.0, 0.871, 0.545, 1);
    for (size_t i = 0; i < count; i++) {
        const NSRange range = NSMakeRange(marks[2 * i], marks[2 * i + 1]);
        if (NSMaxRange(range) > length) continue;
        for (PDFSelection *line in [found selectionForRange:range].selectionsByLine) {
            CGContextFillRect(ctx, [line boundsForPage:found]);
        }
    }
    CGContextRestoreGState(ctx);
}

// Rasterize exactly one page. A memory data provider means no document URL,
// PDFKit annotations, actions, document scripts, or external links to execute.
int perihelion_pdf_page(const unsigned char *bytes, size_t length, size_t page,
                   const char *password, const size_t *marks, size_t markCount,
                   size_t *count, void **output, size_t *outLength) {
    @autoreleasepool {
        NSData *data = [NSData dataWithBytesNoCopy:(void *)bytes length:length freeWhenDone:NO];
        CGDataProviderRef provider = CGDataProviderCreateWithCFData((__bridge CFDataRef)data);
        if (!provider) return 1;
        CGPDFDocumentRef doc = CGPDFDocumentCreateWithProvider(provider);
        CGDataProviderRelease(provider);
        if (!doc) return 1;
        int result = 1;
        CGContextRef ctx = NULL;
        CGImageRef image = NULL;
        CGImageDestinationRef dest = NULL;
        do {
            if (!CGPDFDocumentIsUnlocked(doc) &&
                !(password && CGPDFDocumentUnlockWithPassword(doc, password))) {
                result = 2;
                break;
            }
            *count = CGPDFDocumentGetNumberOfPages(doc);
            if (page == 0 || page > *count) break;
            CGPDFPageRef p = CGPDFDocumentGetPage(doc, page);
            if (!p) break;
            CGSize box = CGPDFPageGetBoxRect(p, kCGPDFCropBox).size;
            if (!isfinite(box.width) || !isfinite(box.height) || box.width <= 0 || box.height <= 0) break;
            const int angle = CGPDFPageGetRotationAngle(p);
            if (angle % 180 != 0) box = CGSizeMake(box.height, box.width);
            const double scale = fmin(2.0, 1536.0 / fmax(box.width, box.height));
            size_t w = (size_t)fmax(1, fmin(1536, ceil(box.width * scale)));
            size_t h = (size_t)fmax(1, fmin(1536, ceil(box.height * scale)));
            CGColorSpaceRef rgb = CGColorSpaceCreateDeviceRGB();
            ctx = CGBitmapContextCreate(NULL, w, h, 8, w * 4, rgb, (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
            CGColorSpaceRelease(rgb);
            if (!ctx) break;
            CGRect target = CGRectMake(0, 0, w, h);
            CGContextSetRGBFillColor(ctx, 1, 1, 1, 1);
            CGContextFillRect(ctx, target);
            CGContextConcatCTM(ctx, CGPDFPageGetDrawingTransform(p, kCGPDFCropBox, target, 0, true));
            CGContextDrawPDFPage(ctx, p);
            if (markCount) {
                @try {
                    PDFDocument *text = perihelion_pdf_document(bytes, length, password);
                    if (text) perihelion_pdf_mark(ctx, text, page, marks, markCount);
                } @catch (NSException *exception) {
                    // The page shows without its marks.
                }
            }
            image = CGBitmapContextCreateImage(ctx);
            if (!image) break;
            NSMutableData *png = [NSMutableData data];
            dest = CGImageDestinationCreateWithData((__bridge CFMutableDataRef)png, CFSTR("public.png"), 1, NULL);
            if (!dest) break;
            CGImageDestinationAddImage(dest, image, NULL);
            if (!CGImageDestinationFinalize(dest) || png.length == 0) break;
            void *out = malloc(png.length);
            if (!out) break;
            memcpy(out, png.bytes, png.length);
            *output = out;
            *outLength = png.length;
            result = 0;
        } while (0);
        if (dest) CFRelease(dest);
        if (image) CGImageRelease(image);
        if (ctx) CGContextRelease(ctx);
        CGPDFDocumentRelease(doc);
        return result;
    }
}
void perihelion_preview_free(void *ptr) { free(ptr); }

// A TIFF or HEIF picture as a JPEG, or a PNG when it has transparency, upright
// and no longer than `maxEdge` on a side. Its size is read before any pixels:
// 2 says it is past `maxPixels` of 8-bit colour with alpha (deeper ones count
// for more) or `maxSide`.
int perihelion_picture_convert(const unsigned char *bytes, size_t length, size_t maxPixels,
                               size_t maxSide, size_t maxEdge, void **output,
                               size_t *outputLength, size_t *width, size_t *height, int *jpeg) {
    @autoreleasepool {
        CGImageSourceRef source = CGImageSourceCreateWithData(
            (__bridge CFDataRef)[NSData dataWithBytes:bytes length:length], NULL);
        if (!source) return 1;
        // Only what the name promised: ImageIO reads many more kinds.
        NSString *type = (__bridge NSString *)CGImageSourceGetType(source);
        if (![@[ @"public.tiff", @"public.heic", @"public.heif" ] containsObject:type ?: @""]) {
            CFRelease(source);
            return 1;
        }
        size_t index = CGImageSourceGetPrimaryImageIndex(source);
        NSDictionary *properties =
            CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(source, index, NULL));
        size_t w = [properties[(id)kCGImagePropertyPixelWidth] unsignedLongValue];
        size_t h = [properties[(id)kCGImagePropertyPixelHeight] unsignedLongValue];
        if (!w || !h) {
            CFRelease(source);
            return 1;
        }
        // The memory of decoding goes with the bits: four channels unless it is gray.
        size_t depth = MAX([properties[(id)kCGImagePropertyDepth] unsignedLongValue], 8);
        BOOL gray = [properties[(id)kCGImagePropertyColorModel]
            isEqual:(id)kCGImagePropertyColorModelGray];
        size_t bits = depth * (gray ? 2 : 4);
        if (w > maxSide || h > maxSide || w > maxPixels / h || w * h > maxPixels * 32 / bits) {
            CFRelease(source);
            return 2;
        }
        CGImageRef image = CGImageSourceCreateThumbnailAtIndex(
            source, index, (__bridge CFDictionaryRef)@{
                (id)kCGImageSourceCreateThumbnailFromImageAlways : @YES,
                (id)kCGImageSourceCreateThumbnailWithTransform : @YES,
                (id)kCGImageSourceThumbnailMaxPixelSize : @(MIN(MAX(w, h), maxEdge)),
            });
        CFRelease(source);
        if (!image) return 1;
        BOOL opaque = ![properties[(id)kCGImagePropertyHasAlpha] boolValue];
        NSMutableData *encoded = [NSMutableData data];
        CGImageDestinationRef destination = CGImageDestinationCreateWithData(
            (__bridge CFMutableDataRef)encoded,
            opaque ? CFSTR("public.jpeg") : CFSTR("public.png"), 1, NULL);
        BOOL written = NO;
        if (destination) {
            CGImageDestinationAddImage(
                destination, image,
                (__bridge CFDictionaryRef)@{
                    (id)kCGImageDestinationLossyCompressionQuality : @0.92
                });
            written = CGImageDestinationFinalize(destination);
            CFRelease(destination);
        }
        *width = CGImageGetWidth(image);
        *height = CGImageGetHeight(image);
        CGImageRelease(image);
        void *copy = written ? malloc(encoded.length) : NULL;
        if (!copy) return 1;
        memcpy(copy, encoded.bytes, encoded.length);
        *output = copy;
        *outputLength = encoded.length;
        *jpeg = opaque;
        return 0;
    }
}

static void putBytes(NSMutableData *data, uint32_t value, int count) {
    for (int shift = (count - 1) * 8; shift >= 0; shift -= 8) {
        uint8_t byte = (uint8_t)(value >> shift);
        [data appendBytes:&byte length:1];
    }
}

static int byTag(const void *a, const void *b) {
    uint32_t x = *(const uint32_t *)a, y = *(const uint32_t *)b;
    return x < y ? -1 : x > y;
}

// The tables of a font CoreGraphics reads, WOFF and WOFF2 among them, as a plain
// TrueType or OpenType file of at most `cap` bytes, which the text system takes.
int perihelion_font_sfnt(const unsigned char *bytes, size_t length, size_t cap,
                         void **output, size_t *outputLength) {
    @autoreleasepool {
        CGDataProviderRef provider = CGDataProviderCreateWithCFData(
            (__bridge CFDataRef)[NSData dataWithBytes:bytes length:length]);
        CGFontRef font = provider ? CGFontCreateWithDataProvider(provider) : NULL;
        CGDataProviderRelease(provider);
        if (!font) return 1;
        CFArrayRef held = CGFontCopyTableTags(font);
        CFIndex count = held ? CFArrayGetCount(held) : 0;
        uint32_t tags[128];
        if (count < 1 || count > 128) {
            if (held) CFRelease(held);
            CGFontRelease(font);
            return 1;
        }
        for (CFIndex i = 0; i < count; i++)
            tags[i] = (uint32_t)(uintptr_t)CFArrayGetValueAtIndex(held, i);
        CFRelease(held);
        qsort(tags, (size_t)count, sizeof *tags, byTag);

        BOOL postScript = NO;
        NSMutableData *directory = [NSMutableData data], *body = [NSMutableData data];
        size_t start = 12 + 16 * (size_t)count;
        for (CFIndex i = 0; i < count; i++) {
            postScript |= tags[i] == 'CFF ' || tags[i] == 'CFF2';
            NSData *table = CFBridgingRelease(CGFontCopyTableForTag(font, tags[i]));
            if (!table || table.length > cap || body.length > cap - table.length) {
                CGFontRelease(font);
                return 1;
            }
            uint32_t sum = 0;
            const uint8_t *p = table.bytes;
            for (size_t at = 0; at < table.length; at++)
                sum += (uint32_t)p[at] << (24 - 8 * (at % 4));
            putBytes(directory, tags[i], 4);
            putBytes(directory, sum, 4);
            putBytes(directory, (uint32_t)(start + body.length), 4);
            putBytes(directory, (uint32_t)table.length, 4);
            [body appendData:table];
            [body increaseLengthBy:(4 - body.length % 4) % 4];
        }
        CGFontRelease(font);

        int selector = 0;
        while ((2 << selector) <= count) selector++;
        NSMutableData *sfnt = [NSMutableData data];
        putBytes(sfnt, postScript ? 'OTTO' : 0x00010000, 4);
        putBytes(sfnt, (uint32_t)count, 2);
        putBytes(sfnt, (uint32_t)16 << selector, 2);
        putBytes(sfnt, (uint32_t)selector, 2);
        putBytes(sfnt, (uint32_t)(16 * count - (16 << selector)), 2);
        [sfnt appendData:directory];
        [sfnt appendData:body];
        void *copy = malloc(sfnt.length);
        if (!copy) return 1;
        memcpy(copy, sfnt.bytes, sfnt.length);
        *output = copy;
        *outputLength = sfnt.length;
        return 0;
    }
}

static AVURLAsset *localAsset(const char *path) {
    NSString *p = [[NSFileManager defaultManager] stringWithFileSystemRepresentation:path length:strlen(path)];
    if (!p.isAbsolutePath) return nil;
    // Disallow playlists/references to other files, other origins and external
    // alias resolution; only bytes in the item the user opened may be used.
    NSURL *url = [NSURL fileURLWithPath:p isDirectory:NO];
    return [AVURLAsset URLAssetWithURL:url options:@{
        AVURLAssetReferenceRestrictionsKey: @(AVAssetReferenceRestrictionForbidAll),
        AVURLAssetShouldSupportAliasDataReferencesKey: @NO,
    }];
}

// Called only on the background loader. The legacy sync accessors also work
// on supported pre-macOS-13 systems; no main-thread synchronous I/O.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
int perihelion_media_probe(const char *path, int video, double *seconds) {
    @autoreleasepool {
        AVURLAsset *a = localAsset(path);
        if (!a || a.hasProtectedContent || !a.playable) return 0;
        NSArray<AVAssetTrack *> *tracks = [a tracksWithMediaType:video ? AVMediaTypeVideo : AVMediaTypeAudio];
        BOOL decodable = NO;
        for (AVAssetTrack *track in tracks) decodable |= track.decodable;
        if (!decodable) return 0;
        *seconds = CMTimeGetSeconds(a.duration);
        return 1;
    }
}
#pragma clang diagnostic pop

// Native player sheet, intentionally NOT the system's Open With handler.
// The parent is the NSView belonging to the Perihelion window (never keyWindow).
int perihelion_media_sheet(void *parentView, const char *path) {
    if (![NSThread isMainThread] || !parentView) return 0;
    NSWindow *parent = ((__bridge NSView *)parentView).window;
    AVURLAsset *asset = localAsset(path);
    if (!parent || parent.attachedSheet || !asset) return 0;
    AVPlayer *player = [AVPlayer playerWithPlayerItem:[AVPlayerItem playerItemWithAsset:asset]];
    player.allowsExternalPlayback = NO;
    AVPlayerView *view = [[AVPlayerView alloc] initWithFrame:NSMakeRect(0, 0, 580, 320)];
    view.player = player;
    view.controlsStyle = AVPlayerViewControlsStyleInline;
    view.showsSharingServiceButton = NO;
    view.showsFullScreenToggleButton = NO;
    if (@available(macOS 13.0, *)) view.allowsVideoFrameAnalysis = NO;
    NSAlert *sheet = [[NSAlert alloc] init];
    sheet.messageText = asset.URL.lastPathComponent;
    sheet.accessoryView = view;
    [sheet addButtonWithTitle:@"Done"];
    [sheet beginSheetModalForWindow:parent completionHandler:^(NSModalResponse _) {
        [player pause];
        [player replaceCurrentItemWithPlayerItem:nil];
        view.player = nil;
    }];
    [player play];
    return 1;
}

// The attachment-only route receives canonical PCM bytes, never a pathname.
// The retained player owns an immutable copy independent of the source file.
void *perihelion_wav_make(const unsigned char *bytes, size_t length) {
    @autoreleasepool {
        if (!bytes || length < 44 || length > 16 * 1024 * 1024) return NULL;
        NSData *data = [NSData dataWithBytes:bytes length:length];
        AVAudioPlayer *player = [[AVAudioPlayer alloc] initWithData:data error:NULL];
        if (!player || !isfinite(player.duration) || player.duration <= 0 || ![player prepareToPlay])
            return NULL;
        return (__bridge_retained void *)player;
    }
}

int perihelion_wav_play(void *ptr) {
    return [(__bridge AVAudioPlayer *)ptr play];
}

void perihelion_wav_pause(void *ptr) {
    [(__bridge AVAudioPlayer *)ptr pause];
}

void perihelion_wav_seek(void *ptr, double seconds) {
    AVAudioPlayer *player = (__bridge AVAudioPlayer *)ptr;
    if (isfinite(seconds)) player.currentTime = fmax(0, fmin(player.duration, seconds));
}

void perihelion_wav_state(void *ptr, double *position, double *duration, int *playing) {
    AVAudioPlayer *player = (__bridge AVAudioPlayer *)ptr;
    *position = player.currentTime;
    *duration = player.duration;
    *playing = player.playing;
}

void perihelion_wav_drop(void *ptr) {
    AVAudioPlayer *player = (__bridge_transfer AVAudioPlayer *)ptr;
    [player stop];
}
