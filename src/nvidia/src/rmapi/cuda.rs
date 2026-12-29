//! The nodes for the kernels of CUDA.
//!
//! Windows gives a node the job of another program only when the running one is done or was interrupted. On the 3D node every
//! Direct3D program waited for a long kernel. Stock 621.47 has a node "Cuda" for them, and `nvcuda64.dll` takes the 3D node only
//! when no node has that role. Each node here is the graphics engine once more, and the engine itself shares its time between the
//! channels of all of them.
//!
//! Stock has one such node: Windows interrupts a kernel there when another program waits. This driver cannot do that yet, so
//! there are some more of them, and each program finds another one in its private data.
use super::video;

/// The first of them, behind the video engines.
pub const FIRST: u32 = video::BASE_NODES + 3;
pub const COUNT: usize = 4;
/// Nodes of a board that has them.
pub const NODES: u32 = FIRST + COUNT as u32;
/// Role of such a node in the tables user mode reads, and that of an engine the board does not have.
pub const ROLE: u32 = 0x24;
pub const ABSENT_ROLE: u32 = 2;
/// Row of the node table in the private data for an engine the board does not have, as node 2 of the RTX 4060: role, whether the
/// engine is there, `+0x0c` a graphics class node, `+0x14` page table levels, `+0x18` a node user mode copies or draws on.
pub const ABSENT_ROW: [u32; 7] = [ABSENT_ROLE, 0, 0, 0, 0, 4, 0];

/// Which of them this node is.
pub const fn index(node: u32) -> Option<usize> {
    if node >= FIRST && node < NODES {
        Some((node - FIRST) as usize)
    } else {
        None
    }
}

/// The one for `process`: the one that was given to it before, or else the one with the fewest contexts, from `turn` on, so that
/// two programs that start at the same time get different ones.
pub fn choose(process: u64, given: &[u64; COUNT], contexts: &[u32; COUNT], turn: usize) -> usize {
    if let Some(i) = given.iter().position(|&p| p == process) {
        return i;
    }
    let mut best = turn % COUNT;
    for k in 1..COUNT {
        let i = (turn + k) % COUNT;
        if contexts[i] < contexts[best] {
            best = i;
        }
    }
    best
}

/// Makes one of them the node for CUDA in the private data. Stock 621.47 gives it the row of the 3D node in the node table
/// (`+0x7327`) with another role, the attachments of the 3D node (`+0x1d02`) and a bit in the mask of attached nodes (`+0x1cdb`),
/// if the 3D node has one. The others are absent.
pub fn name_node(index: usize, out: &mut [u8]) {
    if out.get(0x77ff..0x7803) != Some(&NODES.to_le_bytes()[..]) {
        return;
    }
    let attached = out[0x1cdb] & 1 != 0;
    for i in 0..COUNT {
        let node = FIRST as usize + i;
        if i != index {
            leave_out(node, out);
            continue;
        }
        let mut row = ABSENT_ROW;
        for (v, slot) in row.iter_mut().zip(out[0x7327..].as_chunks::<4>().0) {
            *v = u32::from_le_bytes(*slot);
        }
        row[0] = ROLE;
        write_row(node, row, out);
        out.copy_within(0x1d02..0x1d02 + 0x110, 0x1d02 + node * 0x110);
        attach(node, attached, out);
    }
}

fn write_row(node: usize, row: [u32; 7], out: &mut [u8]) {
    let slots = out[0x7327 + node * 0x28..][..0x1c].as_chunks_mut::<4>().0;
    for (slot, v) in slots.iter_mut().zip(row) {
        slot.copy_from_slice(&v.to_le_bytes());
    }
}

fn attach(node: usize, attached: bool, out: &mut [u8]) {
    let (byte, bit) = (0x1cdb + node / 8, 1u8 << (node % 8));
    out[byte] = out[byte] & !bit | if attached { bit } else { 0 };
}

/// Makes `node` an engine the board does not have, in the private data.
pub(super) fn leave_out(node: usize, out: &mut [u8]) {
    write_row(node, ABSENT_ROW, out);
    out[0x1d02 + node * 0x110..][..0x110].fill(0);
    attach(node, false, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_get_different_nodes() {
        let mut given = [0; COUNT];
        // Nobody has a context yet: one after the other. The same program gets the same node again.
        for turn in 0..COUNT {
            let i = choose(100 + turn as u64, &given, &[0; COUNT], turn);
            assert_eq!(i, turn);
            given[i] = 100 + turn as u64;
        }
        assert_eq!(choose(102, &given, &[0; COUNT], 7), 2);
        // Otherwise the one with the fewest contexts.
        assert_eq!(choose(9, &given, &[2, 2, 2, 0], 0), 3);
        assert_eq!(choose(9, &given, &[2, 1, 2, 2], 3), 1);
        assert_eq!(choose(9, &given, &[2; COUNT], 6), 2);
    }

    #[test]
    fn only_the_named_node_is_there() {
        let word = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let mut out = [0u8; 0x7803];
        // Without the nodes nothing changes.
        name_node(0, &mut out);
        assert!(out.iter().all(|&b| b == 0));
        out[0x77ff..].copy_from_slice(&NODES.to_le_bytes());
        out[0x1cdb..0x1cdf].copy_from_slice(&0x1fu32.to_le_bytes());
        for (at, v) in [(0, 0x1b4u32), (8, 1), (12, 9)] {
            out[0x1d02 + at..][..4].copy_from_slice(&v.to_le_bytes());
        }
        for (i, v) in [1u32, 1, 0, 1, 0, 4, 1].into_iter().enumerate() {
            out[0x7327 + i * 4..][..4].copy_from_slice(&v.to_le_bytes());
        }
        for named in [0, 2, 1] {
            name_node(named, &mut out);
            assert_eq!(word(&out, 0x1cdb), 0x1f | 1 << (FIRST + named as u32));
            for i in 0..COUNT {
                let node = FIRST as usize + i;
                let want = if i == named {
                    [ROLE, 1, 0, 1, 0, 4, 1]
                } else {
                    ABSENT_ROW
                };
                for (k, v) in want.into_iter().enumerate() {
                    assert_eq!(word(&out, 0x7327 + node * 0x28 + k * 4), v);
                }
                let entry = [0, 8, 12].map(|k| word(&out, 0x1d02 + node * 0x110 + k));
                assert_eq!(entry, if i == named { [0x1b4, 1, 9] } else { [0; 3] });
            }
        }
    }
}
