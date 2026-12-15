# nvdriver-windows Performance Findings

Distilled durable truths and rejected ideas from `perf/optimization_status.md`. Read before proposing new experiments.

## Established Truths

1. **RTX 5090 Clocks (2026-12-15):** Under `nvdriver_wddm.sys` `20.0.16.2303`, GSP-RM already runs the RTX 5090 at **2,407 MHz core / 14,001 MHz GDDR7** (575 W power limit). Low FPS on cross-adapter D3D11 workloads is **not** a 210 MHz P8 clock-lock issue.
2. **Vulkan `NVGL` Segment Routing (2026-12-15, commit `1bf0733`):** Misclassifying `NVGL` bit `0x800` as `CrossAdapter` forced all 32 MiB Vulkan heaps into SysMem Segment 2 (`3.21 FPS`). Restricting `is_std_cross_adapter` to `!is_nvgl` moved Vulkan heaps to GDDR7 VRAM Segment 1, lifting 3DMark Solar Bay to **155–160 FPS** (~50× speedup).
3. **PresentMon on Cross-Adapter VirtIO DOD (2026-12-15):** PresentMon 2.6.1 must be invoked elevated with `--no_track_gpu --no_track_display` to record frame rows on `nvdriver_wddm.sys`.

## Rejected Ideas

1. **Removing `BAR0_L2_SYSMEM_INVALIDATE` on submit (2026-12-15, Exp 1 `20.0.16.2304`):** Removing the entire `flush_tlb_gb202()` from `submit_d3d_async` / `dxgk_ddi_submit_command_virtual` caused `HwHung` / `ResetEng` on Node 2 (`0x005f404b`) because Blackwell `GB202` GPU L2 can hold stale SysMem lines without `BAR0_L2_SYSMEM_INVALIDATE`. Never skip L2 sysmem invalidation on CPU-written SysMem pushbuffers.
2. **Skipping `BAR0_MMU_INVALIDATE` (`SYS_MEMBAR | ACK_GLOBALLY`) on submit (2026-12-15, Exp 1b `20.0.16.2305`):** Splitting out `BAR0_MMU_INVALIDATE` and keeping only `BAR0_L2_SYSMEM_INVALIDATE` caused `GspEvt 0x1004` (MMU fault) + `ResetEng` on `heaven`. Keep full `flush_tlb_gb202` on submit.
3. **Measurement Trap — Locked Session (`LogonUI`) (2026-12-15):** Driver install triggers `LogonUI`; running PresentMon while locked causes `DXGI_STATUS_OCCLUDED` (~1,090 FPS false positive on `goose`). `bench.ps1` now aborts if `LogonUI` is active in the console session.
4. **32-entry MRU VA→PA cache in `read_d3d_gpfifo` (2026-12-15, Exp 4 `20.0.16.2308`):** Neutral (`goose` +0.16%, `heaven` -0.25%). `walk_va_to_pa` is not on the critical path for `goose` (62 Hz DWM-capped) or `heaven` (8.1 FPS). Reverted.
5. **Restricting `is_std_cross_adapter` to `(seg_pref & 1) == 0` (2026-12-15, Exp 5 `20.0.16.2309`):** Broke `dwm.exe` (`LogonUI=2` crash-loop) because DWM cross-adapter `NVDX` surfaces carry `seg_pref == 0x41` (`VRAM | Aperture`) with `nvda_flags & 0x800`. Keep `!is_nvgl && (nvda_flags & 0x800) != 0`.
6. **Blocking `fast_spin = 150 µs` inside `submit_d3d_async` (2026-12-15, Exp 6 `20.0.16.2311`):** Triggered `GspEvt 0x1004` / `ResetEng` by stalling `hw_completion_poller` before draining subsequent queued items. Keep `spin_us = 0` in `submit_d3d_async`.





