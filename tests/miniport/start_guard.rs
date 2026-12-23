//! The files of the start guard, in memory.
use super::*;
use std::{cell::RefCell, collections::BTreeSet, string::String};

const FILE: usize = 0x7f72;

#[derive(Default)]
struct Disk {
    files: BTreeSet<String>,
    /// `ZwCreateFile` fails with this.
    broken: i32,
    open: isize,
    flushed: usize,
}
std::thread_local! {static DISK: RefCell<Disk> = RefCell::default();}

/// `ZwCreateFile` for a file that is written. `None`: it is not one of ours.
pub(crate) fn create(path: &str, options: u32) -> Option<Result<Handle, i32>> {
    path.contains("nvwin_start_").then(|| {
        assert_eq!(options, 0x62, "write through, synchronous, a file");
        DISK.with_borrow_mut(|d| {
            if d.broken < 0 {
                return Err(d.broken);
            }
            if !d.files.insert(path.into()) {
                return Err(NtStatus::OBJECT_NAME_COLLISION.raw());
            }
            d.open += 1;
            Ok(FILE as Handle)
        })
    })
}
pub(crate) fn close(file: Handle) -> bool {
    let ours = file as usize == FILE;
    DISK.with_borrow_mut(|d| d.open -= isize::from(ours));
    ours
}
#[unsafe(no_mangle)]
unsafe extern "system" fn ZwFlushBuffersFile(file: Handle, _: *mut IoStatusBlock) -> i32 {
    assert_eq!(file as usize, FILE);
    DISK.with_borrow_mut(|d| d.flushed += 1);
    0
}
#[unsafe(no_mangle)]
unsafe extern "system" fn ZwDeleteFile(attributes: *mut ObjectAttributes) -> i32 {
    let name = unsafe { &*(*attributes).object_name };
    let units = unsafe { core::slice::from_raw_parts(name.buffer, usize::from(name.length / 2)) };
    let there = DISK.with_borrow_mut(|d| d.files.remove(&String::from_utf16_lossy(units)));
    if there {
        0
    } else {
        0xc000_0034_u32 as i32
    }
}

fn files() -> std::vec::Vec<String> {
    DISK.with_borrow(|d| {
        assert_eq!(d.open, 0);
        d.files.iter().cloned().collect()
    })
}
const fn guard() -> StartGuard {
    StartGuard {
        held: AtomicU32::new(0),
    }
}

#[test]
fn a_start_that_was_cut_off_is_refused_once() {
    // Windows goes down while the card on bus 11 starts. The guard is gone, the file is on the disk.
    let crashed = guard();
    assert!(unsafe { crashed.enter(0x0b) });
    assert_eq!(files(), [r"\SystemRoot\Temp\nvwin_start_0b.lock"]);
    assert_eq!(DISK.with_borrow(|d| d.flushed), 1);
    // The next boot: another card starts as ever, this one does not.
    let (other, refused) = (guard(), guard());
    assert!(unsafe { other.enter(1) });
    assert!(!unsafe { refused.enter(0x0b) });
    unsafe { refused.passed() };
    assert_eq!(files(), [r"\SystemRoot\Temp\nvwin_start_01.lock"]);
    // The boot after that tries again, and this time it goes well.
    let again = guard();
    assert!(unsafe { again.enter(0x0b) });
    unsafe {
        again.passed();
        again.passed();
        other.passed();
    }
    assert!(files().is_empty());
}

#[test]
fn a_disk_that_takes_no_file_does_not_cost_the_card() {
    DISK.with_borrow_mut(|d| d.broken = 0xc000_007f_u32 as i32);
    let start = guard();
    assert!(unsafe { start.enter(2) });
    unsafe { start.passed() };
    assert!(files().is_empty());
}
