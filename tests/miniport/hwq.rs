//! Hardware queues before their context has a channel, and the end of a job that the kernel wrote.
use super::*;
use crate::hw_exec::HwExecManager;
use core::mem::zeroed;
use core::ptr::{from_mut, null_mut};
use nv_win_core::channels::hw_queue::QueueRequest;
use std::alloc::{alloc_zeroed, Layout};
use std::vec::Vec;

const OK: NtStatusRaw = 0;

fn with_context(f: impl FnOnce(*mut WddmContextWrapper)) {
    let ctx = unsafe { alloc_zeroed(Layout::new::<WddmAdapterContext>()) }.cast();
    let ctx: &mut WddmAdapterContext = unsafe { &mut *ctx };
    ctx.hw_exec = unsafe { HwExecManager::alloc_uninit(&raw const ctx.shared) };
    let mut context: WddmContextWrapper = unsafe { zeroed() };
    context.adapter = ctx;
    context.handle = 5;
    context.wish.queue_group = 0x7700_0001;
    f(&mut context);
}

fn create(context: *mut WddmContextWrapper, data: &mut [u8]) -> (NtStatusRaw, Pvoid) {
    let mut args: hwq::DxgkArgCreateHwQueue = unsafe { zeroed() };
    args.private_data_size = data.len() as u32;
    if !data.is_empty() {
        args.private_data = data.as_mut_ptr().cast();
    }
    let status = unsafe { hwq::create(context.cast(), &mut args) };
    (status, args.queue)
}

fn request() -> Vec<u8> {
    let mut data = std::vec![0; QueueRequest::BYTES];
    for (at, value) in [
        (0, 0x4e56_4441),
        (8, QueueRequest::BYTES as u32),
        (0x10, 0x800),
        (0x18, 0x045b_0000),
        (0x20, 0x1_0000),
    ] {
        data[at..at + 4].copy_from_slice(&u32::to_le_bytes(value));
    }
    data
}

fn submit(context: *mut WddmContextWrapper, queue: Pvoid) -> NtStatusRaw {
    let mut args: hwq::DxgkArgSubmitCommandToHwQueue = unsafe { zeroed() };
    args.queue = queue;
    (args.commands, args.commands_size) = (0x10_0000, 0x20);
    unsafe { hwq::submit((*context).adapter.cast(), &args) }
}

#[test]
fn queues_come_before_the_channel_of_their_context() {
    with_context(|context| {
        let mut data = request();
        let (status, program) = create(context, &mut data);
        assert_eq!(status, OK);
        let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        assert_eq!(word(0x48), 0x7700_0001);
        assert_ne!(word(0x40), 0);
        assert_eq!(word(0x4c), word(0x40) & 0xffff);
        assert_eq!(word(0x50), 0x2000 / 12);
        // One that Windows makes for itself has no data.
        let (status, own) = create(context, &mut []);
        assert_eq!(status, OK);
        // Nothing runs without a channel.
        assert_ne!(submit(context, program), OK);
        assert_ne!(submit(context, own), OK);
        for queue in [program, own] {
            assert_eq!(unsafe { hwq::destroy(queue) }, OK);
        }
        assert!(unsafe { (*context).queues.iter().all(|q| q.is_null()) });
    });
}

#[test]
fn a_context_has_no_more_queues_than_channels_fit_into_its_group() {
    with_context(|context| {
        let most = unsafe { (*context).queues.len() };
        let queues: Vec<_> = (0..most).map(|_| create(context, &mut [])).collect();
        assert!(queues.iter().all(|q| q.0 == OK));
        assert_ne!(create(context, &mut []).0, OK);
        unsafe { hwq::destroy(queues[2].1) };
        assert_eq!(create(context, &mut []).0, OK);
    });
}

#[test]
fn only_contexts_with_a_group_for_them_get_queues() {
    with_context(|context| {
        assert_ne!(create(context, &mut [0; 0x20]).0, OK);
        unsafe { (*context).wish.queue_group = 0 };
        assert_ne!(create(context, &mut []).0, OK);
    });
}

#[test]
fn the_end_goes_behind_the_commands() {
    with_context(|context| {
        let (_, queue) = create(context, &mut []);
        let mut buffer = [0u32; 32];
        let mut args: DxgkArgSignalMonitoredFence = unsafe { zeroed() };
        args.kernel_submission_type = 2;
        args.p_dma_buffer = from_mut(&mut buffer[4]).cast();
        args.dma_size = 28 * 4;
        args.monitored_fence_gpu_va = 0x12_3456_7890;
        args.monitored_fence_value = 9;
        args.h_hw_queue = queue;
        let mut fence = 0u64;
        let mut mark = [0u32; 4];
        args.p_dma_buffer_private_data = mark.as_mut_ptr().cast();
        args.dma_buffer_private_data_size = 16;
        let starts = args.p_dma_buffer as usize & 0xfff == 0;
        args.monitored_fence_cpu_va = from_mut(&mut fence).cast();
        let signal =
            |args: &mut _| unsafe { dxgk_ddi_signal_monitored_fence(context.cast(), args) };
        assert_eq!(signal(&mut args), OK);
        let end = args.p_dma_buffer as usize;
        let words = (end - buffer.as_ptr() as usize) / 4 - 4;
        assert!(words == 8 || words == 10);
        assert_eq!(args.dma_size as usize, (28 - words) * 4);
        assert_eq!((buffer[3], buffer[5], buffer[8]), (0, 0x12, 9));
        // A job that draws nothing has a mark of its own, at the start of a buffer only.
        assert_eq!(
            unsafe { present::read_mark(mark.as_mut_ptr().cast(), 16) },
            starts.then_some(None)
        );
        // The card does that, when the job is done.
        assert_eq!(fence, 0);
        args.dma_size = 40;
        assert_eq!(signal(&mut args), 0xc01e_0001_u32 as i32);
        args.p_dma_buffer = null_mut();
        assert_ne!(signal(&mut args), OK);
    });
}
