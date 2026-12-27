//! What Windows and the user mode drivers are told when nodes take hardware queues (hardware-accelerated GPU scheduling).
//!
//! Stock 621.47 on TU106 then has no nodes for asynchronous compute and for a second graphics list: programs put that work into
//! queues of the 3D node. Its copy nodes for programs take hardware queues too.
use super::cuda;
use nv_win_abi::wddm::UMDRIVERPRIVATE_SIZE_621;

/// The nodes that take them, 3D and copy, and how many jobs of one queue Windows lets the card have at a time.
pub const NODES: [(u32, u32); 2] = [(0, 12), (1, 32)];
/// The nodes that user mode does not see in this mode.
const LEFT_OUT: [usize; 2] = [3, 4];

/// Jobs of one queue of this node that the card has at a time. `None`: the node takes no hardware queues.
pub fn in_flight(node: u32) -> Option<u32> {
    NODES.iter().find(|n| n.0 == node).map(|n| n.1)
}

/// `DXGK_NODEMETADATA`, after [`super::fill_node_metadata`]: `ContextSchedulingSupported`, and from bit 16 on
/// `MaxInFlightHwQueueBuffers`.
pub fn metadata(node: u32, out: &mut [u8]) {
    if let Some(jobs) = in_flight(node) {
        if let Some(flags) = out.get_mut(0x44..0x48) {
            flags.copy_from_slice(&(jobs << 16 | 1).to_le_bytes());
        }
    }
}

/// `UMDRIVERPRIVATE`, when all the rest is in it: the node table (`+0x08` takes hardware queues, `+0x14` how many jobs) and two
/// words that stock sets in this mode only.
pub fn private_data(out: &mut [u8]) {
    if out.len() != UMDRIVERPRIVATE_SIZE_621 {
        return;
    }
    for node in LEFT_OUT {
        cuda::leave_out(node, out);
    }
    let mut set = |at: usize, value: u32| out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    for (node, jobs) in NODES {
        let row = 0x7327 + node as usize * 0x28;
        set(row + 0x08, 1);
        set(row + 0x14, jobs);
    }
    set(0xccd4, 1);
    set(0xccd8, 1);
}

#[cfg(test)]
mod tests {
    use super::super::{
        fill_node_metadata, fill_umdriver_private_with_vram, test_cards, UMDRIVERPRIVATE_SIZE_621,
    };
    use super::*;
    extern crate std;

    #[test]
    fn the_3d_node_and_the_copy_node_take_them() {
        let card = Some(test_cards::start(0x1f06));
        for (node, flags) in [(0, 0x000c_0001), (1, 0x0020_0001), (2, 0), (3, 0)] {
            let mut out = [0; 0x4a];
            fill_node_metadata(card, node, &mut out).unwrap();
            metadata(node, &mut out);
            assert_eq!(out[0x44..0x48], u32::to_le_bytes(flags), "{node}");
            assert_eq!(out[0x48], 1);
        }
    }

    #[test]
    fn programs_see_the_nodes_of_the_mode() {
        let card = Some(test_cards::start(0x1f06));
        let mut out = std::vec![0; UMDRIVERPRIVATE_SIZE_621];
        fill_umdriver_private_with_vram(card, 1, 0x100, 0, &mut out).unwrap();
        cuda::name_node(1, &mut out);
        let before = out.clone();
        private_data(&mut out);
        let row = |data: &[u8], node: usize| -> [u32; 7] {
            core::array::from_fn(|i| {
                let at = 0x7327 + node * 0x28 + i * 4;
                u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
            })
        };
        assert_eq!(row(&out, 0), [1, 1, 1, 1, 0, 12, 1]);
        let mut copy = row(&before, 1);
        (copy[2], copy[5]) = (1, 32);
        assert_eq!(row(&out, 1), copy);
        for node in LEFT_OUT {
            assert_eq!(row(&out, node), cuda::ABSENT_ROW);
        }
        for node in [2, 5, 6, 7, 8, 9, 10] {
            assert_eq!(row(&out, node), row(&before, node), "{node}");
        }
        assert_eq!(out[0x1cdb], before[0x1cdb] & !0x18);
        assert_eq!(out[0x77ff..0x7803], before[0x77ff..0x7803]);
    }
}
