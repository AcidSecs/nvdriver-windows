//! Smallest CUDA workload through the stock user-mode driver (`nvcuda64.dll`, loaded at run time): init, context,
//! allocate, memset, synchronize, read back. Each step prints before it runs, so a hang names its step.
use core::ffi::{c_char, c_void};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryA(name: *const c_char) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    fn GetLastError() -> u32;
}

fn sym(dll: *mut c_void, name: &core::ffi::CStr) -> *mut c_void {
    let p = unsafe { GetProcAddress(dll, name.as_ptr()) };
    if p.is_null() {
        println!("missing export {}", name.to_string_lossy());
        std::process::exit(3);
    }
    p
}

macro_rules! cu {
    ($dll:expr, $name:literal, ($($t:ty),*), ($($a:expr),*)) => {{
        println!("-> {}", $name.to_string_lossy());
        let f: unsafe extern "system" fn($($t),*) -> i32 = unsafe { core::mem::transmute(sym($dll, $name)) };
        let r = unsafe { f($($a),*) };
        println!("   {} = {r}", $name.to_string_lossy());
        r
    }};
}

fn check(r: i32) {
    if r != 0 {
        println!("FAILED with CUresult {r}");
        std::process::exit(1);
    }
}

fn main() {
    const WORDS: usize = 1024 * 1024;
    const VALUE: u32 = 0x5aa5_1234;
    let dll = unsafe { LoadLibraryA(c"nvcuda64.dll".as_ptr()) };
    if dll.is_null() {
        println!("LoadLibrary nvcuda64.dll failed, error {}", unsafe { GetLastError() });
        std::process::exit(2);
    }
    check(cu!(dll, c"cuInit", (u32), (0)));
    let mut ver = 0i32;
    check(cu!(dll, c"cuDriverGetVersion", (*mut i32), (&mut ver)));
    let mut n = 0i32;
    check(cu!(dll, c"cuDeviceGetCount", (*mut i32), (&mut n)));
    let mut dev = 0i32;
    check(cu!(dll, c"cuDeviceGet", (*mut i32, i32), (&mut dev, 0)));
    let mut name = [0u8; 128];
    check(cu!(dll, c"cuDeviceGetName", (*mut u8, i32, i32), (name.as_mut_ptr(), 128, dev)));
    let end = name.iter().position(|&b| b == 0).unwrap_or(128);
    println!("cuda version {ver}, devices {n}, device 0 = {}", String::from_utf8_lossy(&name[..end]));
    let (mut major, mut minor) = (0i32, 0i32);
    check(cu!(dll, c"cuDeviceGetAttribute", (*mut i32, i32, i32), (&mut major, 75, dev)));
    check(cu!(dll, c"cuDeviceGetAttribute", (*mut i32, i32, i32), (&mut minor, 76, dev)));
    println!("compute capability {major}.{minor} (GA106 is 8.6)");
    let mut ctx: *mut c_void = core::ptr::null_mut();
    check(cu!(dll, c"cuCtxCreate_v2", (*mut *mut c_void, u32, i32), (&mut ctx, 0, dev)));
    let mut p = 0u64;
    check(cu!(dll, c"cuMemAlloc_v2", (*mut u64, usize), (&mut p, WORDS * 4)));
    println!("device pointer 0x{p:x}");
    check(cu!(dll, c"cuMemsetD32_v2", (u64, u32, usize), (p, VALUE, WORDS)));
    check(cu!(dll, c"cuCtxSynchronize", (), ()));
    let mut back = vec![0u32; WORDS];
    check(cu!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (back.as_mut_ptr().cast(), p, WORDS * 4)));
    let bad = back.iter().filter(|&&w| w != VALUE).count();
    println!("readback: {bad} wrong words of {WORDS}");
    check(cu!(dll, c"cuMemFree_v2", (u64), (p)));
    check(cu!(dll, c"cuCtxDestroy_v2", (*mut c_void), (ctx)));
    println!("{}", if bad == 0 { "PASS" } else { "FAIL" });
    std::process::exit(if bad == 0 { 0 } else { 4 });
}
