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

/// Like `cu!` without printing (for timed loops); exits on an error.
macro_rules! cq {
    ($dll:expr, $name:literal, ($($t:ty),*), ($($a:expr),*)) => {{
        let f: unsafe extern "system" fn($($t),*) -> i32 = unsafe { core::mem::transmute(sym($dll, $name)) };
        let r = unsafe { f($($a),*) };
        if r != 0 {
            println!("{} = {r}", $name.to_string_lossy());
            std::process::exit(1);
        }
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
    println!("compute capability {major}.{minor} (TU106 is 7.5, GA106 is 8.6)");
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
.target sm_75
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
.visible .entry clk(.param .u64 out, .param .u32 iters)
{
    .reg .b32 %i<3>;
    .reg .b64 %t<8>;
    .reg .f32 %f<3>;
    .reg .pred %q;
    ld.param.u64 %t1, [out];
    ld.param.u32 %i1, [iters];
    cvta.to.global.u64 %t1, %t1;
    mov.u64 %t2, %globaltimer;
    mov.u64 %t3, %clock64;
    mov.f32 %f1, 0f3F800000;
    mov.u32 %i2, 0;
LOOP:
    fma.rn.f32 %f1, %f1, 0f3F7FFFFF, 0f3A000000;
    add.u32 %i2, %i2, 1;
    setp.lt.u32 %q, %i2, %i1;
    @%q bra LOOP;
    mov.u64 %t4, %globaltimer;
    mov.u64 %t5, %clock64;
    sub.u64 %t6, %t4, %t2;
    sub.u64 %t7, %t5, %t3;
    st.global.u64 [%t1], %t6;
    st.global.u64 [%t1+8], %t7;
    st.global.f32 [%t1+16], %f1;
    ret;
}
.visible .entry spin(.param .u64 out, .param .u32 iters, .param .u32 rounds)
{
    .reg .b32 %i<5>;
    .reg .b64 %t<6>;
    .reg .f32 %f<3>;
    .reg .pred %q;
    ld.param.u64 %t1, [out];
    ld.param.u32 %i1, [iters];
    ld.param.u32 %i3, [rounds];
    cvta.to.global.u64 %t1, %t1;
    mov.u64 %t2, %globaltimer;
    mov.f32 %f1, 0f3F800000;
    mov.u32 %i4, 0;
OUTER:
    mov.u32 %i2, 0;
INNER:
    fma.rn.f32 %f1, %f1, 0f3F7FFFFF, 0f3A000000;
    add.u32 %i2, %i2, 1;
    setp.lt.u32 %q, %i2, %i1;
    @%q bra INNER;
    add.u32 %i4, %i4, 1;
    setp.lt.u32 %q, %i4, %i3;
    @%q bra OUTER;
    mov.u64 %t3, %globaltimer;
    sub.u64 %t4, %t3, %t2;
    st.global.u64 [%t1], %t4;
    st.global.f32 [%t1+8], %f1;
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
    if bad + kbad == 0 && std::env::args().any(|a| a == "bench") {
        // SM clock: one thread runs a dependent loop, %clock64 cycles over %globaltimer ns.
        let mut clk: *mut c_void = core::ptr::null_mut();
        check(cu!(dll, c"cuModuleGetFunction", (*mut *mut c_void, *mut c_void, *const c_char), (&mut clk, module, c"clk".as_ptr())));
        let (mut out_p, mut iters) = (p, 20_000_000u32);
        let mut cp: [*mut c_void; 2] = [(&mut out_p as *mut u64).cast(), (&mut iters as *mut u32).cast()];
        cq!(
            dll,
            c"cuLaunchKernel",
            (*mut c_void, u32, u32, u32, u32, u32, u32, u32, *mut c_void, *mut *mut c_void, *mut *mut c_void),
            (clk, 1, 1, 1, 1, 1, 1, 0, core::ptr::null_mut(), cp.as_mut_ptr(), core::ptr::null_mut())
        );
        cq!(dll, c"cuCtxSynchronize", (), ());
        let mut o = [0u64; 3];
        cq!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (o.as_mut_ptr().cast(), p, 24));
        println!("sm clock: {} cycles in {} ns = {:.0} MHz", o[1], o[0], o[1] as f64 * 1e3 / o[0].max(1) as f64);
        bench(dll, func, clk);
        // Warm now: the same measurement again.
        cq!(
            dll,
            c"cuLaunchKernel",
            (*mut c_void, u32, u32, u32, u32, u32, u32, u32, *mut c_void, *mut *mut c_void, *mut *mut c_void),
            (clk, 1, 1, 1, 1, 1, 1, 0, core::ptr::null_mut(), cp.as_mut_ptr(), core::ptr::null_mut())
        );
        cq!(dll, c"cuCtxSynchronize", (), ());
        cq!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (o.as_mut_ptr().cast(), p, 24));
        println!("sm clock warm: {} cycles in {} ns = {:.0} MHz", o[1], o[0], o[1] as f64 * 1e3 / o[0].max(1) as f64);
    }
    if bad + kbad == 0 {
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "long") {
            let secs = args.get(i + 1).and_then(|s| s.parse::<f64>().ok()).unwrap_or(30.0);
            long(dll, module, p, secs);
        }
    }
    let ebad = if bad + kbad == 0 && std::env::args().any(|a| a == "evict") { evict(dll) } else { 0 };
    let ebad = ebad + if bad + kbad == 0 && std::env::args().any(|a| a == "hold") { hold(dll, false) } else { 0 };
    let ebad = ebad + if bad + kbad == 0 && std::env::args().any(|a| a == "hog") { hold(dll, true) } else { 0 };
    let kbad = kbad + ebad;
    check(cu!(dll, c"cuModuleUnload", (*mut c_void), (module)));
    let bad = bad + kbad;
    check(cu!(dll, c"cuMemFree_v2", (u64), (p)));
    check(cu!(dll, c"cuCtxDestroy_v2", (*mut c_void), (ctx)));
    println!("{}", if bad == 0 { "PASS" } else { "FAIL" });
    std::process::exit(if bad == 0 { 0 } else { 4 });
}

/// Timed runs, GPU time from CUDA events (each figure the best of 5 runs): kernel launch latency, a VRAM-writing
/// kernel, memset, device-to-device copy, and host<->device copies from pageable and pinned host memory.
fn bench(dll: *mut c_void, func: *mut c_void, clk: *mut c_void) {
    const BYTES: usize = 16 << 20;
    const W: u32 = (BYTES / 4) as u32;
    let null = core::ptr::null_mut::<c_void>();
    // Largest single device allocation (halving from 8 GiB), and free/total as CUDA sees them.
    let (mut free, mut total) = (0usize, 0usize);
    cq!(dll, c"cuMemGetInfo_v2", (*mut usize, *mut usize), (&mut free, &mut total));
    let mut big = 8usize << 30;
    let alloc: unsafe extern "system" fn(*mut u64, usize) -> i32 = unsafe { core::mem::transmute(sym(dll, c"cuMemAlloc_v2")) };
    let free_fn: unsafe extern "system" fn(u64) -> i32 = unsafe { core::mem::transmute(sym(dll, c"cuMemFree_v2")) };
    while big >= 1 << 20 {
        let mut q = 0u64;
        let r = unsafe { alloc(&mut q, big) };
        if r == 0 {
            unsafe { free_fn(q) };
            break;
        }
        big /= 2;
    }
    println!("memory: free {} MiB, total {} MiB, largest allocation {} MiB", free >> 20, total >> 20, big >> 20);
    let (mut a, mut b) = (0u64, 0u64);
    cq!(dll, c"cuMemAlloc_v2", (*mut u64, usize), (&mut a, BYTES));
    cq!(dll, c"cuMemAlloc_v2", (*mut u64, usize), (&mut b, BYTES));
    let (mut e0, mut e1) = (null, null);
    cq!(dll, c"cuEventCreate", (*mut *mut c_void, u32), (&mut e0, 0));
    cq!(dll, c"cuEventCreate", (*mut *mut c_void, u32), (&mut e1, 0));
    let mut pageable = vec![0x11u8; BYTES];
    let mut pinned = null;
    cq!(dll, c"cuMemAllocHost_v2", (*mut *mut c_void, usize), (&mut pinned, BYTES));
    unsafe { core::ptr::write_bytes(pinned.cast::<u8>(), 0x22, BYTES) };
    let launch = |n: u32, words: u32, ptr: u64| {
        let (mut pp, mut nn) = (ptr, words);
        let mut params: [*mut c_void; 2] = [(&mut pp as *mut u64).cast(), (&mut nn as *mut u32).cast()];
        for _ in 0..n {
            cq!(
                dll,
                c"cuLaunchKernel",
                (*mut c_void, u32, u32, u32, u32, u32, u32, u32, *mut c_void, *mut *mut c_void, *mut *mut c_void),
                (func, words.div_ceil(256).max(1), 1, 1, 256, 1, 1, 0, core::ptr::null_mut(), params.as_mut_ptr(), core::ptr::null_mut())
            );
        }
    };
    // Warm-up before every sample: ~25 ms of the clock kernel, so each figure is taken at boost clocks.
    let mut scratch = 0u64;
    cq!(dll, c"cuMemAlloc_v2", (*mut u64, usize), (&mut scratch, 4096));
    let warm = || {
        let (mut o, mut it) = (scratch, 40_000_000u32);
        let mut cp: [*mut c_void; 2] = [(&mut o as *mut u64).cast(), (&mut it as *mut u32).cast()];
        cq!(
            dll,
            c"cuLaunchKernel",
            (*mut c_void, u32, u32, u32, u32, u32, u32, u32, *mut c_void, *mut *mut c_void, *mut *mut c_void),
            (clk, 1, 1, 1, 1, 1, 1, 0, core::ptr::null_mut(), cp.as_mut_ptr(), core::ptr::null_mut())
        );
        cq!(dll, c"cuCtxSynchronize", (), ());
    };
    // Best GPU time (ms) of 5 runs of `body`, each right after a warm-up.
    let timed = |body: &dyn Fn()| {
        let mut best = f32::MAX;
        for _ in 0..5 {
            warm();
            cq!(dll, c"cuEventRecord", (*mut c_void, *mut c_void), (e0, core::ptr::null_mut()));
            body();
            cq!(dll, c"cuEventRecord", (*mut c_void, *mut c_void), (e1, core::ptr::null_mut()));
            cq!(dll, c"cuEventSynchronize", (*mut c_void), (e1));
            let mut ms = 0f32;
            cq!(dll, c"cuEventElapsedTime", (*mut f32, *mut c_void, *mut c_void), (&mut ms, e0, e1));
            best = best.min(ms);
        }
        best
    };
    let gbs = |bytes: usize, ms: f32| bytes as f64 / (f64::from(ms) * 1e-3) / 1e9;
    println!("--- bench (best of 5, each after a warm-up, GPU time from events)");
    // Launch latency: 1000 launches of a kernel with nothing to do (n = 0), GPU time and CPU wall time.
    let t = std::time::Instant::now();
    let ms = timed(&|| launch(1000, 0, a));
    println!("launch: {:.2} us a kernel (GPU), {:.2} us a kernel (CPU wall, 5 x 1000 incl. sync)", ms, t.elapsed().as_secs_f64() * 1e6 / 5000.0);
    let ms = timed(&|| launch(1, W, a));
    println!("kernel write 16 MiB: {ms:.3} ms = {:.1} GB/s", gbs(BYTES, ms));
    let ms = timed(&|| cq!(dll, c"cuMemsetD32_v2", (u64, u32, usize), (a, 0x1234_5678, BYTES / 4)));
    println!("memsetD32 16 MiB: {ms:.3} ms = {:.1} GB/s", gbs(BYTES, ms));
    let ms = timed(&|| cq!(dll, c"cuMemcpyDtoD_v2", (u64, u64, usize), (b, a, BYTES)));
    println!("copy DtoD 16 MiB: {ms:.3} ms = {:.1} GB/s (read + write {:.1} GB/s)", gbs(BYTES, ms), gbs(2 * BYTES, ms));
    let pg = pageable.as_mut_ptr().cast::<c_void>();
    let ms = timed(&|| cq!(dll, c"cuMemcpyHtoD_v2", (u64, *const c_void, usize), (a, pg, BYTES)));
    println!("copy HtoD pageable 16 MiB: {ms:.3} ms = {:.2} GB/s", gbs(BYTES, ms));
    let ms = timed(&|| cq!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (pg, a, BYTES)));
    println!("copy DtoH pageable 16 MiB: {ms:.3} ms = {:.2} GB/s", gbs(BYTES, ms));
    let ms = timed(&|| cq!(dll, c"cuMemcpyHtoD_v2", (u64, *const c_void, usize), (a, pinned, BYTES)));
    println!("copy HtoD pinned 16 MiB: {ms:.3} ms = {:.2} GB/s", gbs(BYTES, ms));
    let ms = timed(&|| cq!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (pinned, a, BYTES)));
    println!("copy DtoH pinned 16 MiB: {ms:.3} ms = {:.2} GB/s", gbs(BYTES, ms));
    // Data check: memset on the device, one pinned copy back, every word compared.
    cq!(dll, c"cuMemsetD32_v2", (u64, u32, usize), (a, 0x1234_5678, BYTES / 4));
    cq!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (pinned, a, BYTES));
    let ok = unsafe { core::slice::from_raw_parts(pinned.cast::<u32>(), BYTES / 4) }.iter().all(|&w| w == 0x1234_5678);
    println!("bench data check: {}", if ok { "ok" } else { "WRONG" });
    cq!(dll, c"cuMemFreeHost", (*mut c_void), (pinned));
    cq!(dll, c"cuMemFree_v2", (u64), (scratch));
    cq!(dll, c"cuMemFree_v2", (u64), (a));
    cq!(dll, c"cuMemFree_v2", (u64), (b));
    drop(pageable);
}

/// More video memory than the GPU has: three 4.5 GiB buffers (13.5 GiB against ~11 GiB free), each memset to its
/// own value in two rounds, so Windows must move buffers out to system memory and back (paging TRANSFER/FILL).
/// Then 4 MiB slices at the start, 1/3, 2/3 and end of each buffer are read back and checked. Returns wrong words.
fn evict(dll: *mut c_void) -> usize {
    const N: usize = 3;
    const BYTES: usize = 4608 << 20;
    const SLICE: usize = 4 << 20;
    println!("--- evict: {N} x {} MiB", BYTES >> 20);
    let t = std::time::Instant::now();
    let mut bufs = [0u64; N];
    for (k, b) in bufs.iter_mut().enumerate() {
        let alloc: unsafe extern "system" fn(*mut u64, usize) -> i32 = unsafe { core::mem::transmute(sym(dll, c"cuMemAlloc_v2")) };
        let r = unsafe { alloc(b, BYTES) };
        println!("alloc {k}: {r} at 0x{:x}", *b);
        if r != 0 {
            return 1;
        }
    }
    for round in 0..2u32 {
        for (k, &b) in bufs.iter().enumerate() {
            let v = 0xa000_0000 | round << 8 | k as u32;
            check(cu!(dll, c"cuMemsetD32_v2", (u64, u32, usize), (b, v, BYTES / 4)));
            check(cu!(dll, c"cuCtxSynchronize", (), ()));
        }
    }
    let mut wrong = 0usize;
    let mut back = vec![0u32; SLICE / 4];
    for (k, &b) in bufs.iter().enumerate() {
        let want = 0xa000_0100 | k as u32;
        for off in [0, BYTES / 3 & !0xfff, 2 * BYTES / 3 & !0xfff, BYTES - SLICE] {
            check(cu!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (back.as_mut_ptr().cast(), b + off as u64, SLICE)));
            let w = back.iter().filter(|&&x| x != want).count();
            println!("buffer {k} @ {} MiB: {w} wrong (first {:x})", off >> 20, back[0]);
            wrong += w;
        }
    }
    for &b in &bufs {
        cq!(dll, c"cuMemFree_v2", (u64), (b));
    }
    println!("evict: {wrong} wrong words, {:.1} s", t.elapsed().as_secs_f64());
    wrong
}

/// Two-process eviction test. `hold`: two 3.5 GiB buffers memset to their own values, prints `ready`, waits for
/// `C:\nvd\go` (up to 180 s; meanwhile a `hog` process takes 7 GiB, so Windows must page these out to system
/// memory), then checks 4 MiB slices of each (paged back in). `hog`: the same allocations and memsets, 3 s, free.
fn hold(dll: *mut c_void, hog: bool) -> usize {
    const BYTES: usize = 3584 << 20;
    const SLICE: usize = 4 << 20;
    let tag = if hog { 0xb000_0000u32 } else { 0xa000_0000 };
    let mut bufs = [0u64; 2];
    for (k, b) in bufs.iter_mut().enumerate() {
        let alloc: unsafe extern "system" fn(*mut u64, usize) -> i32 = unsafe { core::mem::transmute(sym(dll, c"cuMemAlloc_v2")) };
        let r = unsafe { alloc(b, BYTES) };
        println!("{} alloc {k}: {r}", if hog { "hog" } else { "hold" });
        if r != 0 {
            return 1;
        }
        check(cu!(dll, c"cuMemsetD32_v2", (u64, u32, usize), (*b, tag | k as u32, BYTES / 4)));
    }
    check(cu!(dll, c"cuCtxSynchronize", (), ()));
    if hog {
        std::thread::sleep(std::time::Duration::from_secs(3));
        for &b in &bufs {
            cq!(dll, c"cuMemFree_v2", (u64), (b));
        }
        println!("hog done");
        return 0;
    }
    println!("ready");
    let t = std::time::Instant::now();
    while !std::path::Path::new("C:\\nvd\\go").exists() && t.elapsed().as_secs() < 180 {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let mut wrong = 0usize;
    let mut back = vec![0u32; SLICE / 4];
    for (k, &b) in bufs.iter().enumerate() {
        for off in [0, BYTES / 3 & !0xfff, 2 * BYTES / 3 & !0xfff, BYTES - SLICE] {
            check(cu!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (back.as_mut_ptr().cast(), b + off as u64, SLICE)));
            let w = back.iter().filter(|&&x| x != (tag | k as u32)).count();
            println!("hold buffer {k} @ {} MiB: {w} wrong (first {:x})", off >> 20, back[0]);
            wrong += w;
        }
    }
    for &b in &bufs {
        cq!(dll, c"cuMemFree_v2", (u64), (b));
    }
    println!("hold: {wrong} wrong words");
    wrong
}

/// `long <seconds>`: one compute kernel of about that many seconds, so that a test can see whether the driver leaves long work
/// alone, or can kill this process in the middle of it. One thread runs `rounds` x 1,000,000 turns of the dependent loop of the
/// `clk` kernel. The number of rounds comes from a 200 M turn calibration with `clk` right before. Prints `long: launched` once
/// cuLaunchKernel has returned, then waits in cuCtxSynchronize.
fn long(dll: *mut c_void, module: *mut c_void, p: u64, secs: f64) {
    let (mut clk, mut spin): (*mut c_void, *mut c_void) = (core::ptr::null_mut(), core::ptr::null_mut());
    check(cu!(dll, c"cuModuleGetFunction", (*mut *mut c_void, *mut c_void, *const c_char), (&mut clk, module, c"clk".as_ptr())));
    check(cu!(dll, c"cuModuleGetFunction", (*mut *mut c_void, *mut c_void, *const c_char), (&mut spin, module, c"spin".as_ptr())));
    let mut o = [0u64; 3];
    let mut ns_turn = 0f64;
    // Twice: the first run may be at idle clocks.
    for _ in 0..2 {
        let (mut out_p, mut iters) = (p, 200_000_000u32);
        let mut cp: [*mut c_void; 2] = [(&mut out_p as *mut u64).cast(), (&mut iters as *mut u32).cast()];
        cq!(
            dll,
            c"cuLaunchKernel",
            (*mut c_void, u32, u32, u32, u32, u32, u32, u32, *mut c_void, *mut *mut c_void, *mut *mut c_void),
            (clk, 1, 1, 1, 1, 1, 1, 0, core::ptr::null_mut(), cp.as_mut_ptr(), core::ptr::null_mut())
        );
        cq!(dll, c"cuCtxSynchronize", (), ());
        cq!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (o.as_mut_ptr().cast(), p, 24));
        ns_turn = o[0] as f64 / 200e6;
        println!("long: calibration {} ns for 200 M turns = {:.3} ns a turn, {:.0} MHz", o[0], ns_turn, o[1] as f64 * 1e3 / o[0].max(1) as f64);
    }
    let rounds = ((secs * 1e9 / (ns_turn.max(0.01) * 1e6)).round() as u64).clamp(1, u64::from(u32::MAX)) as u32;
    let (mut out_p, mut iters, mut rd) = (p, 1_000_000u32, rounds);
    let mut sp: [*mut c_void; 3] = [(&mut out_p as *mut u64).cast(), (&mut iters as *mut u32).cast(), (&mut rd as *mut u32).cast()];
    println!("long: launching one kernel of about {secs} s ({rounds} rounds of 1 M turns), pid {}", std::process::id());
    let t = std::time::Instant::now();
    cq!(
        dll,
        c"cuLaunchKernel",
        (*mut c_void, u32, u32, u32, u32, u32, u32, u32, *mut c_void, *mut *mut c_void, *mut *mut c_void),
        (spin, 1, 1, 1, 1, 1, 1, 0, core::ptr::null_mut(), sp.as_mut_ptr(), core::ptr::null_mut())
    );
    println!("long: launched after {:.3} s", t.elapsed().as_secs_f64());
    cq!(dll, c"cuCtxSynchronize", (), ());
    let wall = t.elapsed().as_secs_f64();
    cq!(dll, c"cuMemcpyDtoH_v2", (*mut c_void, u64, usize), (o.as_mut_ptr().cast(), p, 16));
    println!("long: kernel done, wall {wall:.2} s, GPU timer {:.2} s", o[0] as f64 / 1e9);
}
