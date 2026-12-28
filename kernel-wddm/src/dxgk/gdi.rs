//! `DxgkDdiRenderGdi`: the card draws what programs draw with GDI.
//!
//! Windows calls it for the context of its own display driver (cdd.dll), when `DXGK_PRESENTATIONCAPS` says that the card can do
//! that. The surfaces of windows lie in the memory of the card then, and nothing of them goes through system memory: not the
//! text, and not the pictures that Direct3D, OpenGL and Vulkan programs present in a window.

use super::*;
use nv_win_core::gdi::{descriptors, Command, Place, Places, Writer};
use nv_win_core::present::Rect;

/// `DXGKARG_RENDERGDI`.
#[repr(C)]
struct RenderGdi {
    commands: *const u8,
    commands_size: u32,
    dma_buffer: *mut u32,
    /// Of the page that `dma_buffer` is in.
    dma_address: u64,
    dma_size: u32,
    private: *mut [u32; 4],
    private_size: u32,
    allocations: *const Listed,
    allocation_count: u32,
    multipass: u32,
}

/// `DXGK_ALLOCATIONLIST`.
#[repr(C)]
struct Listed {
    allocation: Pvoid,
    flags: u32,
    address: u64,
}

const _: () = {
    assert!(offset_of!(RenderGdi, dma_buffer) == 0x10);
    assert!(offset_of!(RenderGdi, dma_size) == 0x20);
    assert!(offset_of!(RenderGdi, private) == 0x28);
    assert!(offset_of!(RenderGdi, allocations) == 0x38);
    assert!(offset_of!(RenderGdi, multipass) == 0x44);
    assert!(size_of::<Listed>() == 0x18);
};

/// `DXGK_CREATECONTEXTFLAGS`: `GdiContext`.
pub(super) const CONTEXT: u32 = 1 << 1;
/// Elements of its allocation list. cdd.dll names up to 256 surfaces in a buffer.
pub(super) const LISTED: u32 = 0x200;

/// STATUS_GRAPHICS_INSUFFICIENT_DMA_BUFFER: Windows runs this buffer and calls again with an empty one.
const GOES_ON: NtStatusRaw = 0xc01e_0001_u32 as i32;

/// `DXGK_PRESENTATIONCAPS` of a card with the shader: SupportKernelModeCommandBuffer instead of SupportSoftwareDeviceBitmaps.
pub(super) fn presentation_caps(others: u32) -> u32 {
    others & !(1 << 28) | 1 << 2
}

/// The numbers that contexts have, see [`ChannelWish::gdi`]. cdd.dll makes one such context.
static NUMBERS: AtomicU64 = AtomicU64::new(u64::MAX << nv_win_core::gdi::CONTEXTS);

/// A [`ChannelWish::gdi`] for a new context, 0 when all are in use.
pub(super) fn take_number() -> u32 {
    let free = |used: u64| (used != u64::MAX).then(|| used | used + 1);
    match NUMBERS.fetch_update(Ordering::AcqRel, Ordering::Acquire, free) {
        Ok(used) => used.trailing_ones() + 1,
        Err(_) => 0,
    }
}

/// After the end of its channel.
pub(super) fn give_back(number: u32) {
    if let Some(n) = number.checked_sub(1) {
        NUMBERS.fetch_and(!(1 << n), Ordering::AcqRel);
    }
}

/// Whether the card gets these commands.
pub(super) fn draws(family: Option<ArchFamily>) -> bool {
    family == Some(ArchFamily::Turing)
}

/// # Safety
/// The arguments of `DxgkDdiRenderGdi`, at PASSIVE_LEVEL.
pub(super) unsafe extern "system" fn render(context: Pvoid, args: Pvoid) -> NtStatusRaw {
    if context.is_null() || args.is_null() {
        return NtStatus::INVALID_PARAMETER.raw();
    }
    let wish = unsafe { &*context.cast::<WddmContextWrapper>() }.wish;
    let Some(number) = wish.gdi.checked_sub(1) else {
        // More contexts than there are pages for: Windows takes an error here for the loss of the card.
        klog::record(b"GdiMany", 0, 0, 0, 0);
        return NtStatus::SUCCESS.raw();
    };
    let a = unsafe { &mut *args.cast::<RenderGdi>() };
    let at = a.dma_address + (a.dma_buffer as u64 & 0xfff);
    let room = a.dma_size as usize / 4;
    if a.dma_buffer.is_null() || a.commands.is_null() {
        return GOES_ON;
    }
    let words = unsafe { core::slice::from_raw_parts_mut(a.dma_buffer, room) };
    let Some(mut writer) = Writer::new(words, at, descriptors(number)) else {
        return GOES_ON;
    };
    let mut commands = unsafe { core::slice::from_raw_parts(a.commands, a.commands_size as usize) };
    let list = if a.allocations.is_null() {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(a.allocations, a.allocation_count as usize) }
    };
    // Steps that earlier buffers have, and those that have been looked at now.
    let (before, mut seen) = (a.multipass as usize, 0);
    let mut full = false;
    while let Some((size, command)) = Command::read(commands) {
        commands = &commands[size..];
        let Some(c) = command else { continue };
        let whole = [c.to_rect];
        let (count, address) = c.parts;
        let parts = if count == 0 || address == 0 {
            &whole[..]
        } else {
            unsafe { core::slice::from_raw_parts(address as *const Rect, count as usize) }
        };
        let Some(places) = (unsafe { places(&c, list) }) else {
            continue;
        };
        let steps = c.steps(&places, parts);
        let done = before.saturating_sub(seen).min(steps);
        let next = if done == steps {
            done
        } else {
            writer.draw(&c, &places, parts, done)
        };
        seen += next;
        if next < steps {
            full = true;
            break;
        }
    }
    let used = writer.end();
    a.dma_buffer = unsafe { a.dma_buffer.add(used) };
    a.dma_size -= used as u32 * 4;
    if !a.private.is_null() && a.private_size as usize >= size_of_val(&present::MARK) {
        unsafe {
            a.private.write_unaligned(present::MARK);
            a.private = a.private.add(1);
        }
        a.private_size -= size_of_val(&present::MARK) as u32;
    }
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    if LOGGED.fetch_add(1, Ordering::Relaxed) < 32 {
        // `Gdi`: size of the commands << 32 | steps, address of the buffer, words << 32 | elements of the list, full.
        klog::record(
            b"Gdi",
            u64::from(a.commands_size) << 32 | seen as u64,
            at,
            (used as u64) << 32 | list.len() as u64,
            u64::from(full),
        );
    }
    if full {
        a.multipass = seen as u32;
        return GOES_ON;
    }
    NtStatus::SUCCESS.raw()
}

/// Where the surfaces of a command are. `None`, and `GdiNo` in the log: one of them is not for the shader.
unsafe fn places(c: &Command, list: &[Listed]) -> Option<Places> {
    static REFUSED: AtomicU32 = AtomicU32::new(0);
    let place = |index: u32, pitch: u32| {
        let listed = list.get(index as usize)?;
        let shape = unsafe { allocation::shape(listed.allocation) };
        let place = shape.and_then(|s| Place::new(&s, listed.address, pitch));
        if place.is_none() && REFUSED.fetch_add(1, Ordering::Relaxed) < 16 {
            // Its number and format, address, size, and whether it is in blocks and its pitch.
            let s = shape.as_ref();
            klog::record(
                b"GdiNo",
                u64::from(index) << 32 | s.map_or(0xffff, |s| u64::from(s.format)),
                listed.address,
                s.map_or(0, |s| u64::from(s.width) << 32 | u64::from(s.height)),
                s.map_or(0, |s| u64::from(s.tiled) << 32 | u64::from(s.pitch)),
            );
        }
        place
    };
    Some(Places {
        to: place(c.to.0, c.to.1)?,
        from: match c.from {
            Some((index, pitch)) => Some(place(index, pitch)?),
            None => None,
        },
        gamma: match c.gamma {
            Some(index) => Some(place(index, 0)?),
            None => None,
        },
    })
}
