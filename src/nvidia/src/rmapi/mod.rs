//! Clean-room RM server, `NvlEscapeHeader` dispatcher, `\\.\NvAdminDevice` unwrap,
//! core `NV0000`/`NV0080`/`NV2080` RM controls, and `KMTQAITYPE_UMDRIVERPRIVATE` serializer.
//! Mirrors `nvdriver/src/nvidia/src/rmapi/` with zero unsafe code.

pub mod bus_info;
pub mod controls;
pub mod cpu;
pub mod cuda;
mod escape_table;
pub mod gpu_list;
pub mod info_tables;
pub mod lists;
pub mod load;
pub mod mainboard;
pub mod private_facts;
pub mod programs;
pub mod pstates;
pub mod stock_answers;
mod stock_tables;
pub mod time_pairs;
pub mod video;
pub use controls::fill_gr_info_entries;

use crate::gpu::gsp_pointer_controls;
use crate::gpu::gsp_rpc::{func as gsp_func, GspAbiVersion, MSG_PAGE_BYTES, RPC_HEADER_BYTES};
use crate::gpu::gsp_transport::{
    recv_rpc_reassembled_620, send_rpc_fragmented_620, GspBootHost, RingIndices, PRIMARY_QUEUE_ID,
};
use crate::gpu::ProbedIdentity;
use nv_win_abi::wddm::{
    esc_id, CommonProcessAdapterInfo, EscapeCategory, EscapeHeader, KmdAdapterInfo, KmdCudaP2pCaps,
    KmdCudaSyncObj, KmdNvmlTelemetry, KmdNvmlUtilization, KmdVramMemoryInfo, NativeEscapeOp,
    NvAdminEnumAdapters, NvAdminIoctlHeader, NvlEscapeHeader, QueryGpuMmuCaps, RmAlloc21,
    RmAllocContextDma2, RmAllocInlineHeader, RmAllocMemory64, RmBindContextDma, RmConfigGet,
    RmControlInlineHeader, RmDupObject, RmI2cAccess, RmMapMemory, RmMapMemoryDma, RmShare,
    RmUnmapMemoryDma, RmVidHeapControl, NVL_ESC_CLIENT_SIGNATURE, NVL_ESC_HEADER_BYTES,
    NVL_ESC_KMD_SIGNATURE, NVL_ESC_SIGNATURE, NVL_ESC_STATUS_SUCCESS, NVWIN_ESCAPE_MAGIC,
    UMDRIVERPRIVATE_COMPACT_SIZE, UMDRIVERPRIVATE_OFF_ADAPTER_ID, UMDRIVERPRIVATE_OFF_ARCH_ID,
    UMDRIVERPRIVATE_OFF_BOARD_ID_A, UMDRIVERPRIVATE_OFF_BOARD_ID_B,
    UMDRIVERPRIVATE_OFF_DRV_VER_621, UMDRIVERPRIVATE_OFF_GPU_COUNT,
    UMDRIVERPRIVATE_OFF_GPU_COUNT_621, UMDRIVERPRIVATE_OFF_GPU_IDS, UMDRIVERPRIVATE_OFF_PCI_DEV_ID,
    UMDRIVERPRIVATE_OFF_PCI_REV_ID, UMDRIVERPRIVATE_OFF_PCI_SUBSYS_ID,
    UMDRIVERPRIVATE_OFF_PCI_VEN_DEV_ID, UMDRIVERPRIVATE_OFF_STATUS, UMDRIVERPRIVATE_SIZE_582,
    UMDRIVERPRIVATE_SIZE_621, UMDRIVERPRIVATE_VERSION_1_4,
};
use nv_win_abi::{NvStatus, RmAlloc, RmControl, RmFree, Wire, DRIVER_VERSION};

/// Standard NVIDIA RM root/device/subdevice class IDs.
pub mod rm_class {
    pub const NV01_ROOT: u32 = 0x0000_0000;
    pub const NV01_ROOT_NON_PRIV: u32 = 0x0000_0001;
    pub const NV01_ROOT_CLIENT: u32 = 0x0000_0041;
    pub const NV01_DEVICE_0: u32 = 0x0000_0080;
    pub const NV20_SUBDEVICE_0: u32 = 0x0000_2080;
}

/// 621.47 has no small limit. NVML makes a client each time it is opened and never frees it, so a monitor that opens it again
/// and again collects them until it ends.
const MAX_CLIENTS: usize = 1024;
const MAX_OBJECTS: usize = 4096;
/// The first client handle, and how many each image of the driver has: four images fill c1d00000 to c1dfffff.
const CLIENT_BASE: u32 = 0xC1D0_0000;
const CLIENT_RANGE: u32 = 0x4_0000;
const MAX_DMA_MAPPINGS: usize = 256;

/// Default simulated GPU VA bump allocator base for `RM_MAP_MEMORY_DMA` (64 MiB aligned).
const GPU_VA_BASE: u64 = 0x0000_0001_0000_0000;
/// Default reported VRAM size when identity is GB202 (RTX 5090 = 32 GiB).
const DEFAULT_VRAM_BYTES: u64 = 32u64 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DmaMappingEntry {
    in_use: bool,
    h_client: u32,
    h_memory: u32,
    dma_offset: u64,
    length: u64,
}

impl DmaMappingEntry {
    const fn empty() -> Self {
        Self {
            in_use: false,
            h_client: 0,
            h_memory: 0,
            dma_offset: 0,
            length: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RmObjectEntry {
    in_use: bool,
    h_client: u32,
    h_parent: u32,
    h_object: u32,
    class_id: u32,
}

impl RmObjectEntry {
    const fn empty() -> Self {
        Self {
            in_use: false,
            h_client: 0,
            h_parent: 0,
            h_object: 0,
            class_id: 0,
        }
    }
}

/// Offset of the board's UUID in the long private data.
const PRIVATE_UUID: usize = 0x15cb;

/// Who asks: a process, and the device of it that the request came through. 0 when it is not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller {
    pub process: u64,
    pub device: u64,
}

impl Caller {
    pub const NOBODY: Self = Self::process(0);

    pub const fn process(process: u64) -> Self {
        Self { process, device: 0 }
    }
}

/// How a client came here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Maker {
    process: u64,
    /// The device that it was made through, 0 when there was none or when it is gone.
    device: u64,
    /// Its place in the order of all clients.
    number: u32,
    /// How many clients had been made when it was last used.
    used: u32,
    /// Its device is gone.
    left: bool,
    /// Another image of the driver made it.
    adopted: bool,
}

impl Maker {
    const NONE: Self = Self {
        process: 0,
        device: 0,
        number: 0,
        used: 0,
        left: false,
        adopted: false,
    };
}

/// Stateful `#![no_std]` RM client/object/DMA handle server for Windows escape dispatch.
pub struct RmServer {
    next_client_handle: u32,
    next_gpu_va: u64,
    vram_total: u64,
    vram_probed: bool,
    vram_used: u64,
    /// Bytes of the WDDM allocations that are in video memory now.
    resident_bytes: u64,
    gpu_id: u32,
    /// Handles, 0 for a free place.
    clients: [u32; MAX_CLIENTS],
    makers: [Maker; MAX_CLIENTS],
    /// Clients made so far.
    made: u32,
    /// Whose request runs now. Only set inside `with_caller`.
    caller: Caller,
    objects: [RmObjectEntry; MAX_OBJECTS],
    dma_mappings: [DmaMappingEntry; MAX_DMA_MAPPINGS],
    cpu: cpu::CpuInfo,
    system_memory: u64,
    /// UUID of the board as GSP-RM names it, all zero while unknown.
    board_uuid: [u8; 16],
    info: info_tables::Tables,
    mainboard: mainboard::Mainboard,
}

impl RmServer {
    pub const fn new() -> Self {
        Self {
            next_client_handle: CLIENT_BASE + 1,
            next_gpu_va: GPU_VA_BASE,
            vram_total: DEFAULT_VRAM_BYTES,
            vram_probed: false,
            vram_used: 0,
            resident_bytes: 0,
            gpu_id: 0x0100,
            clients: [0; MAX_CLIENTS],
            makers: [Maker::NONE; MAX_CLIENTS],
            made: 0,
            caller: Caller::NOBODY,
            objects: [RmObjectEntry::empty(); MAX_OBJECTS],
            dma_mappings: [DmaMappingEntry::empty(); MAX_DMA_MAPPINGS],
            cpu: cpu::CpuInfo::EMPTY,
            system_memory: 0,
            board_uuid: [0; 16],
            info: info_tables::Tables::EMPTY,
            mainboard: mainboard::Mainboard::UNKNOWN,
        }
    }

    /// Initializes a zero-filled `RmServer` in-place with zero stack allocation.
    pub fn init_zeroed(&mut self) {
        self.next_client_handle = CLIENT_BASE + 1;
        self.next_gpu_va = GPU_VA_BASE;
        self.vram_total = DEFAULT_VRAM_BYTES;
        self.vram_probed = false;
        self.vram_used = 0;
        self.resident_bytes = 0;
        self.gpu_id = 0x0100;
        self.cpu = cpu::CpuInfo::EMPTY;
        self.system_memory = 0;
        self.board_uuid = [0; 16];
        self.info = info_tables::Tables::EMPTY;
        self.mainboard = mainboard::Mainboard::UNKNOWN;
    }

    /// The processor as `NV0000_CTRL_CMD_SYSTEM_GET_CPU_INFO` reports it and the `SystemMemorySize` of
    /// `DXGK_DEVICE_INFO`, both read once at StartDevice.
    pub fn set_host_info(&mut self, cpu: cpu::CpuInfo, system_memory: u64) {
        self.cpu = cpu;
        self.system_memory = system_memory;
    }

    /// The PC around the card, read once at StartDevice.
    pub fn set_mainboard(&mut self, mainboard: mainboard::Mainboard) {
        self.mainboard = mainboard;
    }

    /// The link of the card with what the port above it says.
    pub fn complete_link(&self, link: Option<bus_info::Link>) -> Option<bus_info::Link> {
        self.mainboard.complete(link)
    }

    /// The memory of the PC in bytes.
    pub fn system_memory(&self) -> u64 {
        self.system_memory
    }

    /// The memory on the board in bytes.
    pub fn vram_total(&self) -> u64 {
        self.vram_total
    }

    /// System memory in bytes that the card may use: twice the half of it in whole pages (621.47 0x1419b4642).
    pub fn coherent_aperture(&self) -> u64 {
        ((self.system_memory >> 1) & !0xfff) * 2
    }

    /// Host words of the 621 adapter private data: processor caps and MHz at `+0x40`, system memory in MiB, rounded up
    /// to 8 MiB, at `+0x48`, the size of the coherent aperture at `+0x4c` and `+0x50`, the chipset at `+0xe4` and the processor at
    /// `+0x1573`.
    pub fn fill_host_words(&self, out: &mut [u8]) {
        if out.len() != UMDRIVERPRIVATE_SIZE_621 {
            return;
        }
        let [caps, mhz] = self.cpu.adapter_words();
        let mib = ((self.system_memory >> 20) as u32).wrapping_add(7) & !7;
        let aperture = (self.coherent_aperture() >> 20) as u32;
        for (i, v) in [caps, mhz, mib, aperture, aperture].into_iter().enumerate() {
            out[0x40 + i * 4..0x44 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        self.cpu.write_adapter_block(out);
        self.mainboard.write(out);
        if self.board_uuid != [0; 16] {
            out[PRIVATE_UUID..PRIVATE_UUID + 16].copy_from_slice(&self.board_uuid);
        }
    }

    /// The UUID of the board (`NV2080_CTRL_CMD_GPU_GET_GID_INFO`, binary). CUDA compares it with
    /// `CUDA_VISIBLE_DEVICES=GPU-...`, and Vulkan and CUDA find each other's device by it.
    pub fn set_board_uuid(&mut self, uuid: [u8; 16]) {
        self.board_uuid = uuid;
    }

    /// For what GSP-RM says about the memory and the bus.
    pub fn info_mut(&mut self) -> &mut info_tables::Tables {
        &mut self.info
    }

    /// Writes both into the private data. A board with a table of its own keeps that one.
    pub fn fill_info(
        &self,
        identity: Option<ProbedIdentity>,
        link: Option<bus_info::Link>,
        out: &mut [u8],
    ) {
        if stock_tables::fb_info(controls::chip_specs(identity).pci_device_id).is_none() {
            self.info.write(out);
        }
        info_tables::write_link(out, self.gpu_id, link);
    }

    /// Whether this server answers `cmd` itself although GSP-RM would take it: GSP-RM refuses the copy engine caps, and
    /// its class and engine lists differ from the ones stock host RM hands to user mode.
    pub fn answers_before_gsp(identity: Option<ProbedIdentity>, cmd: u32) -> bool {
        let Some(id) = identity else { return false };
        let device = controls::chip_specs(identity).pci_device_id;
        match cmd {
            CE_GET_CAPS_V2 => {
                crate::gpu::ga10x_admit::uses_ga10x_boot(id.arch_family, id.boot_id.implementation)
            }
            controls::cmd::NV0080_CTRL_CMD_GPU_GET_CLASSLIST_V2 => {
                stock_tables::classes(device).is_some()
            }
            controls::cmd::NV2080_CTRL_CMD_GPU_GET_ENGINES_V2
            | BSP_GET_CAPS_V2
            | DMA_GET_CAPS_V2 => stock_tables::engines(device).is_some(),
            _ => false,
        }
    }

    /// Controls answered here on the GA10x path; `None` for all others.
    fn ga10x_control(
        &self,
        identity: Option<ProbedIdentity>,
        h_client: u32,
        h_object: u32,
        cmd: u32,
        params: &mut [u8],
    ) -> Option<NvStatus> {
        let id = identity?;
        if !crate::gpu::ga10x_admit::uses_ga10x_boot(id.arch_family, id.boot_id.implementation) {
            return None;
        }
        let device = controls::chip_specs(identity).pci_device_id;
        let word = |p: &[u8], o: usize| u32::from_le_bytes(p[o..o + 4].try_into().unwrap());
        match cmd {
            controls::cmd::NV0000_CTRL_CMD_SYSTEM_GET_CPU_INFO => {
                Some(self.cpu.write_control(params))
            }
            // Stock gives these boards the SLI status 0x40 (offset 0x10) where a GB202 has 1.
            controls::cmd::NV0000_CTRL_CMD_GPU_GET_ID_INFO_V2
                if params.len() == 32 && stock_tables::engines(device).is_some() =>
            {
                let st =
                    controls::dispatch_rm_control_with_gpu_id(identity, self.gpu_id, cmd, params);
                params[0x10..0x14].copy_from_slice(&0x40u32.to_le_bytes());
                Some(st)
            }
            // `NV0000_CTRL_GPU_GET_UUID_FROM_GPU_ID_PARAMS`: GPU id, flags (2 = binary), UUID, its length at 0x108.
            controls::cmd::NV0000_CTRL_CMD_GPU_GET_UUID_FROM_GPU_ID
                if params.len() == 0x10c
                    && word(params, 0) == self.gpu_id
                    && word(params, 4) & 3 == 2
                    && self.board_uuid != [0; 16] =>
            {
                params[8..0x108].fill(0);
                params[8..24].copy_from_slice(&self.board_uuid);
                params[0x108..0x10c].copy_from_slice(&16u32.to_le_bytes());
                Some(NvStatus::OK)
            }
            // nvoglv64.dll asks for the classes of the three fixed children of the kernel-owned channel 0xff040000 and
            // binds them with SET_OBJECT at the start of the first job of a graphics or compute context. Refused, it
            // leaves the binding out, and the first macro stops the channel (Xid 13, MISSING_MACRO_DATA).
            GET_CLASS_ENGINE_ID
                if h_client == 0 && h_object == KERNEL_CHANNEL && params.len() == 16 =>
            {
                let class: u32 = match word(params, 0) {
                    0xff1f_e026 if id.arch_family == crate::gpu::chip_arch::ArchFamily::Ada => {
                        0xc997
                    }
                    0xff1f_e026 if id.arch_family == crate::gpu::chip_arch::ArchFamily::Turing => {
                        0xc597
                    }
                    0xff1f_e026 => 0xc797,
                    0xff1f_e02c => 0x902d,
                    0xff1f_e01a => 0xa140,
                    _ => return Some(NvStatus::OBJECT_NOT_FOUND),
                };
                params[4..8].copy_from_slice(&class.to_le_bytes());
                params[8..12].copy_from_slice(&class.to_le_bytes());
                params[12..16].copy_from_slice(&1u32.to_le_bytes());
                Some(NvStatus::OK)
            }
            // Bit 0: a copy engine that shares GR's runlist (the first two).
            // The fifth one, on Turing, has not been measured: it gets the caps of the third and fourth.
            CE_GET_CAPS_V2 if params.len() == 8 => match word(params, 0) {
                e if (9..=0x0c).contains(&e)
                    || e == 0x0d
                        && stock_tables::engines(device).is_some_and(|l| l.contains(&e)) =>
                {
                    params[4..8].copy_from_slice(&[0xe2 | u8::from(e <= 0x0a), 0x03, 0, 0]);
                    Some(NvStatus::OK)
                }
                _ => Some(NvStatus::INVALID_ARGUMENT),
            },
            controls::cmd::NV0080_CTRL_CMD_GPU_GET_CLASSLIST_V2 => {
                let list = stock_tables::classes(device)?;
                Some(write_counted_list(
                    params,
                    list.iter().map(|&c| u32::from(c)),
                ))
            }
            controls::cmd::NV2080_CTRL_CMD_GPU_GET_ENGINES_V2 => {
                let list = stock_tables::engines(device)?;
                Some(write_counted_list(params, list.iter().copied()))
            }
            // Caps bytes, then the instance the caller asked for. nvoglv64.dll lists its video queues only with these.
            BSP_GET_CAPS_V2 if params.len() == 12 => {
                stock_tables::engines(device)?;
                params[..8].copy_from_slice(&stock_tables::BSP_CAPS_107);
                Some(NvStatus::OK)
            }
            // Table size (8), then the caps bytes.
            DMA_GET_CAPS_V2 if params.len() == 12 => {
                stock_tables::engines(device)?;
                params[4..].copy_from_slice(&[0x19, 0, 0, 0, 0, 0, 0, 0]);
                Some(NvStatus::OK)
            }
            _ => None,
        }
    }

    /// Updates the reported adapter/GPU ID (e.g. `(pci_bus << 8)` = `0x0600` on Bus 6).
    pub fn set_gpu_id(&mut self, gpu_id: u32) {
        if gpu_id != 0 {
            self.gpu_id = gpu_id;
        }
    }

    pub const fn gpu_id(&self) -> u32 {
        self.gpu_id
    }

    /// Updates total usable VRAM reported by live GSP-RM `GspStaticConfigInfo::fb_length` or BAR0 probe.
    /// What `nvidia-smi` shows as memory in use. RM's own objects are not part of it (621.47 1418cb608, #145 of the
    /// author's repository).
    pub fn set_resident_bytes(&mut self, bytes: u64) {
        self.resident_bytes = bytes;
    }

    pub fn set_vram_total(&mut self, bytes: u64) {
        if bytes != 0 {
            self.vram_total = bytes;
            self.vram_probed = true;
        }
    }

    /// Returns the probed VRAM override in bytes, or `0` if using architecture defaults.
    pub const fn vram_total_override(&self) -> u64 {
        if self.vram_probed {
            self.vram_total
        } else {
            0
        }
    }

    /// Clients and objects made here, or adopted from another image of the driver.
    pub fn knows_client(&self, h_client: u32) -> bool {
        self.has_client(h_client)
    }

    pub fn knows_object(&self, h_client: u32, h_object: u32) -> bool {
        self.has_object(h_client, h_object)
    }

    /// User mode uses a client it made on one adapter on all of them. With more than one image of the driver, the others
    /// take it over like this.
    pub fn adopt_client(&mut self, h_client: u32) {
        if h_client != 0 && !self.has_client(h_client) && self.alloc_root(h_client).is_ok() {
            if let Some(i) = self.clients.iter().position(|&c| c == h_client) {
                self.makers[i].adopted = true;
            }
        }
    }

    /// Each image hands out client handles of its own range, so that one can be adopted by the others.
    pub fn set_client_range(&mut self, image: u32) {
        self.next_client_handle = CLIENT_BASE + (image & 3) * CLIENT_RANGE + 1;
    }

    /// Runs a request of `caller`: the clients it makes belong to that process.
    pub fn with_caller<R>(&mut self, caller: Caller, run: impl FnOnce(&mut Self) -> R) -> R {
        self.caller = caller;
        let result = run(self);
        self.caller = Caller::NOBODY;
        result
    }

    /// Frees what `process`, which has ended, still has here. Returns the number of clients.
    ///
    /// 621.47 keeps a list for each process (`14192a390`): of the device that the client was made through, or by its id
    /// (`141954f00`). It frees them with the process (`14193a3b0`), not with the device.
    pub fn release_process_clients(&mut self, process: u64) -> usize {
        let mut n = 0;
        if process != 0 {
            for i in 0..MAX_CLIENTS {
                let client = self.clients[i];
                if client != 0 && self.makers[i].process == process {
                    let _ = self.free_object(client, client);
                    n += 1;
                }
            }
        }
        n
    }

    /// `device` is gone. The clients made through it stay, but they are the first to go when the table is full.
    pub fn device_gone(&mut self, device: u64) {
        for maker in self
            .makers
            .iter_mut()
            .filter(|m| device != 0 && m.device == device)
        {
            maker.device = 0;
            maker.left = true;
        }
    }

    /// Clients in use, and of the process that has the most of them: its id and their number.
    pub fn client_census(&self) -> (usize, u64, usize) {
        let used = |i: &usize| self.clients[*i] != 0;
        let mut most = (0, 0);
        for i in (0..MAX_CLIENTS).filter(used) {
            let process = self.makers[i].process;
            let n = (i..MAX_CLIENTS)
                .filter(used)
                .filter(|&k| self.makers[k].process == process)
                .count();
            if n > most.1 {
                most = (process, n);
            }
        }
        ((0..MAX_CLIENTS).filter(used).count(), most.0, most.1)
    }

    /// A request of `h_client` runs: it is in use.
    pub fn note_use(&mut self, h_client: u32) {
        let known = |&c: &u32| h_client != 0 && c == h_client;
        if let Some(i) = self.clients.iter().position(known) {
            self.makers[i].used = self.made;
        }
    }

    /// The process that has more than half of all places.
    fn crowd(&self) -> Option<u64> {
        let of = |i: usize| (self.clients[i] != 0).then_some(self.makers[i].process);
        let (mut process, mut lead) = (0, 0usize);
        for other in (0..MAX_CLIENTS).filter_map(of) {
            if lead == 0 {
                process = other;
            }
            if other == process {
                lead += 1;
            } else {
                lead -= 1;
            }
        }
        let places = (0..MAX_CLIENTS).filter(|&i| of(i) == Some(process));
        (process != 0 && places.count() > MAX_CLIENTS / 2).then_some(process)
    }

    /// The client that a program has not used for the longest time, when it has more than half of all places. NVML makes a new
    /// one each time it is opened and never frees it, and the clients of the second and third card come without a device that
    /// could tell when it is closed. One that was used since the last 64 were made stays, and so does one whose device is open.
    fn left_behind(&self, keep: u32) -> Option<usize> {
        const LATELY: u32 = 64;
        let process = self.crowd()?;
        (0..MAX_CLIENTS)
            .filter(|&i| {
                let maker = &self.makers[i];
                self.clients[i] != 0
                    && self.clients[i] != keep
                    && maker.process == process
                    && maker.device == 0
                    && self.made.wrapping_sub(maker.used) >= LATELY
            })
            .min_by_key(|&i| (self.makers[i].used, self.makers[i].number))
    }

    /// Makes room in a full table: takes the oldest client, other than `keep`, that nobody misses. These are, in this order,
    /// one without a process, one whose device is gone, and one of another image without objects here, which comes back when
    /// it is used again. Of the other clients of running programs only those go that [`Self::left_behind`] finds.
    fn drop_a_client(&mut self, keep: u32) -> Result<usize, NvStatus> {
        let rank = |s: &Self, i: usize| {
            let (client, maker) = (s.clients[i], &s.makers[i]);
            let kind = if client == 0 || client == keep {
                return None;
            } else if maker.process == 0 {
                0
            } else if maker.left {
                1
            } else if maker.adopted
                && maker.device == 0
                && !s.objects.iter().any(|o| o.in_use && o.h_client == client)
            {
                2
            } else {
                return None;
            };
            Some((kind, maker.number, i))
        };
        let first = (0..MAX_CLIENTS).filter_map(|i| rank(self, i)).min();
        let i = match first {
            Some((_, _, i)) => i,
            None => self
                .left_behind(keep)
                .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?,
        };
        let client = self.clients[i];
        let _ = self.free_object(client, client);
        Ok(i)
    }

    fn has_client(&self, h_client: u32) -> bool {
        h_client != 0 && self.clients.contains(&h_client)
    }

    fn alloc_root(&mut self, requested: u32) -> Result<u32, NvStatus> {
        if self.has_client(requested) {
            return Err(NvStatus::STATE_IN_USE);
        }
        let place = match self.clients.iter().position(|c| *c == 0) {
            Some(i) => i,
            None => self.drop_a_client(0)?,
        };
        let mut handle = requested;
        while handle == 0 || (requested == 0 && self.has_client(handle)) {
            handle = self.next_client_handle;
            // Stays in the range of this image, and leaves out its first number.
            let next = (handle + 1) % CLIENT_RANGE;
            self.next_client_handle = handle - handle % CLIENT_RANGE + next.max(1);
        }
        self.made = self.made.wrapping_add(1);
        self.clients[place] = handle;
        self.makers[place] = Maker {
            process: self.caller.process,
            device: self.caller.device,
            number: self.made,
            used: self.made,
            ..Maker::NONE
        };
        Ok(handle)
    }

    fn alloc_object(
        &mut self,
        h_root: u32,
        h_parent: u32,
        h_new: u32,
        class_id: u32,
    ) -> Result<u32, NvStatus> {
        if matches!(
            class_id,
            rm_class::NV01_ROOT | rm_class::NV01_ROOT_NON_PRIV | rm_class::NV01_ROOT_CLIENT
        ) {
            return self.alloc_root(h_new);
        }
        if !self.has_client(h_root) {
            return Err(NvStatus::INVALID_CLIENT);
        }
        if h_new == 0 {
            return Err(NvStatus::INVALID_OBJECT_HANDLE);
        }
        if self
            .objects
            .iter()
            .any(|o| o.in_use && o.h_client == h_root && o.h_object == h_new)
        {
            return Err(NvStatus::STATE_IN_USE);
        }
        let place = loop {
            match self.objects.iter().position(|o| !o.in_use) {
                Some(i) => break i,
                None => self.drop_a_client(h_root)?,
            };
        };
        let slot = &mut self.objects[place];
        *slot = RmObjectEntry {
            in_use: true,
            h_client: h_root,
            h_parent,
            h_object: h_new,
            class_id,
        };
        Ok(h_new)
    }

    fn free_object(&mut self, h_root: u32, h_object: u32) -> NvStatus {
        if !self.has_client(h_root) {
            return NvStatus::INVALID_CLIENT;
        }
        if h_object == h_root {
            for m in &mut self.dma_mappings {
                if m.in_use && m.h_client == h_root {
                    *m = DmaMappingEntry::empty();
                }
            }
            for o in &mut self.objects {
                if o.in_use && o.h_client == h_root {
                    *o = RmObjectEntry::empty();
                }
            }
            for c in &mut self.clients {
                if *c == h_root {
                    *c = 0;
                    return NvStatus::OK;
                }
            }
            return NvStatus::INVALID_CLIENT;
        }
        for o in &mut self.objects {
            if o.in_use && o.h_client == h_root && o.h_object == h_object {
                *o = RmObjectEntry::empty();
                return NvStatus::OK;
            }
        }
        NvStatus::OBJECT_NOT_FOUND
    }

    fn dup_object(&mut self, dup: &RmDupObject) -> NvStatus {
        if !self.has_client(dup.h_client) || !self.has_client(dup.h_client_src) {
            return NvStatus::INVALID_CLIENT;
        }
        let src_class =
            match self.objects.iter().find(|o| {
                o.in_use && o.h_client == dup.h_client_src && o.h_object == dup.h_object_src
            }) {
                Some(o) => o.class_id,
                None => return NvStatus::OBJECT_NOT_FOUND,
            };
        match self.alloc_object(dup.h_client, dup.h_parent, dup.h_object, src_class) {
            Ok(_) => NvStatus::OK,
            Err(e) => e,
        }
    }

    fn has_object(&self, h_client: u32, h_object: u32) -> bool {
        h_object == h_client
            || self
                .objects
                .iter()
                .any(|o| o.in_use && o.h_client == h_client && o.h_object == h_object)
    }

    fn handle_control(&self, ctrl: &RmControl) -> NvStatus {
        if !self.has_client(ctrl.h_client) {
            return NvStatus::INVALID_CLIENT;
        }
        if !self.has_object(ctrl.h_client, ctrl.h_object) {
            return NvStatus::OBJECT_NOT_FOUND;
        }
        NvStatus::NOT_SUPPORTED
    }

    #[inline(never)]
    fn handle_kmd_adapter_info(
        &self,
        identity: Option<ProbedIdentity>,
        payload: &mut [u8],
    ) -> Result<(), NvStatus> {
        if payload.len() != KmdAdapterInfo::SIZE {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        // Live-verified [O] on RTX 5090 stock 621.01:
        // +0x00 = decimal driver version (e.g. 62147 = 621.47 * 100)
        // +0x10 = ASCII branch string ("r620_97-3\0")
        // +0x50 = ASCII product name ("NVIDIA GeForce RTX 5090\0")
        payload.fill(0);
        payload[0x00..0x04].copy_from_slice(&62147u32.to_le_bytes());
        const BRANCH: &[u8] = b"r620_97-3\0";
        payload[0x10..0x10 + BRANCH.len()].copy_from_slice(BRANCH);
        let name: &[u8] = controls::chip_name(identity);
        let n = name.len().min(64);
        payload[0x50..0x50 + n].copy_from_slice(&name[..n]);
        Ok(())
    }

    #[inline(never)]
    fn handle_config_get(
        &self,
        identity: Option<ProbedIdentity>,
        payload: &mut [u8],
    ) -> Result<(), NvStatus> {
        let mut req = RmConfigGet::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        if !self.has_client(req.h_client) {
            req.status = NvStatus::INVALID_CLIENT.0;
        } else {
            req.value = match req.index {
                0x0000_0001 => identity.map_or(0x1b2, |id| id.boot_id.chip_id),
                _ => 0,
            };
            req.status = NvStatus::OK.0;
        }
        req.encode(payload)
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    #[inline(never)]
    fn handle_vid_heap_control(&mut self, payload: &mut [u8]) -> Result<(), NvStatus> {
        if payload.len() != RmVidHeapControl::SIZE {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let h_root = u32::from_le_bytes(payload[0x00..0x04].try_into().unwrap());
        let function = u32::from_le_bytes(payload[0x08..0x0c].try_into().unwrap());
        let status = if !self.has_client(h_root) {
            NvStatus::INVALID_CLIENT
        } else {
            match function {
                // NVOS32_FUNCTION_INFO (5) / FREE (4) / ALLOC_SIZE (2)
                2 => {
                    let size = u64::from_le_bytes(payload[0x38..0x40].try_into().unwrap());
                    let align_sz = (size.saturating_add(0xfff)) & !0xfff;
                    if self.vram_used.saturating_add(align_sz) <= self.vram_total {
                        let off = self.vram_used;
                        self.vram_used = self.vram_used.saturating_add(align_sz);
                        payload[0x30..0x38].copy_from_slice(&off.to_le_bytes());
                        NvStatus::OK
                    } else {
                        NvStatus::INSUFFICIENT_RESOURCES
                    }
                }
                4 | 5 => NvStatus::OK,
                _ => NvStatus::OK,
            }
        };
        let free = self.vram_total.saturating_sub(self.vram_used);
        payload[0x14..0x18].copy_from_slice(&status.0.to_le_bytes());
        payload[0x18..0x20].copy_from_slice(&self.vram_total.to_le_bytes());
        payload[0x20..0x28].copy_from_slice(&free.to_le_bytes());
        Ok(())
    }

    #[inline(never)]
    fn handle_i2c_access(&self, payload: &mut [u8]) -> Result<(), NvStatus> {
        let mut req = RmI2cAccess::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        req.status = if !self.has_client(req.h_client) {
            NvStatus::INVALID_CLIENT.0
        } else {
            NvStatus::NOT_SUPPORTED.0
        };
        req.encode(payload)
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    #[inline(never)]
    fn handle_map_memory(&self, payload: &mut [u8]) -> Result<(), NvStatus> {
        let mut req = RmMapMemory::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        let is_rusd = self.objects.iter().any(|o| {
            o.in_use
                && o.h_client == req.h_client
                && o.h_object == req.h_memory
                && o.class_id == 0x00de
        });
        if !self.has_client(req.h_client) {
            req.status = NvStatus::INVALID_CLIENT.0;
        } else if !self.has_object(req.h_client, req.h_memory) {
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
        } else if is_rusd {
            // RM User Shared Data (`NV00DE_RUSD`) has no kernel-to-user mapped shared page yet;
            // returning NOT_SUPPORTED here triggers NVML's live GSP-RM thermal RPC fallback.
            req.status = NvStatus::NOT_SUPPORTED.0;
        } else {
            // Do not claim OK without mapping a valid user-mode VA into `p_linear_address`,
            // otherwise UMDs (e.g. `nvoglv64.dll` HOPPER_USERMODE_A PTIMER) dereference garbage.
            req.linear_address = 0;
            req.status = NvStatus::NOT_SUPPORTED.0;
        }
        req.encode(payload)
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    #[inline(never)]
    fn handle_map_memory_dma(&mut self, payload: &mut [u8]) -> Result<(), NvStatus> {
        let mut req = RmMapMemoryDma::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        // Live Windows `0x0500001B` (`48` B) also carries `NVOS33_PARAMETERS` (`NvRmMapMemory`),
        // where `hMemory` is at `+0x08` (`req.h_dma`), `+0x0c` (`req.h_memory`) is padding (`0`),
        // and `status` is at `+0x28`. Detect both layouts cleanly.
        let is_nvos33 = req.h_memory == 0 && req.h_dma != 0;
        let mem_handle = if is_nvos33 { req.h_dma } else { req.h_memory };
        let is_rusd = self.objects.iter().any(|o| {
            o.in_use
                && o.h_client == req.h_client
                && o.h_object == mem_handle
                && o.class_id == 0x00de
        });
        if !self.has_client(req.h_client) {
            req.status = NvStatus::INVALID_CLIENT.0;
        } else if !self.has_object(req.h_client, mem_handle) {
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
        } else if is_rusd {
            // RM User Shared Data (`NV00DE_RUSD`) has no kernel-to-user mapped shared page yet;
            // returning NOT_SUPPORTED triggers NVML's live GSP-RM thermal RPC fallback.
            req.status = NvStatus::NOT_SUPPORTED.0;
        } else if is_nvos33 {
            req.status = NvStatus::NOT_SUPPORTED.0;
        } else if let Some(slot) = self.dma_mappings.iter_mut().find(|m| !m.in_use) {
            let align_len = (req.length.max(0x1000).saturating_add(0xffff)) & !0xffff;
            let va = if req.dma_offset != 0 {
                req.dma_offset
            } else {
                let assigned = self.next_gpu_va;
                self.next_gpu_va = self.next_gpu_va.saturating_add(align_len);
                assigned
            };
            *slot = DmaMappingEntry {
                in_use: true,
                h_client: req.h_client,
                h_memory: req.h_memory,
                dma_offset: va,
                length: align_len,
            };
            req.dma_offset = va;
            req.status = NvStatus::OK.0;
        } else {
            req.status = NvStatus::INSUFFICIENT_RESOURCES.0;
        }
        req.encode(payload)
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    #[inline(never)]
    fn handle_unmap_memory_dma(&mut self, payload: &mut [u8]) -> Result<(), NvStatus> {
        let mut req = RmUnmapMemoryDma::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        if !self.has_client(req.h_client) {
            req.status = NvStatus::INVALID_CLIENT.0;
        } else if let Some(slot) = self.dma_mappings.iter_mut().find(|m| {
            m.in_use
                && m.h_client == req.h_client
                && m.h_memory == req.h_memory
                && m.dma_offset == req.dma_offset
        }) {
            *slot = DmaMappingEntry::empty();
            req.status = NvStatus::OK.0;
        } else {
            req.status = NvStatus::OBJECT_NOT_FOUND.0;
        }
        req.encode(payload)
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    #[inline(never)]
    fn handle_alloc_context_dma2(&mut self, payload: &mut [u8]) -> Result<(), NvStatus> {
        let mut req =
            RmAllocContextDma2::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        req.status = match self.alloc_object(
            req.h_object_parent,
            req.h_object_parent,
            req.h_object_new,
            req.h_class,
        ) {
            Ok(_) => NvStatus::OK.0,
            Err(st) => st.0,
        };
        req.encode(payload)
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    #[inline(never)]
    fn handle_bind_context_dma(&self, payload: &mut [u8]) -> Result<(), NvStatus> {
        let mut req = RmBindContextDma::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        req.status = if !self.has_client(req.h_client) {
            NvStatus::INVALID_CLIENT.0
        } else if !self.has_object(req.h_client, req.h_ctx_dma) {
            NvStatus::OBJECT_NOT_FOUND.0
        } else {
            NvStatus::OK.0
        };
        req.encode(payload)
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    #[inline(never)]
    fn handle_alloc_memory64(&mut self, payload: &mut [u8]) -> Result<(), NvStatus> {
        let mut req = RmAllocMemory64::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        req.status = match self.alloc_object(
            req.h_root,
            req.h_object_parent,
            req.h_object_new,
            req.h_class,
        ) {
            Ok(_) => NvStatus::OK.0,
            Err(st) => st.0,
        };
        req.encode(payload)
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    #[inline(never)]
    fn handle_alloc_inline(&mut self, payload: &mut [u8]) -> Result<(), NvStatus> {
        if payload.len() < RmAllocInlineHeader::SIZE {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let mut hdr = RmAllocInlineHeader::decode(&payload[..RmAllocInlineHeader::SIZE])
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        // NVAPI has this number in the place of the status. Then the size of a rights mask (0 or 4) follows, the status, the
        // mask and the parameters.
        const LONGER: u32 = 0x77fe_f81e;
        let longer = hdr.status == LONGER;
        let params_at = if longer {
            let rights = payload
                .get(24..28)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()));
            match rights {
                Some(size @ (0 | 4)) => 32 + size as usize,
                _ => return Err(NvStatus::INVALID_ARGUMENT),
            }
        } else {
            RmAllocInlineHeader::SIZE
        };
        let need = params_at
            .checked_add(hdr.params_size as usize)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        if need > payload.len() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let status = match self.alloc_object(hdr.h_root, hdr.h_parent, hdr.h_new, hdr.class) {
            Ok(h) => {
                if matches!(
                    hdr.class,
                    rm_class::NV01_ROOT | rm_class::NV01_ROOT_NON_PRIV | rm_class::NV01_ROOT_CLIENT
                ) {
                    if !longer {
                        hdr.h_root = h;
                    }
                    hdr.h_new = h;
                    if hdr.params_size >= 4 {
                        payload[params_at..params_at + 4].copy_from_slice(&h.to_le_bytes());
                    }
                }
                NvStatus::OK
            }
            Err(st) => st,
        };
        if longer {
            payload[28..32].copy_from_slice(&status.0.to_le_bytes());
        } else {
            hdr.status = status.0;
        }
        hdr.encode(&mut payload[..RmAllocInlineHeader::SIZE])
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    /// Dispatches one RM control command (`NVOS54` or inline) against a caller-marshaled parameter
    /// slice after validating `(h_client, h_object)`.
    #[inline(never)]
    pub fn dispatch_control_params(
        &self,
        identity: Option<ProbedIdentity>,
        h_client: u32,
        h_object: u32,
        cmd: u32,
        params: &mut [u8],
    ) -> NvStatus {
        if h_client != 0 && !self.has_client(h_client) {
            return NvStatus::INVALID_CLIENT;
        }
        if h_client != 0 && !self.has_object(h_client, h_object) {
            return NvStatus::OBJECT_NOT_FOUND;
        }
        if let Some(st) = self.ga10x_control(identity, h_client, h_object, cmd, params) {
            return st;
        }
        controls::dispatch_rm_control_with_gpu_id_and_vram(
            identity,
            self.gpu_id,
            self.vram_total_override(),
            cmd,
            params,
        )
    }

    #[inline(never)]
    fn handle_control_inline(
        &mut self,
        identity: Option<ProbedIdentity>,
        payload: &mut [u8],
    ) -> Result<(), NvStatus> {
        if payload.len() < RmControlInlineHeader::SIZE {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let mut hdr = RmControlInlineHeader::decode(&payload[..RmControlInlineHeader::SIZE])
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        let need = RmControlInlineHeader::SIZE
            .checked_add(hdr.params_size as usize)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        if need > payload.len() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let inline_params = &mut payload[RmControlInlineHeader::SIZE..need];
        hdr.status = stock_answers::control(identity, hdr.cmd, inline_params)
            .unwrap_or_else(|| {
                self.dispatch_control_params(
                    identity,
                    hdr.h_client,
                    hdr.h_object,
                    hdr.cmd,
                    inline_params,
                )
            })
            .0;
        hdr.encode(&mut payload[..RmControlInlineHeader::SIZE])
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    #[inline(never)]
    fn handle_kmd_or_common_escape(
        &mut self,
        escape_id: u32,
        identity: Option<ProbedIdentity>,
        payload: &mut [u8],
    ) -> Result<(), NvStatus> {
        let chip_id = identity.map_or(0x1b2, |id| id.boot_id.chip_id);
        match escape_id {
            esc_id::KMD_GET_VRAM_MEMORY_INFO => {
                if payload.len() < KmdVramMemoryInfo::SIZE {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                // Live-verified [O] on RTX 5090 stock 621.01 (KiB counters):
                let total_kb = (self.vram_total >> 10) as u32;
                let reserved_kb = 420u32 * 1024;
                let usable_kb = total_kb.saturating_sub(reserved_kb);
                let used_kb = u32::try_from(self.resident_bytes >> 10).unwrap_or(u32::MAX);
                let free_kb = usable_kb.saturating_sub(used_kb);
                let mem = KmdVramMemoryInfo {
                    total_vram_kb: total_kb,
                    usable_vram_kb: usable_kb,
                    free_vram_kb: free_kb,
                    reserved0: 0,
                    shared_sysmem_kb: 8 * 1024 * 1024, // 8 GiB baseline shared sysmem
                    reserved1: [0; 4],
                };
                mem.encode(&mut payload[..KmdVramMemoryInfo::SIZE])
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)
            }
            esc_id::KMD_QUERY_FEATURE_MASK => {
                if payload.len() < 4 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                payload[0..4]
                    .copy_from_slice(&controls::SYSTEM_FEATURES_UNLOCKED_MASK.to_le_bytes());
                Ok(())
            }
            esc_id::KMD_GET_REGISTRY_DWORD => {
                // `0x0100_0077` (0x3c B, NVDX) maps the GPU USERMODE PTIMER MMIO page into
                // user-mode VA at `buf+0x34..0x3c` (`payload[4..12]`). Returning NOT_SUPPORTED
                // cleanly triggers `nvwgf2umx`'s NULL-safe fallback instead of dereferencing
                // an invalid pointer at `+0x400`/`+0x410` during `ExecuteCommandLists`.
                if payload.len() >= 12 {
                    payload[4..12].fill(0);
                }
                Ok(())
            }
            esc_id::KMD_QUERY_REBAR_STATE | esc_id::KMD_QUERY_WDDM_CAPS => {
                if payload.len() < 4 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                payload[0..4].copy_from_slice(&1u32.to_le_bytes());
                Ok(())
            }
            esc_id::KMD_QUERY_TCC_MODE | esc_id::KMD_NVML_QUERY_POWER_STATE => {
                payload.fill(0);
                if !payload.is_empty() {
                    payload[0] = 1; // D0 / WDDM active
                }
                Ok(())
            }
            esc_id::KMD_CUDA_INIT_ADAPTER
            | esc_id::KMD_CUDA_QUERY_GPU_VA_CAPS
            | esc_id::KMD_CUDA_FREE_SYNC_OBJ
            | esc_id::KMD_CUDA_SET_CONTEXT_ATTR
            | esc_id::KMD_CUDA_QUERY_ENGINE_CAPS
            | esc_id::KMD_CUDA_RESERVE_VA
            | esc_id::KMD_CUDA_BATCH_MAP_OP
            | esc_id::KMD_CUDA_GET_STATIC_TOPOLOGY
            | esc_id::KMD_CUDA_REGISTER_RESOURCE
            | esc_id::KMD_CUDA_UNREGISTER_RESOURCE
            | esc_id::KMD_CUDA_ACQUIRE_CONTEXT
            | esc_id::KMD_CUDA_RELEASE_CONTEXT
            | esc_id::COMMON_QUERY_EVENT_STATE => {
                if payload.len() >= 4 {
                    payload[0..4].copy_from_slice(&1u32.to_le_bytes());
                }
                Ok(())
            }
            esc_id::KMD_CUDA_GET_API_VERSION => {
                if payload.len() < 4 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                payload[0..4].copy_from_slice(&12080u32.to_le_bytes()); // CUDA 12.8
                Ok(())
            }
            esc_id::KMD_CUDA_ALLOC_SYNC_OBJ => {
                if payload.len() < KmdCudaSyncObj::SIZE {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                let va = self.next_gpu_va;
                self.next_gpu_va = self.next_gpu_va.wrapping_add(0x1000);
                let sync = KmdCudaSyncObj {
                    sync_handle: 0x5100_0001,
                    flags: 1,
                    fence_gpu_va: va,
                    initial_value: 0,
                };
                sync.encode(&mut payload[..KmdCudaSyncObj::SIZE])
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)
            }
            esc_id::KMD_CUDA_GET_P2P_CAPS => {
                if payload.len() < KmdCudaP2pCaps::SIZE {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                let mut req = KmdCudaP2pCaps::decode(&payload[..KmdCudaP2pCaps::SIZE])
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                req.p2p_caps_mask = controls::P2P_CAPS_UNLOCKED_MASK;
                req.encode(&mut payload[..KmdCudaP2pCaps::SIZE])
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)
            }
            esc_id::KMD_NVML_GET_TELEMETRY => {
                if payload.len() < KmdNvmlTelemetry::SIZE {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                let tel = KmdNvmlTelemetry {
                    temp_c: 38,
                    power_mw: 42_000,
                    fan_pct: 30,
                    sm_clock_mhz: if chip_id == 0x1b2 { 2407 } else { 1530 },
                    mem_clock_mhz: if chip_id == 0x1b2 { 14000 } else { 877 },
                    power_limit_mw: if chip_id == 0x1b2 { 575_000 } else { 300_000 },
                    pcie_gen: if chip_id == 0x1b2 { 5 } else { 3 },
                    pcie_width: 16,
                    vram_used_mb: (self.resident_bytes >> 20) as u32,
                    vram_total_mb: (self.vram_total >> 20) as u32,
                    pstate: 0,
                    ecc_errors: 0,
                    reserved: [0; 6],
                };
                tel.encode(&mut payload[..KmdNvmlTelemetry::SIZE])
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)
            }
            esc_id::KMD_NVML_GET_UTILIZATION => {
                if payload.len() < KmdNvmlUtilization::SIZE {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                let util = KmdNvmlUtilization {
                    gpu_pct: 1,
                    mem_pct: 0,
                    enc_pct: 0,
                    dec_pct: 0,
                    nvenc_sessions_max: controls::NVENC_SESSIONS_UNLIMITED,
                    status: NvStatus::OK.0,
                    reserved: [0; 2],
                };
                util.encode(&mut payload[..KmdNvmlUtilization::SIZE])
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)
            }
            esc_id::COMMON_GET_PROCESS_ADAPTER_INFO => {
                if payload.len() < CommonProcessAdapterInfo::SIZE {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                let info = CommonProcessAdapterInfo {
                    adapter_id: 1,
                    gpu_id: 0x0100,
                    chip_id,
                    wddm_version: 0x3300,
                    flags: controls::SYSTEM_FEATURES_UNLOCKED_MASK,
                    reserved: [0; 38],
                };
                info.encode(&mut payload[..CommonProcessAdapterInfo::SIZE])
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)
            }
            esc_id::KMD_QUERY_REGISTRY => {
                // `nvoglv64.dll` (`0x240` B, min `0x140` B) queries optional driver registry
                // overrides; leave the output value zeroed so the UMD uses clean defaults.
                if payload.len() < 0x110 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                Ok(())
            }
            esc_id::KMD_GET_PCI_LOCATION => {
                // `nvcuda64.dll` (`0x180493640`, `0x54` B = `0x30` hdr + `0x24` payload) reads
                // `[+0x3c, +0x40, +0x44]` = payload `[+0x0c, +0x10, +0x14]` (domain, bus, device).
                if payload.len() < 0x18 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                payload.fill(0);
                let pci_bus = (self.gpu_id >> 8) & 0xff;
                payload[0x0c..0x10].copy_from_slice(&0u32.to_le_bytes()); // domain = 0
                payload[0x10..0x14].copy_from_slice(&pci_bus.to_le_bytes()); // bus = 6
                payload[0x14..0x18].copy_from_slice(&0u32.to_le_bytes()); // device = 0
                Ok(())
            }
            esc_id::KMD_GET_DEVICE_CONTEXT_HANDLE => {
                // `nvoglv64.dll` (`0x180a6755f` / `0x180a6c06a`, `0x38` B = `0x30` hdr + `8` B)
                // reads the 64-bit KMD device/context handle from payload `+0x00..+0x08`.
                if payload.len() < 8 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                let cookie = 0x0000_0001_0000_0000u64 | u64::from(self.next_client_handle);
                self.next_client_handle = self.next_client_handle.wrapping_add(1).max(0xc100_0001);
                payload[0..8].copy_from_slice(&cookie.to_le_bytes());
                Ok(())
            }
            // 0x0100_000f: KMD_GET_NODE_LIST (0x31c B total, 0x2ec B payload, used by `nvcuvid.dll` +0x6a6f).
            // Layout: payload[i*24..] = { engine_type: u32, reserved: u32, flags: u32, ... }, payload[0x2e8..0x2ec] = node_count.
            0x0100_000f => {
                write_node_list(identity, payload);
                Ok(())
            }
            0x0100_0128 => {
                if !payload.is_empty() {
                    payload[0] = 1;
                }
                Ok(())
            }
            // 0x0100_0119: KMD_NVENC_SESSION_RESERVE (0x38 B) / 0x0100_013f: KMD_NVENC_SESSION_RELEASE (0x44 B)
            // / 0x0100_0089: KMD_VIDEO_CTX_INIT (0x34 B).
            0x0100_0119 => {
                if payload.len() >= 4 {
                    payload[0..4].copy_from_slice(&1u32.to_le_bytes());
                }
                Ok(())
            }
            0x0100_013f | 0x0100_0089 => Ok(()),
            // 0x0100_0021: KMD_QUERY_RESET_COUNT (0x38 B, 8-byte payload {is_lost=0, reset_count=0}).
            0x0100_0021 | 0x0100_007c | 0x0100_0088 => {
                payload.fill(0);
                Ok(())
            }
            esc_id::KMD_QUERY_CAPS_69
            | esc_id::KMD_QUERY_GL_CAPS_A7
            | esc_id::KMD_QUERY_GL_CAPS_124 => {
                if payload.len() < 0x10 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                Ok(())
            }
            esc_id::KMD_QUERY_GL_FEATURE => {
                if payload.len() < 0x78 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                Ok(())
            }
            esc_id::KMD_CUDA_QUERY_VA_162 => {
                // `nvcuda64.dll` (`0x1804c70a3`, `0x50` B = `0x30` hdr + `0x20` B):
                // writes 64-bit GPU VA/handle to payload[0x18..0x20].
                if payload.len() < 0x20 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                let va = self.next_gpu_va;
                self.next_gpu_va = self.next_gpu_va.wrapping_add(0x0020_0000);
                payload[0x18..0x20].copy_from_slice(&va.to_le_bytes());
                Ok(())
            }
            esc_id::KMD_CUDA_QUERY_CTX_ID => {
                if payload.len() < 4 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                payload[0..4].copy_from_slice(&1u32.to_le_bytes());
                Ok(())
            }
            esc_id::KMD_D3D_SET_CTX_PROP
            | esc_id::KMD_D3D_QUERY_152
            | esc_id::KMD_D3D_QUERY_06B => {
                if payload.len() < 0x0c {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                Ok(())
            }
            esc_id::KMD_CUDA_SET_CTX_PARAM => {
                if payload.len() < 4 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                Ok(())
            }
            esc_id::COMMON_QUERY_CONTEXT_CHANNEL => {
                // `nvdxgdmal64.dll` (`0x7d` B, `0x18000acdf`): returns channel/context ID at `+0x34` (`payload[0x04..0x08]`), and
                // at `+0x50` (`payload[0x20..0x28]`) the address that OptiX needs, as at `+0xD90` of the context private data.
                if payload.len() < 0x28 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                payload[0x04..0x08].copy_from_slice(&1u32.to_le_bytes());
                // Same word as `+0xD7C` of the context private data: always 1 on stock.
                payload[0x0c..0x10].copy_from_slice(&1u32.to_le_bytes());
                payload[0x20..0x28].copy_from_slice(&crate::mmu::RAY_TRACING_PAGE.to_le_bytes());
                // Command/DMA buffer size in bytes at +0x6c (payload[0x3c..0x40]), checked >= 0x100 by nvwgf2umx.
                if payload.len() >= 0x40 {
                    payload[0x3c..0x40].copy_from_slice(&0x10000u32.to_le_bytes());
                }
                if payload.len() >= 0x44 {
                    payload[0x40..0x44].copy_from_slice(&0x4000u32.to_le_bytes());
                }
                Ok(())
            }
            esc_id::COMMON_DRS_QUERY => {
                // `nvoglv64.dll` (`0xac` B, `"NVDX"`): optional DRS/profile setting query.
                if payload.len() < 0x7c {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                Ok(())
            }
            _ => Err(NvStatus::NOT_SUPPORTED),
        }
    }

    #[inline(never)]
    fn handle_share(&self, payload: &mut [u8]) -> Result<(), NvStatus> {
        let mut req = RmShare::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        req.status = if !self.has_client(req.h_client) {
            NvStatus::INVALID_CLIENT.0
        } else if !self.has_object(req.h_client, req.h_object) {
            NvStatus::OBJECT_NOT_FOUND.0
        } else {
            NvStatus::OK.0
        };
        req.encode(payload)
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(())
    }

    /// Dispatches an REA-verified 48-byte `NvlEscapeHeader` packet in-place.
    pub fn dispatch_nvl_escape(
        &mut self,
        identity: Option<ProbedIdentity>,
        buf: &mut [u8],
    ) -> Result<usize, NvStatus> {
        if buf.len() < NVL_ESC_HEADER_BYTES {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let hdr = NvlEscapeHeader::decode(&buf[..NVL_ESC_HEADER_BYTES])
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        if !hdr.is_valid_signature() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let total_size = hdr.size as usize;
        if total_size < NVL_ESC_HEADER_BYTES || total_size > buf.len() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }

        let payload = &mut buf[NVL_ESC_HEADER_BYTES..total_size];
        let card = stock_answers::Card {
            gpu_id: self.gpu_id,
            professional: controls::is_professional(),
        };
        if let Some(answer) = stock_answers::answer(hdr.escape_id, card, payload) {
            let code = answer?;
            buf[0x2c..0x30].copy_from_slice(&code.to_le_bytes());
            return Ok(total_size);
        }
        match hdr.escape_id {
            esc_id::KMD_ADAPTER_INFO => self.handle_kmd_adapter_info(identity, payload)?,
            esc_id::KMD_GET_REGISTRY_DWORD => {
                if payload.len() < 12 {
                    return Err(NvStatus::INVALID_ARGUMENT);
                }
                if hdr.client_signature == 0x4E56_4458 || hdr.client_signature == 0x4E56_474C {
                    // `nvwgf2umx` ("NVDX") uses `0x0100_0077` to map USERMODE PTIMER MMIO
                    // at `buf+0x34..0x3c` (`payload[4..12]`); returning NULL triggers its clean
                    // fallback in `ExecuteCommandLists`.
                    payload[4..12].fill(0);
                } else {
                    // `nvcuda64` ("NV**") expects non-zero status/value at `payload[4..8]`.
                    payload[4..8].copy_from_slice(&1u32.to_le_bytes());
                    payload[8..12].copy_from_slice(&NvStatus::OK.0.to_le_bytes());
                }
            }
            0x0100_000f => write_node_list(identity, payload),
            0x0100_0128 => {
                if !payload.is_empty() {
                    payload[0] = 1;
                }
            }
            0x0100_0119 => {
                if payload.len() >= 4 {
                    payload[0..4].copy_from_slice(&1u32.to_le_bytes());
                }
            }
            0x0100_013f | 0x0100_00ba => answer_video_session(hdr.escape_id, payload),
            0x0100_0089 => {}
            0x0100_0021 => {
                payload.fill(0);
            }
            0x0100_007c | 0x0100_0088 => answer_gl_channel_query(hdr.escape_id, payload),
            esc_id::KMD_QUERY_REGISTRY
            | esc_id::KMD_GET_DRIVER_VERSION
            | esc_id::KMD_GET_PCI_LOCATION
            | esc_id::KMD_QUERY_FEATURE_MASK
            | esc_id::KMD_GET_DEVICE_CONTEXT_HANDLE
            | esc_id::KMD_QUERY_CAPS_69
            | esc_id::KMD_QUERY_GL_CAPS_A7
            | esc_id::KMD_QUERY_GL_CAPS_124
            | esc_id::KMD_QUERY_GL_FEATURE
            | esc_id::KMD_QUERY_REBAR_STATE
            | esc_id::KMD_D3D_SET_CTX_PROP
            | esc_id::KMD_D3D_QUERY_152
            | esc_id::KMD_D3D_QUERY_06B
            | esc_id::KMD_QUERY_WDDM_CAPS
            | esc_id::KMD_QUERY_TCC_MODE
            | esc_id::KMD_CUDA_INIT_ADAPTER
            | esc_id::KMD_CUDA_QUERY_GPU_VA_CAPS
            | esc_id::KMD_CUDA_ALLOC_SYNC_OBJ
            | esc_id::KMD_CUDA_FREE_SYNC_OBJ
            | esc_id::KMD_CUDA_SET_CONTEXT_ATTR
            | esc_id::KMD_CUDA_QUERY_ENGINE_CAPS
            | esc_id::KMD_CUDA_RESERVE_VA
            | esc_id::KMD_CUDA_BATCH_MAP_OP
            | esc_id::KMD_CUDA_GET_API_VERSION
            | esc_id::KMD_CUDA_QUERY_VA_162
            | esc_id::KMD_CUDA_GET_STATIC_TOPOLOGY
            | esc_id::KMD_CUDA_REGISTER_RESOURCE
            | esc_id::KMD_CUDA_UNREGISTER_RESOURCE
            | esc_id::KMD_CUDA_GET_P2P_CAPS
            | esc_id::KMD_CUDA_ACQUIRE_CONTEXT
            | esc_id::KMD_CUDA_RELEASE_CONTEXT
            | esc_id::KMD_CUDA_QUERY_CTX_ID
            | esc_id::KMD_CUDA_SET_CTX_PARAM
            | esc_id::KMD_NVML_QUERY_POWER_STATE
            | esc_id::KMD_NVML_GET_TELEMETRY
            | esc_id::KMD_NVML_GET_UTILIZATION
            | esc_id::COMMON_QUERY_CONTEXT_CHANNEL
            | esc_id::COMMON_DRS_QUERY
            | esc_id::COMMON_QUERY_EVENT_STATE
            | esc_id::COMMON_GET_PROCESS_ADAPTER_INFO => {
                self.handle_kmd_or_common_escape(hdr.escape_id, identity, payload)?
            }
            esc_id::RM_ALLOC_NVOS21 => {
                // `nvcuda64.dll` sends 32B `RmAlloc21` (NVOS21), while `621.01` `nvml.dll`
                // sends 48B `RmAlloc` (NVOS64 layout) under the same `0x05000003` opcode.
                if payload.len() == RmAlloc::SIZE {
                    let mut req =
                        RmAlloc::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                    match self.alloc_object(req.h_root, req.h_parent, req.h_new, req.class) {
                        Ok(h) => {
                            if req.h_root == 0 {
                                req.h_root = h;
                                req.h_new = h;
                            }
                            req.status = NvStatus::OK.0;
                        }
                        Err(st) => req.status = st.0,
                    }
                    req.encode(payload)
                        .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                } else {
                    let mut req =
                        RmAlloc21::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                    match self.alloc_object(req.h_root, req.h_parent, req.h_new, req.class) {
                        Ok(h) => {
                            if req.h_root == 0 {
                                req.h_root = h;
                                req.h_new = h;
                            }
                            req.status = NvStatus::OK.0;
                        }
                        Err(st) => req.status = st.0,
                    }
                    req.encode(payload)
                        .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                }
            }
            esc_id::RM_CONFIG_GET => self.handle_config_get(identity, payload)?,
            esc_id::RM_FREE => {
                let mut req = RmFree::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                req.status = self.free_object(req.h_root, req.h_object).0;
                req.encode(payload)
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
            }
            esc_id::RM_VID_HEAP_CONTROL => self.handle_vid_heap_control(payload)?,
            esc_id::RM_I2C_ACCESS => self.handle_i2c_access(payload)?,
            esc_id::RM_MAP_MEMORY => self.handle_map_memory(payload)?,
            esc_id::RM_MAP_MEMORY_DMA => self.handle_map_memory_dma(payload)?,
            esc_id::RM_UNMAP_MEMORY_DMA => self.handle_unmap_memory_dma(payload)?,
            esc_id::RM_ALLOC_CONTEXT_DMA2 => self.handle_alloc_context_dma2(payload)?,
            esc_id::RM_BIND_CONTEXT_DMA => self.handle_bind_context_dma(payload)?,
            esc_id::RM_ALLOC_MEMORY64 => self.handle_alloc_memory64(payload)?,
            esc_id::RM_ALLOC_WITH_RIGHTS => {
                let mut req = RmAlloc::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                match self.alloc_object(req.h_root, req.h_parent, req.h_new, req.class) {
                    Ok(h) => {
                        if req.h_root == 0 {
                            req.h_root = h;
                            req.h_new = h;
                        }
                        req.status = NvStatus::OK.0;
                    }
                    Err(st) => req.status = st.0,
                }
                req.encode(payload)
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
            }
            esc_id::RM_CONTROL => {
                let mut req = RmControl::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                req.status = self.handle_control(&req).0;
                req.encode(payload)
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
            }
            esc_id::RM_DUP_OBJECT => {
                let mut req =
                    RmDupObject::decode(payload).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                req.status = self.dup_object(&req).0;
                req.encode(payload)
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
            }
            esc_id::RM_ALLOC_INLINE => self.handle_alloc_inline(payload)?,
            esc_id::RM_CONTROL_INLINE => self.handle_control_inline(identity, payload)?,
            esc_id::RM_SHARE => self.handle_share(payload)?,
            id => {
                // An escape the stock driver registers and this one does not model: keep the caller's buffer and
                // report success, as `gb203-video-nodes-untested` does.
                match escape_table::lookup_stock_escape(id) {
                    Some(desc) if total_size < desc.min_size as usize => {
                        return Err(NvStatus::INVALID_ARGUMENT);
                    }
                    Some(_) => {}
                    None => {
                        return match hdr.category() {
                            EscapeCategory::Kmd | EscapeCategory::Common | EscapeCategory::Rm => {
                                Err(NvStatus::NOT_SUPPORTED)
                            }
                            EscapeCategory::Unknown(_) => Err(NvStatus::INVALID_ARGUMENT),
                        };
                    }
                }
            }
        }
        // Mark `NvlEscapeHeader+0x2c` = 1 (`NVL_ESC_STATUS_SUCCESS`) checked by `nvcuda64.dll`.
        buf[0x2c..0x30].copy_from_slice(&NVL_ESC_STATUS_SUCCESS.to_le_bytes());
        Ok(total_size)
    }

    /// Dispatches `\\.\NvAdminDevice` `DeviceIoControl(0x08DE0004)` (`IOCTL_NV_ADMIN_ENUM_ADAPTERS`,
    /// `0x88` B) observed live `[O]` on RTX 5090 stock `621.01`:
    /// - `mode == 1` (WDDM): returns `adapter_count = 1`, `adapter_ids[0] = 0x0100`
    /// - `mode == 2` (TCC): returns `adapter_count = 0`
    /// - `mode == 0`: all of them, as nvml.dll asks (stock `621.47` with three cards: count 3)
    #[inline(never)]
    pub fn dispatch_admin_enum_adapters(&self, buf: &mut [u8]) -> Result<usize, NvStatus> {
        if buf.len() < NvAdminEnumAdapters::SIZE {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let mut req = NvAdminEnumAdapters::decode(&buf[..NvAdminEnumAdapters::SIZE])
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        req.adapter_ids = [0; 32];
        if req.mode < 2 {
            req.adapter_count = 1;
            req.adapter_ids[0] = self.gpu_id;
        } else {
            req.adapter_count = 0;
        }
        req.encode(&mut buf[..NvAdminEnumAdapters::SIZE])
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        Ok(NvAdminEnumAdapters::SIZE)
    }

    /// Unwraps a `\\.\NvAdminDevice` `DeviceIoControl(0x08DE0008)` buffer (`12B prefix + NvlEscapeHeader + payload`).
    pub fn dispatch_admin_ioctl(
        &mut self,
        identity: Option<ProbedIdentity>,
        buf: &mut [u8],
    ) -> Result<usize, NvStatus> {
        if buf.len() < NvAdminIoctlHeader::SIZE + NVL_ESC_HEADER_BYTES {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let prefix = NvAdminIoctlHeader::decode(&buf[..NvAdminIoctlHeader::SIZE])
            .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
        let esc_len = prefix.escape_size as usize;
        let total = NvAdminIoctlHeader::SIZE
            .checked_add(esc_len)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        if esc_len < NVL_ESC_HEADER_BYTES || total > buf.len() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let written =
            self.dispatch_nvl_escape(identity, &mut buf[NvAdminIoctlHeader::SIZE..total])?;
        Ok(NvAdminIoctlHeader::SIZE + written)
    }
}

impl Default for RmServer {
    fn default() -> Self {
        Self::new()
    }
}

/// The video libraries' copy of the node table (escape 0x0100000f), 24 B a row: engine type, +4 present, +12 the
/// flag of the 3D and plain copy nodes, +20 page table levels; the node count is at +0x2e8.
fn write_node_list(identity: Option<ProbedIdentity>, payload: &mut [u8]) {
    const NODES: [(u32, bool, bool); 5] = [
        (1, true, true),
        (0x0b, true, true),
        (0x0c, true, true),
        (0x17, true, false),
        (0x18, true, false),
    ];
    let Some(list) = payload.get_mut(..0x2ec) else {
        return;
    };
    list.fill(0);
    // The video libraries make no use of the nodes for CUDA: every program sees the first one here.
    let video = (video::BASE_NODES..video::node_count(identity)).map(|n| {
        match video::engine(identity, n) {
            Some(e) => (e.role, true, false),
            None if n == cuda::FIRST => (cuda::ROLE, true, true),
            None => (cuda::ABSENT_ROLE, false, false),
        }
    });
    for (row, (etype, present, flag)) in list
        .as_chunks_mut::<24>()
        .0
        .iter_mut()
        .zip(NODES.into_iter().chain(video))
    {
        row[..4].copy_from_slice(&etype.to_le_bytes());
        row[4] = u8::from(present);
        row[12] = u8::from(flag);
        row[20] = 4;
    }
    list[0x2e8..].copy_from_slice(&video::node_count(identity).to_le_bytes());
}

/// `NV2080_CTRL_CMD_CE_GET_CAPS_V2`: engine, then its caps bytes.
const CE_GET_CAPS_V2: u32 = 0x2080_2a03;
/// `NV0080_CTRL_CMD_BSP_GET_CAPS_V2`.
const BSP_GET_CAPS_V2: u32 = 0x0080_1c02;
/// `NV0080_CTRL_CMD_DMA_GET_CAPS`.
const DMA_GET_CAPS_V2: u32 = 0x0080_180d;
/// `NV906F_CTRL_GET_CLASS_ENGINEID`: object handle, then class, class and engine.
const GET_CLASS_ENGINE_ID: u32 = 0x906f_0101;
/// Handle under which user mode addresses the kernel's own channel.
const KERNEL_CHANNEL: u32 = 0xff04_0000;

/// A count followed by that many words; the rest of the caller's buffer is cleared.
fn write_counted_list(params: &mut [u8], list: impl ExactSizeIterator<Item = u32>) -> NvStatus {
    let n = list.len();
    if params.len() < 4 + n * 4 {
        return NvStatus::INVALID_ARGUMENT;
    }
    params.fill(0);
    params[..4].copy_from_slice(&(n as u32).to_le_bytes());
    for (slot, v) in params[4..].as_chunks_mut::<4>().0.iter_mut().zip(list) {
        slot.copy_from_slice(&v.to_le_bytes());
    }
    NvStatus::OK
}

/// Session notes of the video libraries. Stock 621.47 clears the encoder record
/// (0x0100013f) and the result word of the decoder record (0x010000ba, sent with the
/// process ID in it) and leaves the rest of the latter alone.
fn answer_video_session(escape: u32, payload: &mut [u8]) {
    if escape == 0x0100_013f {
        payload.fill(0);
    } else if let Some(word) = payload.get_mut(0x14..0x18) {
        word.fill(0);
    }
}

/// Stock 621.47 (GB203, AD107 and GA107 agree): 0x0100007c answers one, and 0x01000088
/// returns its input word.
fn answer_gl_channel_query(escape: u32, payload: &mut [u8]) {
    if escape == 0x0100_007c {
        payload.fill(0);
        if let Some(word) = payload.get_mut(..4) {
            word.copy_from_slice(&1u32.to_le_bytes());
        }
    }
}

/// Populates a `KMTQAITYPE_UMDRIVERPRIVATE` (`Type = 0`) buffer supporting BOTH
/// R620 (`621.01`/`621.47`, `0xCDF8` B), R580 (`582.78`, `0xC115` B), and compact (`0x040D` B) UMDs
/// (`nvwgf2umx.dll`, `nvoglv64.dll`, `nvd3dumx.dll`, `nvcuda64.dll`), aligned with live `[O]` `621.01`.
pub fn fill_umdriver_private(
    identity: Option<ProbedIdentity>,
    adapter_id: u32,
    gpu_id: u32,
    out: &mut [u8],
) -> Result<(), NvStatus> {
    fill_umdriver_private_with_vram(identity, adapter_id, gpu_id, 0, out)
}

/// The temperature the board may reach and the one it is held at, in tenths of a degree, for `DXGK_ADAPTER_PERFDATACAPS`.
/// 621.47 on an RTX 3050 6GB and an RTX 4060, 621.24 on an RTX 3060 Ti; the values of nvidia-smi on an RTX 3060 for the others.
pub fn board_temperatures(identity: Option<ProbedIdentity>) -> (u32, u32) {
    match controls::chip_specs(identity).pci_device_id {
        0x2489 => (930, 830),
        0x2584 => (920, 830),
        0x2882 => (900, 830),
        _ => (950, 930),
    }
}

/// Populates a `KMTQAITYPE_UMDRIVERPRIVATE` (`Type = 0`) buffer with an optional probed VRAM
/// override (bytes; `0` selects architecture defaults).
pub fn fill_umdriver_private_with_vram(
    identity: Option<ProbedIdentity>,
    adapter_id: u32,
    gpu_id: u32,
    vram_override_bytes: u64,
    out: &mut [u8],
) -> Result<(), NvStatus> {
    let valid_size = matches!(
        out.len(),
        UMDRIVERPRIVATE_SIZE_621 | UMDRIVERPRIVATE_SIZE_582 | UMDRIVERPRIVATE_COMPACT_SIZE
    );
    if !valid_size {
        return Err(NvStatus::INVALID_ARGUMENT);
    }

    let (arch_id, impl_id, rev_id, pci_dev_id) = match identity {
        Some(id) => {
            let dev = match id.arch_family {
                crate::gpu::chip_arch::ArchFamily::Volta => 0x1db5u32,
                crate::gpu::chip_arch::ArchFamily::Turing
                | crate::gpu::chip_arch::ArchFamily::Ampere
                | crate::gpu::chip_arch::ArchFamily::Ada => {
                    u32::from(controls::chip_specs(identity).pci_device_id)
                }
                crate::gpu::chip_arch::ArchFamily::Hopper => 0x2330u32,
                _ => 0x2b85u32,
            };
            (
                id.boot_id.architecture,
                id.boot_id.implementation,
                (id.boot_id.major_rev << 4) | (id.boot_id.minor_rev & 0xf),
                dev,
            )
        }
        None => (0x1b0, 0x2, 0xa1, 0x2b85),
    };

    // Live-verified [O] compact 0x040D format does not require an NVDA/NV** input header.
    if out.len() == UMDRIVERPRIVATE_COMPACT_SIZE {
        out.fill(0);
        out[0x00..0x04].copy_from_slice(&NVL_ESC_SIGNATURE.to_le_bytes());
        out[0x04..0x08].copy_from_slice(&UMDRIVERPRIVATE_VERSION_1_4.to_le_bytes());
        out[0x08..0x0C].copy_from_slice(&(UMDRIVERPRIVATE_COMPACT_SIZE as u32).to_le_bytes());
        out[0x0C..0x10].copy_from_slice(&NVL_ESC_KMD_SIGNATURE.to_le_bytes());
        out[0x10..0x14].copy_from_slice(&2u32.to_le_bytes());
        // Engine presence bitmask at +0x1C (parsed by nvcuvid.dll +0x35ff3..+0x36170):
        // bits 0x13..0x14 = 2x NVDEC, bits 0x1B..0x1D = 3x NVENC, bit 0x2B = NVJPG0, bit 0x33 = OFA0.
        const GB202_ENGINE_MASK_LO: u64 = (1u64 << 0x13)
            | (1u64 << 0x14)
            | (1u64 << 0x1b)
            | (1u64 << 0x1c)
            | (1u64 << 0x1d)
            | (1u64 << 0x2b)
            | (1u64 << 0x33);
        out[0x1c..0x24].copy_from_slice(&GB202_ENGINE_MASK_LO.to_le_bytes());
        out[0x34..0x38].copy_from_slice(&pci_dev_id.to_le_bytes());
        out[0x38..0x3c].copy_from_slice(&arch_id.to_le_bytes());
        out[0x3c..0x40].copy_from_slice(&impl_id.to_le_bytes());
        // Compact 0x040D UMDRIVERPRIVATE class list parsed by `nvcuvid.dll` (`+0x3424`/`+0x35a00`)
        // for both `cuvidGetDecoderCaps` (NVDEC) and `nvEncodeAPI64.dll` (NVENC):
        // `+0xE9` = class count, `+0xED..` = RM class IDs.
        const COMPACT_CLASSES: [u32; 17] = [
            0x0000_0080, // NV01_DEVICE_0
            0x0000_2080, // NV20_SUBDEVICE_0
            0x0000_90f1, // FERMI_VASPACE_A
            0x0000_503b, // NV50_P2P (unlocked)
            0x0000_a0bc, // NVENC_SW_SESSION (unlocked)
            0x0000_c96f, // HOPPER_CHANNEL_GPFIFO_A (sets [rbx+88h] in nvcuvid+0x35cf6)
            0x0000_ca6f, // BLACKWELL_CHANNEL_GPFIFO_B
            0x0000_cab5, // BLACKWELL_DMA_COPY_B
            0x0000_cd97, // BLACKWELL_A (3D)
            0x0000_cec0, // BLACKWELL_COMPUTE_B
            0x0000_ceb0, // BLACKWELL_NVDEC (GB202)
            0x0000_ceb7, // BLACKWELL_NVENC (GB202)
            0x0000_ced0, // BLACKWELL_NVJPG (GB202)
            0x0000_cefa, // BLACKWELL_OFA (GB202)
            0x0000_cdb0, // ADA_NVDEC fallback
            0x0000_c9b7, // ADA_NVENC fallback
            0x0000_cdfa, // ADA_OFA fallback
        ];
        out[0x00e9..0x00ed].copy_from_slice(&(COMPACT_CLASSES.len() as u32).to_le_bytes());
        for (i, &cls) in COMPACT_CLASSES.iter().enumerate() {
            let off = 0x00ed + i * 4;
            out[off..off + 4].copy_from_slice(&cls.to_le_bytes());
        }
        stock_tables::complete_compact(controls::chip_specs(identity).pci_device_id, out);
        return Ok(());
    }

    let sig = u32::from_le_bytes(out[0x00..0x04].try_into().unwrap());
    let client_sig = u32::from_le_bytes(out[0x0C..0x10].try_into().unwrap());
    // Live Windows dxgkrnl passes a zero-initialized output buffer for KMTQAITYPE_UMDRIVERPRIVATE
    // (pInputData = NULL), while direct callers may pre-fill NVDA / NV**. Accept both.
    let valid_hdr = (sig == 0 && client_sig == 0)
        || (sig == NVL_ESC_SIGNATURE && client_sig == NVL_ESC_CLIENT_SIGNATURE);
    if !valid_hdr {
        return Err(NvStatus::INVALID_ARGUMENT);
    }

    let out_len = out.len() as u32;
    out[0x00..0x04].copy_from_slice(&NVL_ESC_SIGNATURE.to_le_bytes());
    out[0x04..0x08].copy_from_slice(&UMDRIVERPRIVATE_VERSION_1_4.to_le_bytes());
    out[0x08..0x0C].copy_from_slice(&out_len.to_le_bytes());
    // Live-verified [O] 621.01 overwrites +0x0c from "NV**" to "NVKM" and writes status=1 at +0x10.
    out[0x0C..0x10].copy_from_slice(&NVL_ESC_KMD_SIGNATURE.to_le_bytes());
    out[UMDRIVERPRIVATE_OFF_STATUS..UMDRIVERPRIVATE_OFF_STATUS + 4]
        .copy_from_slice(&1u32.to_le_bytes());

    // `+0x001C` is the 0-based WDDM GPU adapter index (`0..31`), used directly by
    // `nvoglv64.dll` (`DrvPresentBuffers+0xaf50`) to index its 32-entry adapter table.
    let gpu_instance = adapter_id.saturating_sub(1).min(31);
    out[UMDRIVERPRIVATE_OFF_ADAPTER_ID..UMDRIVERPRIVATE_OFF_ADAPTER_ID + 4]
        .copy_from_slice(&gpu_instance.to_le_bytes());
    out[UMDRIVERPRIVATE_OFF_PCI_DEV_ID..UMDRIVERPRIVATE_OFF_PCI_DEV_ID + 4]
        .copy_from_slice(&pci_dev_id.to_le_bytes());
    out[UMDRIVERPRIVATE_OFF_PCI_SUBSYS_ID..UMDRIVERPRIVATE_OFF_PCI_SUBSYS_ID + 4]
        .copy_from_slice(&controls::board_subsystem(pci_dev_id).to_le_bytes());
    out[UMDRIVERPRIVATE_OFF_PCI_REV_ID..UMDRIVERPRIVATE_OFF_PCI_REV_ID + 4]
        .copy_from_slice(&rev_id.to_le_bytes());
    let ven_dev = (pci_dev_id << 16) | 0x10de;
    out[UMDRIVERPRIVATE_OFF_PCI_VEN_DEV_ID..UMDRIVERPRIVATE_OFF_PCI_VEN_DEV_ID + 4]
        .copy_from_slice(&ven_dev.to_le_bytes());
    out[UMDRIVERPRIVATE_OFF_ARCH_ID..UMDRIVERPRIVATE_OFF_ARCH_ID + 4]
        .copy_from_slice(&arch_id.to_le_bytes());
    out[UMDRIVERPRIVATE_OFF_ARCH_ID + 4..UMDRIVERPRIVATE_OFF_ARCH_ID + 8]
        .copy_from_slice(&impl_id.to_le_bytes());
    out[UMDRIVERPRIVATE_OFF_ARCH_ID + 8..UMDRIVERPRIVATE_OFF_ARCH_ID + 12]
        .copy_from_slice(&rev_id.to_le_bytes());

    let specs = controls::chip_specs(identity);

    // NVML clock telemetry in kHz (verified via REA on `nvml.dll +0x11a8a3..+0x11a8b5`; this is
    // where nvidia-smi reads its current clocks): +0x00A8 = Graphics/SM clock (kHz),
    // +0x00AC = Memory clock (kHz), +0x00B0 = Video clock (kHz). The live PMU sample published by
    // the driver is used when there is one, else the rated values below.
    if out.len() >= 0x00b4 {
        use crate::gpu::clk_pmumon::{self, ReportedClocks};
        let (gr_khz, mem_khz, vid_khz) = match identity.map(|id| id.arch_family) {
            Some(crate::gpu::chip_arch::ArchFamily::Volta) => {
                (1_530_000u32, 877_000u32, 1_350_000u32)
            }
            Some(crate::gpu::chip_arch::ArchFamily::Turing) => {
                if specs.pci_device_id == 0x1f06 {
                    // The rated clocks of the stock reply (`+0xcc`, `+0xd0`), and its highest video clock.
                    (1_665_000u32, 7_001_000u32, 1_950_000u32)
                } else {
                    (1_815_000u32, 7_750_000u32, 1_650_000u32)
                }
            }
            Some(crate::gpu::chip_arch::ArchFamily::Ampere) => match specs.pci_device_id {
                0x2489 => (1_755_000u32, 7_001_000u32, 1_650_000u32),
                0x2584 => (1_470_000u32, 7_001_000u32, 1_320_000u32),
                _ => (1_700_000u32, 9_750_000u32, 1_650_000u32),
            },
            Some(crate::gpu::chip_arch::ArchFamily::Hopper) => {
                (1_980_000u32, 2_619_000u32, 1_650_000u32)
            }
            Some(crate::gpu::chip_arch::ArchFamily::Ada) => {
                if specs.pci_device_id == 0x2882 {
                    (2_460_000u32, 8_501_000u32, 1_950_000u32)
                } else {
                    (2_520_000u32, 10_501_000u32, 1_950_000u32)
                }
            }
            _ => (2_407_000u32, 14_001_000u32, 1_950_000u32), // GB202 RTX 5090
        };
        let c = clk_pmumon::reported(ReportedClocks {
            gr_khz,
            mem_khz,
            video_khz: vid_khz,
        });
        out[0x00a8..0x00ac].copy_from_slice(&c.gr_khz.to_le_bytes());
        out[0x00ac..0x00b0].copy_from_slice(&c.mem_khz.to_le_bytes());
        out[0x00b0..0x00b4].copy_from_slice(&c.video_khz.to_le_bytes());
        // The same three domains' highest clocks, as nvmlDeviceGetMaxClockInfo (621.47) reads them.
        if out.len() >= 0x00c0 {
            let m = clk_pmumon::reported_max();
            out[0x00b4..0x00b8].copy_from_slice(&m.gr_khz.to_le_bytes());
            out[0x00b8..0x00bc].copy_from_slice(&m.mem_khz.to_le_bytes());
            out[0x00bc..0x00c0].copy_from_slice(&m.video_khz.to_le_bytes());
        }
    }

    if out.len() >= UMDRIVERPRIVATE_OFF_BOARD_ID_B + 4 {
        // Cached `NV2080_CTRL_GR_INFO[63]` table at `+0x01EB..+0x03E3` (63 * 8B `(index, data)`),
        // read directly by `nvoglv64.dll` (`0x180a79e0d`) to serve `NV2080_CTRL_CMD_GR_GET_INFO`.
        {
            const GR_CACHE_OFF: usize = 0x01eb;
            const GR_CACHE_COUNT: usize = 63;
            for i in 0..GR_CACHE_COUNT {
                let off = GR_CACHE_OFF + i * 8;
                out[off..off + 4].copy_from_slice(&(i as u32).to_le_bytes());
                out[off + 4..off + 8].copy_from_slice(&0u32.to_le_bytes());
            }
            fill_gr_info_entries(
                identity,
                &mut out[GR_CACHE_OFF..GR_CACHE_OFF + GR_CACHE_COUNT * 8],
            );
        }
        // Cached `NV2080_CTRL_FB_INFO[69]` table at `+0x11AB..+0x13D3` (69 * 8B `(index, data)`),
        // read directly by `nvoglv64.dll` (`0x180a7a259`) to serve `NV2080_CTRL_CMD_FB_GET_INFO`.
        {
            const FB_CACHE_OFF: usize = 0x11ab;
            const FB_CACHE_COUNT: usize = 69;
            let vram_kb: u32 = if vram_override_bytes >= (64u64 << 20) {
                (vram_override_bytes >> 10) as u32
            } else {
                match identity.map(|id| id.arch_family) {
                    Some(crate::gpu::chip_arch::ArchFamily::Blackwell2) | None => 32_607 * 1024,
                    _ => specs.vram_mb * 1024,
                }
            };
            let stock = stock_tables::fb_info(specs.pci_device_id);
            for i in 0..FB_CACHE_COUNT {
                let off = FB_CACHE_OFF + i * 8;
                let idx = i as u32;
                let val: u32 = match idx {
                    _ if stock.is_some() => stock.map_or(0, |t| t.get(idx)),
                    0x00 | 0x01 | 0x13 | 0x26 => vram_kb, // RAM_SIZE / HEAP_SIZE / USABLE_SIZE (KiB)
                    0x02 => specs.ram_type,               // RAM_TYPE
                    0x05 => specs.bus_width_bits,         // BUS_WIDTH
                    0x06 => specs.fbp_count,              // PARTITION_COUNT
                    0x07 => 256, // RAM_CFG_STRAP (required by D3D12/WinML UMD)
                    0x10 => specs.l2_cache_mb * 1024 * 1024, // L2_CACHE_SIZE
                    0x15 => specs.fbp_count, // FBP_COUNT
                    _ => 0,
                };
                out[off..off + 4].copy_from_slice(&idx.to_le_bytes());
                out[off + 4..off + 8].copy_from_slice(&val.to_le_bytes());
            }
        }
        let pci_bus = (gpu_id >> 8) & 0xff;
        // Bus type at `+0x13d7` = 3 (PCI Express), checked by `nvdxgdmal64.dll` (`0x180002c43`)
        // before copying PCI domain/bus/device (`+0x1537`, `+0x144f`, `+0x1457`).
        out[0x13d7..0x13db].copy_from_slice(&3u32.to_le_bytes());
        // PCI bus / device / domain fields parsed by `nvdxgdmal64.dll` (`0x180002c8e`, `0x1800041b7`).
        out[0x144f..0x1453].copy_from_slice(&pci_bus.to_le_bytes());
        out[0x1457..0x145b].copy_from_slice(&0u32.to_le_bytes());
        out[0x1537..0x153b].copy_from_slice(&0u32.to_le_bytes());
        // Non-zero 16-byte GPU UUID at `+0x15cb` (`nvdxgdmal64.dll` `0x180002bdb`). The kernel driver puts the
        // board's own one there (`RmServer::set_board_uuid`).
        const DEFAULT_UUID: [u8; 16] = [
            0xa1, 0x69, 0xf5, 0x77, 0x17, 0x2e, 0xbb, 0xb9, 0xce, 0x7b, 0xdb, 0x1b, 0x79, 0x29,
            0xcf, 0xa2,
        ];
        out[PRIVATE_UUID..PRIVATE_UUID + 16].copy_from_slice(&DEFAULT_UUID);
        // WDDM DDI version checked at `+0x1763` by `621.01` `nvcuda64.dll` (`cmp eax, 0x2900`).
        out[0x1763..0x1767].copy_from_slice(&0x3200u32.to_le_bytes());
        out[0x18a3..0x18a7].copy_from_slice(&0u32.to_le_bytes());
        out[0x18a7..0x18ab].copy_from_slice(&pci_bus.to_le_bytes());
        out[0x18ab..0x18af].copy_from_slice(&0u32.to_le_bytes());
        out[UMDRIVERPRIVATE_OFF_GPU_COUNT..UMDRIVERPRIVATE_OFF_GPU_COUNT + 4]
            .copy_from_slice(&1u32.to_le_bytes());
        out[UMDRIVERPRIVATE_OFF_GPU_COUNT_621..UMDRIVERPRIVATE_OFF_GPU_COUNT_621 + 4]
            .copy_from_slice(&1u32.to_le_bytes());
        out[UMDRIVERPRIVATE_OFF_GPU_IDS..UMDRIVERPRIVATE_OFF_GPU_IDS + 4]
            .copy_from_slice(&gpu_id.to_le_bytes());
        out[UMDRIVERPRIVATE_OFF_BOARD_ID_A..UMDRIVERPRIVATE_OFF_BOARD_ID_A + 4]
            .copy_from_slice(&gpu_id.to_le_bytes());
        out[UMDRIVERPRIVATE_OFF_BOARD_ID_B..UMDRIVERPRIVATE_OFF_BOARD_ID_B + 4]
            .copy_from_slice(&gpu_id.to_le_bytes());
        if out.len() >= 0x3e8c {
            // Subdevice / GPU count at +0x3df8 checked by nvwgf2umx (+0x21b4fb, +0x22e484).
            out[0x3df8..0x3dfc].copy_from_slice(&1u32.to_le_bytes());
            out[0x3e84..0x3e88].copy_from_slice(&pci_bus.to_le_bytes());
            out[0x3e88..0x3e8c].copy_from_slice(&0u32.to_le_bytes());
        }
        // Cached `NV2080_CTRL_GR_GET_ZCULL_INFO` table at `+0x6fcb..+0x6ff3`,
        // read by `nvwgf2umx.dll` (`0xac6d2b`) during D3D12/D3D11 2D render-target
        // & depth-stencil creation (non-zero SubregionWidthAlignPixels/HeightAlignPixels
        // at `+0x6feb`/`+0x6fef` prevent div-by-zero in ZCull subregion setup).
        if out.len() >= 0x6ff3 {
            let mut zcull_fields: [(usize, u32); 10] = [
                (0x6fcb, 12288), // aliquotTotal
                (0x6fcf, 16),    // widthAlignPixels
                (0x6fd3, 16),    // heightAlignPixels
                (0x6fd7, 16384), // pixelSquaresByAliquots
                (0x6fdb, 32),    // zcullRegionByteMultiplier
                (0x6fdf, 32),    // zcullRegionHeaderSize
                (0x6fe3, 32),    // zcullSubregionHeaderSize
                (0x6fe7, 0),     // subregionCount
                (0x6feb, 16),    // subregionWidthAlignPixels
                (0x6fef, 16),    // subregionHeightAlignPixels
            ];
            if let Some(stock) = stock_tables::zcull_info(specs.pci_device_id) {
                for (field, val) in zcull_fields.iter_mut().zip(stock) {
                    field.1 = val;
                }
            }
            for (off, val) in zcull_fields {
                out[off..off + 4].copy_from_slice(&val.to_le_bytes());
            }
        }
        // Engine/node table parsed by `nvdxgdmal64.dll` (`0x1800036b0`) and checked by
        // `nvcuda64.dll` (`0x1804c0f00`) during `cuCtxCreate_v2`:
        // `+0x77ff`: node_count (5 parsed: 3D 1, Copy 0x0b, Paging 0x0c, Compute 0x17, Copy 0x18; table index = engine type)
        // `+0x7327 + i * 0x28`: +0x00 engine_type, +0x08 hw_queue_supported (0 = WDDM 2.0 virtual context)
        if out.len() >= 0x7803 {
            out[0x77ff..0x7803].copy_from_slice(&5u32.to_le_bytes());
            // Node 0: 3D / Graphics / Compute (engine_type = 1 -> 0x1000, +0x04 enabled = 1)
            out[0x7327..0x732b].copy_from_slice(&1u32.to_le_bytes());
            out[0x732b..0x732f].copy_from_slice(&1u32.to_le_bytes());
            out[0x732f..0x7333].copy_from_slice(&0u32.to_le_bytes());
            out[0x7333..0x7337].copy_from_slice(&0u32.to_le_bytes());
            // Node 1: Copy Engine CE0 (engine_type = 0x0b -> 0x2000, +0x04 enabled = 1)
            out[0x734f..0x7353].copy_from_slice(&0x0bu32.to_le_bytes());
            out[0x7353..0x7357].copy_from_slice(&1u32.to_le_bytes());
            out[0x7357..0x735b].copy_from_slice(&0u32.to_le_bytes());
            out[0x735b..0x735f].copy_from_slice(&0u32.to_le_bytes());
            // Node 2: Paging / Copy Engine CE1 (engine_type = 0x0c, +0x04 enabled = 1)
            out[0x7377..0x737b].copy_from_slice(&0x0cu32.to_le_bytes());
            out[0x737b..0x737f].copy_from_slice(&1u32.to_le_bytes());
            out[0x737f..0x7383].copy_from_slice(&0u32.to_le_bytes());
            out[0x7383..0x7387].copy_from_slice(&0u32.to_le_bytes());
            // Node 3: Async Compute / D3D12 Compute Queue (engine_type = 0x17, +0x04 enabled = 1)
            out[0x739f..0x73a3].copy_from_slice(&0x17u32.to_le_bytes());
            out[0x73a3..0x73a7].copy_from_slice(&1u32.to_le_bytes());
            out[0x73a7..0x73ab].copy_from_slice(&0u32.to_le_bytes());
            out[0x73ab..0x73af].copy_from_slice(&0u32.to_le_bytes());
            // Node 4: second Copy (engine_type = 0x18, +0x04 enabled = 1)
            // D3D12 picks a copy queue's node from engine type 0x18 (then 0x16): node 4 = second Copy.
            out[0x73c7..0x73cb].copy_from_slice(&0x18u32.to_le_bytes());
            out[0x73cb..0x73cf].copy_from_slice(&1u32.to_le_bytes());
            out[0x73cf..0x73d3].copy_from_slice(&0u32.to_le_bytes());
            out[0x73d3..0x73d7].copy_from_slice(&0u32.to_le_bytes());
            // Boards with stock tables: every row as stock has it (`+0x0c` a graphics class node, `+0x14` page table
            // levels, `+0x18` a node user mode copies or draws on).
            if stock_tables::engines(specs.pci_device_id).is_some() {
                let mut put = |ordinal: u32, words: [u32; 7]| {
                    let row = &mut out[0x7327 + ordinal as usize * 0x28..][..0x1c];
                    for (slot, v) in row.as_chunks_mut::<4>().0.iter_mut().zip(words) {
                        slot.copy_from_slice(&v.to_le_bytes());
                    }
                };
                put(0, [1, 1, 0, 1, 0, 4, 1]);
                put(1, [0x0b, 1, 0, 0, 0, 4, 1]);
                put(2, [0x0c, 1, 0, 0, 0, 4, 1]);
                put(3, [0x17, 1, 0, 1, 0, 4, 0]);
                put(4, [0x18, 1, 0, 1, 0, 4, 0]);
            }
            // The video nodes. Those for CUDA follow at the end.
            let nodes = video::node_count(identity);
            for n in video::BASE_NODES..nodes {
                let row = match video::engine(identity, n) {
                    Some(e) => [e.role, 1, 0, 0, 0, 4, 0],
                    None => cuda::ABSENT_ROW,
                };
                let slots = &mut out[0x7327 + n as usize * 0x28..][..0x1c];
                for (slot, v) in slots.as_chunks_mut::<4>().0.iter_mut().zip(row) {
                    slot.copy_from_slice(&v.to_le_bytes());
                }
            }
            out[0x77ff..0x7803].copy_from_slice(&nodes.to_le_bytes());
        }
    }
    if out.len() >= UMDRIVERPRIVATE_SIZE_621 {
        // Total local VRAM in bytes at `+0xb968` (`nvdxgdmal64.dll` `0x180004095` -> `cuDeviceTotalMem_v2`).
        let vram_bytes: u64 = if vram_override_bytes >= (64u64 << 20) {
            vram_override_bytes
        } else {
            match identity.map(|id| id.arch_family) {
                Some(crate::gpu::chip_arch::ArchFamily::Blackwell2) | None => {
                    32_607u64 * 1024 * 1024 // 32607 MiB matching live RTX 5090 usable VRAM
                }
                _ => u64::from(specs.vram_mb) << 20,
            }
        };
        out[0xb968..0xb970].copy_from_slice(&vram_bytes.to_le_bytes());
        // Dedicated/BAR1 & system/GART memory budget in bytes (`nvoglv64.dll` `0x180a7fd67`
        // checks `[rax + 0xB9B0]` = `UMDRIVERPRIVATE[+0xB978]` against SysMem alloc size).
        let sysmem_budget: u64 = 16u64 * 1024 * 1024 * 1024;
        out[0xb970..0xb978].copy_from_slice(&vram_bytes.to_le_bytes());
        out[0xb978..0xb980].copy_from_slice(&sysmem_budget.to_le_bytes());
        // Per-GPU submission/channel caps flags (`UMDRIVERPRIVATE[+0x1D02]`, read by `nvoglv64.dll`
        // at `0xA672DC`: `[r9+0x1D3A]`, stride `0x110` per GPU):
        // bit 7 (`0x80`) -> bit 1 (`0x02`) and bit 8 (`0x100`) -> bit 0 (`0x01`) of `[+0x31A20]`.
        for node_i in 0..8usize {
            let off = 0x1d02 + node_i * 0x110;
            out[off..off + 4].copy_from_slice(&0x0000_0180u32.to_le_bytes());
        }
        // Supported GPU RM class list at `+0xb998` (count) and `+0xb99c` (class IDs),
        // copied by `nvdxgdmal64.dll` (`0x1800040da`) and checked for compute class support
        // (`0xcec0` BLACKWELL_COMPUTE_B, `0xc5c0` TURING_COMPUTE_A, `0xc9c0`, `0xcbc0`, etc.)
        // by `nvcuda64.dll` (`0x1804bdffd`).
        let classes: &[u32] = match identity.map(|id| id.arch_family) {
            Some(crate::gpu::chip_arch::ArchFamily::Volta) => {
                &[0xc3c0, 0xc397, 0xc3b5, 0xc36f, 0x90f1, 0x2080, 0x0080]
            }
            Some(crate::gpu::chip_arch::ArchFamily::Turing) => &[
                0xc5c0, 0xc597, 0xc5b5, 0xc46f, 0xc461, 0x902d, 0xa140, 0x90f1, 0x2080, 0x0080,
                0xa0bc, 0xc4b0,
            ],
            Some(crate::gpu::chip_arch::ArchFamily::Ampere) => &[
                0xc7c0, 0xc797, 0xc7b5, 0xc6b5, 0xc56f, 0x902d, 0xa140, 0x90f1, 0x2080, 0x0080,
                0xa0bc, 0xc6b0,
            ],
            Some(crate::gpu::chip_arch::ArchFamily::Hopper) => {
                &[0xcbc0, 0xcb97, 0xc8b5, 0xc86f, 0x90f1, 0x2080, 0x0080]
            }
            Some(crate::gpu::chip_arch::ArchFamily::Ada) => {
                // Stock 621.47 (AD102, AD107) lists c7b5/c56f, not c8b5/c86f; D3D needs 902d and a140 (issue #105).
                &[
                    0xc9c0, 0xc997, 0xc7b5, 0xc56f, 0x902d, 0xa140, 0x90f1, 0x2080, 0x0080, 0xa0bc,
                    0xc9b0,
                ]
            }
            _ => &[
                0xcec0, 0xce97, 0xcab5, 0xca6f, 0xceb5, 0xc96f, 0x902d, 0xa140, 0x90f1, 0x2080,
                0x0080, 0xa0bc, 0xd1b0, 0xcfb0, 0xceb0, 0xd1b7, 0xcfb7, 0xceb7, 0xcefa, 0xc9d1,
            ],
        };
        out[0xb998..0xb99c].copy_from_slice(&(classes.len() as u32).to_le_bytes());
        for (i, &cls) in classes.iter().enumerate() {
            let off = 0xb99c + i * 4;
            out[off..off + 4].copy_from_slice(&cls.to_le_bytes());
        }
        // D3D12 / WDDM 2.x enable flags checked by `nvwgf2umx!OpenAdapter12` and `GetCaps(D3D12_OPTIONS)`:
        // - `+0x189f` bit 31: virtual addressing / tiled resources capability
        // - `+0xcc9c != 0`: TiledResourcesTier 3/4 (required for FL 12_0 / 12_1 / 12_2)
        // - `+0xcca4 != 0`, `+0xccb4 != 0`: D3D12 adapter enable
        // - `+0xccf4 != 0`: ResourceHeapTier 2
        // Internal shader/SM architecture IDs read by nvwgf2umx.dll / nvgpucomp64.dll during D3D init:
        // - +0x024f: SM architecture version (e.g. 0x0705=Turing, 0x0806=Ampere, 0x0809=Ada, 0x0900=Hopper, 0x0A04=Blackwell2)
        // - +0x1893: shader binary ISA arch (verified in 621.47 nvgpucomp64: 0x6001=Turing SM_75, 0x7001=GA100 SM_80, 0x7002=GA102 SM_86, 0x9004=GB202 SM_120)
        let (sm_arch_id, shader_isa_id): (u32, u32) = match identity.map(|id| id.arch_family) {
            Some(crate::gpu::chip_arch::ArchFamily::Volta) => (0x0700, 0x7000),
            Some(crate::gpu::chip_arch::ArchFamily::Turing) => (0x0705, 0x6001),
            Some(crate::gpu::chip_arch::ArchFamily::Ampere) => {
                let isa = if specs.cc_minor == 0 { 0x7001 } else { 0x7002 };
                (((specs.cc_major << 8) | specs.cc_minor), isa)
            }
            // 0x7005 in the stock 621.47 blob of an AD102 (issue #105) and an AD107.
            Some(crate::gpu::chip_arch::ArchFamily::Ada) => (0x0809, 0x7005),
            Some(crate::gpu::chip_arch::ArchFamily::Hopper) => (0x0900, 0x9001),
            _ => (0x0a04, 0x9004),
        };
        let sm_count = specs.sm_count;
        let warps_per_sm = (specs.max_threads_per_sm / 32).max(32);
        out[0x022f..0x0233].copy_from_slice(&sm_count.to_le_bytes());
        out[0x024f..0x0253].copy_from_slice(&sm_arch_id.to_le_bytes());
        out[0x0257..0x025b].copy_from_slice(&warps_per_sm.to_le_bytes());
        // GR info 0x1c (PES per GPC), 0x1d (lanes) and 0x20 (SMs per TPC): boards with a stock table have both from there.
        let measured = stock_tables::gr_info(specs.pci_device_id).is_some();
        if !measured {
            out[0x02cf..0x02d3].copy_from_slice(&1u32.to_le_bytes());
            // +0x02d7: TotalLaneCount (D3D12DDICAPS_TYPE_SHADER, read by nvwgf2umx+0x5f5ea5). A Turing SM has 64
            // lanes (0x880 for the 34 SMs of the RTX 2060 SUPER on stock), a later one 128.
            let turing = identity
                .is_some_and(|id| id.arch_family == crate::gpu::chip_arch::ArchFamily::Turing);
            let total_lanes = sm_count.saturating_mul(if turing { 64 } else { 128 });
            out[0x02d7..0x02db].copy_from_slice(&total_lanes.to_le_bytes());
            out[0x02ef..0x02f3].copy_from_slice(&1u32.to_le_bytes());
        }
        // Cached `NV2080_CTRL_BUS_INFO` table (`0x34` = 52 entries of `(index: u32, data: u32)`)
        // at `+0x13d3..+0x1573`, read directly by `nvoglv64.dll` (`DrvPresentBuffers+0x1b145`)
        // to service `NV2080_CTRL_CMD_BUS_GET_INFO_V2` (`0x2080_1823`) without a kernel roundtrip.
        // Entry `0x0d` (`GPU_GART_SIZE` in MiB) MUST be non-zero so `nvBaseAllocator` initializes
        // non-zero system-memory/pushbuffer pool capacity during `vkCreateDevice`.
        let stock = stock_tables::bus_info(specs.pci_device_id);
        for idx in 0u32..52u32 {
            let off = 0x13d3 + (idx as usize) * 8;
            let val: u32 = match idx {
                _ if idx != 0x0f && stock.is_some() => stock.map_or(0, |t| t.get(idx)),
                0x00 => 0x03,                 // BUS_TYPE = PCI_EXPRESS
                0x01 => specs.pcie_lanes,     // PCIE_GPU_LINK_LINECAPS (x16)
                0x02 => specs.pcie_gen,       // PCIE_GEN
                0x03 => 0x0000_000f,          // P2P caps unlocked
                0x0b => 0x01,                 // COHERENT_DMA_FLAGS
                0x0c => 0x01,                 // NONCOHERENT_DMA_FLAGS
                0x0d => 0x0001_0000,          // GPU_GART_SIZE = 64 GiB (in MiB)
                0x0f => (gpu_id >> 8) & 0xff, // BUS_NUMBER (e.g. PCI bus 6)
                0x32 => 0x00,                 // GPU_GART_SIZE_HI
                _ => 0,
            };
            out[off..off + 4].copy_from_slice(&idx.to_le_bytes());
            out[off + 4..off + 8].copy_from_slice(&val.to_le_bytes());
        }
        out[0x1893..0x1897].copy_from_slice(&shader_isa_id.to_le_bytes());
        // +0x189f bit 31 is CacheCoherent (read by nvwgf2umx+0x5f6734); must be 0 for discrete non-UMA GPUs.
        out[0x189f..0x18a3].copy_from_slice(&0u32.to_le_bytes());
        out[0xcc9c..0xcca0].copy_from_slice(&1u32.to_le_bytes());
        out[0xcca4..0xcca8].copy_from_slice(&1u32.to_le_bytes());
        out[0xccb4..0xccb8].copy_from_slice(&1u32.to_le_bytes());
        out[0xccf4..0xccf8].copy_from_slice(&1u32.to_le_bytes());
        // UTF-16LE adapter name at `+0xccf8` (`nvdxgdmal64.dll` `0x180003b5a`, max 63 chars).
        let name = specs.name.strip_suffix(b"\0").unwrap_or(specs.name);
        out[0xccf8..0xcd78].fill(0);
        for (i, &b) in name.iter().take(63).enumerate() {
            let off = 0xccf8 + i * 2;
            out[off] = b;
            out[off + 1] = 0;
        }
        // ASCII branch string at `+0xcd78` (`nvdxgdmal64.dll` `0x180003bb3`, < 32 bytes).
        const BRANCH: &[u8] = b"r620_97-3\0";
        out[0xcd78..0xcd78 + BRANCH.len()].copy_from_slice(BRANCH);
        stock_tables::complete_private(specs.pci_device_id, out);
        cuda::name_node(0, out);
    }
    if out.len() >= UMDRIVERPRIVATE_OFF_DRV_VER_621 + 4 {
        out[UMDRIVERPRIVATE_OFF_DRV_VER_621..UMDRIVERPRIVATE_OFF_DRV_VER_621 + 4]
            .copy_from_slice(&62147u32.to_le_bytes());
    }
    Ok(())
}

/// Populates exact WDK `DXGK_GPUMMUCAPS` (`DXGKQAITYPE_GPUMMUCAPS = 13`, `0x18` B).
/// Uses 4-level 47-bit (`9+9+8+9+12`) CPU-virtual page tables matching native Blackwell (`GB202`)
/// `GMMU_FMT_VERSION_3` (`PD2 -> PD1 -> dual PD0 (256x16B) -> PT_4K (512x8B)`), wrapped under
/// static per-process `PD4[0] -> PD3[0] -> WDDM PD2`.
pub fn fill_gpu_mmu_caps(
    _identity: Option<ProbedIdentity>,
    out: &mut [u8],
) -> Result<(), NvStatus> {
    if out.len() < QueryGpuMmuCaps::SIZE {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    let mmu = QueryGpuMmuCaps {
        flags: 0x11, // ReadOnlyMemorySupported (bit 0) | CacheCoherentMemorySupported (bit 4)
        page_table_update_mode: 0, // DXGK_PAGETABLEUPDATE_CPU_VIRTUAL
        va_bit_count: 47,
        leaf_page_table_size_64k: 0,
        page_table_level_count: 4,
        legacy_behaviors: 0,
    };
    mmu.encode(&mut out[..QueryGpuMmuCaps::SIZE])
        .map_err(|_| NvStatus::INVALID_ARGUMENT)
}

/// Populates exact WDK `DXGK_PAGE_TABLE_LEVEL_DESC` (`DXGKQAITYPE_PAGETABLELEVELDESC = 14`, `0x14` B)
/// matching native Blackwell `GMMU_FMT_VERSION_3` 47-bit hierarchy in implicit system memory (`SegmentId = 0`):
/// - Level 0 (`PT_4K`): 9 index bits (`[20:12]`, 512 x 8 B = 4 KiB)
/// - Level 1 (`PD0` dual PDE): 8 index bits (`[28:21]`, 256 x 16 B = 4 KiB)
/// - Level 2 (`PD1`): 9 index bits (`[37:29]`, 512 x 8 B = 4 KiB)
/// - Level 3 (`PD2` root): 9 index bits (`[46:38]`, 512 x 8 B = 4 KiB)
pub fn fill_page_table_level_desc(level_index: u16, out: &mut [u8]) -> Result<(), NvStatus> {
    fill_page_table_level_desc_ex(level_index, false, out)
}

/// WDDM segment id of the CPU-visible local VRAM segment (`fill_segment_descriptor4` index 0).
pub const VRAM_SEGMENT_ID: u32 = 1;

/// Same as [`fill_page_table_level_desc`], optionally placing the two lowest levels (level 0
/// `PT_4K` and level 1 dual `PD0`) in the CPU-visible VRAM segment instead of host memory.
///
/// Those are the tables the GMMU reads on nearly every TLB miss. Kept in host memory they are
/// fetched over PCIe on each miss, which on a Thunderbolt/USB4 eGPU (~1-2 us round trip) cut
/// large-buffer copy bandwidth from ~1.25 TB/s to ~420 GB/s once the working set exceeded TLB
/// reach (measured on RTX 5090 over USB4). The upper levels (`PD1`, root `PD2`) stay in host
/// memory: they are few, cached by the GMMU PDE cache, and the KMD's `PD4 -> PD3 -> PD2` wiring
/// keys address spaces by the root's host physical address. The paging process keeps all levels
/// in host memory.
pub fn fill_page_table_level_desc_ex(
    level_index: u16,
    leaf_tables_in_vram: bool,
    out: &mut [u8],
) -> Result<(), NvStatus> {
    if out.len() < 0x14 || level_index >= 4 {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    out.fill(0);
    let idx_bits: u32 = if level_index == 1 { 8 } else { 9 };
    // +0x00: PageTableIndexBitCount (9, 8, 9, 9 + 12 = 47 VA bits)
    out[0x00..0x04].copy_from_slice(&idx_bits.to_le_bytes());
    // +0x04: PageTableSegmentId: 0 (implicit CPU-accessible system memory segment), or the
    // CPU-visible VRAM segment for levels 0/1 when `leaf_tables_in_vram`.
    let pt_segment: u32 = if leaf_tables_in_vram && level_index <= 1 {
        VRAM_SEGMENT_ID
    } else {
        0
    };
    out[0x04..0x08].copy_from_slice(&pt_segment.to_le_bytes());
    // +0x08: PagingProcessPageTableSegmentId = 0 (implicit system memory segment)
    out[0x08..0x0c].copy_from_slice(&0u32.to_le_bytes());
    // +0x0c: PageTableSizeInBytes = 4096 (512*8B or 256*16B)
    out[0x0c..0x10].copy_from_slice(&0x1000u32.to_le_bytes());
    // +0x10: PageTableAlignmentInBytes = 4096
    out[0x10..0x14].copy_from_slice(&0x1000u32.to_le_bytes());
    Ok(())
}

/// Populates WDDM 2.7 / 3.0 / 3.2 extended capability structs (`HwSch`, `WorkGraphs`, `Paravirt`).
/// Live-verified `[O]` on RTX 5090 stock `621.01`: `KMTQAITYPE_WDDM_2_7_CAPS` returns `0x0000_000b`.
pub fn fill_wddm_ext_caps(out: &mut [u8]) -> Result<(), NvStatus> {
    if out.len() < 4 {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    out.fill(0);
    out[0..4].copy_from_slice(&0x0000_000bu32.to_le_bytes());
    Ok(())
}

/// Populates exact WDK `DXGK_NODEMETADATA` (`0x4a` B) for `DxgkDdiGetNodeMetadata`:
/// `+0x00` `EngineType`, `+0x04` `FriendlyName[32]` (UTF-16LE), `+0x44` `Flags`, `+0x48` `GpuMmuSupported`.
pub fn fill_node_metadata(
    identity: Option<ProbedIdentity>,
    node_ordinal: u32,
    out: &mut [u8],
) -> Result<(), NvStatus> {
    if out.len() < 16 {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    out.fill(0);
    // DXGK_ENGINE_TYPE: 0 = other, 1 = 3D, 2 = video decode, 3 = video encode, 6 = copy. As on stock only an engine of another
    // type has a name; Windows has names for the rest.
    let video = video::engine(identity, node_ordinal);
    let (eng_type, name): (u32, &[u8]) = match node_ordinal {
        _ if video.is_some() => video.map(|e| (e.kind, e.name)).unwrap(),
        0 => (1, b""),
        1 | 2 => (6, b""),
        3 => (0, b"Graphics_1"),
        4 => (0, b"Compute_1"),
        n if cuda::index(n).is_some() => (0, b"Cuda"),
        // Stock's type for an engine the board does not have.
        _ => (7, b""),
    };
    out[0..4].copy_from_slice(&eng_type.to_le_bytes());
    if out.len() >= 0x44 {
        for (i, &ch) in name.iter().take(31).enumerate() {
            let off = 4 + i * 2;
            out[off] = ch;
            out[off + 1] = 0;
        }
    }
    if out.len() >= 0x49 {
        // +0x48: GpuMmuSupported = TRUE
        out[0x48] = 1;
    }
    Ok(())
}

/// Populates exact x64 WDK `DXGK_DRIVERCAPS` (`DXGKQAITYPE_DRIVERCAPS = 1`, `0x23c..0x250` B).
/// Offsets compiler-verified against WDK `10.0.28000.0\shared\d3dkmddi.h`.
pub fn fill_driver_caps_baseline(out: &mut [u8]) -> Result<(), NvStatus> {
    if out.len() < 0x154 {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    out.fill(0);
    // +0x000: HighestAcceptableAddress (48-bit positive physical address ceiling)
    out[0x000..0x008].copy_from_slice(&0x0000_FFFF_FFFF_FFFFu64.to_le_bytes());
    // +0x008: MaxAllocationListSlotId
    out[0x008..0x00C].copy_from_slice(&0x1000u32.to_le_bytes());
    // +0x010: ApertureSegmentCommitLimit (8 GiB shared system memory commit ceiling)
    out[0x010..0x018].copy_from_slice(&0x0000_0002_0000_0000u64.to_le_bytes());
    // +0x018: MaxPointerWidth / +0x01c: MaxPointerHeight / +0x020: PointerCaps (Monochrome|Color)
    out[0x018..0x01C].copy_from_slice(&64u32.to_le_bytes());
    out[0x01C..0x020].copy_from_slice(&64u32.to_le_bytes());
    out[0x020..0x024].copy_from_slice(&0x3u32.to_le_bytes());
    // +0x038: MaxQueuedFlipOnVSync = 1, +0x03c: FlipCaps (FlipOnVSyncMmIo bit 1 = 0x2)
    out[0x038..0x03C].copy_from_slice(&1u32.to_le_bytes());
    out[0x03C..0x040].copy_from_slice(&0x2u32.to_le_bytes());
    // +0x040: SchedulingCaps (MultiEngineAware|PreemptionAware|NoDmaPatching|CancelCommandAware = 0x1d)
    out[0x040..0x044].copy_from_slice(&0x1du32.to_le_bytes());
    // +0x044: MemoryManagementCaps (DedicatedPagingEngine bit 1 | VirtualAddressingSupported bit 5 | GpuMmuSupported bit 6 = 0x62),
    // CrossAdapterResource (0x10, 621.47 14195e42e): a window whose program draws with this card is on the monitor of another
    // card, and ParavirtualizationSupported (0x400): without it dxgkrnl does not show the card to WSL 2 and Hyper-V.
    out[0x044..0x048].copy_from_slice(&0x0000_0476u32.to_le_bytes());
    // +0x048: MemoryManagementCaps.PagingNode = 2 (dedicated paging node separate from user Copy node 1)
    out[0x048..0x04C].copy_from_slice(&2u32.to_le_bytes());
    // +0x04c: GpuEngineTopology.NbAsymetricProcessingNodes = 5 (3D, Copy, Paging, Compute, Copy for D3D12 copy queues)
    out[0x04C..0x050].copy_from_slice(&5u32.to_le_bytes());
    // +0x150: WDDMVersion = DXGKDDI_WDDMv2_6 (0x2600, enables AllowNotZeroed + ADAPTERPERFDATA)
    out[0x150..0x154].copy_from_slice(&0x2600u32.to_le_bytes());
    if out.len() >= 0x218 {
        // +0x210: GraphicsPreemptionGranularity = DMA_BUFFER_BOUNDARY (100)
        // +0x214: ComputePreemptionGranularity  = DMA_BUFFER_BOUNDARY (100)
        out[0x210..0x214].copy_from_slice(&100u32.to_le_bytes());
        out[0x214..0x218].copy_from_slice(&100u32.to_le_bytes());
    }
    if out.len() >= 0x219 {
        // +0x218: SupportNonVGA = TRUE (secondary GPU alongside VirtIO fallback display)
        out[0x218] = 1;
    }
    if out.len() >= 0x21b {
        // +0x21a: SupportPerEngineTDR, as stock. Only then Windows asks `DxgkDdiQueryEngineStatus` before it ends a long job.
        // Without it, every CUDA kernel of more than about 3 seconds was reset (seen by Olifff on an RTX 4090).
        out[0x21a] = 1;
    }
    if out.len() >= 0x220 {
        // +0x21f: HybridDiscrete. 621.47 reports it for all three cards of a desktop PC whose monitors are on the Intel GPU
        // (D3DKMTQueryAdapterInfo, ADAPTERTYPE = 0x2313): DXGI presents a window across the two GPUs then.
        out[0x21f] = 1;
    }
    if out.len() >= 0x239 {
        // +0x228, +0x230: InternalGpuVirtualAddressRangeStart and InternalGpuVirtualAddressRangeEnd (621.47 14195e2f1..312: 0
        // and 2^40 - 1). Windows takes the addresses of its own DMA buffers and staging surfaces from there. An entry of
        // a GPFIFO has room for 40 bits, and the last 256 GiB of them belong to this driver.
        out[0x230..0x238].copy_from_slice(&(crate::mmu::DRIVER_WINDOW.start - 1).to_le_bytes());
        // +0x238: SupportSurpriseRemoval = TRUE
        out[0x238] = 1;
    }
    Ok(())
}

/// Populates exact x64 WDK `DXGK_QUERYSEGMENTOUT4` (`DXGKQAITYPE_QUERYSEGMENT4 = 11`, `0x28` B)
/// header (`NbSegment = 1`: segment 1 = local VRAM; `PagingBufferSegmentId = 0` = implicit system memory,
/// `PagingBufferSize = 64 KiB`). WDDM 2.0 `VirtualAddressingSupported` uses implicit system memory
/// (`SegmentId = 0`) rather than legacy aperture segments.
pub fn fill_query_segment4_header(out: &mut [u8]) -> Result<(), NvStatus> {
    if out.len() < 0x28 {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    // +0x00: NbSegment = 2 (Segment 1 = local VRAM BAR1; Segment 2 = coherent SysMem Aperture)
    out[0x00..0x04].copy_from_slice(&2u32.to_le_bytes());
    // +0x10: PagingBufferSegmentId = 2 (coherent SysMem aperture segment). 0 makes VIDMM build the paging
    // buffer with no allocation object, and dxgmms2 InitPagingProcessVaSpace dereferences it (0x7E on Server
    // 2022 20348 and Windows 10 19044; same fix as upstream PR #56).
    out[0x10..0x14].copy_from_slice(&2u32.to_le_bytes());
    // +0x14: PagingBufferSize = 64 KiB
    out[0x14..0x18].copy_from_slice(&0x1_0000u32.to_le_bytes());
    // +0x18: PagingBufferPrivateDataSize = 0
    out[0x18..0x1C].copy_from_slice(&0u32.to_le_bytes());
    // +0x20: Preserve caller stride (`0x58` on WDDM 2.0, `0x60`/`0x68` on newer OS builds); set 0x58 only if 0.
    let cur_stride = u64::from_le_bytes(out[0x20..0x28].try_into().unwrap());
    if cur_stride == 0 {
        out[0x20..0x28].copy_from_slice(&0x58u64.to_le_bytes());
    }
    Ok(())
}

/// Populates one x64 WDK `DXGK_SEGMENTDESCRIPTOR4` entry (`0x58`..`0x68` B):
/// - `seg_index == 0` (SegmentId 1): Local VRAM segment backed by live PCIe BAR1
/// - `seg_index == 1` (SegmentId 2): Shared system memory segment (`PopulatedFromSystemMemory | NonLocalBudgetGroup`)
///
/// `vram_size` is the size of the local VRAM segment (see
/// [`crate::gpu::vram_layout::vram_segment_size`]); 0 keeps the previous fixed size (BAR1 capped
/// at 30 GiB).
pub fn fill_segment_descriptor4(
    seg_index: u32,
    bar1_phys: u64,
    bar1_size: u64,
    vram_size: u64,
    out: &mut [u8],
) -> Result<(), NvStatus> {
    fill_segment_descriptor4_at(seg_index, bar1_phys, bar1_size, 0, vram_size, out)
}

/// [`fill_segment_descriptor4`] with segment 0 starting at VRAM offset `vram_base` (GPU physical `BaseAddress`,
/// CPU address `bar1_phys + vram_base`, size shortened by `vram_base`): keeps WDDM out of VRAM that GSP-RM
/// reserves below its free heap (GA106: 0..0x031c_ffff). `vram_base` must be below the segment size.
pub fn fill_segment_descriptor4_at(
    seg_index: u32,
    bar1_phys: u64,
    bar1_size: u64,
    vram_base: u64,
    vram_size: u64,
    out: &mut [u8],
) -> Result<(), NvStatus> {
    if out.len() < 0x58 {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    out.fill(0);
    match seg_index {
        0 => {
            // CpuVisible (0x4) | LocalBudgetGroup (0x80000)
            let flags: u32 = if bar1_phys != 0 && bar1_size >= 0x10_0000 {
                0x0008_0004
            } else {
                0x0008_0000
            };
            // VRAM below the GSP-RM regions at the top of the frame buffer (WPR2, FRTS, heaps).
            // Without a known layout: BAR1 capped at 30 GiB, which also stays below them.
            let sz: u64 = if vram_size != 0 {
                vram_size
            } else if bar1_size >= 0x10_0000 {
                bar1_size.min(crate::gpu::vram_layout::LEGACY_VRAM_SEGMENT_CAP)
            } else {
                0x1000_0000
            };
            if vram_base >= sz {
                return Err(NvStatus::INVALID_ARGUMENT);
            }
            let cpu = if bar1_phys != 0 {
                bar1_phys + vram_base
            } else {
                0
            };
            out[0x00..0x04].copy_from_slice(&flags.to_le_bytes());
            out[0x08..0x10].copy_from_slice(&vram_base.to_le_bytes());
            out[0x10..0x18].copy_from_slice(&(sz - vram_base).to_le_bytes());
            out[0x18..0x20].copy_from_slice(&0u64.to_le_bytes());
            out[0x28..0x30].copy_from_slice(&cpu.to_le_bytes());
        }
        1 => {
            // Aperture (0x1) | CacheCoherent (0x10) | NonLocalBudgetGroup (0x100000).
            // Under WDDM 2.0 GpuMmuSupported without AccessedPhysically, VidMm automatically
            // upgrades allocations targeting this aperture segment to implicit system memory
            // (SegmentId = 0) with real host physical PFNs, including ExistingSysMem.
            let flags: u32 = 0x0010_0011;
            let sz: u64 = 0x0000_0002_0000_0000; // 8 GiB shared system memory aperture
            out[0x00..0x04].copy_from_slice(&flags.to_le_bytes());
            out[0x08..0x10].copy_from_slice(&0u64.to_le_bytes());
            out[0x10..0x18].copy_from_slice(&sz.to_le_bytes());
            out[0x18..0x20].copy_from_slice(&sz.to_le_bytes());
            out[0x28..0x30].copy_from_slice(&0u64.to_le_bytes());
        }
        _ => return Err(NvStatus::INVALID_ARGUMENT),
    }
    Ok(())
}

/// Stateless/top-level escape entry point for `DxgkDdiEscape` (dispatches both `NVDA` and `NVWN`).
/// Live GSP-RM RPC transport hook used by `RmServer` when GSP-RM is online.
pub trait GspRpcForwarder {
    /// Sends an RPC `function` with in/out `payload` over the GSP-RM ring and returns
    /// the RPC's `NvStatus` result, updating `payload` in-place with the reply bytes.
    fn forward_rpc(&mut self, function: u32, payload: &mut [u8]) -> Result<NvStatus, NvStatus>;
}

/// Concrete `#![forbid(unsafe_code)]` GSP-RM ring forwarder built over `send_rpc_fragmented_620`
/// and `recv_rpc_reassembled_620` (`CONTINUATION_RECORD` `0x47` capable).
pub struct GspRingForwarder<'a, H: GspBootHost> {
    pub host: &'a mut H,
    pub indices: &'a mut RingIndices,
    pub cmdq_ring: &'a mut [u8],
    pub msgq_ring: &'a mut [u8],
    pub scratch: &'a mut [u8],
    pub max_rpc_bytes: usize,
    pub max_poll_iters: u32,
}

impl<H: GspBootHost> GspRpcForwarder for GspRingForwarder<'_, H> {
    #[inline(never)]
    fn forward_rpc(&mut self, function: u32, payload: &mut [u8]) -> Result<NvStatus, NvStatus> {
        let max_chunk = self
            .max_rpc_bytes
            .max(RPC_HEADER_BYTES + 64)
            .min(MSG_PAGE_BYTES.saturating_sub(0x38));
        let (start_seq, _pkts) = send_rpc_fragmented_620(
            self.host,
            self.indices,
            PRIMARY_QUEUE_ID,
            self.cmdq_ring,
            self.scratch,
            function,
            payload,
            0,
            max_chunk,
        )?;
        self.host.step_device(self.cmdq_ring, self.msgq_ring);
        for _ in 0..self.max_poll_iters.max(1) {
            match recv_rpc_reassembled_620(
                self.host,
                self.indices,
                PRIMARY_QUEUE_ID,
                self.msgq_ring,
                self.scratch,
                function,
                start_seq,
                payload,
            ) {
                Ok((st, _n)) => return Ok(st),
                Err(NvStatus::TIMEOUT) => {
                    self.host.step_device(self.cmdq_ring, self.msgq_ring);
                }
                Err(e) => return Err(e),
            }
        }
        Err(NvStatus::TIMEOUT)
    }
}

/// Dispatches an REA-verified 48-byte `NvlEscapeHeader` packet in-place, optionally forwarding
/// flat `RM_ALLOC`/`RM_CONTROL`/`RM_FREE`/`MAP_MEMORY_DMA`/`UNMAP_MEMORY_DMA` over live GSP-RM.
#[inline(never)]
pub fn dispatch_nvl_escape_with_gsp(
    server: &mut RmServer,
    identity: Option<ProbedIdentity>,
    mut gsp: Option<&mut dyn GspRpcForwarder>,
    buf: &mut [u8],
) -> Result<usize, NvStatus> {
    if buf.len() < NVL_ESC_HEADER_BYTES {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    let hdr = NvlEscapeHeader::decode(&buf[..NVL_ESC_HEADER_BYTES])
        .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
    if !hdr.is_valid_signature() {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    let total_size = hdr.size as usize;
    if total_size < NVL_ESC_HEADER_BYTES || total_size > buf.len() {
        return Err(NvStatus::INVALID_ARGUMENT);
    }

    let abi = identity.map_or(GspAbiVersion::R620, |id| id.gsp_abi);

    // First execute local state/unlock handling so client/object tables remain authoritative.
    let written = server.dispatch_nvl_escape(identity, buf)?;

    // If a live GSP-RM ring is online, forward supported flat RPCs while keeping pointer controls
    // (`gsp_pointer_controls::holds_user_pointer`) strictly CPU-RM local.
    if let Some(ref mut fwd) = gsp {
        let payload = &mut buf[NVL_ESC_HEADER_BYTES..total_size];
        match hdr.escape_id {
            esc_id::RM_ALLOC_INLINE => {
                if payload.len() >= RmAllocInlineHeader::SIZE {
                    let st = fwd.forward_rpc(gsp_func::GSP_RM_ALLOC, payload)?;
                    if let Ok(mut ah) =
                        RmAllocInlineHeader::decode(&payload[..RmAllocInlineHeader::SIZE])
                    {
                        ah.status = st.0;
                        let _ = ah.encode(&mut payload[..RmAllocInlineHeader::SIZE]);
                    }
                }
            }
            esc_id::RM_CONTROL_INLINE => {
                if payload.len() >= RmControlInlineHeader::SIZE {
                    if let Ok(mut ch) =
                        RmControlInlineHeader::decode(&payload[..RmControlInlineHeader::SIZE])
                    {
                        // Only forward flat controls when local unlock controls returned NOT_SUPPORTED
                        // or when the control is flat and not pointer-bearing.
                        let local_answered = ch.status == NvStatus::OK.0;
                        if !local_answered && gsp_pointer_controls::forwards_flat(abi, ch.cmd) {
                            let need = RmControlInlineHeader::SIZE + ch.params_size as usize;
                            if need <= payload.len() {
                                let st = fwd.forward_rpc(
                                    gsp_func::GSP_RM_CONTROL,
                                    &mut payload[RmControlInlineHeader::SIZE..need],
                                )?;
                                ch.status = st.0;
                                let _ = ch.encode(&mut payload[..RmControlInlineHeader::SIZE]);
                            }
                        }
                    }
                }
            }
            esc_id::RM_FREE => {
                let _ = fwd.forward_rpc(gsp_func::FREE, payload)?;
            }
            esc_id::RM_MAP_MEMORY_DMA => {
                let _ = fwd.forward_rpc(gsp_func::MAP_MEMORY_DMA, payload)?;
            }
            esc_id::RM_UNMAP_MEMORY_DMA => {
                let _ = fwd.forward_rpc(gsp_func::UNMAP_MEMORY_DMA, payload)?;
            }
            _ => {}
        }
    }
    Ok(written)
}

/// Top-level WDDM `DxgkDdiEscape` dispatcher with optional live GSP-RM RPC forwarding.
pub fn dispatch_escape_with_gsp(
    server: &mut RmServer,
    identity: Option<ProbedIdentity>,
    gsp: Option<&mut dyn GspRpcForwarder>,
    buf: &mut [u8],
) -> Result<usize, NvStatus> {
    if buf.len() < 4 {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    let sig = u32::from_le_bytes(buf[0..4].try_into().unwrap());
    if sig == NVL_ESC_SIGNATURE {
        dispatch_nvl_escape_with_gsp(server, identity, gsp, buf)
    } else if sig == NVWIN_ESCAPE_MAGIC {
        dispatch_native_escape(identity, buf)
    } else {
        Err(NvStatus::NOT_SUPPORTED)
    }
}

pub fn dispatch_escape(
    server: &mut RmServer,
    identity: Option<ProbedIdentity>,
    buf: &mut [u8],
) -> Result<usize, NvStatus> {
    dispatch_escape_with_gsp(server, identity, None, buf)
}

/// Dispatches an internal `nvdriver-windows` diagnostic escape buffer in-place.
pub fn dispatch_native_escape(
    identity: Option<ProbedIdentity>,
    buf: &mut [u8],
) -> Result<usize, NvStatus> {
    if buf.len() < EscapeHeader::SIZE {
        return Err(NvStatus::INVALID_ARGUMENT);
    }

    let mut hdr =
        EscapeHeader::decode(&buf[..EscapeHeader::SIZE]).map_err(|_| NvStatus::INVALID_ARGUMENT)?;
    if hdr.magic != NVWIN_ESCAPE_MAGIC {
        return Err(NvStatus::NOT_SUPPORTED);
    }

    let op = NativeEscapeOp::from_raw(hdr.op).ok_or(NvStatus::NOT_SUPPORTED)?;
    let payload = &mut buf[EscapeHeader::SIZE..];

    let written = match op {
        NativeEscapeOp::QueryVersion => {
            let n = DRIVER_VERSION.len().min(payload.len());
            payload[..n].copy_from_slice(&DRIVER_VERSION[..n]);
            hdr.payload_size = n as u32;
            hdr.status = NvStatus::OK.0;
            n
        }
        NativeEscapeOp::QueryChipIdentity => {
            if payload.len() < 16 {
                return Err(NvStatus::INVALID_ARGUMENT);
            }
            let Some(id) = identity else {
                hdr.status = NvStatus::OBJECT_NOT_FOUND.0;
                hdr.payload_size = 0;
                hdr.encode(&mut buf[..EscapeHeader::SIZE])
                    .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
                return Ok(EscapeHeader::SIZE);
            };
            payload[0..4].copy_from_slice(&id.boot0.to_le_bytes());
            payload[4..8].copy_from_slice(&id.boot42.to_le_bytes());
            payload[8..12].copy_from_slice(&id.boot_id.chip_id.to_le_bytes());
            payload[12..16].copy_from_slice(&(id.arch_family as u32).to_le_bytes());
            hdr.payload_size = 16;
            hdr.status = NvStatus::OK.0;
            16
        }
        NativeEscapeOp::RmAlloc | NativeEscapeOp::RmControl | NativeEscapeOp::RmFree => {
            hdr.payload_size = 0;
            hdr.status = NvStatus::NOT_SUPPORTED.0;
            0
        }
    };

    hdr.encode(&mut buf[..EscapeHeader::SIZE])
        .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
    Ok(EscapeHeader::SIZE + written)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::gpu::chip_arch::{ArchFamily, BootId};
    use crate::gpu::gsp_boot::GspAbiVersion;
    use nv_win_abi::wddm::NVL_ESC_VERSION_1_2;
    use std::vec;

    /// A new client of `process`, made through `device`.
    fn made_by(srv: &mut RmServer, process: u64, device: u64) -> Result<u32, NvStatus> {
        srv.with_caller(Caller { process, device }, |s| s.alloc_root(0))
    }

    /// The first request of NVAPI, with the words of a recording on 621.47.
    #[test]
    fn nvapi_makes_its_client_with_a_longer_header() {
        let mut srv = std::boxed::Box::new(RmServer::new());
        let mut packet = vec![0u8; 0x54];
        make_nvl_hdr(esc_id::RM_ALLOC_INLINE, 0x54)
            .encode(&mut packet[..0x30])
            .unwrap();
        let put = |p: &mut [u8], at: usize, v: u32| {
            p[at..at + 4].copy_from_slice(&v.to_le_bytes());
        };
        let word = |p: &[u8], at: usize| u32::from_le_bytes(p[at..at + 4].try_into().unwrap());
        for (at, v) in [(0x3c, 0x41), (0x40, 4), (0x44, 0x77fe_f81e)] {
            put(&mut packet, at, v);
        }
        srv.dispatch_nvl_escape(None, &mut packet).unwrap();
        let client = word(&packet, 0x50);
        assert!(client != 0 && srv.has_client(client));
        let answer = [0x30, 0x34, 0x38, 0x3c, 0x40, 0x44, 0x48, 0x4c].map(|at| word(&packet, at));
        assert_eq!(answer, [0, 0, client, 0x41, 4, 0x77fe_f81e, 0, 0]);
        // A device for a client that is not there: only the status changes.
        let mut packet = vec![0u8; 0x88];
        make_nvl_hdr(esc_id::RM_ALLOC_INLINE, 0x88)
            .encode(&mut packet[..0x30])
            .unwrap();
        let device = [(0x30, client + 9), (0x34, client + 9), (0x38, 0xb100_0000)];
        let rest = [(0x3c, 0x80), (0x40, 0x38), (0x44, 0x77fe_f81e), (0x50, 5)];
        for (at, v) in device.into_iter().chain(rest) {
            put(&mut packet, at, v);
        }
        let before = packet.clone();
        srv.dispatch_nvl_escape(None, &mut packet).unwrap();
        assert_eq!(word(&packet, 0x4c), NvStatus::INVALID_CLIENT.0);
        assert_eq!(packet[0x30..0x4c], before[0x30..0x4c]);
        assert_eq!(packet[0x50..], before[0x50..]);
    }

    #[test]
    fn a_process_that_ends_leaves_nothing_behind() {
        let mut srv = std::boxed::Box::new(RmServer::new());
        let a = made_by(&mut srv, 100, 0).unwrap();
        let b = made_by(&mut srv, 200, 0).unwrap();
        let adopted = 0xc1d4_0001;
        srv.with_caller(Caller::process(100), |s| s.adopt_client(adopted));
        srv.alloc_object(a, a, 0x5c00_0001, rm_class::NV01_DEVICE_0)
            .unwrap();
        srv.alloc_object(b, b, 0x5c00_0001, rm_class::NV01_DEVICE_0)
            .unwrap();
        assert_eq!(srv.release_process_clients(100), 2);
        assert!(!srv.has_client(a) && !srv.has_client(adopted));
        assert!(!srv.has_object(a, 0x5c00_0001) && srv.has_object(b, 0x5c00_0001));
        assert_eq!(srv.release_process_clients(100), 0);
        assert_eq!(srv.release_process_clients(0), 0);
    }

    #[test]
    fn a_full_table_never_takes_the_client_of_a_running_program() {
        let mut srv = std::boxed::Box::new(RmServer::new());
        let first = srv.alloc_root(0).unwrap(); // nobody is known to use this one
        let kept: std::vec::Vec<u32> = (1..MAX_CLIENTS as u64)
            .map(|process| made_by(&mut srv, process, 0).unwrap())
            .collect();
        let last = made_by(&mut srv, 9000, 0).unwrap();
        assert!(!srv.has_client(first) && srv.has_client(last));
        let refused = made_by(&mut srv, 9001, 0);
        assert_eq!(refused, Err(NvStatus::INSUFFICIENT_RESOURCES));
        assert_eq!(srv.client_census().0, MAX_CLIENTS);
        assert!(kept.iter().all(|&c| srv.has_client(c)));
        assert_eq!(srv.release_process_clients(9000), 1);
        assert!(made_by(&mut srv, 9001, 0).is_ok());
    }

    /// NVML ends with its devices and never frees its client.
    #[test]
    fn a_monitor_can_open_nvml_for_ever() {
        let mut srv = std::boxed::Box::new(RmServer::new());
        let other = made_by(&mut srv, 5, 0x5000).unwrap();
        let mut last = 0;
        for i in 0..3 * MAX_OBJECTS as u64 {
            let device = 0x10_0000 + i;
            last = made_by(&mut srv, 7, device).unwrap();
            for object in 1..=3 {
                srv.alloc_object(last, last, object, rm_class::NV01_DEVICE_0)
                    .unwrap();
            }
            srv.device_gone(device);
        }
        assert!(srv.has_client(other) && srv.has_client(last) && srv.has_object(last, 3));
        let (used, process, most) = srv.client_census();
        assert!(used <= MAX_CLIENTS && process == 7 && most == used - 1);
        assert_eq!(srv.release_process_clients(7), most);
        assert!(srv.objects.iter().all(|o| !o.in_use));
    }

    /// The same for the second and third card: NVML asks them without a device, so nobody says when it is closed.
    #[test]
    fn a_monitor_can_open_nvml_for_ever_without_a_device() {
        let mut srv = std::boxed::Box::new(RmServer::new());
        let others: std::vec::Vec<u32> = (100..200u64)
            .map(|process| made_by(&mut srv, process, 0).unwrap())
            .collect();
        // The program keeps one client in use, and one that came through a device that is still open.
        let kept = made_by(&mut srv, 7, 0).unwrap();
        let through = made_by(&mut srv, 7, 0x7000).unwrap();
        let mut last = 0;
        for i in 0..3 * MAX_CLIENTS as u32 {
            last = made_by(&mut srv, 7, 0).unwrap();
            srv.alloc_object(last, last, 1, rm_class::NV01_DEVICE_0)
                .unwrap();
            if i % 16 == 0 {
                srv.note_use(kept);
            }
        }
        assert!([kept, through, last].iter().all(|&c| srv.has_client(c)));
        assert!(others.iter().all(|&c| srv.has_client(c)));
        let (used, process, most) = srv.client_census();
        assert_eq!((used, process, most), (MAX_CLIENTS, 7, MAX_CLIENTS - 100));
        // Another program gets a place, too.
        assert!(made_by(&mut srv, 8, 0).is_ok());
    }

    /// Two programs that share the table: nobody can tell whose clients are left behind.
    #[test]
    fn half_of_the_places_are_not_a_crowd() {
        let mut srv = std::boxed::Box::new(RmServer::new());
        for i in 0..MAX_CLIENTS as u64 {
            made_by(&mut srv, 1 + i % 2, 0).unwrap();
        }
        let refused = made_by(&mut srv, 3, 0);
        assert_eq!(refused, Err(NvStatus::INSUFFICIENT_RESOURCES));
    }

    /// A client of another image comes back when it is used again, so it goes before one that was made here. Not while it
    /// has objects here.
    #[test]
    fn adopted_clients_go_first() {
        let mut srv = std::boxed::Box::new(RmServer::new());
        let own = made_by(&mut srv, 1, 0).unwrap();
        for i in 0..MAX_CLIENTS as u32 - 1 {
            srv.with_caller(Caller::process(2), |s| s.adopt_client(0xc1d4_0001 + i));
        }
        srv.alloc_object(0xc1d4_0001, 0xc1d4_0001, 1, rm_class::NV01_DEVICE_0)
            .unwrap();
        let new = made_by(&mut srv, 3, 0).unwrap();
        assert!([own, new, 0xc1d4_0001].iter().all(|&c| srv.has_client(c)));
        assert!(!srv.has_client(0xc1d4_0002) && srv.has_client(0xc1d4_0003));
    }

    #[test]
    fn handles_stay_in_the_range_of_the_image() {
        let mut srv = std::boxed::Box::new(RmServer::new());
        srv.set_client_range(2);
        let first = srv.alloc_root(0).unwrap();
        assert_eq!(first, 0xc1d8_0001);
        srv.next_client_handle = 0xc1db_ffff;
        assert_eq!(srv.alloc_root(0), Ok(0xc1db_ffff));
        assert_eq!(srv.alloc_root(0), Ok(0xc1d8_0002), "the first one is taken");
    }

    #[test]
    fn rm_server_alloc_dup_control_free_over_admin_ioctl() {
        let mut srv = RmServer::new();

        // 1. AllocRoot via 0x05000003 wrapped in 12B NvAdminIoctlHeader (0x5c bytes)
        let mut alloc_root_buf = [0u8; 0x5c];
        NvAdminIoctlHeader {
            adapter_id: 1,
            flags: 0,
            escape_size: 0x50,
        }
        .encode(&mut alloc_root_buf[..12])
        .unwrap();
        NvlEscapeHeader {
            signature: NVL_ESC_SIGNATURE,
            version: NVL_ESC_VERSION_1_2,
            size: 0x50,
            client_signature: NVL_ESC_CLIENT_SIGNATURE,
            escape_id: esc_id::RM_ALLOC_NVOS21,
            reserved0: [0; 3],
            context_id: 0,
            reserved1: [0; 3],
        }
        .encode(&mut alloc_root_buf[12..12 + 0x30])
        .unwrap();
        RmAlloc21 {
            h_root: 0,
            h_parent: 0,
            h_new: 0,
            class: rm_class::NV01_ROOT_CLIENT,
            params: 0,
            status: 0,
            _pad: 0,
        }
        .encode(&mut alloc_root_buf[12 + 0x30..0x5c])
        .unwrap();

        let written = srv.dispatch_admin_ioctl(None, &mut alloc_root_buf).unwrap();
        assert_eq!(written, 0x5c);
        let root_resp = RmAlloc21::decode(&alloc_root_buf[12 + 0x30..0x5c]).unwrap();
        assert_eq!(root_resp.status, NvStatus::OK.0);
        let h_client = root_resp.h_root;
        assert_ne!(h_client, 0);

        // 2. Alloc NV01_DEVICE_0 via 0x05000021 (NVOS64)
        let mut alloc_dev_buf = [0u8; 0x60];
        NvlEscapeHeader {
            signature: NVL_ESC_SIGNATURE,
            version: NVL_ESC_VERSION_1_2,
            size: 0x60,
            client_signature: NVL_ESC_CLIENT_SIGNATURE,
            escape_id: esc_id::RM_ALLOC_WITH_RIGHTS,
            reserved0: [0; 3],
            context_id: 0,
            reserved1: [0; 3],
        }
        .encode(&mut alloc_dev_buf[..0x30])
        .unwrap();
        RmAlloc {
            h_root: h_client,
            h_parent: h_client,
            h_new: 0x1001,
            class: rm_class::NV01_DEVICE_0,
            params: 0,
            rights: 0,
            params_size: 0,
            flags: 0,
            status: 0,
        }
        .encode(&mut alloc_dev_buf[0x30..0x60])
        .unwrap();

        srv.dispatch_nvl_escape(None, &mut alloc_dev_buf).unwrap();
        let dev_resp = RmAlloc::decode(&alloc_dev_buf[0x30..0x60]).unwrap();
        assert_eq!(dev_resp.status, NvStatus::OK.0);

        // 3. Free client root via 0x0500000c (NVOS00)
        let mut free_buf = [0u8; 0x40];
        NvlEscapeHeader {
            signature: NVL_ESC_SIGNATURE,
            version: NVL_ESC_VERSION_1_2,
            size: 0x40,
            client_signature: NVL_ESC_CLIENT_SIGNATURE,
            escape_id: esc_id::RM_FREE,
            reserved0: [0; 3],
            context_id: 0,
            reserved1: [0; 3],
        }
        .encode(&mut free_buf[..0x30])
        .unwrap();
        RmFree {
            h_root: h_client,
            h_parent: h_client,
            h_object: h_client,
            status: 0,
        }
        .encode(&mut free_buf[0x30..0x40])
        .unwrap();
        srv.dispatch_nvl_escape(None, &mut free_buf).unwrap();
        let free_resp = RmFree::decode(&free_buf[0x30..0x40]).unwrap();
        assert_eq!(free_resp.status, NvStatus::OK.0);
    }

    #[test]
    fn fills_umdriver_private_for_gb202() {
        let boot42 = (0x1b2 << 20) | (0xa << 16) | (0x1 << 12);
        let id = ProbedIdentity {
            boot0: 0,
            boot42,
            boot_id: BootId::decode(0, boot42),
            arch_family: ArchFamily::Blackwell2,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        };
        let mut out = vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        out[0..4].copy_from_slice(&NVL_ESC_SIGNATURE.to_le_bytes());
        out[0x0c..0x10].copy_from_slice(&NVL_ESC_CLIENT_SIGNATURE.to_le_bytes());

        fill_umdriver_private(Some(id), 1, 0x0100, &mut out).unwrap();
        assert_eq!(u32::from_le_bytes(out[0x1c..0x20].try_into().unwrap()), 0);
        assert_eq!(
            u32::from_le_bytes(out[0x3df8..0x3dfc].try_into().unwrap()),
            1
        );
        assert_eq!(
            u32::from_le_bytes(out[0x3e04..0x3e08].try_into().unwrap()),
            0x0100
        );
    }

    #[test]
    fn a_context_learns_the_page_for_ray_tracing() {
        let mut srv = RmServer::new();
        let mut packet = [0u8; 0x7d];
        let words = [
            (0, NVL_ESC_SIGNATURE),
            (4, 0x1_0002),
            (8, 0x7d),
            (0xc, NVL_ESC_CLIENT_SIGNATURE),
            (0x10, esc_id::COMMON_QUERY_CONTEXT_CHANNEL),
        ];
        for (at, v) in words {
            packet[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        dispatch_escape(&mut srv, None, &mut packet).unwrap();
        let page = u64::from_le_bytes(packet[0x50..0x58].try_into().unwrap());
        assert_eq!(page, crate::mmu::RAY_TRACING_PAGE);
        assert!(crate::mmu::DRIVER_WINDOW.contains(&page) && page % 0x1_0000 == 0);
        // The channel is valid, as on stock.
        assert_eq!(packet[0x3c..0x40], [1, 0, 0, 0]);
    }

    fn make_nvl_hdr(escape_id: u32, size: u32) -> NvlEscapeHeader {
        NvlEscapeHeader {
            signature: NVL_ESC_SIGNATURE,
            version: NVL_ESC_VERSION_1_2,
            size,
            client_signature: NVL_ESC_CLIENT_SIGNATURE,
            escape_id,
            reserved0: [0; 3],
            context_id: 0,
            reserved1: [0; 3],
        }
    }

    #[test]
    fn wave5_full_rm_0500_and_kmd_adapter_info_escapes() {
        let mut srv = RmServer::new();
        let boot42 = (0x1b2 << 20) | (0xa << 16) | (0x1 << 12);
        let gb202 = ProbedIdentity {
            boot0: 0,
            boot42,
            boot_id: BootId::decode(0, boot42),
            arch_family: ArchFamily::Blackwell2,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        };

        // 1. 0x01000001 KMD_ADAPTER_INFO (0xc0 B over D3DKMTEscape)
        let mut kmd_buf = [0u8; 0xc0];
        make_nvl_hdr(esc_id::KMD_ADAPTER_INFO, 0xc0)
            .encode(&mut kmd_buf[..0x30])
            .unwrap();
        assert_eq!(
            srv.dispatch_nvl_escape(Some(gb202), &mut kmd_buf).unwrap(),
            0xc0
        );
        assert_eq!(
            u32::from_le_bytes(kmd_buf[0x2c..0x30].try_into().unwrap()),
            NVL_ESC_STATUS_SUCCESS
        );
        let kmd_info = KmdAdapterInfo::decode(&kmd_buf[0x30..0xc0]).unwrap();
        assert_eq!(kmd_info.driver_version_num, 62147);
        assert!(kmd_info.branch_name.starts_with(b"r620_97-3\0"));
        assert!(kmd_info
            .adapter_name
            .starts_with(b"NVIDIA GeForce RTX 5090\0"));

        // 2. 0x0500002a RM_ALLOC_INLINE for NV01_ROOT_CLIENT (0x4c B = 0x30 + 0x18 + 4)
        let mut alloc_inline = [0u8; 0x4c];
        make_nvl_hdr(esc_id::RM_ALLOC_INLINE, 0x4c)
            .encode(&mut alloc_inline[..0x30])
            .unwrap();
        RmAllocInlineHeader {
            h_root: 0,
            h_parent: 0,
            h_new: 0,
            class: rm_class::NV01_ROOT_CLIENT,
            params_size: 4,
            status: 0,
        }
        .encode(&mut alloc_inline[0x30..0x48])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut alloc_inline)
            .unwrap();
        let h_client = u32::from_le_bytes(alloc_inline[0x48..0x4c].try_into().unwrap());
        assert_ne!(h_client, 0);

        // 3. 0x0500000b RM_CONFIG_GET (0x44 B)
        let mut cfg_buf = [0u8; 0x44];
        make_nvl_hdr(esc_id::RM_CONFIG_GET, 0x44)
            .encode(&mut cfg_buf[..0x30])
            .unwrap();
        RmConfigGet {
            h_client,
            h_device: 0x1001,
            index: 1,
            value: 0,
            status: 0,
        }
        .encode(&mut cfg_buf[0x30..0x44])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut cfg_buf).unwrap();
        let cfg_resp = RmConfigGet::decode(&cfg_buf[0x30..0x44]).unwrap();
        assert_eq!(cfg_resp.status, NvStatus::OK.0);
        assert_eq!(cfg_resp.value, 0x1b2);

        // 4. 0x05000010 RM_VID_HEAP_CONTROL (0xe8 B)
        let mut heap_buf = [0u8; 0xe8];
        make_nvl_hdr(esc_id::RM_VID_HEAP_CONTROL, 0xe8)
            .encode(&mut heap_buf[..0x30])
            .unwrap();
        heap_buf[0x30..0x34].copy_from_slice(&h_client.to_le_bytes());
        heap_buf[0x38..0x3c].copy_from_slice(&2u32.to_le_bytes()); // ALLOC_SIZE
        heap_buf[0x68..0x70].copy_from_slice(&(0x10_0000u64).to_le_bytes());
        srv.dispatch_nvl_escape(Some(gb202), &mut heap_buf).unwrap();
        let heap_resp = RmVidHeapControl::decode(&heap_buf[0x30..0xe8]).unwrap();
        assert_eq!(heap_resp.status, NvStatus::OK.0);
        assert_eq!(heap_resp.total, 32u64 << 30);
        assert_eq!(heap_resp.free, (32u64 << 30) - 0x10_0000);

        // 5. 0x05000020 RM_ALLOC_MEMORY64 + 0x05000018 RM_MAP_MEMORY + 0x0500001b/1c DMA map/unmap
        let mut mem_buf = [0u8; 0x70];
        make_nvl_hdr(esc_id::RM_ALLOC_MEMORY64, 0x70)
            .encode(&mut mem_buf[..0x30])
            .unwrap();
        RmAllocMemory64 {
            h_root: h_client,
            h_object_parent: h_client,
            h_object_new: 0x3001,
            h_class: 0x0040,
            flags: 0,
            _pad0: 0,
            p_memory: 0,
            limit: 0x1_0000,
            reserved0: 0,
            reserved1: 0,
            status: 0,
            _pad1: 0,
        }
        .encode(&mut mem_buf[0x30..0x70])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut mem_buf).unwrap();
        assert_eq!(
            RmAllocMemory64::decode(&mem_buf[0x30..0x70])
                .unwrap()
                .status,
            NvStatus::OK.0
        );

        let mut map_dma = [0u8; 0x60];
        make_nvl_hdr(esc_id::RM_MAP_MEMORY_DMA, 0x60)
            .encode(&mut map_dma[..0x30])
            .unwrap();
        RmMapMemoryDma {
            h_client,
            h_device: h_client,
            h_dma: 0x4001,
            h_memory: 0x3001,
            offset: 0,
            length: 0x1_0000,
            dma_offset: 0,
            status: 0,
            flags: 0,
        }
        .encode(&mut map_dma[0x30..0x60])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut map_dma).unwrap();
        let dma_resp = RmMapMemoryDma::decode(&map_dma[0x30..0x60]).unwrap();
        assert_eq!(dma_resp.status, NvStatus::OK.0);
        assert!(dma_resp.dma_offset >= GPU_VA_BASE);

        let mut unmap_dma = [0u8; 0x50];
        make_nvl_hdr(esc_id::RM_UNMAP_MEMORY_DMA, 0x50)
            .encode(&mut unmap_dma[..0x30])
            .unwrap();
        RmUnmapMemoryDma {
            h_client,
            h_device: h_client,
            h_dma: 0x4001,
            h_memory: 0x3001,
            dma_offset: dma_resp.dma_offset,
            status: 0,
            flags: 0,
        }
        .encode(&mut unmap_dma[0x30..0x50])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut unmap_dma)
            .unwrap();
        assert_eq!(
            RmUnmapMemoryDma::decode(&unmap_dma[0x30..0x50])
                .unwrap()
                .status,
            NvStatus::OK.0
        );

        // 6. 0x0500001d ALLOC_CONTEXT_DMA2 + 0x0500001e BIND_CONTEXT_DMA + 0x0500002c SHARE
        let mut ctx_buf = [0u8; 0x68];
        make_nvl_hdr(esc_id::RM_ALLOC_CONTEXT_DMA2, 0x68)
            .encode(&mut ctx_buf[..0x30])
            .unwrap();
        RmAllocContextDma2 {
            h_object_parent: h_client,
            h_sub_device: 0,
            h_object_new: 0x5001,
            h_class: 0x0002,
            flags: 0,
            selector: 0,
            h_memory: 0x3001,
            _pad0: 0,
            offset: 0,
            limit: 0x1_0000,
            status: 0,
            _pad1: 0,
        }
        .encode(&mut ctx_buf[0x30..0x68])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut ctx_buf).unwrap();
        assert_eq!(
            RmAllocContextDma2::decode(&ctx_buf[0x30..0x68])
                .unwrap()
                .status,
            NvStatus::OK.0
        );

        let mut bind_buf = [0u8; 0x40];
        make_nvl_hdr(esc_id::RM_BIND_CONTEXT_DMA, 0x40)
            .encode(&mut bind_buf[..0x30])
            .unwrap();
        RmBindContextDma {
            h_client,
            h_channel: 0x6001,
            h_ctx_dma: 0x5001,
            status: 0,
        }
        .encode(&mut bind_buf[0x30..0x40])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut bind_buf).unwrap();
        assert_eq!(
            RmBindContextDma::decode(&bind_buf[0x30..0x40])
                .unwrap()
                .status,
            NvStatus::OK.0
        );

        let mut share_buf = [0u8; 0x48];
        make_nvl_hdr(esc_id::RM_SHARE, 0x48)
            .encode(&mut share_buf[..0x30])
            .unwrap();
        RmShare {
            h_client,
            h_object: 0x3001,
            share_policy: 1,
            status: 0,
            _pad: 0,
        }
        .encode(&mut share_buf[0x30..0x48])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut share_buf)
            .unwrap();
        assert_eq!(
            RmShare::decode(&share_buf[0x30..0x48]).unwrap().status,
            NvStatus::OK.0
        );
    }

    #[test]
    fn wave6_rm_controls_for_gb202_and_gv100_preserve_unlocks() {
        use controls::{
            cmd, NVENC_SESSIONS_UNLIMITED, P2P_CAPS_UNLOCKED_MASK, SYSTEM_FEATURES_UNLOCKED_MASK,
        };

        let mut srv = RmServer::new();
        let gb202_boot42 = (0x1b2 << 20) | (0xa << 16) | (0x1 << 12);
        let gb202 = ProbedIdentity {
            boot0: 0,
            boot42: gb202_boot42,
            boot_id: BootId::decode(0, gb202_boot42),
            arch_family: ArchFamily::Blackwell2,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        };
        let gv100_boot0 = (0x140 << 20) | (0xa << 4) | 0x1;
        let gv100_boot42 = (0x140 << 20) | (0xa << 16) | (0x1 << 12);
        let gv100 = ProbedIdentity {
            boot0: gv100_boot0,
            boot42: gv100_boot42,
            boot_id: BootId::decode(gv100_boot0, gv100_boot42),
            arch_family: ArchFamily::Volta,
            gsp_abi: GspAbiVersion::R580,
            gsp_firmware: None,
        };

        // Allocate client via 0x0500002a RM_ALLOC_INLINE
        let mut root = [0u8; 0x4c];
        make_nvl_hdr(esc_id::RM_ALLOC_INLINE, 0x4c)
            .encode(&mut root[..0x30])
            .unwrap();
        RmAllocInlineHeader {
            h_root: 0,
            h_parent: 0,
            h_new: 0,
            class: rm_class::NV01_ROOT_CLIENT,
            params_size: 4,
            status: 0,
        }
        .encode(&mut root[0x30..0x48])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut root).unwrap();
        let h_client = u32::from_le_bytes(root[0x48..0x4c].try_into().unwrap());

        let run_ctrl = |srv: &mut RmServer, id: ProbedIdentity, c: u32, params: &mut [u8]| {
            let total = 0x30 + RmControlInlineHeader::SIZE + params.len();
            let mut pkt = vec![0u8; total];
            make_nvl_hdr(esc_id::RM_CONTROL_INLINE, total as u32)
                .encode(&mut pkt[..0x30])
                .unwrap();
            RmControlInlineHeader {
                h_client,
                h_object: h_client,
                cmd: c,
                params_size: params.len() as u32,
                status: 0,
            }
            .encode(&mut pkt[0x30..0x44])
            .unwrap();
            pkt[0x44..total].copy_from_slice(params);
            srv.dispatch_nvl_escape(Some(id), &mut pkt).unwrap();
            let rsp = RmControlInlineHeader::decode(&pkt[0x30..0x44]).unwrap();
            assert_eq!(rsp.status, NvStatus::OK.0);
            params.copy_from_slice(&pkt[0x44..total]);
        };

        // 1. Unlocked P2P + system features
        let mut p2p = [0u8; 16];
        run_ctrl(
            &mut srv,
            gb202,
            cmd::NV0000_CTRL_CMD_SYSTEM_GET_P2P_CAPS_V2,
            &mut p2p,
        );
        assert_eq!(
            u32::from_le_bytes(p2p[8..12].try_into().unwrap()),
            P2P_CAPS_UNLOCKED_MASK
        );

        let mut feat = [0u8; 4];
        run_ctrl(
            &mut srv,
            gb202,
            cmd::NV0000_CTRL_CMD_SYSTEM_GET_FEATURES,
            &mut feat,
        );
        assert_eq!(u32::from_le_bytes(feat), SYSTEM_FEATURES_UNLOCKED_MASK);

        // 2. GB202 (RTX 5090): Arch, GR (170 SMs, CC 12.0), FB (32 GiB + ReBAR), GPU_INFO (unlimited NVENC + unpriv profiling), GSP=1
        let mut arch = [0u8; 12];
        run_ctrl(
            &mut srv,
            gb202,
            cmd::NV2080_CTRL_CMD_MC_GET_ARCH_INFO,
            &mut arch,
        );
        assert_eq!(u32::from_le_bytes(arch[0..4].try_into().unwrap()), 0x1b0);
        assert_eq!(u32::from_le_bytes(arch[4..8].try_into().unwrap()), 0x2);

        let mut gr = [0u8; 4 + 3 * 8];
        gr[0..4].copy_from_slice(&3u32.to_le_bytes());
        gr[4..8].copy_from_slice(&0u32.to_le_bytes()); // SM count
        gr[12..16].copy_from_slice(&3u32.to_le_bytes()); // CC major
        gr[20..24].copy_from_slice(&4u32.to_le_bytes()); // CC minor
        run_ctrl(
            &mut srv,
            gb202,
            cmd::NV2080_CTRL_CMD_GR_GET_INFO_V2,
            &mut gr,
        );
        assert_eq!(u32::from_le_bytes(gr[8..12].try_into().unwrap()), 170);
        assert_eq!(u32::from_le_bytes(gr[16..20].try_into().unwrap()), 12);
        assert_eq!(u32::from_le_bytes(gr[24..28].try_into().unwrap()), 0);

        let mut gpu_info = [0u8; 4 + 2 * 8];
        gpu_info[0..4].copy_from_slice(&2u32.to_le_bytes());
        gpu_info[4..8].copy_from_slice(&0x14u32.to_le_bytes()); // NVENC sessions
        gpu_info[12..16].copy_from_slice(&0x15u32.to_le_bytes()); // unpriv profiling
        run_ctrl(
            &mut srv,
            gb202,
            cmd::NV2080_CTRL_CMD_GPU_GET_INFO_V2,
            &mut gpu_info,
        );
        assert_eq!(
            u32::from_le_bytes(gpu_info[8..12].try_into().unwrap()),
            NVENC_SESSIONS_UNLIMITED
        );
        assert_eq!(u32::from_le_bytes(gpu_info[16..20].try_into().unwrap()), 1);

        let mut gsp_gb202 = [0u8; 4];
        run_ctrl(
            &mut srv,
            gb202,
            cmd::NV2080_CTRL_CMD_GSP_GET_FEATURES,
            &mut gsp_gb202,
        );
        assert_eq!(u32::from_le_bytes(gsp_gb202), 1);

        // 3. GV100 (Tesla V100): Pre-GSP=0, 80 SMs, CC 7.0, 4096-bit HBM2 bus, thermal 38 C
        let mut gsp_gv100 = [0u8; 4];
        run_ctrl(
            &mut srv,
            gv100,
            cmd::NV2080_CTRL_CMD_GSP_GET_FEATURES,
            &mut gsp_gv100,
        );
        assert_eq!(u32::from_le_bytes(gsp_gv100), 0);

        let mut fb_gv100 = [0u8; 4 + 16];
        fb_gv100[0..4].copy_from_slice(&2u32.to_le_bytes());
        fb_gv100[4..8].copy_from_slice(&0x05u32.to_le_bytes()); // BUS_WIDTH
        fb_gv100[12..16].copy_from_slice(&0x07u32.to_le_bytes()); // RAM_SIZE (KiB, PR #824)
        run_ctrl(
            &mut srv,
            gv100,
            cmd::NV2080_CTRL_CMD_FB_GET_INFO_V2,
            &mut fb_gv100,
        );
        assert_eq!(
            u32::from_le_bytes(fb_gv100[8..12].try_into().unwrap()),
            4096
        );
        assert_eq!(
            u32::from_le_bytes(fb_gv100[16..20].try_into().unwrap()),
            32 * 1024 * 1024
        );

        // ZCull (0x2080_1206/1207/1208), Clock (0x2080_1001/9009/9064), and Perf/LGC (0x2080_e0af)
        let mut zinfo = [0u8; 40];
        run_ctrl(&mut srv, gb202, 0x2080_1206, &mut zinfo);
        assert_eq!(u32::from_le_bytes(zinfo[0..4].try_into().unwrap()), 0x550);
        let mut zbind = [0u8; 24];
        zbind[0x10..0x14].copy_from_slice(&2u32.to_le_bytes()); // SEPARATE_BUFFER
        run_ctrl(&mut srv, gb202, 0x2080_1207, &mut zbind);
        let mut clk_dom = [0u8; 8];
        run_ctrl(&mut srv, gb202, 0x2080_1001, &mut clk_dom);
        assert_ne!(u32::from_le_bytes(clk_dom[0..4].try_into().unwrap()), 0);
        let mut clk_pub = [0u8; 0x208];
        clk_pub[4..8].copy_from_slice(&2u32.to_le_bytes());
        clk_pub[8..12].copy_from_slice(&1u32.to_le_bytes()); // GPC
        clk_pub[32..36].copy_from_slice(&8u32.to_le_bytes()); // MCLK
        run_ctrl(&mut srv, gb202, 0x2080_9064, &mut clk_pub);
        assert_eq!(
            u32::from_le_bytes(clk_pub[16..20].try_into().unwrap()),
            2_407_000
        );
        assert_eq!(
            u32::from_le_bytes(clk_pub[40..44].try_into().unwrap()),
            14_001_000
        );
        let mut lgc = [0u8; 16];
        run_ctrl(&mut srv, gb202, 0x2080_e0af, &mut lgc);

        // Datacenter/Tesla 582.99 + 621.14 + Linux PR #797 controls:
        // P2P matrix (0x0000_0293), VPState 0x400 (0x2080_2080), NVLink (0x2080_3003), ECC (0x2080_3402), MIG (0x2080_3701)
        let mut p2p_mat = [0u8; 0x80];
        p2p_mat[0..4].copy_from_slice(&1u32.to_le_bytes());
        p2p_mat[4..8].copy_from_slice(&1u32.to_le_bytes());
        run_ctrl(&mut srv, gb202, 0x0000_0293, &mut p2p_mat);
        assert_eq!(
            u32::from_le_bytes(p2p_mat[0x48..0x4c].try_into().unwrap()),
            0x7
        );
        let mut vp = [0u8; 16];
        vp[0..4].copy_from_slice(&0x400u32.to_le_bytes()); // TURBO_BOOST (PR #797)
        run_ctrl(&mut srv, gb202, 0x2080_2080, &mut vp);
        assert_eq!(u32::from_le_bytes(vp[8..12].try_into().unwrap()), 2_407_000);
        for c in [
            0x0000_027c,
            0x0080_028a,
            0x2080_2081,
            0x2080_3003,
            0x2080_3402,
            0x2080_3701,
        ] {
            let mut b = [0u8; 16];
            run_ctrl(&mut srv, gb202, c, &mut b);
        }

        // Linux nvdriver PR #838: NV_MEMORY_MAPPER (0x00fe) queue submit & admission bounds
        let mut mm_ok = [0u8; 8];
        mm_ok[0..4].copy_from_slice(&4u32.to_le_bytes());
        run_ctrl(&mut srv, gb202, 0x00fe_0101, &mut mm_ok);
        assert_eq!(u32::from_le_bytes(mm_ok[4..8].try_into().unwrap()), 4);
        let mut mm_oob = [0u8; 8];
        mm_oob[0..4].copy_from_slice(&512u32.to_le_bytes());
        assert_eq!(
            controls::dispatch_rm_control_with_gpu_id(
                Some(gb202),
                0x0600,
                0x00fe_0101,
                &mut mm_oob
            ),
            NvStatus::INVALID_ARGUMENT
        );
        let mut mm_rz = [0u8; 4];
        mm_rz[0..4].copy_from_slice(&1024u32.to_le_bytes());
        run_ctrl(&mut srv, gb202, 0x00fe_0102, &mut mm_rz);

        // Linux nvdriver PR #795: 0x2080_1213 returns NV_OK + 0 for fused/out-of-range GPCs
        let mut tpc = [0u8; 8];
        tpc[0..4].copy_from_slice(&11u32.to_le_bytes()); // GB202 fused GPC11
        run_ctrl(&mut srv, gb202, 0x2080_1213, &mut tpc);
        assert_eq!(u32::from_le_bytes(tpc[4..8].try_into().unwrap()), 0);
        tpc[0..4].copy_from_slice(&0u32.to_le_bytes()); // active GPC0
        run_ctrl(&mut srv, gb202, 0x2080_1213, &mut tpc);
        assert_eq!(u32::from_le_bytes(tpc[4..8].try_into().unwrap()), 0x00ff);

        let mut therm = [0u8; 8];
        run_ctrl(
            &mut srv,
            gv100,
            cmd::NV2080_CTRL_CMD_THERMAL_GET_TEMPERATURE,
            &mut therm,
        );
        assert_eq!(u32::from_le_bytes(therm[4..8].try_into().unwrap()), 38);
    }

    #[test]
    fn wave8_gsp_ring_forwarding_handles_fragmentation_and_pointer_interception() {
        use crate::gpu::gsp_rpc::{
            pack_message_620, unpack_message_620, ContinuationSplitter, RpcHeader,
            MSG_ELEM_HDR_620_NO_ENC, NVDM_TYPE_RM_RPC, NV_PGSP_CMDQ_TAIL_0, NV_PGSP_MSGQ_TAIL_0,
            NV_PGSP_QUEUE_HEAD_0, NV_PGSP_QUEUE_TAIL_0,
        };
        use crate::gpu::gsp_transport::{read_ring_pages, write_ring_pages};
        use crate::gpu::MmioAccess;

        struct MockGspRpcHost {
            cmdq_head: u32,
            cmdq_tail: u32,
            msgq_head: u32,
            msgq_tail: u32,
            ring_pages: u32,
            forwarded_funcs: std::vec::Vec<u32>,
        }

        impl MmioAccess for MockGspRpcHost {
            fn read32(&self, offset: u32) -> u32 {
                match offset {
                    NV_PGSP_QUEUE_HEAD_0 => self.cmdq_head,
                    NV_PGSP_CMDQ_TAIL_0 => self.cmdq_tail,
                    NV_PGSP_QUEUE_TAIL_0 => self.msgq_head,
                    NV_PGSP_MSGQ_TAIL_0 => self.msgq_tail,
                    _ => 0,
                }
            }
            fn write32(&mut self, offset: u32, value: u32) {
                match offset {
                    NV_PGSP_QUEUE_HEAD_0 => self.cmdq_head = value,
                    NV_PGSP_MSGQ_TAIL_0 => self.msgq_tail = value,
                    _ => {}
                }
            }
        }

        impl GspBootHost for MockGspRpcHost {
            fn step_device(&mut self, cmdq_ring: &[u8], msgq_ring: &mut [u8]) {
                let mut tmp = vec![0u8; MSG_PAGE_BYTES];
                let mut reasm_buf = vec![0u8; 4096];
                let mut total_len = 0usize;
                let mut orig_func = 0u32;
                let mut orig_seq = 0u32;
                let mut saw_any = false;

                while self.cmdq_tail != self.cmdq_head {
                    read_ring_pages(cmdq_ring, self.ring_pages, self.cmdq_tail, 1, &mut tmp)
                        .unwrap();
                    let (_t, rpc, pl) = unpack_message_620(&tmp, false).unwrap();
                    self.cmdq_tail = (self.cmdq_tail + 1) % self.ring_pages;
                    if !saw_any {
                        orig_func = rpc.function;
                        orig_seq = rpc.sequence;
                        saw_any = true;
                    }
                    reasm_buf[total_len..total_len + pl.len()].copy_from_slice(pl);
                    total_len += pl.len();
                }

                if saw_any {
                    self.forwarded_funcs.push(orig_func);
                    if orig_func == gsp_func::GSP_RM_CONTROL && total_len >= 4 {
                        reasm_buf[0..4].copy_from_slice(&0xCAFE_BABEu32.to_le_bytes());
                    }
                    let mut splitter = ContinuationSplitter::new(
                        orig_func,
                        &reasm_buf[..total_len],
                        orig_seq,
                        0,
                        128,
                    )
                    .unwrap();
                    while let Some((mut rhdr, chunk)) = splitter.next_chunk() {
                        rhdr.rpc_result = NvStatus::OK.0;
                        let mut pkt = vec![0u8; MSG_PAGE_BYTES];
                        let (n, _) =
                            pack_message_620(&mut pkt, NVDM_TYPE_RM_RPC, &rhdr, chunk, false, None)
                                .unwrap();
                        self.msgq_head =
                            write_ring_pages(msgq_ring, self.ring_pages, self.msgq_head, &pkt[..n])
                                .unwrap();
                    }
                }
            }
        }

        let mut srv = RmServer::new();
        let boot42 = (0x1b2 << 20) | (0xa << 16) | (0x1 << 12);
        let gb202 = ProbedIdentity {
            boot0: 0,
            boot42,
            boot_id: BootId::decode(0, boot42),
            arch_family: ArchFamily::Blackwell2,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        };

        let mut host = MockGspRpcHost {
            cmdq_head: 0,
            cmdq_tail: 0,
            msgq_head: 0,
            msgq_tail: 0,
            ring_pages: 16,
            forwarded_funcs: vec![],
        };
        let mut indices = RingIndices::new(16);
        let mut cmdq = vec![0u8; 16 * MSG_PAGE_BYTES];
        let mut msgq = vec![0u8; 16 * MSG_PAGE_BYTES];
        let mut scratch = vec![0u8; MSG_PAGE_BYTES];

        let mut fwd = GspRingForwarder {
            host: &mut host,
            indices: &mut indices,
            cmdq_ring: &mut cmdq,
            msgq_ring: &mut msgq,
            scratch: &mut scratch,
            max_rpc_bytes: 128, // Force multi-packet CONTINUATION_RECORD fragmentation!
            max_poll_iters: 16,
        };

        // 1. Alloc client root -> forwards GSP_RM_ALLOC (0x67)
        let mut root = [0u8; 0x4c];
        make_nvl_hdr(esc_id::RM_ALLOC_INLINE, 0x4c)
            .encode(&mut root[..0x30])
            .unwrap();
        RmAllocInlineHeader {
            h_root: 0,
            h_parent: 0,
            h_new: 0,
            class: rm_class::NV01_ROOT_CLIENT,
            params_size: 4,
            status: 0,
        }
        .encode(&mut root[0x30..0x48])
        .unwrap();
        dispatch_escape_with_gsp(&mut srv, Some(gb202), Some(&mut fwd), &mut root).unwrap();
        let h_client = u32::from_le_bytes(root[0x48..0x4c].try_into().unwrap());
        assert_ne!(h_client, 0);

        // 2. Flat control (`0x2080_0199`, 256B -> fragmented!) not handled locally forwards to GSP.
        let flat_len = 0x30 + RmControlInlineHeader::SIZE + 256;
        let mut flat_ctrl = vec![0u8; flat_len];
        make_nvl_hdr(esc_id::RM_CONTROL_INLINE, flat_len as u32)
            .encode(&mut flat_ctrl[..0x30])
            .unwrap();
        RmControlInlineHeader {
            h_client,
            h_object: h_client,
            cmd: 0x2080_0199,
            params_size: 256,
            status: 0,
        }
        .encode(&mut flat_ctrl[0x30..0x44])
        .unwrap();
        dispatch_escape_with_gsp(&mut srv, Some(gb202), Some(&mut fwd), &mut flat_ctrl).unwrap();
        let rsp_hdr = RmControlInlineHeader::decode(&flat_ctrl[0x30..0x44]).unwrap();
        assert_eq!(rsp_hdr.status, NvStatus::OK.0);
        assert_eq!(
            u32::from_le_bytes(flat_ctrl[0x44..0x48].try_into().unwrap()),
            0xCAFE_BABE
        );

        // 3. Pointer control (`0x2080_0122` GPU_EXEC_REG_OPS) must NOT be forwarded flat to GSP!
        let before_count = fwd.host.forwarded_funcs.len();
        let ptr_len = 0x30 + RmControlInlineHeader::SIZE + 32;
        let mut ptr_ctrl = vec![0u8; ptr_len];
        make_nvl_hdr(esc_id::RM_CONTROL_INLINE, ptr_len as u32)
            .encode(&mut ptr_ctrl[..0x30])
            .unwrap();
        RmControlInlineHeader {
            h_client,
            h_object: h_client,
            cmd: 0x2080_0122,
            params_size: 32,
            status: 0,
        }
        .encode(&mut ptr_ctrl[0x30..0x44])
        .unwrap();
        dispatch_escape_with_gsp(&mut srv, Some(gb202), Some(&mut fwd), &mut ptr_ctrl).unwrap();
        assert_eq!(fwd.host.forwarded_funcs.len(), before_count);

        // 4. RM_FREE forwards `func::FREE` (0x0a)
        let mut free_pkt = [0u8; 0x40];
        make_nvl_hdr(esc_id::RM_FREE, 0x40)
            .encode(&mut free_pkt[..0x30])
            .unwrap();
        RmFree {
            h_root: h_client,
            h_parent: h_client,
            h_object: h_client,
            status: 0,
        }
        .encode(&mut free_pkt[0x30..0x40])
        .unwrap();
        dispatch_escape_with_gsp(&mut srv, Some(gb202), Some(&mut fwd), &mut free_pkt).unwrap();

        assert_eq!(
            fwd.host.forwarded_funcs,
            vec![
                gsp_func::GSP_RM_ALLOC,
                gsp_func::GSP_RM_CONTROL,
                gsp_func::FREE
            ]
        );
        let _ = (MSG_ELEM_HDR_620_NO_ENC, RpcHeader::request(0, 0, 0, 0));
    }

    #[test]
    fn wave10_replay_nvidia_smi_nvml_and_cuda_kernel_lifecycle() {
        use controls::{cmd, NVENC_SESSIONS_UNLIMITED, P2P_CAPS_UNLOCKED_MASK};

        let mut srv = RmServer::new();
        let boot42 = (0x1b2 << 20) | (0xa << 16) | (0x1 << 12);
        let gb202 = ProbedIdentity {
            boot0: 0,
            boot42,
            boot_id: BootId::decode(0, boot42),
            arch_family: ArchFamily::Blackwell2,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        };

        // --- Part 1: nvidia-smi -q / nvmlInit_v2 replay ---
        let mut mem_pkt = [0u8; 0x54];
        make_nvl_hdr(esc_id::KMD_GET_VRAM_MEMORY_INFO, 0x54)
            .encode(&mut mem_pkt[..0x30])
            .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut mem_pkt).unwrap();
        let mem = KmdVramMemoryInfo::decode(&mem_pkt[0x30..0x54]).unwrap();
        assert_eq!(mem.total_vram_kb, 32 * 1024 * 1024);
        assert!(mem.usable_vram_kb < mem.total_vram_kb);
        assert_eq!(mem.free_vram_kb, mem.usable_vram_kb);
        srv.set_resident_bytes(6 << 30);
        srv.dispatch_nvl_escape(Some(gb202), &mut mem_pkt).unwrap();
        let mem = KmdVramMemoryInfo::decode(&mem_pkt[0x30..0x54]).unwrap();
        assert_eq!(mem.usable_vram_kb - mem.free_vram_kb, 6 << 20);

        let mut tel_pkt = [0u8; 0x78];
        make_nvl_hdr(esc_id::KMD_NVML_GET_TELEMETRY, 0x78)
            .encode(&mut tel_pkt[..0x30])
            .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut tel_pkt).unwrap();
        let tel = KmdNvmlTelemetry::decode(&tel_pkt[0x30..0x78]).unwrap();
        assert_eq!(tel.temp_c, 38);
        assert_eq!(tel.vram_total_mb, 32768);
        assert_eq!(tel.pcie_gen, 5);

        let mut util_pkt = [0u8; 0x50];
        make_nvl_hdr(esc_id::KMD_NVML_GET_UTILIZATION, 0x50)
            .encode(&mut util_pkt[..0x30])
            .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut util_pkt).unwrap();
        let util = KmdNvmlUtilization::decode(&util_pkt[0x30..0x50]).unwrap();
        assert_eq!(util.nvenc_sessions_max, NVENC_SESSIONS_UNLIMITED);

        // --- Part 2: cuInit -> cuCtxCreate -> cuMemAlloc -> cuLaunchKernel -> cuCtxSynchronize ---
        let mut proc_pkt = [0u8; 0xdc];
        make_nvl_hdr(esc_id::COMMON_GET_PROCESS_ADAPTER_INFO, 0xdc)
            .encode(&mut proc_pkt[..0x30])
            .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut proc_pkt).unwrap();
        let pinfo = CommonProcessAdapterInfo::decode(&proc_pkt[0x30..0xdc]).unwrap();
        assert_eq!(pinfo.chip_id, 0x1b2);

        let mut p2p_pkt = [0u8; 0x38];
        make_nvl_hdr(esc_id::KMD_CUDA_GET_P2P_CAPS, 0x38)
            .encode(&mut p2p_pkt[..0x30])
            .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut p2p_pkt).unwrap();
        assert_eq!(
            KmdCudaP2pCaps::decode(&p2p_pkt[0x30..0x38])
                .unwrap()
                .p2p_caps_mask,
            P2P_CAPS_UNLOCKED_MASK
        );

        let mut sync_pkt = [0u8; 0x48];
        make_nvl_hdr(esc_id::KMD_CUDA_ALLOC_SYNC_OBJ, 0x48)
            .encode(&mut sync_pkt[..0x30])
            .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut sync_pkt).unwrap();
        let sync = KmdCudaSyncObj::decode(&sync_pkt[0x30..0x48]).unwrap();
        assert_ne!(sync.fence_gpu_va, 0);

        // Allocate root client + query UUID, Clocks, Power, NVLink 5.0, GMMU Ver3
        let mut root = [0u8; 0x4c];
        make_nvl_hdr(esc_id::RM_ALLOC_INLINE, 0x4c)
            .encode(&mut root[..0x30])
            .unwrap();
        RmAllocInlineHeader {
            h_root: 0,
            h_parent: 0,
            h_new: 0,
            class: rm_class::NV01_ROOT_CLIENT,
            params_size: 4,
            status: 0,
        }
        .encode(&mut root[0x30..0x48])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut root).unwrap();
        let h_client = u32::from_le_bytes(root[0x48..0x4c].try_into().unwrap());

        for (c, len) in [
            (cmd::NV2080_CTRL_CMD_GPU_GET_GID_INFO, 32usize),
            (cmd::NV2080_CTRL_CMD_CLK_GET_INFO, 12),
            (cmd::NV2080_CTRL_CMD_PMGR_PWR_MONITOR_GET_STATUS, 12),
            (cmd::NV2080_CTRL_CMD_FAN_COOLER_GET_STATUS, 8),
            (cmd::NV2080_CTRL_CMD_NVLINK_GET_NVLINK_CAPS, 48),
            (cmd::NV2080_CTRL_CMD_BUS_GET_PCIE_SUPPORTED_GPU_ATOMICS, 4),
            (cmd::NV90F1_CTRL_CMD_VASPACE_GET_GMMU_FORMAT, 4),
        ] {
            let total = 0x30 + RmControlInlineHeader::SIZE + len;
            let mut pkt = vec![0u8; total];
            make_nvl_hdr(esc_id::RM_CONTROL_INLINE, total as u32)
                .encode(&mut pkt[..0x30])
                .unwrap();
            RmControlInlineHeader {
                h_client,
                h_object: h_client,
                cmd: c,
                params_size: len as u32,
                status: 0,
            }
            .encode(&mut pkt[0x30..0x44])
            .unwrap();
            srv.dispatch_nvl_escape(Some(gb202), &mut pkt).unwrap();
            let rsp = RmControlInlineHeader::decode(&pkt[0x30..0x44]).unwrap();
            assert_eq!(rsp.status, NvStatus::OK.0, "control {c:#x} failed");
        }
    }

    #[test]
    fn wave12_umd_handshakes_d3d12_vulkan_cuda_nvenc_dual_r620_and_r580() {
        let gb202_boot42 = (0x1b2 << 20) | (0xa << 16) | (0x1 << 12);
        let gb202 = ProbedIdentity {
            boot0: 0,
            boot42: gb202_boot42,
            boot_id: BootId::decode(0, gb202_boot42),
            arch_family: ArchFamily::Blackwell2,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        };
        let gv100_boot0 = (0x140 << 20) | (0xa << 4) | 0x1;
        let gv100_boot42 = (0x140 << 20) | (0xa << 16) | (0x1 << 12);
        let gv100 = ProbedIdentity {
            boot0: gv100_boot0,
            boot42: gv100_boot42,
            boot_id: BootId::decode(gv100_boot0, gv100_boot42),
            arch_family: ArchFamily::Volta,
            gsp_abi: GspAbiVersion::R580,
            gsp_firmware: None,
        };

        // 1. D3D12 (nvwgf2umx.dll) / Vulkan (nvoglv64.dll) R620 0xCDF8 handshake
        let mut r620_buf = vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        r620_buf[0..4].copy_from_slice(&NVL_ESC_SIGNATURE.to_le_bytes());
        r620_buf[0x0c..0x10].copy_from_slice(&NVL_ESC_CLIENT_SIGNATURE.to_le_bytes());
        fill_umdriver_private(Some(gb202), 1, 0x0100, &mut r620_buf).unwrap();
        assert_eq!(
            u32::from_le_bytes(r620_buf[0x08..0x0c].try_into().unwrap()) as usize,
            UMDRIVERPRIVATE_SIZE_621
        );
        assert_eq!(
            u32::from_le_bytes(r620_buf[0x1c..0x20].try_into().unwrap()),
            0
        );

        // 2. R580 (582.78) 0xC115 handshake on GV100
        let mut r580_buf = vec![0u8; UMDRIVERPRIVATE_SIZE_582];
        r580_buf[0..4].copy_from_slice(&NVL_ESC_SIGNATURE.to_le_bytes());
        r580_buf[0x0c..0x10].copy_from_slice(&NVL_ESC_CLIENT_SIGNATURE.to_le_bytes());
        fill_umdriver_private(Some(gv100), 1, 0x0100, &mut r580_buf).unwrap();
        assert_eq!(
            u32::from_le_bytes(r580_buf[0x08..0x0c].try_into().unwrap()) as usize,
            UMDRIVERPRIVATE_SIZE_582
        );
        assert_eq!(
            u32::from_le_bytes(r580_buf[0x1c..0x20].try_into().unwrap()),
            0
        );

        // 3. QueryAdapterInfo GpuMmuCaps (exact WDK 0x18B 4-level 47-bit for GB202) + PageTableLevelDesc + DriverCaps + Segment4 + NodeMetadata
        let mut mmu_raw = [0u8; QueryGpuMmuCaps::SIZE];
        fill_gpu_mmu_caps(Some(gb202), &mut mmu_raw).unwrap();
        let mmu_gb = QueryGpuMmuCaps::decode(&mmu_raw).unwrap();
        assert_eq!(
            (mmu_gb.va_bit_count, mmu_gb.page_table_level_count),
            (47, 4)
        );

        let mut pt_raw = [0u8; 0x14];
        fill_page_table_level_desc(0, &mut pt_raw).unwrap();
        assert_eq!(u32::from_le_bytes(pt_raw[0..4].try_into().unwrap()), 9);
        assert_eq!(u32::from_le_bytes(pt_raw[4..8].try_into().unwrap()), 0);
        for (level, want) in [(0u16, 1u32), (1, 1), (2, 0), (3, 0)] {
            let mut d = [0u8; 0x14];
            fill_page_table_level_desc_ex(level, true, &mut d).unwrap();
            assert_eq!(u32::from_le_bytes(d[4..8].try_into().unwrap()), want);
            assert_eq!(u32::from_le_bytes(d[8..12].try_into().unwrap()), 0);
        }
        assert_eq!(
            u32::from_le_bytes(pt_raw[12..16].try_into().unwrap()),
            0x1000
        );

        let mut caps_raw = [0u8; 0x250];
        fill_driver_caps_baseline(&mut caps_raw).unwrap();
        assert_eq!(
            u32::from_le_bytes(caps_raw[0x44..0x48].try_into().unwrap()),
            0x476
        );
        assert_eq!(caps_raw[0x218..0x220], [1, 0, 1, 0, 0, 0, 0, 1]);
        assert_eq!(caps_raw[0x228..0x230], [0; 8]);
        assert_eq!(
            u64::from_le_bytes(caps_raw[0x230..0x238].try_into().unwrap()),
            crate::mmu::DRIVER_WINDOW.start - 1
        );
        assert_eq!(
            u32::from_le_bytes(caps_raw[0x4c..0x50].try_into().unwrap()),
            5
        );
        assert_eq!(
            u32::from_le_bytes(caps_raw[0x150..0x154].try_into().unwrap()),
            0x2600
        );

        let mut seg_hdr = [0u8; 0x28];
        fill_query_segment4_header(&mut seg_hdr).unwrap();
        assert_eq!(u32::from_le_bytes(seg_hdr[0..4].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(seg_hdr[0x10..0x14].try_into().unwrap()),
            2
        );
        assert_eq!(
            u64::from_le_bytes(seg_hdr[0x20..0x28].try_into().unwrap()),
            0x58
        );
        let mut seg0 = [0u8; 0x60];
        fill_segment_descriptor4(0, 0x3828_0000_0000, 32u64 << 30, 0, &mut seg0).unwrap();
        assert_eq!(
            u64::from_le_bytes(seg0[0x28..0x30].try_into().unwrap()),
            0x3828_0000_0000
        );
        // Without a known layout the segment keeps the 30 GiB cap; with one it uses that size.
        assert_eq!(
            u64::from_le_bytes(seg0[0x10..0x18].try_into().unwrap()),
            30u64 << 30
        );
        fill_segment_descriptor4(0, 0x3828_0000_0000, 32u64 << 30, 0x7_efc0_0000, &mut seg0)
            .unwrap();
        assert_eq!(
            u64::from_le_bytes(seg0[0x10..0x18].try_into().unwrap()),
            0x7_efc0_0000
        );

        let mut node_raw = [0u8; 0x4a];
        fill_node_metadata(None, 0, &mut node_raw).unwrap();
        assert_eq!(u32::from_le_bytes(node_raw[0..4].try_into().unwrap()), 1); // 3D
        assert_eq!(node_raw[0x48], 1); // GpuMmuSupported
        fill_node_metadata(None, 3, &mut node_raw).unwrap();
        assert_eq!(u32::from_le_bytes(node_raw[0..4].try_into().unwrap()), 0);
        assert_eq!(&node_raw[4..14], b"G\0r\0a\0p\0h\0");
    }

    #[test]
    fn wave14_live_rtx5090_621_wire_parity_regression() {
        use controls::cmd;
        let srv = RmServer::new();
        let gb202_boot42 = (0x1b2 << 20) | (0xa << 16) | (0x1 << 12);
        let gb202 = ProbedIdentity {
            boot0: 0,
            boot42: gb202_boot42,
            boot_id: BootId::decode(0, gb202_boot42),
            arch_family: ArchFamily::Blackwell2,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        };

        // 1. \\.\NvAdminDevice IOCTL 0x08DE0004 (WDDM mode=1 -> 1 adapter; TCC mode=2 -> 0)
        let mut enum_buf = [0u8; NvAdminEnumAdapters::SIZE];
        enum_buf[0..4].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(
            srv.dispatch_admin_enum_adapters(&mut enum_buf).unwrap(),
            0x88
        );
        let e1 = NvAdminEnumAdapters::decode(&enum_buf).unwrap();
        assert_eq!(
            (e1.mode, e1.adapter_count, e1.adapter_ids[0]),
            (1, 1, 0x0100)
        );

        enum_buf.fill(0);
        enum_buf[0..4].copy_from_slice(&2u32.to_le_bytes());
        srv.dispatch_admin_enum_adapters(&mut enum_buf).unwrap();
        let e2 = NvAdminEnumAdapters::decode(&enum_buf).unwrap();
        assert_eq!((e2.mode, e2.adapter_count), (2, 0));

        // 2. UMDRIVERPRIVATE 0xCDF8 (NVKM signature, PCI IDs, board_id, drv ver) & 0x040D compact
        let mut u621 = vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        u621[0..4].copy_from_slice(&NVL_ESC_SIGNATURE.to_le_bytes());
        u621[0x0c..0x10].copy_from_slice(&NVL_ESC_CLIENT_SIGNATURE.to_le_bytes());
        fill_umdriver_private(Some(gb202), 1, 0x0600, &mut u621).unwrap();
        assert_eq!(
            u32::from_le_bytes(u621[0x0c..0x10].try_into().unwrap()),
            NVL_ESC_KMD_SIGNATURE
        );
        assert_eq!(
            u32::from_le_bytes(u621[0x30..0x34].try_into().unwrap()),
            0x2b85
        );
        assert_eq!(
            u32::from_le_bytes(u621[0x3c..0x40].try_into().unwrap()),
            0x2b85_10de
        );
        assert_eq!(
            u32::from_le_bytes(u621[0xec..0xf0].try_into().unwrap()),
            0x1b0
        );
        assert_eq!(
            u32::from_le_bytes(u621[0x3e24..0x3e28].try_into().unwrap()),
            0x0600
        );
        assert_eq!(
            u32::from_le_bytes(u621[0xbcc0..0xbcc4].try_into().unwrap()),
            62147
        );

        let mut u40d = vec![0u8; UMDRIVERPRIVATE_COMPACT_SIZE];
        fill_umdriver_private(Some(gb202), 1, 0x0600, &mut u40d).unwrap();
        assert_eq!(
            u32::from_le_bytes(u40d[0x34..0x38].try_into().unwrap()),
            0x2b85
        );
        assert_eq!(
            u32::from_le_bytes(u40d[0x38..0x3c].try_into().unwrap()),
            0x1b0
        );
        assert_eq!(
            u32::from_le_bytes(u40d[0x3c..0x40].try_into().unwrap()),
            0x2
        );

        // 3. Live-verified R620 RM control wire formats
        let mut short_name = [0u8; 64];
        assert_eq!(
            controls::dispatch_rm_control(
                Some(gb202),
                cmd::NV2080_CTRL_CMD_GPU_GET_SHORT_NAME_STRING,
                &mut short_name
            ),
            NvStatus::OK
        );
        assert!(short_name.starts_with(b"GB202-A\0"));

        let mut arch = [0u8; 16];
        assert_eq!(
            controls::dispatch_rm_control(
                Some(gb202),
                cmd::NV2080_CTRL_CMD_MC_GET_ARCH_INFO,
                &mut arch
            ),
            NvStatus::OK
        );
        assert_eq!(u32::from_le_bytes(arch[0..4].try_into().unwrap()), 0x1b0);
        assert_eq!(u32::from_le_bytes(arch[4..8].try_into().unwrap()), 0x2);
        assert_eq!(u32::from_le_bytes(arch[8..12].try_into().unwrap()), 0xa1);
        assert_eq!(u32::from_le_bytes(arch[12..16].try_into().unwrap()), 0x1);

        let mut pci = [0u8; 16];
        assert_eq!(
            controls::dispatch_rm_control(
                Some(gb202),
                cmd::NV2080_CTRL_CMD_BUS_GET_PCI_INFO,
                &mut pci
            ),
            NvStatus::OK
        );
        assert_eq!(u32::from_le_bytes(pci[12..16].try_into().unwrap()), 0x2b85);

        let mut bars = [0u8; 200];
        assert_eq!(
            controls::dispatch_rm_control(
                Some(gb202),
                cmd::NV2080_CTRL_CMD_BUS_GET_PCI_BAR_INFO,
                &mut bars
            ),
            NvStatus::OK
        );
        assert_eq!(u32::from_le_bytes(bars[0..4].try_into().unwrap()), 4);
        assert_eq!(u32::from_le_bytes(bars[0x0c..0x10].try_into().unwrap()), 64);
        assert_eq!(
            u32::from_le_bytes(bars[0x24..0x28].try_into().unwrap()),
            32768
        );

        let mut pstate = [0u8; 4];
        assert_eq!(
            controls::dispatch_rm_control(
                Some(gb202),
                cmd::NV2080_CTRL_CMD_PERF_GET_CURRENT_PSTATE,
                &mut pstate
            ),
            NvStatus::OK
        );
        assert_eq!(u32::from_le_bytes(pstate), 0x0000_0001); // Bitmask 1 << 0 (P0)

        let mut gid = [0u8; 268];
        gid[4..8].copy_from_slice(&1u32.to_le_bytes()); // ASCII format
        assert_eq!(
            controls::dispatch_rm_control(
                Some(gb202),
                cmd::NV2080_CTRL_CMD_GPU_GET_GID_INFO,
                &mut gid
            ),
            NvStatus::OK
        );
        assert_eq!(u32::from_le_bytes(gid[8..12].try_into().unwrap()), 41);
        assert!(gid[0x0c..].starts_with(b"GPU-"));

        let mut probed = [0u8; 384];
        assert_eq!(
            controls::dispatch_rm_control(
                Some(gb202),
                cmd::NV0000_CTRL_CMD_GPU_GET_PROBED_IDS,
                &mut probed
            ),
            NvStatus::OK
        );
        assert_eq!(
            u32::from_le_bytes(probed[32 * 4..33 * 4].try_into().unwrap()),
            u32::MAX
        );

        let mut idv2 = [0u8; 32];
        assert_eq!(
            controls::dispatch_rm_control(
                Some(gb202),
                cmd::NV0000_CTRL_CMD_GPU_GET_ID_INFO_V2,
                &mut idv2
            ),
            NvStatus::OK
        );
        assert_eq!(
            u32::from_le_bytes(idv2[0x1c..0x20].try_into().unwrap()),
            u32::MAX
        );
    }

    #[test]
    fn wave16_live_umd_cuda_vulkan_nvml_parity() {
        use controls::cmd;
        let mut srv = RmServer::new();
        srv.set_gpu_id(0x0600);
        let gb202_boot42 = (0x1b2 << 20) | (0xa << 16) | (0x1 << 12);
        let gb202 = ProbedIdentity {
            boot0: 0,
            boot42: gb202_boot42,
            boot_id: BootId::decode(0, gb202_boot42),
            arch_family: ArchFamily::Blackwell2,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        };

        // 1. UMDRIVERPRIVATE (0xCDF8) Wave 16 CUDA/NVML fields
        let mut u621 = vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        fill_umdriver_private(Some(gb202), 1, 0x0600, &mut u621).unwrap();
        assert_eq!(
            u32::from_le_bytes(u621[0x00f0..0x00f4].try_into().unwrap()),
            0x2
        );
        assert_eq!(
            u32::from_le_bytes(u621[0x13d7..0x13db].try_into().unwrap()),
            3
        ); // PCIe
        assert_eq!(
            u32::from_le_bytes(u621[0x144f..0x1453].try_into().unwrap()),
            6
        ); // PCI bus 6
        assert_eq!(
            u32::from_le_bytes(u621[0x1763..0x1767].try_into().unwrap()),
            0x3200
        );
        assert_eq!(
            u32::from_le_bytes(u621[0x18a7..0x18ab].try_into().unwrap()),
            6
        );
        assert_eq!(
            u32::from_le_bytes(u621[0x3e84..0x3e88].try_into().unwrap()),
            6
        );
        assert_eq!(
            u64::from_le_bytes(u621[0xb968..0xb970].try_into().unwrap()),
            32_607u64 * 1024 * 1024
        );
        assert_eq!(
            u32::from_le_bytes(u621[0xb998..0xb99c].try_into().unwrap()),
            20
        );
        assert_eq!(
            u32::from_le_bytes(u621[0xb99c..0xb9a0].try_into().unwrap()),
            0xcec0
        );
        // UTF-16LE adapter name at +0xccf8 & ASCII branch at +0xcd78
        assert_eq!(
            u16::from_le_bytes(u621[0xccf8..0xccfa].try_into().unwrap()),
            b'N' as u16
        );
        assert!(u621[0xcd78..].starts_with(b"r620_97-3\0"));

        let mk_hdr = |eid: u32, sz: usize, sig: u32| NvlEscapeHeader {
            signature: NVL_ESC_SIGNATURE,
            version: NVL_ESC_VERSION_1_2,
            size: sz as u32,
            client_signature: sig,
            escape_id: eid,
            reserved0: [0; 3],
            context_id: 0,
            reserved1: [0; 3],
        };

        // 2. NVDX / NVGL client signatures accepted alongside NV**
        for client_sig in [NVL_ESC_CLIENT_SIGNATURE, 0x4E56_4458, 0x4E56_474C] {
            let mut esc = vec![0u8; NVL_ESC_HEADER_BYTES + 0x18];
            mk_hdr(esc_id::KMD_GET_PCI_LOCATION, esc.len(), client_sig)
                .encode(&mut esc[..NVL_ESC_HEADER_BYTES])
                .unwrap();
            srv.dispatch_nvl_escape(Some(gb202), &mut esc).unwrap();
            assert_eq!(
                u32::from_le_bytes(
                    esc[NVL_ESC_HEADER_BYTES + 0x10..NVL_ESC_HEADER_BYTES + 0x14]
                        .try_into()
                        .unwrap()
                ),
                6
            );
        }

        // 3. Wave 16 CUDA & Vulkan KMD/Common escapes
        // 0x0100_0113 KMD_CUDA_QUERY_UVA_RANGE (0x45 B)
        let mut uva = vec![0u8; 0x45];
        mk_hdr(
            esc_id::KMD_CUDA_QUERY_UVA_RANGE,
            0x45,
            NVL_ESC_CLIENT_SIGNATURE,
        )
        .encode(&mut uva[..NVL_ESC_HEADER_BYTES])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut uva).unwrap();
        assert_eq!(uva[NVL_ESC_HEADER_BYTES], 1);
        assert_eq!(
            u64::from_le_bytes(
                uva[NVL_ESC_HEADER_BYTES + 5..NVL_ESC_HEADER_BYTES + 13]
                    .try_into()
                    .unwrap()
            ),
            0x2000_0000
        );

        // 0x0100_0057 KMD_GET_DEVICE_CONTEXT_HANDLE (0x38 B)
        let mut devctx = vec![0u8; 0x38];
        mk_hdr(
            esc_id::KMD_GET_DEVICE_CONTEXT_HANDLE,
            0x38,
            NVL_ESC_CLIENT_SIGNATURE,
        )
        .encode(&mut devctx[..NVL_ESC_HEADER_BYTES])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut devctx).unwrap();
        assert_ne!(
            u64::from_le_bytes(
                devctx[NVL_ESC_HEADER_BYTES..NVL_ESC_HEADER_BYTES + 8]
                    .try_into()
                    .unwrap()
            ),
            0
        );

        // Vulkan/CUDA query escapes succeed cleanly
        for (eid, sz) in [
            (esc_id::KMD_QUERY_REGISTRY, 0x140usize),
            (esc_id::KMD_QUERY_CAPS_69, 0x40),
            (esc_id::KMD_QUERY_GL_FEATURE, 0xa8),
            (esc_id::KMD_CUDA_QUERY_VA_162, 0x50),
            (esc_id::KMD_CUDA_QUERY_CTX_ID, 0x34),
            (esc_id::KMD_CUDA_SET_CTX_PARAM, 0x34),
            (esc_id::COMMON_DRS_QUERY, 0xac),
        ] {
            let mut buf = vec![0u8; sz];
            mk_hdr(eid, sz, NVL_ESC_CLIENT_SIGNATURE)
                .encode(&mut buf[..NVL_ESC_HEADER_BYTES])
                .unwrap();
            assert_eq!(srv.dispatch_nvl_escape(Some(gb202), &mut buf).unwrap(), sz);
        }

        // 4. NV00DE_RUSD (0x00de) alloc succeeds; NVOS33-layout 0x0500_001B map returns NOT_SUPPORTED
        let h_client = srv
            .alloc_object(0, 0, 0, rm_class::NV01_ROOT_CLIENT)
            .unwrap();
        srv.alloc_object(h_client, h_client, 0x1001, rm_class::NV01_DEVICE_0)
            .unwrap();
        srv.alloc_object(h_client, 0x1001, 0x1002, 0x00de).unwrap();
        let mut map_buf = vec![0u8; NVL_ESC_HEADER_BYTES + RmMapMemoryDma::SIZE];
        mk_hdr(
            esc_id::RM_MAP_MEMORY_DMA,
            map_buf.len(),
            NVL_ESC_CLIENT_SIGNATURE,
        )
        .encode(&mut map_buf[..NVL_ESC_HEADER_BYTES])
        .unwrap();
        // NVOS33 layout: hClient(+0), hDevice(+4), hMemory(+8 = h_dma slot), pad(+0x0c = 0)
        RmMapMemoryDma {
            h_client,
            h_device: 0x1001,
            h_dma: 0x1002,
            h_memory: 0,
            offset: 0,
            length: 0xc70,
            dma_offset: 0,
            status: 0,
            flags: 1,
        }
        .encode(&mut map_buf[NVL_ESC_HEADER_BYTES..])
        .unwrap();
        srv.dispatch_nvl_escape(Some(gb202), &mut map_buf).unwrap();
        let map_rep = RmMapMemoryDma::decode(&map_buf[NVL_ESC_HEADER_BYTES..]).unwrap();
        assert_eq!(map_rep.status, NvStatus::NOT_SUPPORTED.0);

        // 5. NV0000 attach controls & 0x2080_0406 timer correlation & 0x0000_0101 pointer preservation
        let mut attach = [0u8; 16];
        for c in [
            cmd::NV0000_CTRL_CMD_GPU_ATTACH_IDS,
            cmd::NV0000_CTRL_CMD_GPU_DETACH_IDS,
            0x0000_021b,
            0x0000_0279,
            0x0000_0289,
            0x0000_0290,
        ] {
            assert_eq!(
                controls::dispatch_rm_control_with_gpu_id(Some(gb202), 0x0600, c, &mut attach),
                NvStatus::OK
            );
        }
        let mut corr = [0u8; 32];
        corr[1] = 1;
        assert_eq!(
            controls::dispatch_rm_control_with_gpu_id(Some(gb202), 0x0600, 0x2080_0406, &mut corr),
            NvStatus::OK
        );
        assert_ne!(u64::from_le_bytes(corr[8..16].try_into().unwrap()), 0);
        assert_ne!(u64::from_le_bytes(corr[16..24].try_into().unwrap()), 0);
        let mut classlist = [0u8; 16];
        classlist[8..16].copy_from_slice(&0x0000_7ff0_1234_5678u64.to_le_bytes());
        assert_eq!(
            controls::dispatch_rm_control_with_gpu_id(
                Some(gb202),
                0x0600,
                0x0000_0101,
                &mut classlist
            ),
            NvStatus::OK
        );
        assert_eq!(
            u64::from_le_bytes(classlist[8..16].try_into().unwrap()),
            0x0000_7ff0_1234_5678
        );
    }

    /// Answers recorded from host RM of stock 621.47 on 10de:2584 and 10de:2882.
    #[test]
    fn ga107_ad107_controls_match_stock_host_rm() {
        let id = |chip: u32, family| ProbedIdentity {
            boot0: 0,
            boot42: (chip << 20) | 0xa1000,
            boot_id: BootId::decode(0, (chip << 20) | 0xa1000),
            arch_family: family,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        };
        let word = |b: &[u8], i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        let mut srv = RmServer::new();
        let cpu = cpu::CpuInfo::detect(
            |leaf, _| match leaf {
                0 => [16, 0x6874_7541, 0x444d_4163, 0x6974_6e65],
                1 => [0x00b4_0f40, 16 << 16, 0x1818_0001, 0x1788_8010],
                _ => [0; 4],
            },
            16,
            true,
            7,
            3700,
        );
        srv.set_host_info(cpu, 0x1f_ec30_0000);
        let mut umd = vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        srv.fill_host_words(&mut umd);
        assert_eq!(
            [0x11, 0x12, 0x13, 0x14].map(|i| word(&umd, i)),
            [3700, 0x1fec8, 0x1fec3, 0x1fec3]
        );
        assert_eq!(umd[PRIVATE_UUID..PRIVATE_UUID + 16], [0; 16]);
        let uuid = 0x6818_c2b6_7e8b_fba8_fad8_0cd2_e6a3_1898u128.to_be_bytes();
        srv.set_board_uuid(uuid);
        srv.fill_host_words(&mut umd);
        assert_eq!(umd[PRIVATE_UUID..PRIVATE_UUID + 16], uuid);
        for (child, class) in [(0xff1f_e026u32, 0xc597), (0xff1f_e02c, 0x902d)] {
            let mut p = [0u8; 16];
            p[..4].copy_from_slice(&child.to_le_bytes());
            let turing = Some(id(0x166, ArchFamily::Turing));
            let st = srv.dispatch_control_params(turing, 0, 0xff04_0000, 0x906f_0101, &mut p);
            assert_eq!((st, word(&p, 1)), (NvStatus::OK, class));
        }
        for (chip, family, threed, classes, compute) in [
            (0x177, ArchFamily::Ampere, 0xc797, 125, 0xc7c0),
            (0x197, ArchFamily::Ada, 0xc997, 127, 0xc9c0),
        ] {
            let id = Some(id(chip, family));
            for (child, class) in [
                (0xff1f_e026u32, threed),
                (0xff1f_e02c, 0x902d),
                (0xff1f_e01a, 0xa140),
            ] {
                let mut p = [0u8; 16];
                p[..4].copy_from_slice(&child.to_le_bytes());
                let st = srv.dispatch_control_params(id, 0, 0xff04_0000, 0x906f_0101, &mut p);
                assert_eq!(st, NvStatus::OK);
                assert_eq!([0, 1, 2, 3].map(|i| word(&p, i)), [child, class, class, 1]);
            }
            let mut p = [0u8; 16];
            assert_eq!(
                srv.dispatch_control_params(id, 0, 0xff04_0000, 0x906f_0101, &mut p),
                NvStatus::OBJECT_NOT_FOUND
            );

            for (engine, caps) in [(9u32, 0x3e3), (0xa, 0x3e3), (0xb, 0x3e2), (0xc, 0x3e2)] {
                let mut p = [0u8; 8];
                p[..4].copy_from_slice(&engine.to_le_bytes());
                let st = srv.dispatch_control_params(id, 0, 0, 0x2080_2a03, &mut p);
                assert_eq!((st, word(&p, 1)), (NvStatus::OK, caps));
            }

            let mut p = [0u8; 0x10c];
            p[..4].copy_from_slice(&srv.gpu_id().to_le_bytes());
            p[4] = 2;
            assert_eq!(
                srv.dispatch_control_params(id, 0, 0, 0x0000_0275, &mut p),
                NvStatus::OK
            );
            assert_eq!((&p[8..24], word(&p, 0x42)), (&uuid[..], 16));
            let mut p = [0u8; 32];
            assert_eq!(
                srv.dispatch_control_params(id, 0, 0, 0x0000_0205, &mut p),
                NvStatus::OK
            );
            assert_eq!([1, 4, 7].map(|i| word(&p, i)), [1, 0x40, u32::MAX]);

            let mut p = [0u8; 4 + 200 * 4];
            assert_eq!(
                srv.dispatch_control_params(id, 0, 0, 0x0080_0292, &mut p),
                NvStatus::OK
            );
            assert_eq!(word(&p, 0), classes);
            let has = |c| (1..=classes as usize).any(|i| word(&p, i) == c);
            assert!([compute, threed, 0x902d, 0xa140, 0xc56f]
                .into_iter()
                .all(has));
            assert_eq!(word(&p, classes as usize + 1), 0);

            let mut p = [0xffu8; 4 + 84 * 4];
            assert_eq!(
                srv.dispatch_control_params(id, 0, 0, 0x2080_0170, &mut p),
                NvStatus::OK
            );
            assert_eq!(
                [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11].map(|i| word(&p, i)),
                [10, 1, 9, 0xa, 0xb, 0xc, 0x13, 0x1b, 0x22, 0x26, 0x33, 0]
            );

            let mut p = [0u8; 0x6c];
            assert_eq!(
                srv.dispatch_control_params(id, 0, 0, 0x0000_0102, &mut p),
                NvStatus::OK
            );
            assert_ne!(word(&p, 0), 0);
            assert!(
                RmServer::answers_before_gsp(id, 0x0080_0292)
                    && RmServer::answers_before_gsp(id, 0x2080_0170)
                    && RmServer::answers_before_gsp(id, 0x2080_2a03)
                    && !RmServer::answers_before_gsp(id, 0x2080_0110)
            );
        }
        assert!(!RmServer::answers_before_gsp(None, 0x0080_0292));

        // The node table of the private data and the one of escape 0x0100000f name the same nodes in the same order.
        let id = Some(id(0x197, ArchFamily::Ada));
        let mut umd = vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        fill_umdriver_private(id, 1, 0x100, &mut umd).unwrap();
        let mut list = [0xffu8; 0x2ec];
        write_node_list(id, &mut list);
        let at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        assert_eq!((at(&umd, 0x77ff), at(&list, 0x2e8)), (12, 12));
        let roles = [
            1, 0x0b, 0x0c, 0x17, 0x18, 0x1a, 0x13, 0x21, 0x24, 2, 2, 2, 0,
        ];
        for (i, role) in roles.into_iter().enumerate() {
            assert_eq!(
                (at(&umd, 0x7327 + i * 0x28), at(&list, i * 24)),
                (role, role)
            );
            let present = u32::from(i < 9);
            assert_eq!(
                (at(&umd, 0x732b + i * 0x28), at(&list, i * 24 + 4)),
                (present, present)
            );
        }
        // A program with another one of the nodes for CUDA: row, attachments and mask move with it.
        let node = |b: &[u8], n: usize| {
            [
                0x7327 + n * 0x28,
                0x7327 + n * 0x28 + 0x18,
                0x1d02 + n * 0x110,
            ]
            .map(|o| at(b, o))
        };
        assert_eq!(at(&umd, 0x1cdb), 0x11f);
        assert_eq!(node(&umd, 8), [0x24, 1, 0x1b4]);
        cuda::name_node(2, &mut umd);
        assert_eq!(at(&umd, 0x1cdb), 0x41f);
        assert_eq!(node(&umd, 8), [2, 0, 0]);
        assert_eq!(node(&umd, 10), [0x24, 1, 0x1b4]);
        assert_eq!(umd[0x1d02..0x1e12], umd[0x1d02 + 10 * 0x110..][..0x110]);
        assert_eq!(node(&umd, 12), [0, 0, 0]);
    }

    #[test]
    fn measured_boards_umdriver_private_match_stock() {
        // Expected values: the KMTQAITYPE_UMDRIVERPRIVATE blobs of stock 621.47 on 10de:1f06, 10de:2584, 10de:2882
        // and 10de:2684, and of 621.24 on 10de:2489.
        struct Want {
            chip: u32,
            family: ArchFamily,
            device: u32,
            compute: u32,
            channel: u32,
            copy: u32,
            sms: u32,
            sm_arch: u32,
            isa: u32,
            lanes: u32,
            gpcs: u32,
            tpcs: u32,
            zcull_total: u32,
            name: &'static [u8],
        }
        let cases = [
            Want {
                chip: 0x166,
                family: ArchFamily::Turing,
                device: 0x1f06,
                compute: 0xc5c0,
                channel: 0xc46f,
                copy: 0xc5b5,
                sms: 34,
                sm_arch: 0x0705,
                isa: 0x6001,
                lanes: 0x880,
                gpcs: 3,
                tpcs: 17,
                zcull_total: 272,
                name: b"NVIDIA GeForce RTX 2060 SUPER\0",
            },
            Want {
                chip: 0x177,
                family: ArchFamily::Ampere,
                device: 0x2584,
                compute: 0xc7c0,
                channel: 0xc56f,
                copy: 0xc7b5,
                sms: 18,
                sm_arch: 0x0806,
                isa: 0x7002,
                lanes: 0x900,
                gpcs: 2,
                tpcs: 9,
                zcull_total: 144,
                name: b"NVIDIA GeForce RTX 3050\0",
            },
            Want {
                chip: 0x174,
                family: ArchFamily::Ampere,
                device: 0x2489,
                compute: 0xc7c0,
                channel: 0xc56f,
                copy: 0xc7b5,
                sms: 38,
                sm_arch: 0x0806,
                isa: 0x7002,
                lanes: 0x1300,
                gpcs: 5,
                tpcs: 19,
                zcull_total: 304,
                name: b"NVIDIA GeForce RTX 3060 Ti\0",
            },
            Want {
                chip: 0x197,
                family: ArchFamily::Ada,
                device: 0x2882,
                compute: 0xc9c0,
                channel: 0xc56f,
                copy: 0xc7b5,
                sms: 24,
                sm_arch: 0x0809,
                isa: 0x7005,
                lanes: 0xc00,
                gpcs: 3,
                tpcs: 12,
                zcull_total: 192,
                name: b"NVIDIA GeForce RTX 4060\0",
            },
            Want {
                chip: 0x192,
                family: ArchFamily::Ada,
                device: 0x2684,
                compute: 0xc9c0,
                channel: 0xc56f,
                copy: 0xc7b5,
                sms: 128,
                sm_arch: 0x0809,
                isa: 0x7005,
                lanes: 0x4000,
                gpcs: 11,
                tpcs: 64,
                zcull_total: 1024,
                name: b"NVIDIA GeForce RTX 4090\0",
            },
        ];
        for w in cases {
            let (boot0, boot42) = ((w.chip << 20) | 0xa1, (w.chip << 20) | (0xa1 << 12));
            let id = ProbedIdentity {
                boot0,
                boot42,
                boot_id: BootId::decode(boot0, boot42),
                arch_family: w.family,
                gsp_abi: GspAbiVersion::R620,
                gsp_firmware: Some("gsp_ga10x.bin"),
            };
            assert_eq!(id.boot_id.implementation, w.chip & 0xf);
            let mut umd = vec![0u8; UMDRIVERPRIVATE_SIZE_621];
            fill_umdriver_private_with_vram(Some(id), 1, 0x0100, 0, &mut umd).unwrap();
            let rd = |o: usize| u32::from_le_bytes(umd[o..o + 4].try_into().unwrap());
            assert_eq!(rd(UMDRIVERPRIVATE_OFF_PCI_DEV_ID), w.device);
            assert_eq!(rd(0x022f), w.sms);
            assert_eq!(rd(0x024f), w.sm_arch);
            assert_eq!(rd(0x1893), w.isa);
            assert_eq!(rd(0x02d7), w.lanes);
            assert_eq!(rd(0x01ef + 0x07 * 8), w.gpcs);
            assert_eq!(rd(0x01ef + 0x09 * 8), w.tpcs);
            assert_eq!(rd(0x6fcb), w.zcull_total);
            let n = rd(0xb998) as usize;
            for c in [w.compute, w.channel, w.copy, 0x902d, 0xa140] {
                assert!(
                    (0..n).any(|i| rd(0xb99c + i * 4) == c),
                    "{:04x} lacks class {c:04x}",
                    w.device
                );
            }
            for (i, &b) in w.name.iter().enumerate() {
                assert_eq!(umd[0xccf8 + i * 2], b);
            }
        }
    }

    #[test]
    fn board_subsystem_is_the_boards_own_only_for_its_device() {
        assert_eq!(controls::board_subsystem(0x2b85), 0x1761_19da);
        controls::set_board_pci_ids(0x2882_10de, 0x4107_1458);
        assert_eq!(controls::board_subsystem(0x2882), 0x4107_1458);
        assert_eq!(controls::board_subsystem(0x2b85), 0x1761_19da);
        controls::set_board_pci_ids(u32::MAX, u32::MAX);
        assert_eq!(controls::board_subsystem(0x2882), 0x1761_19da);
    }

    #[test]
    fn ga106_rtx3060_umdriver_private_is_not_gb202() {
        let (boot0, boot42) = (0x1760_00a1u32, (0x176 << 20) | (0xa << 16) | (0x1 << 12));
        let ga106 = ProbedIdentity {
            boot0,
            boot42,
            boot_id: BootId::decode(boot0, boot42),
            arch_family: ArchFamily::Ampere,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        };
        assert_eq!(ga106.boot_id.implementation, 6);
        let mut umd = vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        fill_umdriver_private_with_vram(Some(ga106), 1, 0x0100, 12u64 << 30, &mut umd).unwrap();
        let rd = |o: usize| u32::from_le_bytes(umd[o..o + 4].try_into().unwrap());
        assert_eq!(rd(UMDRIVERPRIVATE_OFF_PCI_DEV_ID), 0x2504);
        assert_eq!(rd(0xb99c), 0xc7c0); // AMPERE_COMPUTE_B leads the class list
        assert_eq!(rd(0x022f), 28); // SMs
        assert_eq!(rd(0x024f), 0x0806); // SM architecture 8.6
        assert_eq!(rd(0x1893), 0x7002); // shader ISA
        for (i, &b) in b"NVIDIA GeForce RTX 3060\0".iter().enumerate() {
            assert_eq!(umd[0xccf8 + i * 2], b);
        }
    }

    #[test]
    fn turing_tu104_open_iov_specs_and_umdriver_private() {
        use controls::cmd;
        let tu104_boot0 = 0x1640_00a1u32;
        let tu104_boot42 = (0x164 << 20) | (0xa << 16) | (0x1 << 12);
        let tu104 = ProbedIdentity {
            boot0: tu104_boot0,
            boot42: tu104_boot42,
            boot_id: BootId::decode(tu104_boot0, tu104_boot42),
            arch_family: ArchFamily::Turing,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_tu10x.bin"),
        };
        assert_eq!(tu104.arch_family, ArchFamily::Turing);
        assert_eq!(tu104.boot_id.implementation, 4);

        let mut umd = vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        fill_umdriver_private(Some(tu104), 1, 0x0100, &mut umd).unwrap();
        // PCI device ID must be TU104 (0x1e81), never GB202 (0x2b85).
        let dev_id = u32::from_le_bytes(
            umd[UMDRIVERPRIVATE_OFF_PCI_DEV_ID..UMDRIVERPRIVATE_OFF_PCI_DEV_ID + 4]
                .try_into()
                .unwrap(),
        );
        let ven_dev = u32::from_le_bytes(
            umd[UMDRIVERPRIVATE_OFF_PCI_VEN_DEV_ID..UMDRIVERPRIVATE_OFF_PCI_VEN_DEV_ID + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(dev_id, 0x1e81);
        assert_eq!(ven_dev, 0x1e81_10de);

        // RM control BUS_GET_PCI_INFO (0x2080_1801) reports 0x1e81 on TU104.
        let mut pci_info = [0u8; 16];
        assert_eq!(
            controls::dispatch_rm_control_with_gpu_id(
                Some(tu104),
                0x0100,
                cmd::NV2080_CTRL_CMD_BUS_GET_PCI_INFO,
                &mut pci_info
            ),
            NvStatus::OK
        );
        assert_eq!(
            u32::from_le_bytes(pci_info[0..4].try_into().unwrap()),
            0x1e81_10de
        );

        // TU104 UMDRIVERPRIVATE must report Turing compute class (0xc5c0), SM 7.5 (0x0705 / 0x7500),
        // 48 SMs, 32 warps/SM, UTF-16LE TU104 name, and probed 4 GiB VRAM override.
        let mut umd4g = vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        fill_umdriver_private_with_vram(Some(tu104), 1, 0x0100, 4u64 << 30, &mut umd4g).unwrap();
        assert_eq!(
            u64::from_le_bytes(umd4g[0xb968..0xb970].try_into().unwrap()),
            4u64 << 30
        );
        assert_eq!(
            u32::from_le_bytes(umd4g[0xb99c..0xb9a0].try_into().unwrap()),
            0xc5c0
        );
        assert_eq!(
            u32::from_le_bytes(umd4g[0x022f..0x0233].try_into().unwrap()),
            48
        );
        // GR_CACHE index 0x09 (SHADER_PIPE_SUB_COUNT = total TPCs) is at 0x01eb + 9*8 + 4 = 0x0237.
        assert_eq!(
            u32::from_le_bytes(umd4g[0x0237..0x023b].try_into().unwrap()),
            24
        );
        assert_eq!(
            u32::from_le_bytes(umd4g[0x024f..0x0253].try_into().unwrap()),
            0x0705
        );
        assert_eq!(
            u32::from_le_bytes(umd4g[0x0257..0x025b].try_into().unwrap()),
            32
        );
        assert_eq!(
            u32::from_le_bytes(umd4g[0x1893..0x1897].try_into().unwrap()),
            0x6001
        );
        // UTF-16LE adapter name starts with "NVIDIA GeForce RTX 2080 SUPER"
        let expected_name = b"NVIDIA GeForce RTX 2080 SUPER";
        for (i, &b) in expected_name.iter().enumerate() {
            assert_eq!(umd4g[0xccf8 + i * 2], b);
            assert_eq!(umd4g[0xccf8 + i * 2 + 1], 0);
        }
        assert_eq!(umd4g[0xccf8 + expected_name.len() * 2], 0);
        assert_eq!(umd4g[0xccf8 + expected_name.len() * 2 + 1], 0);

        // NV2080_CTRL_CMD_GR_GET_GLOBAL_SM_ORDER (0x2080_121b) R620 layout (0x2818 B)
        let mut sm_r620 = vec![0u8; 0x2818];
        assert_eq!(
            controls::dispatch_rm_control_with_gpu_id(
                Some(tu104),
                0x0100,
                0x2080_121b,
                &mut sm_r620
            ),
            NvStatus::OK
        );
        assert_eq!(u16::from_le_bytes([sm_r620[0x2800], sm_r620[0x2801]]), 48);
        assert_eq!(u16::from_le_bytes([sm_r620[0x2802], sm_r620[0x2803]]), 24);
        // Last SM (#47) lives in GPC 5, local TPC 3, local SM 1, global TPC 23.
        let last_off = 47 * 20;
        assert_eq!(
            u16::from_le_bytes([sm_r620[last_off], sm_r620[last_off + 1]]),
            5
        );
        assert_eq!(
            u16::from_le_bytes([sm_r620[last_off + 2], sm_r620[last_off + 3]]),
            3
        );
        assert_eq!(
            u16::from_le_bytes([sm_r620[last_off + 4], sm_r620[last_off + 5]]),
            1
        );
        assert_eq!(
            u16::from_le_bytes([sm_r620[last_off + 6], sm_r620[last_off + 7]]),
            23
        );

        // Legacy layout (0x2418 B) also works and honors GB202 170-SM cap.
        let mut sm_legacy = vec![0u8; 0x2418];
        assert_eq!(
            controls::dispatch_rm_control_with_gpu_id(None, 0x0100, 0x2080_121b, &mut sm_legacy),
            NvStatus::OK
        );
        assert_eq!(
            u16::from_le_bytes([sm_legacy[0x2400], sm_legacy[0x2401]]),
            170
        );
        assert_eq!(
            u16::from_le_bytes([sm_legacy[0x2402], sm_legacy[0x2403]]),
            85
        );

        // RmServer::set_vram_total propagates into NV2080_CTRL_CMD_FB_GET_INFO_V2 (0x2080_1302).
        let mut srv = RmServer::new();
        srv.set_vram_total(4u64 << 30);
        let mut fb_info = [0u8; 4 + 2 * 8];
        fb_info[0..4].copy_from_slice(&2u32.to_le_bytes());
        fb_info[4..8].copy_from_slice(&0x07u32.to_le_bytes()); // RAM_SIZE (KiB)
        fb_info[12..16].copy_from_slice(&0x13u32.to_le_bytes()); // HEAP_SIZE (KiB)
        assert_eq!(
            srv.dispatch_control_params(
                Some(tu104),
                0,
                0,
                cmd::NV2080_CTRL_CMD_FB_GET_INFO_V2,
                &mut fb_info
            ),
            NvStatus::OK
        );
        assert_eq!(
            u32::from_le_bytes(fb_info[8..12].try_into().unwrap()),
            4 * 1024 * 1024
        );
        assert_eq!(
            u32::from_le_bytes(fb_info[16..20].try_into().unwrap()),
            4 * 1024 * 1024
        );
    }
}
