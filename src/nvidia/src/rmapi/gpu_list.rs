//! The question for the GPUs of the driver (07000002h): a number, how many there are, the RM ids of up to 64, and a 1 for each.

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
    for ((id, flag), gpu) in ids
        .chunks_exact_mut(4)
        .zip(flags.chunks_exact_mut(4))
        .zip(gpus)
    {
        id.copy_from_slice(&gpu.to_le_bytes());
        flag.copy_from_slice(&1u32.to_le_bytes());
        n += 1;
    }
    count.copy_from_slice(&n.to_le_bytes());
}
