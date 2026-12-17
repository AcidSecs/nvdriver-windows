//! Exercise the same volatile accessors, queue and dispatcher as the KMD
//! with BAR and coherent allocations backed only by the host test heap.
use super::*;

struct Fixture {
    session: *mut GspRuntimeSession,
    bar: MappedBar0,
}
impl Fixture {
    fn new() -> Self {
        let session = unsafe { GspRuntimeSession::alloc_uninit() };
        assert!(!session.is_null());
        let bar = unsafe {
            MappedBar0::map(PciResourceBar {
                bar_index: 0,
                flags: 0,
                physical_address: 0x1000,
                size: 0x112000,
            })
        }
        .unwrap();
        let fixture = Self { session, bar };
        let s = unsafe { &mut *fixture.session };
        s.shm_dma = unsafe {
            DmaAllocation::alloc_coherent(s.queues.total_bytes() as usize, DEFAULT_DMA_MAX_PHYS)
        };
        assert!(s.shm_dma.is_some());
        fixture
    }
    fn page(&mut self, slot: u32) -> &mut [u8] {
        let s = unsafe { &mut *self.session };
        let off = s.queues.msgq_entry(slot) as usize;
        let mem = unsafe { s.shm_dma.as_mut().unwrap().as_bytes_mut() };
        &mut mem[off..off + MSG_PAGE_BYTES]
    }
    fn inject(&mut self, slot: u32, seq: u32) {
        let rpc = RpcHeader::request(func::GSP_RM_CONTROL, 1, seq, 0);
        pack_message_620(
            self.page(slot),
            NVDM_TYPE_RM_RPC,
            &rpc,
            &[0xcd],
            false,
            None,
        )
        .unwrap();
    }
    fn receive(&mut self) -> Result<Option<Msg620>, NvStatus> {
        unsafe { &mut *self.session }.recv_msg_620(&mut self.bar, 0)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        unsafe {
            self.bar.unmap();
            GspRuntimeSession::destroy(self.session);
        }
    }
}

#[test]
fn stale_then_fresh_releases_both_dma_slots_in_one_call() {
    let mut f = Fixture::new();
    f.inject(0, 1);
    f.inject(1, 2);
    f.page(0)[..4].copy_from_slice(&MCTP_MAGIC_SEEN.to_le_bytes());
    f.bar.write32(NV_PGSP_QUEUE_TAIL_0, 2);
    assert!(matches!(f.receive(),Ok(Some(Msg620::Rpc(h,1)))if h.sequence==2));
    assert_eq!(f.bar.read32(NV_PGSP_MSGQ_TAIL_0), 2);
    assert_eq!(&f.page(1)[..4], &MCTP_MAGIC_SEEN.to_le_bytes());
}

#[test]
fn bad_rpc_body_does_not_steal_the_next_completion() {
    let mut f = Fixture::new();
    f.inject(0, 7);
    f.inject(1, 8);
    f.page(0)[MSG_ELEM_HDR_620_NO_ENC + 4] ^= 1;
    f.bar.write32(NV_PGSP_QUEUE_TAIL_0, 2);
    assert!(matches!(f.receive(), Err(NvStatus::INVALID_DATA)));
    assert_eq!(f.bar.read32(NV_PGSP_MSGQ_TAIL_0), 1);
    assert_eq!(&f.page(0)[..4], &MCTP_MAGIC_SEEN.to_le_bytes());
    assert!(matches!(f.receive(),Ok(Some(Msg620::Rpc(h,1)))if h.sequence==8));
}

#[test]
fn malformed_transport_releases_one_unmarked_page() {
    let mut f = Fixture::new();
    f.inject(0, 0);
    f.page(0)[4..8].fill(0);
    f.bar.write32(NV_PGSP_QUEUE_TAIL_0, 1);
    assert!(matches!(f.receive(), Err(NvStatus(0x3a))));
    assert_eq!(f.bar.read32(NV_PGSP_MSGQ_TAIL_0), 1);
    assert_eq!(
        &f.page(0)[..4],
        &nv_win_core::gpu::gsp_rpc::MCTP_MAGIC.to_le_bytes()
    );
}

#[test]
fn two_turns_publish_all_63_slots_and_do_not_overwrite_an_unread_page() {
    let mut f = Fixture::new();
    let s = unsafe { &mut *f.session };
    let cap = s.queues.count;
    assert_eq!(cap, 63);
    for seq in 0..cap {
        assert_eq!(
            s.push_rpc(Some(&mut f.bar), func::GSP_RM_CONTROL, &[seq as u8]),
            Ok(seq)
        );
    }
    assert_eq!(f.bar.read32(NV_PGSP_QUEUE_HEAD_0), cap);
    f.bar.write32(NV_PGSP_CMDQ_TAIL_0, 0xffffeeee);
    assert_eq!(
        s.push_rpc(Some(&mut f.bar), func::GSP_RM_CONTROL, &[0xff]),
        Err(NvStatus(3))
    );
    assert_eq!(s.rpc_seq, cap);
    assert_eq!(f.bar.read32(NV_PGSP_QUEUE_HEAD_0), cap);
    let first = s.queues.cmdq_entry(0) as usize;
    let mem = unsafe { s.shm_dma.as_ref().unwrap().as_bytes() };
    assert_eq!(mem[first + MSG_ELEM_HDR_620_NO_ENC + RPC_HEADER_BYTES], 0);
    f.bar.write32(NV_PGSP_CMDQ_TAIL_0, cap);
    for seq in cap..2 * cap {
        assert_eq!(
            s.push_rpc(Some(&mut f.bar), func::GSP_RM_CONTROL, &[seq as u8]),
            Ok(seq)
        );
    }
    assert_eq!(f.bar.read32(NV_PGSP_QUEUE_HEAD_0), 2 * cap);
}
