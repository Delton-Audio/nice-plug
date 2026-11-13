// DELTON FORK DELTA: au-view-static-1, the view factory class belongs to the .component
//! A class whose structure lives in THIS image's static memory, registered with
//! `objc_readClassPair`, so the Objective-C runtime counts it as this image's class.
//!
//! Why: AU hosts look the `CocoaUI` view factory up with `-[NSBundle classNamed:]` on the
//! `.component` bundle (Apple's sample host does, and so does FL Studio, which otherwise falls back
//! to its generic knobs). That only answers a class the bundle's image defines: it checks
//! `+[NSBundle bundleForClass:]`, which goes by `class_getImageName`, which goes by the address of the
//! class structure. A class made with `objc_allocateClassPair` lives on the heap, has no image, and
//! belongs to the host's main bundle, so `classNamed:` returns nil for it (found on Sam's Mac,
//! 2026-11-13, with a probe host: `NSClassFromString` found the class, `classNamed:` did not).
//! JUCE avoids it with a class the compiler emits; this crate has no Objective-C compiler, so it lays
//! the structure out by hand: `class_t` and `class_ro_t`, the layout every Apple compiler has emitted
//! for the 64-bit runtime. Only the structure has to be static. Methods and protocols are added
//! after registration with `class_addMethod` / `class_addProtocol`, as for any class.
//!
//! One class per image: the statics are not generic, so a second call (a second plugin type in one
//! binary, as in a test binary) gets `None` and the caller makes a runtime class.

use std::cell::UnsafeCell;
use std::ffi::{c_char, c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::runtime::AnyClass;

/// `class_ro_t`.
#[repr(C)]
struct ClassRo {
    flags: u32,
    instance_start: u32,
    instance_size: u32,
    reserved: u32,
    ivar_layout: *const u8,
    name: *const c_char,
    methods: *const c_void,
    protocols: *const c_void,
    ivars: *const c_void,
    weak_ivar_layout: *const u8,
    properties: *const c_void,
}

/// `class_t` (`objc_class`): isa, superclass, cache, vtable (unused), data.
#[repr(C)]
struct ClassT {
    isa: *const c_void,
    superclass: *const c_void,
    cache: *const c_void,
    vtable: *const c_void,
    data: *const ClassRo,
}

/// `objc_image_info`.
#[repr(C)]
struct ImageInfo {
    version: u32,
    flags: u32,
}

/// `RO_META`: the read-only data of a metaclass.
const RO_META: u32 = 1;

const EMPTY_RO: ClassRo = ClassRo {
    flags: 0,
    instance_start: 0,
    instance_size: 0,
    reserved: 0,
    ivar_layout: ptr::null(),
    name: ptr::null(),
    methods: ptr::null(),
    protocols: ptr::null(),
    ivars: ptr::null(),
    weak_ivar_layout: ptr::null(),
    properties: ptr::null(),
};

const EMPTY_CLASS: ClassT = ClassT {
    isa: ptr::null(),
    superclass: ptr::null(),
    cache: ptr::null(),
    vtable: ptr::null(),
    data: ptr::null(),
};

struct Pair {
    meta_ro: ClassRo,
    ro: ClassRo,
    meta: ClassT,
    class: ClassT,
}

/// Writable static memory (the runtime writes into a class it realizes), so `__DATA`.
struct Slot(UnsafeCell<Pair>);

// SAFETY: written once, before registration, by the one caller that won `TAKEN`; after that only the
// Objective-C runtime touches it, under its own lock.
unsafe impl Sync for Slot {}

static SLOT: Slot = Slot(UnsafeCell::new(Pair {
    meta_ro: EMPTY_RO,
    ro: EMPTY_RO,
    meta: EMPTY_CLASS,
    class: EMPTY_CLASS,
}));
static TAKEN: AtomicBool = AtomicBool::new(false);

#[link(name = "objc")]
unsafe extern "C" {
    static _objc_empty_cache: u8;
    fn objc_readClassPair(cls: *mut ClassT, info: *const ImageInfo) -> *const AnyClass;
    fn object_getClass(object: *const c_void) -> *const c_void;
    fn class_getInstanceSize(class: *const c_void) -> usize;
}

/// Registers a class named `name`, a subclass of `superclass` with no instance variables of its own,
/// whose structure lives in this image. `None` when this image's one static class is already taken
/// or the runtime refused (a class of that name exists). The class has no methods yet.
pub(crate) fn register(name: &CStr, superclass: &AnyClass) -> Option<&'static AnyClass> {
    if TAKEN.swap(true, Ordering::AcqRel) {
        return None;
    }
    // The name must outlive the class: leaked once per image.
    let name: &'static CStr = Box::leak(name.to_owned().into_boxed_c_str());
    let superclass = superclass as *const AnyClass as *const c_void;
    // SAFETY: `superclass` is a live, realized class; `object_getClass` of a class is its metaclass,
    // and of a metaclass the root metaclass. `SLOT` is written only here, once (`TAKEN`), and the
    // pointers stored in it point into `SLOT` itself, into libobjc, or at the leaked name, all of which
    // live as long as the image. `objc_readClassPair` takes a compiler-laid-out class pair whose
    // superclass is realized, which is what this is.
    unsafe {
        let super_meta = object_getClass(superclass);
        let root_meta = object_getClass(super_meta);
        let pair = &mut *SLOT.0.get();
        let meta_size = class_getInstanceSize(super_meta) as u32;
        let instance_size = class_getInstanceSize(superclass) as u32;
        pair.meta_ro = ClassRo {
            flags: RO_META,
            instance_start: meta_size,
            instance_size: meta_size,
            name: name.as_ptr(),
            ..EMPTY_RO
        };
        pair.ro = ClassRo {
            instance_start: instance_size,
            instance_size,
            name: name.as_ptr(),
            ..EMPTY_RO
        };
        let cache = ptr::addr_of!(_objc_empty_cache) as *const c_void;
        pair.meta = ClassT {
            isa: root_meta,
            superclass: super_meta,
            cache,
            vtable: ptr::null(),
            data: ptr::addr_of!(pair.meta_ro),
        };
        pair.class = ClassT {
            isa: ptr::addr_of!(pair.meta) as *const c_void,
            superclass,
            cache,
            vtable: ptr::null(),
            data: ptr::addr_of!(pair.ro),
        };
        let info = ImageInfo { version: 0, flags: 0 };
        let class = objc_readClassPair(ptr::addr_of_mut!(pair.class), &info);
        class.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn class_getImageName(class: *const c_void) -> *const c_char;
    }

    #[repr(C)]
    struct DlInfo {
        fname: *const c_char,
        fbase: *mut c_void,
        sname: *const c_char,
        saddr: *mut c_void,
    }

    unsafe extern "C" {
        fn dladdr(address: *const c_void, info: *mut DlInfo) -> i32;
    }

    /// The class belongs to this image (what `-[NSBundle classNamed:]` goes by), works as a class, and
    /// the image's one slot is not handed out twice.
    #[test]
    fn the_class_belongs_to_this_image_and_the_slot_is_used_once() {
        let superclass = AnyClass::get(c"NSObject").unwrap();
        let class = register(c"NiceImageClassTest_au_view_static_1", superclass).expect("registered");
        assert_eq!(class.name(), c"NiceImageClassTest_au_view_static_1");
        assert_eq!(class.superclass().map(AnyClass::name), Some(c"NSObject"));
        // SAFETY: plain runtime and dyld queries with live pointers.
        let (image, this_image) = unsafe {
            let image = CStr::from_ptr(class_getImageName(class as *const AnyClass as *const c_void));
            let mut info: DlInfo = std::mem::zeroed();
            assert_ne!(dladdr(register as *const c_void, &mut info), 0);
            (image.to_owned(), CStr::from_ptr(info.fname).to_owned())
        };
        assert_eq!(image, this_image, "the class is this image's");
        // An instance can be made and released.
        let object: objc2::rc::Retained<objc2::runtime::AnyObject> =
            unsafe { objc2::msg_send![class, new] };
        drop(object);
        assert!(register(c"NiceImageClassTest_second", superclass).is_none());
    }
}
