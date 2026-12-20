//! The Dock (macOS): bringing the application forward, asking for attention, and the badge on
//! its icon.

use std::cell::Cell;
use std::ptr;

use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send, sel};

use super::CGSize;
use super::clipboard::ns_string;
use crate::window::Attention;

#[link(name = "AppKit", kind = "framework")]
// SAFETY: matches AppKit's symbol, a global NSString valid for the whole process.
unsafe extern "C" {
    static NSDeviceRGBColorSpace: &'static AnyObject;
}

/// `NSRequestUserAttentionType`.
const CRITICAL_REQUEST: usize = 0;
const INFORMATIONAL_REQUEST: usize = 10;

thread_local! {
    /// The pending attention request, to cancel it.
    static REQUEST: Cell<Option<isize>> = const { Cell::new(None) };
}

fn app() -> *mut AnyObject {
    // SAFETY: a class method returning the shared application, on the main thread.
    unsafe { msg_send![class!(NSApplication), sharedApplication] }
}

/// Makes the application active, so that its window can come to the front.
pub(crate) fn activate() {
    // SAFETY: public NSApplication methods on the main thread. `activate` replaces
    // `activateIgnoringOtherApps:` from macOS 14; earlier systems have only the latter.
    unsafe {
        let app = app();
        let current: Bool = msg_send![app, respondsToSelector: sel!(activate)];
        if current.as_bool() {
            let _: () = msg_send![app, activate];
        } else {
            let _: () = msg_send![app, activateIgnoringOtherApps: Bool::YES];
        }
    }
}

/// Bounces the Dock icon, or stops: a new request replaces the pending one.
pub(crate) fn request_attention(attention: Option<Attention>) {
    // SAFETY: public NSApplication methods on the main thread; the cancelled request is one this
    // application made, and AppKit ignores one already ended.
    unsafe {
        if let Some(request) = REQUEST.take() {
            let _: () = msg_send![app(), cancelUserAttentionRequest: request];
        }
        let Some(attention) = attention else {
            return;
        };
        let kind = match attention {
            Attention::Informational => INFORMATIONAL_REQUEST,
            Attention::Critical => CRITICAL_REQUEST,
        };
        let request: isize = msg_send![app(), requestUserAttention: kind];
        // Zero while the application is active: nothing to cancel.
        REQUEST.set((request != 0).then_some(request));
    }
}

/// Shows `text` on the Dock icon, or removes the badge.
pub(crate) fn set_badge(text: Option<&str>) {
    let label = text.and_then(ns_string);
    let label = label.as_deref().map_or(ptr::null(), ptr::from_ref);
    // SAFETY: public NSApplication and NSDockTile methods on the main thread; the label is nil or
    // a valid NSString, which the Dock tile copies.
    unsafe {
        let tile: *mut AnyObject = msg_send![app(), dockTile];
        let _: () = msg_send![tile, setBadgeLabel: label];
    }
}

/// Sets the Dock icon from straight-alpha RGBA pixels, unless the bundle already declares one.
pub(crate) fn set_icon(width: u32, height: u32, rgba: &[u8]) {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || rgba.len() < w.saturating_mul(h).saturating_mul(4) {
        return;
    }
    if bundle_has_icon() {
        return;
    }
    autoreleasepool(|_| {
        // SAFETY: public AppKit methods on the main thread; every pointer is null-checked and
        // pixels are written within the allocated `bytes_per_row * h` buffer.
        unsafe {
            let rep: Allocated<AnyObject> = msg_send![class!(NSBitmapImageRep), alloc];
            let rep: Option<Retained<AnyObject>> = msg_send![
                rep,
                initWithBitmapDataPlanes: ptr::null_mut::<*mut u8>(),
                pixelsWide: w as isize,
                pixelsHigh: h as isize,
                bitsPerSample: 8isize,
                samplesPerPixel: 4isize,
                hasAlpha: true,
                isPlanar: false,
                colorSpaceName: NSDeviceRGBColorSpace,
                bytesPerRow: 0isize,
                bitsPerPixel: 0isize
            ];
            let Some(rep) = rep else {
                return;
            };
            let data: *mut u8 = msg_send![&*rep, bitmapData];
            if data.is_null() {
                return;
            }
            let bytes_per_row: isize = msg_send![&*rep, bytesPerRow];
            for (y, row) in rgba.chunks_exact(w * 4).enumerate().take(h) {
                let out = data.offset(y as isize * bytes_per_row);
                for (x, px) in row.chunks_exact(4).enumerate() {
                    let a = u16::from(px[3]);
                    let r = ((u16::from(px[0]) * a + 127) / 255) as u8;
                    let g = ((u16::from(px[1]) * a + 127) / 255) as u8;
                    let b = ((u16::from(px[2]) * a + 127) / 255) as u8;
                    out.add(x * 4).copy_from_nonoverlapping([r, g, b, px[3]].as_ptr(), 4);
                }
            }
            let image: Allocated<AnyObject> = msg_send![class!(NSImage), alloc];
            let image: Option<Retained<AnyObject>> = msg_send![
                image,
                initWithSize: CGSize { w: f64::from(width), h: f64::from(height) }
            ];
            let Some(image) = image else {
                return;
            };
            let _: () = msg_send![&*image, addRepresentation: &*rep];
            let _: () = msg_send![app(), setApplicationIconImage: &*image];
        }
    });
}

fn bundle_has_icon() -> bool {
    let Some(key_file) = ns_string("CFBundleIconFile") else {
        return false;
    };
    let Some(key_name) = ns_string("CFBundleIconName") else {
        return false;
    };
    // SAFETY: public Foundation `NSBundle` methods on the main thread; every returned pointer is
    // checked for null before inspection.
    unsafe {
        let bundle: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
        if bundle.is_null() {
            return false;
        }
        let icon_file: *mut AnyObject = msg_send![bundle, objectForInfoDictionaryKey: &*key_file];
        if !icon_file.is_null() {
            return true;
        }
        let icon_name: *mut AnyObject = msg_send![bundle, objectForInfoDictionaryKey: &*key_name];
        !icon_name.is_null()
    }
}
