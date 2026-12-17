//! Exercise the registered miniport implementations with synthetic inputs.
//! The matching driver under test supplies all of the callback bodies.
use super::*;
use core::ptr::{from_mut, null_mut};
use std::boxed::Box;

// Keep the large per-adapter tables out of the ordinary test stack. The
// fixture has no physical device, hardware executor or GSP connection.
fn with_adapter(f: impl FnOnce(&mut WddmAdapterContext) + Send) {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn_scoped(scope, move || {
                let mut storage = Box::<WddmAdapterContext>::new_zeroed();
                let p = storage.as_mut_ptr();
                // SAFETY: initialize the typed objects before making a reference.
                // The remaining fields contain only raw pointers, atomic integers,
                // zero-valid queue storage, and integer arrays (as in AddDevice).
                let mut ctx = unsafe {
                    (&raw mut (*p).dxgk_interface).write(DxgkInterface::empty());
                    (&raw mut (*p).state_lock).write(SpinLock::uninit());
                    (&raw mut (*p).bar0_map).write(MappedBar0::unmapped());
                    (&raw mut (*p).adapter).write(GpuAdapter::new_added());
                    (&raw mut (*p).rm_server).write(RmServer::new());
                    (&raw mut (*p).wddm_state).write(WddmState::new());
                    (&raw mut (*p).display).write(DisplayEngine::new());
                    storage.assume_init()
                };
                f(&mut ctx);
            })
            .unwrap()
            .join()
            .unwrap();
    });
}

#[test]
fn root_size_and_entry_count_are_both_outputs() {
    // 621.01 1419A03BF-3DB. Independent page-count expression and
    // boundary vectors for the narrow byte conversion and wide round-up.
    with_adapter(|ctx| {
        let inputs = (0u32..=4096).chain([
            0x1fff_fe00,
            0x1fff_fe01,
            0x1fff_ffff,
            0x2000_0000,
            0x2000_0001,
            u32::MAX,
        ]);
        for count in inputs {
            let pages = (count & 0x1fff_ffff).div_ceil(512);
            let mut a = DxgkArgGetRootPageTableSize {
                number_of_pte: count,
                physical_adapter_index: 0x55aa,
            };
            let size = unsafe { dxgk_ddi_get_root_page_table_size(from_mut(ctx).cast(), &mut a) };
            assert_eq!(
                (size, a.number_of_pte, a.physical_adapter_index),
                (pages as usize * 4096, pages * 512, 0x55aa),
                "input {count:#x}"
            );
        }
    });
}

#[test]
fn unavailable_root_query_preserves_input() {
    let mut a = DxgkArgGetRootPageTableSize {
        number_of_pte: 513,
        physical_adapter_index: 3,
    };
    let size = unsafe { dxgk_ddi_get_root_page_table_size(null_mut(), &mut a) };
    assert_eq!(
        (size, a.number_of_pte, a.physical_adapter_index),
        (0, 513, 3)
    );
    // Defensive policy outside the WDK contract. Stock dereferences args
    // even in its diagnostics, so no null-argument parity claim.
    assert_eq!(
        unsafe { dxgk_ddi_get_root_page_table_size(null_mut(), null_mut()) },
        0
    );
}

#[test]
fn vsync_boolean_all_sources() {
    with_adapter(|ctx| {
        ctx.display.init_zeroed();
        ctx.display.commit_mode(0, DisplayMode::UHD_4K_60);
        ctx.display.commit_mode(1, DisplayMode::UHD_4K_60);
        for enable in [true, false, false, true] {
            let status =
                unsafe { dxgk_ddi_control_interrupt(from_mut(ctx).cast(), 3, u8::from(enable)) };
            assert_eq!(status, 0);
            assert_eq!(ctx.wddm_state.interrupt_mask & 8 != 0, enable);
            assert_eq!(ctx.display.heads[0].vsync_enabled(), enable);
            assert_eq!(ctx.display.heads[1].vsync_enabled(), enable);
        }
    });
}

#[test]
fn vsync_v2_broadcasts_the_inverted_state_enum() {
    with_adapter(|ctx| {
        ctx.display.init_zeroed();
        ctx.display.commit_mode(0, DisplayMode::UHD_4K_60);
        ctx.display.commit_mode(1, DisplayMode::UHD_4K_60);
        for state in [0, 1, 0, 0, 1, 2] {
            let args = DxgkArgControlInterrupt2 {
                interrupt_type: 3,
                interrupt_state: state,
            };
            let status = unsafe { dxgk_ddi_control_interrupt2(from_mut(ctx).cast(), args) };
            assert_eq!(status, 0);
            assert_eq!(ctx.display.heads[0].vsync_enabled(), state == 0);
            assert_eq!(ctx.display.heads[1].vsync_enabled(), state == 0);
            assert_eq!(ctx.wddm_state.interrupt_mask & 8 != 0, state == 0);
        }
    });
}

#[test]
fn vsync_v3_checks_mappings_and_preserves_other_sources() {
    with_adapter(|ctx| {
        ctx.display.init_zeroed();
        ctx.display.commit_mode(0, DisplayMode::UHD_4K_60);
        ctx.display.commit_mode(1, DisplayMode::UHD_4K_60);
        let all = 0xffff_fffdu32;
        for (source, state, result, enabled) in [
            (1, 0, 0, 2),
            (0, 0, 0, 3),
            (1, 1, 0, 1),
            (2, 0, NtStatus::NOT_IMPLEMENTED.raw(), 1),
            (u32::MAX, 1, NtStatus::NOT_IMPLEMENTED.raw(), 1),
            (all, 1, 0, 0),
            (all, 0, 0, 3),
            (0, 2, 0, 2),
            (1, 1, 0, 0),
        ] {
            let args = DxgkArgControlInterrupt3 {
                interrupt_type: 3,
                interrupt_state: state,
                vid_pn_source_id: source,
            };
            let status = unsafe { dxgk_ddi_control_interrupt3(from_mut(ctx).cast(), &args) };
            assert_eq!(status, result);
            assert_eq!(ctx.display.heads[0].vsync_enabled(), enabled & 1 != 0);
            assert_eq!(ctx.display.heads[1].vsync_enabled(), enabled & 2 != 0);
            assert_eq!(ctx.wddm_state.interrupt_mask & 8 != 0, enabled != 0);
        }
    });
}

#[test]
fn non_vsync_does_not_alias_the_vsync_mask() {
    with_adapter(|ctx| {
        let a = DxgkArgControlInterrupt2 {
            interrupt_type: 35,
            interrupt_state: 1,
        };
        assert_eq!(
            unsafe { dxgk_ddi_control_interrupt2(from_mut(ctx).cast(), a) },
            NtStatus::NOT_IMPLEMENTED.raw()
        );
        assert_eq!(ctx.wddm_state.interrupt_mask, 0);
        assert!(!ctx.display.heads.iter().any(|h| h.vsync_enabled()));
    });
}

fn context(ctx: &mut WddmAdapterContext) -> WddmContextWrapper {
    WddmContextWrapper {
        adapter: from_mut(ctx),
        handle: 0xc0000001,
        node_ordinal: 0,
        physical_adapter: 0,
    }
}

#[test]
fn queue_allocation_failure_clears_handle_and_releases_reservation() {
    with_adapter(|ctx| {
        let mut c = context(ctx);
        // POD, all fields are integers and raw pointers.
        let mut a: DxgkArgCreateHwQueue = unsafe { core::mem::zeroed() };
        a.h_hw_queue = from_mut(&mut c).cast();
        crate::host::fail_next_allocation();
        let status = unsafe { dxgk_ddi_create_hw_queue(from_mut(&mut c).cast(), &mut a) };
        assert_eq!(status, NtStatus::INSUFFICIENT_RESOURCES.raw());
        assert!(a.h_hw_queue.is_null());
        // The failed wrapper must not consume any queue slots.
        for _ in 0..nv_win_core::wddm_state::MAX_WDDM_HW_QUEUES {
            ctx.wddm_state.create_hw_queue(c.handle, 0x20000).unwrap();
        }
        a.h_hw_queue = from_mut(&mut c).cast();
        let status = unsafe { dxgk_ddi_create_hw_queue(from_mut(&mut c).cast(), &mut a) };
        assert_eq!(status, NtStatus::INSUFFICIENT_RESOURCES.raw());
        assert!(a.h_hw_queue.is_null());
    });
}

#[test]
fn hardware_submit_rejects_missing_inputs_before_publication() {
    with_adapter(|ctx| {
        let mut queue = WddmHwQueueWrapper {
            adapter: from_mut(ctx),
            handle: ctx.wddm_state.create_hw_queue(0xc0000001, 0x20000).unwrap(),
        };
        let mut private = [0u64; 0x590 / 8];
        for missing in 0..4 {
            let mut a: DxgkArgSubmitCommandToHwQueue = unsafe { core::mem::zeroed() };
            if missing != 0 {
                a.h_hw_queue = from_mut(&mut queue).cast()
            }
            if missing != 1 {
                a.dma_buffer_private_data = private.as_mut_ptr().cast()
            }
            if missing != 2 {
                a.dma_buffer_virtual_address = 0x10000
            }
            if missing != 3 {
                a.dma_buffer_size = 32
            }
            a.dma_buffer_private_data_size = 0x590;
            a.hw_queue_progress_fence_id = 0x1_0000_0001;
            let status = unsafe { dxgk_ddi_submit_command_to_hw_queue(from_mut(ctx).cast(), &a) };
            assert_eq!(
                (
                    status,
                    ctx.wddm_state.hw_queue_submissions,
                    ctx.wddm_state.last_doorbell_token
                ),
                (NtStatus::INVALID_PARAMETER.raw(), 0, 0),
                "missing {missing}"
            );
            assert!(ctx.wddm_state.take_pending_interrupt().is_none());
            assert!(private.iter().all(|&x| x == 0));
        }
    });
}

#[test]
fn monitored_fence_missing_queue_leaves_all_outputs_alone() {
    with_adapter(|ctx| {
        let mut c = context(ctx);
        for op in [0, 1, 2, 3] {
            for len in [31, 32, 40, 43, 44] {
                let mut buffer = [0xabab_ababu32; 16];
                let mut value = 9u64;
                let mut a: DxgkArgSignalMonitoredFence = unsafe { core::mem::zeroed() };
                a.kernel_submission_type = op;
                a.p_dma_buffer = buffer.as_mut_ptr().cast();
                a.dma_size = len;
                a.monitored_fence_cpu_va = from_mut(&mut value).cast();
                a.monitored_fence_gpu_va = 0x10000;
                a.monitored_fence_value = 0x1_0000_0002;
                let status =
                    unsafe { dxgk_ddi_signal_monitored_fence(from_mut(&mut c).cast(), &mut a) };
                assert_eq!(status, NtStatus::INVALID_PARAMETER.raw());
                assert_eq!(
                    (a.p_dma_buffer, a.dma_size),
                    (buffer.as_mut_ptr().cast(), len)
                );
                assert_eq!((value, buffer), (9, [0xabab_abab; 16]));
                assert!(ctx.wddm_state.take_pending_interrupt().is_none());
            }
        }
    })
}

#[test]
fn submissions_use_their_own_pre_dispatch_status() {
    // C01, C02, C05 have three different outer error policies.
    let result = unsafe {
        [
            dxgk_ddi_submit_command(null_mut(), core::ptr::null()),
            dxgk_ddi_submit_command_virtual(null_mut(), core::ptr::null()),
            dxgk_ddi_submit_command_to_hw_queue(null_mut(), core::ptr::null()),
        ]
    };
    assert_eq!(
        result,
        [
            0,
            NtStatus::NOT_SUPPORTED.raw(),
            NtStatus::INVALID_PARAMETER.raw()
        ]
    );
}

#[test]
fn virtual_submission_without_private_pointer_does_not_reserve_a_lane() {
    with_adapter(|ctx| {
        let mut c = context(ctx);
        let mut a: DxgkArgSubmitCommandVirtual = unsafe { core::mem::zeroed() };
        a.h_context = from_mut(&mut c).cast();
        let seq = ctx.gp_sequences;
        let status = unsafe { dxgk_ddi_submit_command_virtual(from_mut(ctx).cast(), &a) };
        assert_eq!(status, NtStatus::NOT_SUPPORTED.raw());
        assert_eq!(ctx.gp_sequences, seq);
        assert_eq!(ctx.wddm_state.virtual_commands_submitted, 0);
        assert_eq!(ctx.d3d_q_tail.load(Ordering::Acquire), 0);
    });
}

#[test]
fn no_adapter_leaves_engine_query_and_reset_outputs_untouched() {
    let mut group = QueryDependentEngineGroup {
        node_ordinal: 0,
        engine_ordinal: 0,
        dependent_node_ordinal_mask: 0xaaaa_0000_5555_1111,
    };
    let mut status = [0, 0, 0xeeee_eeeeu32];
    let mut reset = [0, 0, 0xcccc_ccccu32];
    let results = unsafe {
        [
            dxgk_ddi_query_dependent_engine_group(null_mut(), from_mut(&mut group).cast()),
            dxgk_ddi_query_engine_status(null_mut(), status.as_mut_ptr().cast()),
            dxgk_ddi_reset_engine(null_mut(), reset.as_mut_ptr().cast()),
            dxgk_ddi_reset_hw_engine(null_mut(), reset.as_mut_ptr().cast()),
        ]
    };
    assert_eq!(
        (results, group.dependent_node_ordinal_mask, status, reset),
        (
            [
                0,
                0,
                NtStatus::INVALID_PARAMETER.raw(),
                NtStatus::INVALID_PARAMETER.raw()
            ],
            0xaaaa_0000_5555_1111,
            [0, 0, 0xeeee_eeee],
            [0, 0, 0xcccc_cccc]
        )
    );
}

#[test]
fn preemption_and_timeout_no_adapter_skip_dispatch() {
    let result = unsafe {
        [
            dxgk_ddi_preempt_command(null_mut(), core::ptr::null()),
            dxgk_ddi_reset_from_timeout(null_mut()),
            dxgk_ddi_restart_from_timeout(null_mut()),
        ]
    };
    assert_eq!(result, [0; 3]);
}

#[test]
fn missing_allocation_private_data_cannot_publish_an_opening() {
    with_adapter(|ctx| {
        let mut device = WddmDeviceWrapper {
            adapter: from_mut(ctx),
            handle: ctx.wddm_state.create_device(0).unwrap(),
        };
        let mut item: DxgkOpenAllocationInfo = unsafe { core::mem::zeroed() };
        item.h_allocation = 1;
        let mut a: DxgkArgOpenAllocation = unsafe { core::mem::zeroed() };
        a.p_open_allocation = &mut item;
        a.num_allocations = 1;
        let status = unsafe {
            dxgk_ddi_open_allocation(from_mut(&mut device).cast(), from_mut(&mut a).cast())
        };
        assert_eq!(status, NtStatus::INVALID_PARAMETER.raw());
        assert!(item.h_device_specific_allocation.is_null());
        assert_eq!(
            unsafe { dxgk_ddi_close_allocation(null_mut(), null_mut()) },
            0
        );
    });
}

#[test]
fn open_allocation_rejects_a_bad_second_item_and_out_of_range_subresource() {
    with_adapter(|ctx| {
        let mut device = WddmDeviceWrapper {
            adapter: from_mut(ctx),
            handle: ctx.wddm_state.create_device(0).unwrap(),
        };
        let mut private = [[0x5au8; 0x24b]; 2];
        let mut items: [DxgkOpenAllocationInfo; 2] = unsafe { core::mem::zeroed() };
        for (i, item) in items.iter_mut().enumerate() {
            item.h_allocation = i as u32 + 1;
            item.p_private_driver_data = private[i].as_mut_ptr().cast();
            item.private_driver_data_size = 0x24a;
        }
        let mut a: DxgkArgOpenAllocation = unsafe { core::mem::zeroed() };
        a.num_allocations = 2;
        a.p_open_allocation = items.as_mut_ptr();
        a.subresource_offset = 1234;
        a.pitch = 42;
        for (subresource, size) in [(0, 0x249), (0, 0x24b), (2, 0x24a), (u32::MAX, 0x24a)] {
            a.subresource_index = subresource;
            items[1].private_driver_data_size = size;
            let status = unsafe {
                dxgk_ddi_open_allocation(from_mut(&mut device).cast(), from_mut(&mut a).cast())
            };
            assert_eq!(status, NtStatus::INVALID_PARAMETER.raw());
            assert!(items
                .iter()
                .all(|i| i.h_device_specific_allocation.is_null()));
            assert_eq!(private, [[0x5au8; 0x24b]; 2]);
            assert_eq!((a.subresource_offset, a.pitch), (1234, 42));
        }
    });
}
