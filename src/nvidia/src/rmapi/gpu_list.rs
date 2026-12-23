//! The questions of NVAPI for the GPUs of the driver. The first one (07000002h): a number, how many there are, the RM ids of up
//! to 64, and a 1 for each.

pub const ID: u32 = 0x0700_0002;
pub const BYTES: usize = 8 + 2 * 4 * PLACES;
const PLACES: usize = 64;

/// Writes the list behind the first number.
pub fn write(p: &mut [u8], gpus: impl Iterator<Item = u32>) {
    let Some(p) = p.get_mut(4..BYTES) else {
        return;
    };
    p.fill(0);
    let (count, places) = p.split_at_mut(4);
    let (ids, flags) = places.split_at_mut(4 * PLACES);
    let mut n = 0u32;
    let rows = ids
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(flags.as_chunks_mut::<4>().0);
    for ((id, flag), gpu) in rows.zip(gpus) {
        *id = gpu.to_le_bytes();
        *flag = 1u32.to_le_bytes();
        n += 1;
    }
    count.copy_from_slice(&n.to_le_bytes());
}

/// The question for the logical GPUs (07000004h), which are groups of linked cards. Here each card is one of its own. A number,
/// how many there are, and a row for each: its handle, the ids of its GPUs, how many those are, the id of the first, 0 and 1.
pub const LOGICAL_ID: u32 = 0x0700_0004;
pub const LOGICAL_BYTES: usize = 8 + PLACES * ROW;
const ROW: usize = 0x214;

/// Writes the rows behind the first number.
pub fn write_logical(p: &mut [u8], gpus: impl Iterator<Item = u32>) {
    let Some(p) = p.get_mut(4..LOGICAL_BYTES) else {
        return;
    };
    p.fill(0);
    let (count, rows) = p.split_at_mut(4);
    let mut n = 0u32;
    for (row, gpu) in rows.as_chunks_mut::<ROW>().0.iter_mut().zip(gpus) {
        let handle = 0xaa00_0000 | n << 8 | (n + 1);
        for (at, v) in [(0, handle), (4, gpu), (0x204, 1), (0x208, gpu), (0x210, 1)] {
            row[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        n += 1;
    }
    count.copy_from_slice(&n.to_le_bytes());
}
