//! Smallest CUDA workload through the stock user-mode driver (`nvcuda64.dll`, loaded at run time): init, context,
//! allocate, memset, synchronize, read back, then a compute kernel (PTX, JIT-compiled by the driver) that writes
//! `i * 3 + 7` to every word, read back again. Each step prints before it runs, so a hang names its step.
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
    // Compute: a PTX kernel on the GR/compute engine (one thread per word, 256 a block).
    const PTX: &core::ffi::CStr = c".version 7.1
.target sm_86
.address_size 64
.visible .entry fill(.param .u64 p, .param .u32 n)
{
    .reg .b32 %r<7>;
    .reg .b64 %rd<4>;
    .reg .pred %q;
    ld.param.u64 %rd1, [p];
    ld.param.u32 %r1, [n];
    mov.u32 %r2, %ctaid.x;
    mov.u32 %r3, %ntid.x;
    mov.u32 %r4, %tid.x;
    mad.lo.s32 %r5, %r2, %r3, %r4;
    setp.ge.u32 %q, %r5, %r1;
    @%q bra DONE;
    cvta.to.global.u64 %rd2, %rd1;
    mul.wide.u32 %rd3, %r5, 4;
    add.s64 %rd2, %rd2, %rd3;
    mad.lo.s32 %r6, %r5, 3, 7;
    st.global.u32 [%rd2], %r6;
DONE:
    ret;
}
";
    let mut module: *mut c_void = core::ptr::null_mut();
    // CU_JIT_ERROR_LOG_BUFFER (5) and its size (6), CU_JIT_INFO_LOG_BUFFER (3) and its size (4).
    let mut elog = vec![0u8; 8192];
    let mut ilog = vec![0u8; 8192];
    let mut opts = [5u32, 6, 3, 4];
    let mut vals: [*mut c_void; 4] =
        [elog.as_mut_ptr().cast(), 8192usize as *mut c_void, ilog.as_mut_ptr().cast(), 8192usize as *mut c_void];
    let r = cu!(
        dll,
        c"cuModuleLoadDataEx",
        (*mut *mut c_void, *const c_void, u32, *mut u32, *mut *mut c_void),
        (&mut module, PTX.as_ptr().cast(), 4, opts.as_mut_ptr(), vals.as_mut_ptr())
    );
    for (n, l) in [("jit error log", &elog), ("jit info log", &ilog)] {
        let e = l.iter().position(|&b| b == 0).unwrap_or(l.len());
        if e > 0 {
            println!("{n}: {}", String::from_utf8_lossy(&l[..e]));
        }
    }
    check(r);
    let mut func: *mut c_void = core::ptr::null_mut();
    check(cu!(dll, c"cuModuleGetFunction", (*mut *mut c_void, *mut c_void, *const c_char), (&mut func, module, c"fill".as_ptr())));
    let mut arg_p = p;
    let mut arg_n = WORDS as u32;
    let mut params: [*mut c_void; 2] = [(&mut arg_p as *mut u64).cast(), (&mut arg_n as *mut u32).cast()];
    let blocks = (WORDS as u32).div_ceil(256);
    check(cu!(
        dll,
        c"cuLaunchKernel",
        (*mut c_void, u32, u32, u32, u32, u32, u32, u32, *mut c_void, *mut *mut c_void, *mut *mut c_void),
        (func, blocks, 1, 1, 256, 1, 1, 0, core::ptr::null_mut(), params.as_mut_ptr(), core::ptr::null_mut())
    ));
    check(cu!(dll, c"cuCtxSynchronize", (), ()));
    check(cu!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (back.as_mut_ptr().cast(), p, WORDS * 4)));
    let kbad = back.iter().enumerate().filter(|&(i, &w)| w != (i as u32).wrapping_mul(3).wrapping_add(7)).count();
    println!("kernel readback: {kbad} wrong words of {WORDS} (first words {:x} {:x} {:x})", back[0], back[1], back[WORDS - 1]);
    check(cu!(dll, c"cuModuleUnload", (*mut c_void), (module)));
    let bad = bad + kbad;
    check(cu!(dll, c"cuMemFree_v2", (u64), (p)));
    check(cu!(dll, c"cuCtxDestroy_v2", (*mut c_void), (ctx)));
    println!("{}", if bad == 0 { "PASS" } else { "FAIL" });
    std::process::exit(if bad == 0 { 0 } else { 4 });
}
