//! `NV2080_CTRL_CMD_GPU_GET_PIDS`: the programs on the card. `nvidia-smi` lists them, and other tools look there for a free
//! card.

use nv_win_abi::NvStatus;

pub const CMD: u32 = 0x2080_018d;
/// Kind of question, class, number of programs, their process IDs.
pub const BYTES: usize = 12 + 4 * MOST;
const MOST: usize = 950;
/// All programs with an object of this class.
const BY_CLASS: u32 = 0;
/// The process ID of Windows itself.
const SYSTEM: u64 = 4;

fn word(params: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([params[at], params[at + 1], params[at + 2], params[at + 3]])
}

/// Writes the answer into `params`. `programs` has the owner of every channel, so a program may come several times.
///
/// Every channel for 3D has a compute object too, and a channel for compute counts as one for 3D here, so `nvidia-smi` shows
/// all programs as `C+G`.
pub fn answer(params: &mut [u8], programs: impl Iterator<Item = u64>) -> NvStatus {
    if params.len() != BYTES || word(params, 0) != BY_CLASS {
        return NvStatus::INVALID_ARGUMENT;
    }
    let mut n = 0;
    for pid in programs.filter(|&pid| pid != 0 && pid != SYSTEM) {
        let pid = pid as u32;
        if n < MOST && (0..n).all(|i| word(params, 12 + i * 4) != pid) {
            params[12 + n * 4..16 + n * 4].copy_from_slice(&pid.to_le_bytes());
            n += 1;
        }
    }
    params[8..12].copy_from_slice(&(n as u32).to_le_bytes());
    NvStatus::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_program_comes_once() {
        let mut p = [0u8; BYTES];
        assert_eq!(BYTES, 0xee4);
        p[4..8].copy_from_slice(&0xc9c0u32.to_le_bytes());
        let owners = [4, 7000, 0, 7000, 8124, 7000];
        assert_eq!(answer(&mut p, owners.into_iter()), NvStatus::OK);
        assert_eq!([word(&p, 8), word(&p, 12), word(&p, 16)], [2, 7000, 8124]);
        assert_eq!(answer(&mut p, core::iter::empty()), NvStatus::OK);
        assert_eq!(word(&p, 8), 0);
        assert_eq!(answer(&mut p, 5..2000), NvStatus::OK);
        assert_eq!(word(&p, 8), 950);
        p[0] = 1;
        assert_eq!(
            answer(&mut p, core::iter::empty()),
            NvStatus::INVALID_ARGUMENT
        );
    }
}
