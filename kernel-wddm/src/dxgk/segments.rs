//! Where the video memory segments of a card start. VidMm hands the driver addresses relative to the segment (measured: the
//! first video PTEs are 0x0, 0x1000, ...), so every one of them gets this added before it reaches the GPU.

use super::{AtomicU64, Ordering};

/// Zero-valid.
pub(super) struct Segments {
    /// Of segment 1 in VRAM, as reported in `QuerySegment`. 0 except on GA10x, where GSP-RM reserves the VRAM below it.
    pub first: AtomicU64,
    /// Of segment 3 (GA10x VRAM past the BAR1 window, not CPU-visible); 0 when there is none.
    pub rest: AtomicU64,
}

impl Segments {
    /// Whether there is a segment 3.
    pub fn has_rest(&self) -> bool {
        self.rest.load(Ordering::Relaxed) != 0
    }

    /// True for the segments that are video memory (1, and 3 on GA10x).
    pub fn is_vram(&self, segment_id: u32) -> bool {
        segment_id == 1 || (segment_id == 3 && self.has_rest())
    }

    /// GPU physical address of a segment-relative address in segment `segment_id`.
    pub fn gpu_pa(&self, segment_id: u32, offset: u64) -> u64 {
        match segment_id {
            1 => offset + self.first.load(Ordering::Relaxed),
            3 => offset + self.rest.load(Ordering::Relaxed),
            _ => offset,
        }
    }
}
