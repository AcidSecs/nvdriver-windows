//! What a GMCAPI GSP-RM (620.85.02) needs from the CPU on Turing and not on GA10x / AD10x: the generic falcon
//! bootloader command, the LibOS 2 log regions, the out-of-memory report region and the size of the firmware heap.
//!
//! Ported from `nvdriver` #1818 (commit `66e61204`, MIT), which booted GSP-RM 620.73.04 on TU102, TU104 and TU106.
//! The reference is NVIDIA's open kernel module 620.85.02: `kernel_gsp_falcon_tu102.c`, `kernel_falcon_tu102.c`,
//! `kernel_gsp.c`. `turing_gmc_vectors.rs` holds the register trace of those functions, compiled from that tree.

/// `NV_ERR_INVALID_ARGUMENT`
const INVALID_ARGUMENT: u32 = 0x1f;

/// `NV_PGSP`, the base of the GSP falcon.
const FALCON: u32 = 0x0011_0000;
const MAILBOX0: u32 = FALCON + 0x040;
const BOOTVEC: u32 = FALCON + 0x104;
const HWCFG: u32 = FALCON + 0x108;
const DMACTL: u32 = FALCON + 0x10c;
const IMEMC0: u32 = FALCON + 0x180;
const IMEMD0: u32 = FALCON + 0x184;
const IMEMT0: u32 = FALCON + 0x188;
const DMEMC0: u32 = FALCON + 0x1c0;
const DMEMD0: u32 = FALCON + 0x1c4;
const FBIF_TRANSCFG0: u32 = FALCON + 0x600;
const FBIF_CTL: u32 = FALCON + 0x624;
/// `NV_PFALCON_FBIF_TRANSCFG__SIZE_1`
const TRANSCFG_COUNT: u32 = 8;
/// `NV_PFALCON_FALCON_IMEMC_AINCW` / `_DMEMC_AINCW`
const AINCW: u32 = 1 << 24;
/// `FLCN_BLK_ALIGNMENT`
const BLOCK: u32 = 256;
/// `FLCN_ERR_BINARY_NOT_STARTED`
const BINARY_NOT_STARTED: u32 = 0xfe;

/// `GMCAPI_CMD_EXEC_GENERIC_BOOTLOADER`
pub const EXEC_GENERIC_BOOTLOADER: u32 = 0x0001_0002;

/// `sizeof(RM_FLCN_BL_DMEM_DESC)`
pub const DMEM_DESC_BYTES: usize = 0x54;

/// The GSP falcon as the reference sees it: absolute BAR0 registers, and the steps that are HAL calls of their own.
/// Errors are `NV_STATUS` values.
pub trait GspFalcon {
    fn rd(&mut self, addr: u32) -> u32;
    fn wr(&mut self, addr: u32, value: u32);
    /// `kgspWaitForProcessorSuspend_HAL`
    fn wait_processor_suspend(&mut self) -> Result<(), u32>;
    /// `kflcnReset_HAL`
    fn falcon_reset(&mut self) -> Result<(), u32>;
    /// `kflcnStartCpu_HAL`
    fn start_cpu(&mut self);
    /// `kflcnWaitForHalt_HAL`
    fn wait_for_halt(&mut self) -> Result<(), u32>;
    /// `kgspExecuteCoreResume_HAL`
    fn core_resume(&mut self) -> Result<(), u32>;
}

/// The generic falcon bootloader (`ksec2GetGenericBlUcode_TU102`).
#[derive(Clone, Copy)]
pub struct GenericBl<'a> {
    pub image: &'a [u8],
    pub start_tag: u32,
    pub code_size: u32,
}

/// `GspLoadExecGenericBootloaderParams` (`rmgspseq.h`), the request of [`EXEC_GENERIC_BOOTLOADER`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GenericBlParams {
    /// `RM_FLCN_BL_DMEM_DESC`, written to DMEM as GSP-RM sent it.
    pub dmem_desc: [u8; DMEM_DESC_BYTES],
    pub dmem_desc_size: u32,
    /// 1 system memory, 2 video memory.
    pub addr_space: u32,
    /// 0 cached, 1 uncached.
    pub cpu_cache_attrib: u32,
}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

impl GenericBlParams {
    pub const BYTES: usize = 112;

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < Self::BYTES {
            return None;
        }
        let mut dmem_desc = [0u8; DMEM_DESC_BYTES];
        for (to, from) in dmem_desc.iter_mut().zip(b) {
            *to = *from;
        }
        Some(Self {
            dmem_desc,
            dmem_desc_size: word(b, DMEM_DESC_BYTES),
            addr_space: word(b, DMEM_DESC_BYTES + 4),
            cpu_cache_attrib: word(b, DMEM_DESC_BYTES + 8),
        })
    }

    /// `RM_FLCN_BL_DMEM_DESC.ctxDma`
    pub fn ctx_dma(&self) -> u32 {
        word(&self.dmem_desc, 0x20)
    }
}

/// `kflcnDisableCtxReq_TU102`
fn disable_ctx_req(io: &mut impl GspFalcon) {
    let ctl = io.rd(FBIF_CTL);
    io.wr(FBIF_CTL, ctl | 1 << 7); // ALLOW_PHYS_NO_CTX
    io.wr(DMACTL, 0);
}

/// `s_setupLoaderAperture`: `NV_PFALCON_FBIF_TRANSCFG_TARGET` for an address space and CPU cache attribute.
const fn aperture_target(addr_space: u32, cpu_cache_attrib: u32) -> Option<u32> {
    match (addr_space, cpu_cache_attrib) {
        (2, _) => Some(0), // LOCAL_FB
        (1, 0) => Some(1), // COHERENT_SYSMEM
        (1, 1) => Some(2), // NONCOHERENT_SYSMEM
        _ => None,
    }
}

/// `s_setupLoader`: the descriptor at DMEM 0, the bootloader's code at the top of IMEM, `BOOTVEC` at its start tag.
fn setup_loader(io: &mut impl GspFalcon, p: &GenericBlParams, bl: &GenericBl) -> Result<(), u32> {
    let size = bl.code_size.next_multiple_of(BLOCK);
    let code = bl.image.get(..size as usize).ok_or(INVALID_ARGUMENT)?;
    disable_ctx_req(io);
    let target = aperture_target(p.addr_space, p.cpu_cache_attrib).ok_or(INVALID_ARGUMENT)?;
    let cfg = FBIF_TRANSCFG0 + 4 * p.ctx_dma();
    let v = io.rd(cfg);
    io.wr(cfg, v & !7 | target | 1 << 2); // MEM_TYPE PHYSICAL
                                          // s_dmemCopyTo_TU102
    io.wr(DMEMC0, AINCW);
    for at in (0..DMEM_DESC_BYTES).step_by(4) {
        io.wr(DMEMD0, word(&p.dmem_desc, at));
    }
    // HWCFG.IMEM_SIZE in blocks. The subtraction wraps in the reference too.
    let dst = (io.rd(HWCFG) & 0x1ff).wrapping_sub(size / BLOCK) << 8;
    // s_imemCopyTo_TU102: every block gets its tag before its words
    io.wr(IMEMC0, dst & 0xfffc | AINCW);
    for at in (0..code.len()).step_by(4) {
        if (at as u32).is_multiple_of(BLOCK) {
            io.wr(IMEMT0, (bl.start_tag + at as u32 / BLOCK) & 0xffff);
        }
        io.wr(IMEMD0, word(code, at));
    }
    io.wr(BOOTVEC, bl.start_tag << 8);
    Ok(())
}

/// `kgspLoadAndExecuteGenericBootloader_TU102`: GSP-RM asks the CPU to run a signed falcon program on the GSP while
/// its own core is suspended. An error is the reference's `NV_STATUS`; `TRANSCFG` then stays as it is, as there.
pub fn exec_generic_bootloader(
    io: &mut impl GspFalcon,
    p: &GenericBlParams,
    bl: &GenericBl,
) -> Result<(), u32> {
    if p.ctx_dma() >= TRANSCFG_COUNT || p.dmem_desc_size as usize != DMEM_DESC_BYTES {
        return Err(INVALID_ARGUMENT);
    }
    if let Err(status) = io.wait_processor_suspend() {
        let _ = io.rd(MAILBOX0); // printed by the reference
        return Err(status);
    }
    io.falcon_reset()?;
    disable_ctx_req(io);
    let cfg = FBIF_TRANSCFG0 + 4 * p.ctx_dma();
    let saved = io.rd(cfg);
    setup_loader(io, p, bl)?;
    io.wr(MAILBOX0, BINARY_NOT_STARTED);
    io.start_cpu();
    io.wait_for_halt()?;
    io.wr(cfg, saved);
    io.core_resume()
}

/// LibOS 2 has no kernel log and only these two tasks (`kgspHasLibosKernelLogging` is false).
pub const LOGS: [(&[u8], u64); 2] = [(b"LOGINIT", 0x1_0000), (b"LOGRM", 0x1_0000)];

/// `GSP_OOM_REPORT_BUFFER_SIZE` (`gsp_oom_report.h`). GSP-RM 620.85.02 for Turing looks up this LibOS region while it
/// starts, and does not check that it is there (`nvdriver` #1430).
pub const OOM_REPORT_BYTES: u64 = 16 * 1024;

/// `GSP_FW_HEAP_PARAM` of 620: 7 MiB more than 580 for the ucodes on TU10x (`ucode_reclaim_tu10x`).
pub const HEAP_EXTRA: u64 = 7 << 20;

/// Moves the start of the firmware heap down by [`HEAP_EXTRA`], and what lies below it with it. Takes and returns
/// `(heap address, heap size, WPR2 address, address of the unprotected heap)`. `None`: not enough room.
pub fn grow_heap(at: (u64, u64, u64, u64), fb_size: u64) -> Option<(u64, u64, u64, u64)> {
    let (heap, size, wpr2, non_wpr) = at;
    let non_wpr = non_wpr.checked_sub(HEAP_EXTRA)?;
    // The VBIOS scrubbed only the top 256 MiB (`kgspGetPrescrubbedTopFbSize`): the firmware must stay inside.
    if non_wpr < fb_size.checked_sub(256 << 20)? {
        return None;
    }
    Some((
        heap - HEAP_EXTRA,
        size + HEAP_EXTRA,
        wpr2 - HEAP_EXTRA,
        non_wpr,
    ))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{format, string::String, vec, vec::Vec};

    mod vectors {
        include!("turing_gmc_vectors.rs");
    }

    struct Log {
        regs: Vec<u32>,
        fail: &'static str,
        log: Vec<String>,
    }

    impl Log {
        fn op(&mut self, name: &str) -> Result<(), u32> {
            self.log.push(String::from(name));
            if self.fail == name {
                Err(0x65)
            } else {
                Ok(())
            }
        }
    }

    impl GspFalcon for Log {
        fn rd(&mut self, a: u32) -> u32 {
            let v = self.regs[((a - FALCON) / 4) as usize];
            self.log.push(format!("R {a} {v}"));
            v
        }
        fn wr(&mut self, a: u32, v: u32) {
            self.log.push(format!("W {a} {v}"));
            self.regs[((a - FALCON) / 4) as usize] = v;
        }
        fn wait_processor_suspend(&mut self) -> Result<(), u32> {
            self.op("SUSPEND")
        }
        fn falcon_reset(&mut self) -> Result<(), u32> {
            self.op("RESET")
        }
        fn start_cpu(&mut self) {
            let _ = self.op("START");
        }
        fn wait_for_halt(&mut self) -> Result<(), u32> {
            self.op("HALT")
        }
        fn core_resume(&mut self) -> Result<(), u32> {
            self.op("RESUME")
        }
    }

    #[test]
    fn runs_the_bootloader_as_the_reference_does() {
        let image: Vec<u8> = (0..vectors::BL_IMAGE_BYTES)
            .map(|i| (i as u32).wrapping_mul(29).wrapping_add(11) as u8)
            .collect();
        let mut io = Log {
            regs: vec![0; 0x4000],
            fail: "",
            log: Vec::new(),
        };
        for &(name, [ctx, size, space, cache, hwcfg, cfg, code], fail) in vectors::CASES {
            io.regs.fill(0);
            io.regs[0x624 / 4] = 0x5a5a_5a5a;
            io.regs[0x108 / 4] = hwcfg;
            if ctx < 8 {
                io.regs[(0x600 / 4 + ctx) as usize] = cfg;
            }
            io.fail = fail;
            io.log.push(format!("case {name}"));
            let mut dmem_desc = [0u8; DMEM_DESC_BYTES];
            for (i, b) in dmem_desc.iter_mut().enumerate() {
                *b = (i as u32 * 7 + 3) as u8;
            }
            dmem_desc[0x20..0x24].copy_from_slice(&ctx.to_le_bytes());
            let p = GenericBlParams {
                dmem_desc,
                dmem_desc_size: size,
                addr_space: space,
                cpu_cache_attrib: cache,
            };
            let bl = GenericBl {
                image: &image,
                start_tag: vectors::BL_START_TAG,
                code_size: code,
            };
            let r = exec_generic_bootloader(&mut io, &p, &bl);
            io.log.push(format!("-> {}", r.err().unwrap_or(0)));
        }
        assert_eq!(io.log.len(), vectors::TRACE.len(), "trace length");
        for (i, (got, want)) in io.log.iter().zip(vectors::TRACE).enumerate() {
            assert_eq!(got, want, "trace line {i}");
        }
    }

    #[test]
    fn decodes_the_request() {
        let b: Vec<u8> = (0..GenericBlParams::BYTES as u8).collect();
        let p = GenericBlParams::decode(&b).unwrap();
        assert_eq!(p.dmem_desc[..], b[..0x54]);
        assert_eq!(p.ctx_dma(), 0x2322_2120);
        assert_eq!(p.dmem_desc_size, 0x5756_5554);
        assert_eq!(p.addr_space, 0x5b5a_5958);
        assert_eq!(p.cpu_cache_attrib, 0x5f5e_5d5c);
        assert_eq!(GenericBlParams::decode(&b[..111]), None);
    }

    /// An 8 GiB card: 105 MiB with 580, 112 MiB with 620 (`nvdriver` `fw_heap_size_pins_tu104_8gib_...`).
    #[test]
    fn the_620_heap_is_7_mib_larger() {
        const M: u64 = 1 << 20;
        let fb = 8192 * M;
        let at = (fb - 200 * M, 105 * M, fb - 201 * M, fb - 202 * M);
        let want = (fb - 207 * M, 112 * M, fb - 208 * M, fb - 209 * M);
        assert_eq!(grow_heap(at, fb), Some(want));
        let low = (fb - 248 * M, 105 * M, fb - 249 * M, fb - 250 * M);
        assert_eq!(grow_heap(low, fb), None);
        assert_eq!(grow_heap((8, 8, 8, 8), fb), None);
    }
}
