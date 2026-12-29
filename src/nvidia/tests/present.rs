//! A window that presents by copy: its back buffer, as the Direct3D 11 library asks for it, and the staging surface that
//! Windows draws the window from.

use nv_win_core::allocation::{
    self, describe::Description, kinds::Memory, standard, Private, PRIVATE_BYTES,
};
use nv_win_core::present::{Copy, Picture, Shape};

const STAGING: u32 = 3;

fn memory() -> Memory {
    // Raw mode, compression pages of 64 KiB.
    let mut config = [0; 0x28];
    (config[2], config[0x16], config[0x18]) = (1, 1, 16);
    Memory::new(Some(&config))
}

fn put(p: &mut Private, words: &[(usize, u32)]) {
    for &(at, value) in words {
        p[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
}

/// Render target of 64 x 64 for other devices too, recorded from the library: only the format is another one.
fn back_buffer(format: u32) -> Private {
    let mut p = [0; PRIVATE_BYTES];
    put(
        &mut p,
        &[
            (0, nv_win_abi::wddm::NVL_ESC_SIGNATURE),
            (4, 0x1_0004),
            (8, PRIVATE_BYTES as u32),
            (0xc, 0x4e56_4458),
            (0x10, 0x828),
            (0x18, 0x40_0000),
            (0x20, 0x8011),
            (0x28, format),
            (0x30, 64),
            (0x34, 64),
            (0x58, 1),
            (0x6a, 64),
            (0x6e, 4),
            (0x72, 3),
            (0x76, 3),
            (0x7a, 1),
            (0x10e, 0x100),
            (0x112, 0x4000),
            (0x11e, 0x2_0004),
            (0x122, 4),
            (0x12a, 3),
            (0x132, 4),
            (0x136, 1),
            (0x13a, 1),
            (0x146, 0x4000),
        ],
    );
    p
}

fn staging(width: u32, height: u32) -> (Private, u32) {
    let mut p = [0xaa; PRIVATE_BYTES];
    let mut request = [width, height, 0xdead];
    standard::initialize(&mut p);
    let status = standard::generate(&mut p, STAGING, &mut request);
    assert_eq!(status.0, 0);
    (p, request[2])
}

#[test]
fn windows_hears_the_size_and_the_format() {
    for (format, d3d) in [(0x20, 32), (7, 21), (9, 22), (0x36, 31), (0x29, 113)] {
        let d = allocation::answer(&mut back_buffer(format), &memory()).unwrap();
        assert_eq!(
            d.description,
            Description {
                width: 64,
                height: 64,
                format: d3d,
                multisample: [1, 0],
                refresh: [0, 0],
            }
        );
    }
}

#[test]
fn the_staging_surface_is_system_memory_that_the_processor_reads() {
    let (mut p, pitch) = staging(161, 90);
    assert_eq!(pitch, 768);
    let d = allocation::answer(&mut p, &memory()).unwrap();
    let a = &d.input.access;
    assert!(a.host && a.selectors.read & 1 == 0 && a.selectors.write & 1 == 0);
    assert!(d.pages.size >= 768 * 90);
    assert_eq!(
        d.shape,
        Shape {
            format: 9,
            width: 161,
            height: 90,
            samples: 0,
            tiled: false,
            pitch: 768,
            block: [0, 0],
        }
    );
    assert_eq!((d.description.width, d.description.format), (161, 22));
}

/// `D3DKMDT_GDISURFACE_TEXTURE_CPUVISIBLE`: Windows draws the parts of a window that GDI draws in it with the processor, and
/// a present by copy goes straight into it.
#[test]
fn the_surface_of_a_window_is_system_memory_in_rows() {
    const GDI: u32 = 4;
    // Width, height, D3DFMT_A8R8G8B8, kind of surface, and what comes back.
    let mut request = [2561, 1080, 21, 6, 0, 0xdead];
    let mut p = [0xaa; PRIVATE_BYTES];
    standard::initialize(&mut p);
    let status = standard::generate(&mut p, GDI, &mut request);
    assert_eq!((status.0, request[5]), (0, 10368));
    // Programs draw on it, as on the kind 1. With the usage of the cross-adapter kind (bit 24) Direct3D 11 draws nothing.
    assert_eq!(p[0x20..0x24], 0x8000_8011u32.to_le_bytes());
    let d = allocation::answer(&mut p, &memory()).unwrap();
    let a = &d.input.access;
    assert!(a.host && a.selectors.read & 1 == 0 && a.selectors.write & 1 == 0);
    assert!(d.pages.size >= 10368 * 1080);
    assert_eq!(
        (d.shape.format, d.shape.tiled, d.shape.pitch),
        (7, false, 10368)
    );
    assert!(Picture::new(&d.shape).is_some());
}

#[test]
fn the_window_goes_there() {
    let from = allocation::answer(&mut back_buffer(0x20), &memory()).unwrap();
    let to = allocation::answer(&mut staging(64, 64).0, &memory()).unwrap();
    assert!(from.shape.tiled && from.shape.block == [3, 0] && from.shape.pitch == 0x100);
    let (from, to) = (
        Picture::new(&from.shape).unwrap(),
        Picture::new(&to.shape).unwrap(),
    );
    let copy = Copy {
        from,
        from_address: 0x10_0000,
        from_rect: from.bounds(),
        to,
        to_address: 0x20_0000,
        to_rect: to.bounds(),
        to_srgb: false,
    };
    let mut words = [0; 128];
    let (used, next) = copy.write(&[to.bounds()], 0, &mut words);
    assert!(used > 40 && next == 1);
    // A8B8G8R8 in blocks of eight GOBs, to X8R8G8B8 in rows.
    assert!(words.windows(2).any(|w| w == [0x2001_608c, 0xd5]));
    assert!(words.windows(2).any(|w| w == [0x2001_608e, 0x30]));
    assert!(words.windows(2).any(|w| w == [0x2001_6080, 0xe6]));
    assert!(words.windows(2).any(|w| w == [0x2001_6085, 256]));
}
