//! Creates a WDDM device and a GPU-virtual context on each node of every adapter through `gdi32.dll`
//! (`D3DKMTEnumAdapters2`, `D3DKMTCreateDevice`, `D3DKMTCreateContextVirtual`), then frees them.
//! Node 0 is the graphics/compute engine, so this makes the driver build a GR channel without a user-mode driver.
use core::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AdapterInfo {
    h_adapter: u32,
    luid_low: u32,
    luid_high: i32,
    num_of_sources: u32,
    present_move_regions_preferred: u32,
}
#[repr(C)]
struct EnumAdapters2 {
    num_adapters: u32,
    p_adapters: *mut AdapterInfo,
}
#[repr(C)]
struct CreateDevice {
    h_adapter: u64, // union { D3DKMT_HANDLE hAdapter; VOID* pAdapter }
    flags: u32,
    h_device: u32,
    p_command_buffer: *mut c_void,
    command_buffer_size: u32,
    p_allocation_list: *mut c_void,
    allocation_list_size: u32,
    p_patch_location_list: *mut c_void,
    patch_location_list_size: u32,
}
#[repr(C)]
struct CreateContextVirtual {
    h_device: u32,
    node_ordinal: u32,
    engine_affinity: u32,
    flags: u32,
    p_private_driver_data: *mut c_void,
    private_driver_data_size: u32,
    client_hint: u32,
    h_context: u32,
}
#[repr(C)]
struct DestroyContext {
    h_context: u32,
}
#[repr(C)]
struct DestroyDevice {
    h_device: u32,
}
#[repr(C)]
struct CloseAdapter {
    h_adapter: u32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn D3DKMTEnumAdapters2(p: *mut EnumAdapters2) -> i32;
    fn D3DKMTCreateDevice(p: *mut CreateDevice) -> i32;
    fn D3DKMTCreateContextVirtual(p: *mut CreateContextVirtual) -> i32;
    fn D3DKMTDestroyContext(p: *const DestroyContext) -> i32;
    fn D3DKMTDestroyDevice(p: *const DestroyDevice) -> i32;
    fn D3DKMTCloseAdapter(p: *const CloseAdapter) -> i32;
}

fn main() {
    let nodes: Vec<u32> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
    let nodes = if nodes.is_empty() { vec![0, 1, 2] } else { nodes };
    let mut list = [AdapterInfo::default(); 16];
    let mut e = EnumAdapters2 { num_adapters: 16, p_adapters: list.as_mut_ptr() };
    let st = unsafe { D3DKMTEnumAdapters2(&mut e) };
    println!("EnumAdapters2 nt=0x{:08x} count={}", st as u32, e.num_adapters);
    for a in &list[..(e.num_adapters as usize).min(16)] {
        println!("adapter h=0x{:08x} luid={:08x}:{:08x} sources={}", a.h_adapter, a.luid_high, a.luid_low, a.num_of_sources);
        let mut d = CreateDevice {
            h_adapter: u64::from(a.h_adapter),
            flags: 0,
            h_device: 0,
            p_command_buffer: core::ptr::null_mut(),
            command_buffer_size: 0,
            p_allocation_list: core::ptr::null_mut(),
            allocation_list_size: 0,
            p_patch_location_list: core::ptr::null_mut(),
            patch_location_list_size: 0,
        };
        let st = unsafe { D3DKMTCreateDevice(&mut d) };
        println!("  CreateDevice nt=0x{:08x} hDevice=0x{:08x}", st as u32, d.h_device);
        if st >= 0 {
            for &n in &nodes {
                let mut c = CreateContextVirtual {
                    h_device: d.h_device,
                    node_ordinal: n,
                    engine_affinity: 0,
                    flags: 0,
                    p_private_driver_data: core::ptr::null_mut(),
                    private_driver_data_size: 0,
                    client_hint: 0,
                    h_context: 0,
                };
                let st = unsafe { D3DKMTCreateContextVirtual(&mut c) };
                println!("  CreateContextVirtual node={n} nt=0x{:08x} hContext=0x{:08x}", st as u32, c.h_context);
                if st >= 0 {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    let st = unsafe { D3DKMTDestroyContext(&DestroyContext { h_context: c.h_context }) };
                    println!("  DestroyContext nt=0x{:08x}", st as u32);
                }
            }
            let _ = unsafe { D3DKMTDestroyDevice(&DestroyDevice { h_device: d.h_device }) };
        }
        let _ = unsafe { D3DKMTCloseAdapter(&CloseAdapter { h_adapter: a.h_adapter }) };
    }
}
