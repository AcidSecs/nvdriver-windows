//! What Windows and the user mode drivers are told when the 3D node takes hardware queues (hardware-accelerated GPU scheduling).
//!
//! Stock 621.47 on TU106 then has no nodes for asynchronous compute and for a second graphics list: programs put that work into
//! queues of the 3D node. A copy node takes hardware queues there too. Here the copy nodes stay as they are.
use super::cuda;
use nv_win_abi::wddm::UMDRIVERPRIVATE_SIZE_621;

/// The node that takes them.
pub const NODE: u32 = 0;
/// Jobs of one queue that Windows lets the card have at a time.
const IN_FLIGHT: u32 = 12;
/// The nodes that user mode does not see in this mode.
const LEFT_OUT: [usize; 2] = [3, 4];

/// `DXGK_NODEMETADATA`, after [`super::fill_node_metadata`]: `ContextSchedulingSupported`, and from bit 16 on
/// `MaxInFlightHwQueueBuffers`.
pub fn metadata(node: u32, out: &mut [u8]) {
    if node == NODE {
        if let Some(flags) = out.get_mut(0x44..0x48) {
            flags.copy_from_slice(&(IN_FLIGHT << 16 | 1).to_le_bytes());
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
    let row = 0x7327 + NODE as usize * 0x28;
    for (at, value) in [
        (row + 0x08, 1),
        (row + 0x14, IN_FLIGHT),
        (0xccd4, 1),
        (0xccd8, 1),
    ] {
        out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        fill_node_metadata, fill_umdriver_private_with_vram, test_cards, UMDRIVERPRIVATE_SIZE_621,
    };
    use super::*;
    extern crate std;

    #[test]
    fn only_the_3d_node_takes_them() {
        let card = Some(test_cards::start(0x1f06));
        for (node, flags) in [(0, 0x000c_0001), (1, 0), (2, 0), (3, 0)] {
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
        for node in LEFT_OUT {
            assert_eq!(row(&out, node), cuda::ABSENT_ROW);
        }
        for node in [1, 2, 5, 6, 7, 8, 9, 10] {
            assert_eq!(row(&out, node), row(&before, node), "{node}");
        }
        assert_eq!(out[0x1cdb], before[0x1cdb] & !0x18);
        assert_eq!(out[0x77ff..0x7803], before[0x77ff..0x7803]);
    }
}
