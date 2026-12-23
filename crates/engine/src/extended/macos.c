#include <CoreGraphics/CoreGraphics.h>
#include <ImageIO/ImageIO.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>


static CFURLRef file_url(const char *path) {
    return CFURLCreateFromFileSystemRepresentation(NULL, (const UInt8 *)path, strlen(path), false);
}

static uint32_t number(CFDictionaryRef values, CFStringRef key, uint32_t fallback) {
    CFNumberRef value = CFDictionaryGetValue(values, key);
    int64_t output;
    if (!value || CFGetTypeID(value) != CFNumberGetTypeID() ||
        !CFNumberGetValue(value, kCFNumberSInt64Type, &output) || output <= 0 || output > UINT32_MAX) {
        return fallback;
    }
    return (uint32_t)output;
}

static CGRect pdf_bounds(CGPDFPageRef page) {
    CGRect rect = CGPDFPageGetBoxRect(page, kCGPDFMediaBox);
    int rotation = CGPDFPageGetRotationAngle(page);
    if (rotation % 180) return CGRectMake(0, 0, rect.size.height, rect.size.width);
    return CGRectMake(0, 0, rect.size.width, rect.size.height);
}

bool gi_image_probe(const char *path, bool pdf, uint32_t *width, uint32_t *height, uint16_t *orientation, bool *alpha) {
    CFURLRef url = file_url(path);
    if (!url) return false;
    bool valid = false;
    if (pdf) {
        CGPDFDocumentRef document = CGPDFDocumentCreateWithURL(url);
        if (document) {
            CGPDFPageRef page = CGPDFDocumentGetPage(document, 1);
            if (page) {
                CGRect bounds = pdf_bounds(page);
                if (bounds.size.width > 0 && bounds.size.height > 0 &&
                    bounds.size.width <= UINT32_MAX && bounds.size.height <= UINT32_MAX) {
                    *width = (uint32_t)ceil(bounds.size.width);
                    *height = (uint32_t)ceil(bounds.size.height);
                    *orientation = 1;
                    *alpha = false;
                    valid = true;
                }
            }
            CGPDFDocumentRelease(document);
        }
    } else {
        CGImageSourceRef source = CGImageSourceCreateWithURL(url, NULL);
        if (source) {
            CFDictionaryRef properties = CGImageSourceCopyPropertiesAtIndex(source, 0, NULL);
            if (properties) {
                *width = number(properties, kCGImagePropertyPixelWidth, 0);
                *height = number(properties, kCGImagePropertyPixelHeight, 0);
                uint32_t orientation_value = number(properties, kCGImagePropertyOrientation, 1);
                *orientation = orientation_value <= 8 ? (uint16_t)orientation_value : 1;
                *alpha = CFDictionaryGetValue(properties, kCGImagePropertyHasAlpha) == kCFBooleanTrue;
                valid = *width && *height;
                CFRelease(properties);
            }
            CFRelease(source);
        }
    }
    CFRelease(url);
    return valid;
}

bool gi_image_decode(const char *path, bool pdf, uint32_t width, uint32_t height, bool reduced, uint8_t *pixels) {
    if (!path || !pixels || width == 0 || height == 0) return false;
    CFURLRef url = file_url(path);
    if (!url) return false;
    CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (!space) {
        CFRelease(url);
        return false;
    }
    CGContextRef context = CGBitmapContextCreate(pixels, width, height, 8, (size_t)width * 4, space,
        kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
    CGColorSpaceRelease(space);
    bool decoded = false;
    if (context) {
        CGRect rect = CGRectMake(0, 0, width, height);
        CGContextSetInterpolationQuality(context, kCGInterpolationHigh);
        if (pdf) {
            CGPDFDocumentRef document = CGPDFDocumentCreateWithURL(url);
            if (document) {
                CGPDFPageRef page = CGPDFDocumentGetPage(document, 1);
                if (page) {
                    CGContextSetRGBFillColor(context, 1.0, 1.0, 1.0, 1.0);
                    CGContextFillRect(context, rect);
                    CGContextConcatCTM(context, CGPDFPageGetDrawingTransform(page, kCGPDFMediaBox, rect, 0, true));
                    CGContextDrawPDFPage(context, page);
                    decoded = true;
                }
                CGPDFDocumentRelease(document);
            }
        } else {
            CGImageSourceRef source = CGImageSourceCreateWithURL(url, NULL);
            if (source) {
                CGImageRef image = NULL;
                if (reduced) {
                    int64_t edge = width > height ? width : height;
                    CFNumberRef limit = CFNumberCreate(NULL, kCFNumberSInt64Type, &edge);
                    if (limit) {
                        const void *keys[] = { kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceThumbnailMaxPixelSize };
                        const void *values[] = { kCFBooleanTrue, limit };
                        CFDictionaryRef options = CFDictionaryCreate(NULL, keys, values, 2,
                            &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
                        if (options) {
                            image = CGImageSourceCreateThumbnailAtIndex(source, 0, options);
                            CFRelease(options);
                        }
                        CFRelease(limit);
                    }
                } else {
                    image = CGImageSourceCreateImageAtIndex(source, 0, NULL);
                }
                if (image) {
                    CGContextDrawImage(context, rect, image);
                    CGImageRelease(image);
                    decoded = true;
                }
                CFRelease(source);
            }
        }
        CGContextRelease(context);
    }
    CFRelease(url);
    return decoded;
}

bool gi_image_supports(const char *type, bool camera_raw) {
    if (!type) return false;
    CFArrayRef types = CGImageSourceCopyTypeIdentifiers();
    if (!types) return false;
    CFStringRef identifier = CFStringCreateWithCString(NULL, type, kCFStringEncodingUTF8);
    if (!identifier) {
        CFRelease(types);
        return false;
    }
    CFIndex count = CFArrayGetCount(types);
    bool supported = CFArrayContainsValue(types, CFRangeMake(0, count), identifier);
    if (camera_raw && !supported) {
        // ImageIO advertises camera-specific type identifiers, such as com.canon.cr3-raw-image.
        for (CFIndex index = 0; index < count; ++index) {
            CFStringRef item = CFArrayGetValueAtIndex(types, index);
            if (item && CFStringHasSuffix(item, CFSTR("raw-image"))) { supported = true; break; }
        }
    }
    CFRelease(identifier);
    CFRelease(types);
    return supported;
}
