//! Creates a WDDM device and a GPU-virtual context on each node of every adapter through `gdi32.dll`
//! (`D3DKMTEnumAdapters2`, `D3DKMTCreateDevice`, `D3DKMTCreateContextVirtual`), then frees them.
//! Node 0 is the graphics/compute engine. The driver makes the channel of a context with the context's first job, so
//! `--submit` sends one job (`D3DKMTSubmitCommand`) per context, to NVIDIA adapters only. The job is the first and the last 16
//! bytes of a GPU address range that reads as zero (`D3DKMTMapGpuVirtualAddress`): empty methods. The range is 5 MiB, so
//! it takes whole directory entries and single pages. Without a range the process has no page
//! tables, and the driver gets no root to make a channel with.
//! `--hang` sends the job from an address that nothing is mapped at: the engine faults and Windows has to reset it. Run the
//! probe again with `--submit` afterwards to see whether the driver works again.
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
/// `D3DKMT_SUBMITCOMMAND`.
#[repr(C)]
struct SubmitCommand {
    commands: u64,
    command_length: u32,
    flags: u32,
    present_history_token: u64,
    broadcast_context_count: u32,
    broadcast_context: [u32; 64],
    p_private_driver_data: *mut c_void,
    private_driver_data_size: u32,
    num_primaries: u32,
    written_primaries: [u32; 16],
    num_history_buffers: u32,
    history_buffer_array: *mut c_void,
}
/// `D3DKMT_CREATEPAGINGQUEUE`.
#[repr(C)]
struct CreatePagingQueue {
    h_device: u32,
    priority: i32,
    h_paging_queue: u32,
    h_sync_object: u32,
    fence_value: *const u64,
    physical_adapter_index: u32,
}
/// `D3DDDI_MAPGPUVIRTUALADDRESS`.
#[repr(C)]
#[derive(Default)]
struct MapGpuVa {
    h_paging_queue: u32,
    base: u64,
    minimum: u64,
    maximum: u64,
    h_allocation: u32,
    offset_in_pages: u64,
    size_in_pages: u64,
    protection: u64,
    driver_protection: u64,
    reserved0: u32,
    reserved1: u64,
    virtual_address: u64,
    paging_fence_value: u64,
}
const PROTECTION_ZERO: u64 = 1 << 2;
const ZERO_PAGES: u64 = 0x500;
const JOB_BYTES: u32 = 16;
/// `NVL_ESC_SIGNATURE` of the driver.
const NVDA_SIGNATURE: u32 = 0x4E56_4441;
/// `D3DKMT_QUERY_DEVICE_IDS`.
#[repr(C)]
#[derive(Default)]
struct QueryDeviceIds {
    physical_adapter_index: u32,
    vendor: u32,
    device: u32,
    sub_vendor: u32,
    sub_system: u32,
    revision: u32,
    bus_type: u32,
}
#[repr(C)]
struct QueryAdapterInfo {
    h_adapter: u32,
    kind: u32,
    p_data: *mut c_void,
    size: u32,
}
const KMTQAITYPE_PHYSICALADAPTERDEVICEIDS: u32 = 31;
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
    fn D3DKMTCreatePagingQueue(p: *mut CreatePagingQueue) -> i32;
    fn D3DKMTMapGpuVirtualAddress(p: *mut MapGpuVa) -> i32;
    fn D3DKMTSubmitCommand(p: *const SubmitCommand) -> i32;
    fn D3DKMTQueryAdapterInfo(p: *mut QueryAdapterInfo) -> i32;
    fn D3DKMTDestroyContext(p: *const DestroyContext) -> i32;
    fn D3DKMTDestroyDevice(p: *const DestroyDevice) -> i32;
    fn D3DKMTCloseAdapter(p: *const CloseAdapter) -> i32;
}

fn vendor(h_adapter: u32) -> u32 {
    let mut ids = QueryDeviceIds::default();
    let mut q = QueryAdapterInfo {
        h_adapter,
        kind: KMTQAITYPE_PHYSICALADAPTERDEVICEIDS,
        p_data: (&raw mut ids).cast(),
        size: size_of::<QueryDeviceIds>() as u32,
    };
    // SAFETY: `q` and the `ids` it points to live through the call and have the size given.
    if unsafe { D3DKMTQueryAdapterInfo(&mut q) } < 0 { 0 } else { ids.vendor }
}

/// Maps `ZERO_PAGES` that read as zero into the GPU address space of the process; `None` when that fails.
fn zero_range(h_device: u32) -> Option<u64> {
    let mut q = CreatePagingQueue {
        h_device,
        priority: 0,
        h_paging_queue: 0,
        h_sync_object: 0,
        fence_value: core::ptr::null(),
        physical_adapter_index: 0,
    };
    // SAFETY: `q` lives through the call.
    let st = unsafe { D3DKMTCreatePagingQueue(&mut q) };
    println!("  CreatePagingQueue nt=0x{:08x}", st as u32);
    if st < 0 {
        return None;
    }
    let mut m = MapGpuVa {
        h_paging_queue: q.h_paging_queue,
        minimum: 0x1_0000,
        maximum: 0x80_0000_0000,
        size_in_pages: ZERO_PAGES,
        protection: PROTECTION_ZERO,
        ..MapGpuVa::default()
    };
    // SAFETY: `m` lives through the call; no allocation goes with a zero range.
    let st = unsafe { D3DKMTMapGpuVirtualAddress(&mut m) };
    println!("  MapGpuVirtualAddress nt=0x{:08x} va=0x{:x} fence={}", st as u32, m.virtual_address, m.paging_fence_value);
    // STATUS_PENDING (0x103) is a success code: the map is done when the fence gets there.
    for _ in 0..50 {
        // SAFETY: dxgkrnl keeps the fence value mapped for as long as the paging queue exists, here to the end.
        if st < 0 || unsafe { q.fence_value.read_volatile() } >= m.paging_fence_value {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    (st >= 0).then_some(m.virtual_address)
}

/// The private data of a job as `nvcuda64.dll` lays it out: signature, offset of the list at +0x0c, GPFIFO entries there.
/// The driver runs those entries, not the command address. Two entries of `JOB_BYTES`: both
/// ends of the zero range at `commands`.
fn private_data(commands: u64) -> [u32; 16] {
    let mut d = [0; 16];
    d[0] = NVDA_SIGNATURE;
    d[1] = size_of_val(&d) as u32;
    d[3] = 0x30;
    let last = commands + (ZERO_PAGES << 12) - u64::from(JOB_BYTES);
    for (i, at) in [commands, last].into_iter().enumerate() {
        let entry = at | u64::from(JOB_BYTES / 4) << 42;
        d[12 + 2 * i] = entry as u32;
        d[13 + 2 * i] = (entry >> 32) as u32;
    }
    d
}

fn submit(h_context: u32, commands: u64) {
    let mut data = private_data(commands);
    let mut c = SubmitCommand {
        commands,
        command_length: JOB_BYTES,
        flags: 0,
        present_history_token: 0,
        broadcast_context_count: 1,
        broadcast_context: [0; 64],
        p_private_driver_data: data.as_mut_ptr().cast(),
        private_driver_data_size: size_of_val(&data) as u32,
        num_primaries: 0,
        written_primaries: [0; 16],
        num_history_buffers: 0,
        history_buffer_array: core::ptr::null_mut(),
    };
    c.broadcast_context[0] = h_context;
    // SAFETY: `c` and `data` live through the call; every count that goes with a null pointer is 0.
    let st = unsafe { D3DKMTSubmitCommand(&c) };
    println!("  SubmitCommand nt=0x{:08x}", st as u32);
}

fn main() {
    let hang = std::env::args().any(|a| a == "--hang");
    let jobs = hang || std::env::args().any(|a| a == "--submit");
    let nodes: Vec<u32> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
    let nodes = if nodes.is_empty() { vec![0, 1, 2] } else { nodes };
    let mut list = [AdapterInfo::default(); 16];
    let mut e = EnumAdapters2 { num_adapters: 16, p_adapters: list.as_mut_ptr() };
    let st = unsafe { D3DKMTEnumAdapters2(&mut e) };
    println!("EnumAdapters2 nt=0x{:08x} count={}", st as u32, e.num_adapters);
    for a in &list[..(e.num_adapters as usize).min(16)] {
        println!("adapter h=0x{:08x} luid={:08x}:{:08x} sources={}", a.h_adapter, a.luid_high, a.luid_low, a.num_of_sources);
        let nvidia = jobs && vendor(a.h_adapter) == 0x10de;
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
            let job = if nvidia { zero_range(d.h_device) } else { None };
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
                    if let Some(va) = job {
                        // 4 GiB further on nothing is mapped.
                        submit(c.h_context, if hang { va + (1 << 32) } else { va });
                        std::thread::sleep(std::time::Duration::from_secs(if hang { 12 } else { 6 }));
                    }
                    let st = unsafe { D3DKMTDestroyContext(&DestroyContext { h_context: c.h_context }) };
                    println!("  DestroyContext nt=0x{:08x}", st as u32);
                }
            }
            let _ = unsafe { D3DKMTDestroyDevice(&DestroyDevice { h_device: d.h_device }) };
        }
        let _ = unsafe { D3DKMTCloseAdapter(&CloseAdapter { h_adapter: a.h_adapter }) };
    }
}
