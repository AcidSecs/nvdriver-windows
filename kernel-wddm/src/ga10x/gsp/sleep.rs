//! GSP-RM sleeps with the card and goes on afterwards with everything it had: clients, channels, contexts.
//!
//! The order is that of `gpu_suspend.c`, `kernel_gsp.c`, `kernel_gsp_tu102.c` and `fbsr_gm107.c` in NVIDIA's open kernel modules
//! 620.85.02. GSP-RM writes its own video memory into memory of the system, Booter Unload writes WPR2 there, too, signed and
//! encrypted, and Booter Load brings WPR2 back. Then GSP-RM fetches the rest and says `GSP_RESUME_DONE`.

use super::*;
use nv_rs_core::gpu::gsp_boot::GspSrMeta;
use nv_rs_core::gpu::gsp_rpc::func;
use nv_win_core::gpu::system_memory;

/// `GMCAPI_GSP_SUSPEND_FLAGS_PM_TRANSITION`
const SUSPEND_PM: u8 = 1;
/// `GSP_ARGUMENTS_FLAG_IN_PM_TRANSITION`
const ARGS_IN_PM: u32 = 1;
/// `GSP_SR_INIT_ARGUMENTS`: `NV2080_CTRL_GPU_SET_POWER_STATE_GPU_LEVEL_3` and `GPU_STATE_FLAGS_PM_SUSPEND`.
const OLD_LEVEL: u32 = 3;
const LEVEL_FLAGS: u32 = 8;

/// The system memory of one sleep. Zero-valid: there is none.
pub(super) struct Kept {
    /// `GspFwSRMeta`: where WPR2 goes.
    meta: DmaBuf,
    wpr2: Radix3,
    /// For the video memory of GSP-RM outside of WPR2.
    heap: Radix3,
    /// `GSP_RESUME_DONE` has come.
    pub(super) awake: bool,
}

impl Radix3 {
    /// Without data, for GSP-RM to write into.
    fn blank(pci: *mut c_void, bytes: u64) -> Result<Self, i32> {
        let mut new = Self {
            addr: 0,
            bytes,
            handle: ptr::null_mut(),
        };
        let len = bytes as usize;
        match unsafe {
            nv_rs_gsp_radix3_alloc(pci, ptr::null(), len, &mut new.addr, &mut new.handle)
        } {
            0 => Ok(new),
            error => Err(error),
        }
    }
}

impl Ga10xGsp {
    /// Gets the memory for a sleep and shows GSP-RM where its video memory goes: `object` is the client, the device
    /// and the handle of that memory. Returns the address of the description of WPR2. After an error GSP-RM runs on.
    #[inline(never)]
    pub(crate) fn prepare_sleep(&mut self, object: (u32, u32, u32)) -> Result<u64, i32> {
        if !self.gmc
            || !self.running
            || self.is_fmc_boot()
            || fsp::boots_through_fsp(self.fw_family)
        {
            return Err(EOPNOTSUPP);
        }
        self.free_kept();
        let l = &self.layout;
        let (start, end) = (l.nonwpr_addr + l.nonwpr_size, l.frts_addr + l.frts_size);
        // At most all that is behind the memory of the clients.
        let own = start.checked_sub(self.static_gmc.heap_limit + 1);
        let own = own.ok_or(EINVAL)? + l.vga_size;
        let wpr2 = end.checked_sub(start).ok_or(EINVAL)?;
        self.kept.wpr2 = Radix3::blank(self.pci, wpr2)?;
        self.kept.heap = Radix3::blank(self.pci, own)?;
        self.kept.meta.alloc_into(&mut self.dma, GSP_PAGE)?;
        let mut meta = [0u8; 256];
        GspSrMeta::new(self.kept.wpr2.addr(), wpr2)
            .write_header_le(&mut meta)
            .ok_or(EINVAL)?;
        self.kept.meta.write(&mut self.dma, 0, &meta)?;
        self.show_heap(object)?;
        Ok(self.kept.meta.addr())
    }

    /// `ALLOC_MEMORY` for the pages of `kept.heap`.
    #[inline(never)]
    fn show_heap(&mut self, object: (u32, u32, u32)) -> Result<(), i32> {
        let pages = self.kept.heap.pages() as usize;
        let len = system_memory::message_bytes(pages).ok_or(E2BIG)?;
        let mut message = Bytes::zeroed(len)?;
        let handle = self.kept.heap.handle;
        system_memory::write(message.get(), object, |page| unsafe {
            nv_rs_gsp_radix3_page(handle, page)
        });
        let (status, _) = self.rpc_inplace(func::ALLOC_MEMORY, message.get(), len)?;
        self.note(
            b"sleep: memory for GSP-RM (status, bytes, bytes of WPR2)\0",
            u64::from(status),
            self.kept.heap.bytes,
            self.kept.wpr2.bytes,
            0,
        );
        (status == 0).then_some(()).ok_or(EIO)
    }

    /// GSP-RM writes all it has to system memory and ends. When this returns true the card can lose its power.
    #[inline(never)]
    pub(crate) fn fall_asleep(&mut self) -> bool {
        let suspended = self.suspend_gmc(SUSPEND_PM);
        self.running = false;
        if !suspended {
            return false;
        }
        let meta = self.kept.meta.addr();
        let saved = self.end_wpr2(meta as u32, (meta >> 32) as u32);
        let queues = self.queue_registers();
        self.note(
            b"sleep: queue registers\0",
            queues[0],
            queues[1],
            queues[2],
            queues[3],
        );
        // Nothing on the card may touch system memory any more.
        let stopped = self.reset(GSP).is_ok() & self.reset(SEC2).is_ok();
        saved && stopped
    }

    fn queue_registers(&self) -> [u64; 4] {
        use msgq_gmc::{gsp_msgq_head, gsp_msgq_tail, gsp_queue_head, gsp_queue_tail};
        [
            gsp_queue_head(0),
            gsp_queue_tail(0),
            gsp_msgq_head(0),
            gsp_msgq_tail(0),
        ]
        .map(|register| u64::from(self.rd(register)))
    }

    /// GSP-RM goes on after [`Self::fall_asleep`]. The card answers and has set up its memory.
    #[inline(never)]
    pub(crate) fn wake_up(&mut self) -> Result<(), i32> {
        let began = now_ns();
        unsafe { self.bus_master.enable(self.pci) }?;
        self.program_sysmem_flush()?;
        // kgspPopulateGspRmInitArgs: the stack is where it was.
        let level = gsp_gmc::rm_args::sr_init() as u64;
        for (at, value) in [
            (gsp_gmc::rm_args::flags() as u64, ARGS_IN_PM),
            (level, OLD_LEVEL),
            (level + 4, LEVEL_FLAGS),
        ] {
            self.rmargs.wr32(&self.dma, at, value)?;
        }
        // kgspBootstrap_TU102 with KGSP_BOOT_MODE_SR_RESUME: neither FWSEC-FRTS nor the reset into RISC-V.
        self.run_ad10x_scrubber_if_needed()?;
        self.kept.awake = false;
        let meta = self.kept.meta.addr();
        let (error, more) = self.run(0, SEC2, meta as u32, Some((meta >> 32) as u32))?;
        if error != 0 {
            self.error(
                b"wake: booter-load (mbox0, mbox1)\0",
                u64::from(error),
                u64::from(more),
                0,
                0,
            );
            self.dump(b"wake: booter-load failed\0");
            return Err(EIO);
        }
        self.fwr(GSP, 0x080, 0);
        if !self.riscv_active() && !self.gsp_suspended() {
            self.dump(b"wake: RISC-V not active\0");
            return Err(EIO);
        }
        self.running = true;
        let end = now_ns() + INIT_DONE_TIMEOUT_MS * 1_000_000;
        while !self.kept.awake {
            let drained = self.drain_gmc(u32::MAX, 0, end, &mut DrainOut::default());
            if drained.is_err() || now_ns() > end {
                self.running = false;
                let queues = self.queue_registers();
                self.error(
                    b"wake: no GSP_RESUME_DONE (queue registers)\0",
                    queues[0],
                    queues[1],
                    queues[2],
                    queues[3],
                );
                self.dump(b"wake\0");
                self.dump_gmc();
                return Err(drained.err().unwrap_or(ETIMEDOUT));
            }
            sleep_us(100);
        }
        let queues = self.queue_registers();
        self.note(
            b"wake: GSP-RM goes on (us, queue head, tail, status head)\0",
            (now_ns() - began) / 1000,
            queues[0],
            queues[1],
            queues[2],
        );
        Ok(())
    }

    /// Frees the memory of a sleep. GSP-RM does not know it any more, or does not run.
    pub(crate) fn free_kept(&mut self) {
        self.kept.wpr2.free();
        self.kept.heap.free();
        self.kept.meta.free(&mut self.dma);
    }
}
