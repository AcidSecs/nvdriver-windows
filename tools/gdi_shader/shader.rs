//! The compute shader for GDI commands: `src/nvidia/src/gdi/pixel.rs` for each pixel of a rectangle.
#![no_std]
#![feature(abi_ptx, stdarch_nvptx)]

use core::arch::nvptx::{_block_idx_x, _block_idx_y, _thread_idx_x, _thread_idx_y};

#[path = "../../src/nvidia/src/gdi/pixel.rs"]
mod pixel;
use pixel::{draw, Job, Memory};

struct Card;

impl Memory for Card {
    #[inline(always)]
    fn load(&self, address: u64, bytes: u32) -> u32 {
        unsafe {
            if bytes == 1 {
                (address as *const u8).read() as u32
            } else {
                (address as *const u32).read()
            }
        }
    }

    #[inline(always)]
    fn store(&self, address: u64, bytes: u32, value: u32) {
        unsafe {
            if bytes == 1 {
                (address as *mut u8).write(value as u8)
            } else {
                (address as *mut u32).write(value)
            }
        }
    }
}

/// Groups of 8 x 8 pixels.
///
/// # Safety
/// The surfaces of the job are mapped, and the rectangles are in them.
#[no_mangle]
pub unsafe extern "ptx-kernel" fn gdi(job: Job) {
    let (x, y) = unsafe {
        (
            (_block_idx_x() * 8 + _thread_idx_x()) as u32,
            (_block_idx_y() * 8 + _thread_idx_y()) as u32,
        )
    };
    if x < job.size[0] && y < job.size[1] {
        draw(&job, &Card, x, y);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
