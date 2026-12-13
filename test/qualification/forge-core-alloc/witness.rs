#![no_std]
#![no_main]
#![feature(alloc_error_handler, addr_parse_ascii)]

extern crate alloc;

use alloc::borrow::Cow;
use alloc::string::String;
use core::alloc::{GlobalAlloc, Layout};
use core::ffi::CStr;
use core::net::Ipv4Addr;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[repr(align(4096))]
struct Aligned([u8; 4096]);

static mut ARENA: Aligned = Aligned([0; 4096]);
static CURSOR: AtomicUsize = AtomicUsize::new(0);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static FREES: AtomicUsize = AtomicUsize::new(0);

struct Arena;
#[global_allocator]
static ALLOCATOR: Arena = Arena;

// The freestanding fixture is single-threaded, never reuses freed ranges,
// and only passes arena memory through the ordinary Rust allocator ABI.
unsafe impl GlobalAlloc for Arena {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let base = CURSOR.load(Relaxed);
        let start = (base + layout.align() - 1) & !(layout.align() - 1);
        let Some(end) = start.checked_add(layout.size()) else { return ptr::null_mut() };
        if end > 4096 || layout.align() > 4096 {
            return ptr::null_mut();
        }
        CURSOR.store(end, Relaxed);
        ALLOCS.fetch_add(1, Relaxed);
        // SAFETY: start and end are bounded by the arena and monotonically
        // advance. The arena is suitably aligned and has static lifetime.
        unsafe { ptr::addr_of_mut!(ARENA.0).cast::<u8>().add(start) }
    }

    unsafe fn dealloc(&self, _p: *mut u8, _layout: Layout) {
        FREES.fetch_add(1, Relaxed);
    }
}

unsafe extern "C" {
    fn exit_with(status: i32) -> !;
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    unsafe { exit_with(70) }
}

#[alloc_error_handler]
fn oom(_: Layout) -> ! {
    unsafe { exit_with(71) }
}

/// Called once with the process argc and first argument, from _start.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn forge_core_alloc_witness(argc: usize, argument: *const i8) -> i32 {
    if argc != 2 || argument.is_null() {
        return 41;
    }
    // SAFETY: _start passes argv[1], which the kernel NUL-terminates.
    let bytes = unsafe { CStr::from_ptr(argument) }.to_bytes();
    let Ok(address) = Ipv4Addr::parse_ascii(bytes) else { return 42 };
    if address.octets() != [198, 51, 100, 17] {
        return 43;
    }

    let input = core::hint::black_box(b"native\xffpayload");
    let decoded = String::from_utf8_lossy(input);
    if !matches!(&decoded, Cow::Owned(_)) || decoded.as_bytes() != b"native\xef\xbf\xbdpayload" {
        return 44;
    }
    drop(decoded);
    if ALLOCS.load(Relaxed) == 0 || FREES.load(Relaxed) == 0 {
        return 45;
    }
    0
}
