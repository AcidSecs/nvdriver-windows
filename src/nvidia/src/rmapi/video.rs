//! Video engines of the GA10x path. Measured on stock 621.47 for the RTX 3050 6GB (GA107) and the RTX 4060 (AD107):
//! the firmware of both lists NVDEC0, NVENC0 and OFA0, and the stock node table gives them the roles 0x1a, 0x13 and
//! 0x21. Other GA10x and AD10x chips keep the five nodes they had.
use super::stock_tables;
use crate::gpu::{chip_arch::ArchFamily, ProbedIdentity};

/// 3D, copy, paging, compute and the second copy node.
pub const BASE_NODES: u32 = 5;
/// The node for the kernels of CUDA, behind the video engines. It is the graphics engine once more: Windows gives a node the job
/// of another program only when the running one is done or interrupted, so on the 3D node every Direct3D program waited for a
/// long kernel. The engine itself shares its time between the channels of both nodes. Stock 621.47 names it "Cuda", and
/// `nvcuda64.dll` takes the 3D node when no node has this role.
pub const CUDA_NODE: u32 = BASE_NODES + 3;
/// Role of that node in the tables user mode reads.
pub const CUDA_ROLE: u32 = 0x24;
/// The per-node arrays of the kernel driver hold at least this many.
pub const MAX_NODES: u32 = CUDA_NODE + 1;

/// Nodes whose channels belong to the graphics engine.
pub const fn is_graphics(node: u32) -> bool {
    matches!(node, 0 | 3 | 4 | CUDA_NODE)
}

/// Nodes whose contexts can have further channels for lists of their own, which a job names.
pub const fn has_lists(node: u32) -> bool {
    matches!(node, 0 | CUDA_NODE)
}

/// A video engine as the RM names it: public engine ID, class of the object that drives it, and the `ENGDESC` of its
/// falcon in `NV2080_CTRL_CMD_GPU_GET_CONSTRUCTED_FALCON_INFO`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoEngine {
    pub role: u32,
    pub id: u32,
    pub class: u32,
    pub falcon: u32,
    /// `DXGK_ENGINE_TYPE` of the node.
    pub kind: u32,
    pub name: &'static [u8],
}

/// The video engine behind a node ordinal.
pub fn engine(identity: Option<ProbedIdentity>, ordinal: u32) -> Option<VideoEngine> {
    let id = identity?;
    stock_tables::engines(super::controls::chip_specs(identity).pci_device_id)?;
    // The three classes differ from one generation to the next only in their upper byte.
    let generation: u32 = if id.arch_family == ArchFamily::Ada {
        0xc900
    } else {
        0xc700
    };
    let row = |role, rm, class: u32, falcon: u32, kind, name| VideoEngine {
        role,
        id: rm,
        class: generation | class,
        falcon: falcon << 8,
        kind,
        name,
    };
    match ordinal.checked_sub(BASE_NODES)? {
        0 => Some(row(0x1a, 0x13, 0xb0, 0x8f_99e1, 2, b"VideoDecode")),
        1 => Some(row(0x13, 0x1b, 0xb7, 0xe9_7b6c, 3, b"VideoEncode")),
        2 => Some(row(0x21, 0x33, 0xfa, 0xdd_7bab, 0, b"OFA_0")),
        _ => None,
    }
}

/// How many nodes the driver reports for this board.
pub fn node_count(identity: Option<ProbedIdentity>) -> u32 {
    if engine(identity, BASE_NODES).is_some() {
        MAX_NODES
    } else {
        BASE_NODES
    }
}

/// Bytes of `NV2080_CTRL_GPU_GET_CONSTRUCTED_FALCON_INFO`: a count and 64 rows of five words.
pub const FALCON_INFO_BYTES: usize = 4 + 0x40 * 0x14;

/// Context bytes of a falcon in the reply of that control.
pub fn falcon_context(reply: &[u8], descriptor: u32) -> Option<u32> {
    let word = |at: usize| Some(u32::from_le_bytes(reply.get(at..at + 4)?.try_into().ok()?));
    let count = (word(0)? as usize).min(0x40);
    (0..count).find_map(|i| {
        let at = 4 + i * 0x14;
        (word(at)? == descriptor).then(|| word(at + 8)).flatten()
    })
}

/// Bytes of `NV2080_CTRL_GPU_PROMOTE_CTX_PARAMS`.
pub const PROMOTION_BYTES: usize = 0x230;

/// `NV2080_CTRL_CMD_GPU_PROMOTE_CTX` for the context buffer of a video falcon, in the one-buffer form that
/// `kflcnAllocContext` uses for an address space the caller owns: the physical pages first, then their address once
/// the engine object exists.
pub fn falcon_promotion(
    out: &mut [u8],
    engine: u32,
    client: u32,
    channel: u32,
    pages: Option<(u64, u64)>,
    mapping: Option<u64>,
) -> Option<&mut [u8]> {
    let p = out.get_mut(..PROMOTION_BYTES)?;
    if engine == 0 || client == 0 || channel == 0 || pages.is_some() == mapping.is_some() {
        return None;
    }
    p.fill(0);
    let mut put = |at: usize, v: &[u8]| p[at..at + v.len()].copy_from_slice(v);
    put(0x00, &engine.to_le_bytes());
    put(0x0c, &client.to_le_bytes());
    put(0x10, &channel.to_le_bytes());
    put(0x28, &1u32.to_le_bytes());
    if let Some((pa, size)) = pages {
        put(0x04, &client.to_le_bytes());
        put(0x20, &size.to_le_bytes());
        put(0x30, &pa.to_le_bytes());
        put(0x40, &size.to_le_bytes());
        // Coherent system memory, not cached by the GPU; initialize it, not mapped yet.
        put(0x48, &5u32.to_le_bytes());
        put(0x4e, &[1, 1]);
    }
    if let Some(va) = mapping {
        put(0x38, &va.to_le_bytes());
    }
    Some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::{chip_arch::BootId, gsp_rpc::GspAbiVersion};

    fn board(chip: u32, arch_family: ArchFamily) -> Option<ProbedIdentity> {
        let boot42 = (chip << 20) | 0xa1000;
        Some(ProbedIdentity {
            boot0: 0,
            boot42,
            boot_id: BootId::decode(0, boot42),
            arch_family,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        })
    }

    #[test]
    fn measured_boards_have_three_video_nodes() {
        for (id, classes) in [
            (board(0x177, ArchFamily::Ampere), [0xc7b0, 0xc7b7, 0xc7fa]),
            (board(0x197, ArchFamily::Ada), [0xc9b0, 0xc9b7, 0xc9fa]),
        ] {
            assert_eq!(node_count(id), 9);
            let e = [5, 6, 7].map(|n| engine(id, n).unwrap());
            assert_eq!(e.map(|e| e.class), classes);
            assert_eq!(e.map(|e| e.id), [0x13, 0x1b, 0x33]);
            assert_eq!(e.map(|e| e.role), [0x1a, 0x13, 0x21]);
            assert!(engine(id, 4).is_none() && engine(id, CUDA_NODE).is_none());
        }
        assert_eq!((0..MAX_NODES).filter(|&n| is_graphics(n)).count(), 4);
        assert!(has_lists(0) && has_lists(CUDA_NODE) && !has_lists(3) && !has_lists(4));
        assert_eq!(node_count(board(0x176, ArchFamily::Ampere)), 5);
        assert_eq!(node_count(None), 5);
    }

    #[test]
    fn falcon_packets_match_the_open_kernel_modules() {
        let word = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let mut raw = [0xa5; 0x700];
        let p = falcon_promotion(&mut raw, 0x13, 7, 9, Some((0x1234_5000, 0x3000)), None).unwrap();
        assert_eq!(p.len(), PROMOTION_BYTES);
        // engineType, hClient, ChID, hChanClient, hObject, hVirtMemory, size, entryCount
        assert_eq!(
            [0, 4, 8, 12, 16, 20, 0x20, 0x28].map(|at| word(p, at)),
            [0x13, 7, 0, 7, 9, 0, 0x3000, 1]
        );
        // PA, VA, size, attributes, buffer 0 with bInitialize and bNonmapped
        assert_eq!(
            [0x30, 0x38, 0x40, 0x48, 0x4c].map(|at| word(p, at)),
            [0x1234_5000, 0, 0x3000, 5, 0x0101_0000]
        );
        let p = falcon_promotion(&mut raw, 0x13, 7, 9, None, Some(0xff_e400_0000)).unwrap();
        assert_eq!(
            [0, 4, 0x20, 0x28, 0x30, 0x38, 0x3c, 0x40, 0x48, 0x4c].map(|at| word(p, at)),
            [0x13, 0, 0, 1, 0, 0xe400_0000, 0xff, 0, 0, 0]
        );
        assert!(falcon_promotion(&mut raw, 0x13, 7, 9, None, None).is_none());

        let mut reply = [0u8; FALCON_INFO_BYTES];
        reply[..4].copy_from_slice(&1u32.to_le_bytes());
        for (k, v) in [0x8f99_e100u32, 1, 0x2000, 3, 0].into_iter().enumerate() {
            reply[4 + k * 4..8 + k * 4].copy_from_slice(&v.to_le_bytes());
        }
        assert_eq!(falcon_context(&reply, 0x8f99_e100), Some(0x2000));
        assert_eq!(falcon_context(&reply, 0xe97b_6c00), None);
    }
}
