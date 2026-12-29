//! `DxgkDdiRenderGdi`: what programs draw with GDI, for the compute engine.
//!
//! Windows collects bit block transfers, fills and text in a buffer of `DXGK_RENDERKM_COMMAND`. Each rectangle of a command is one
//! run of a small compute shader (`pixel.rs`) here. The stock driver has the same operations as programs for its engines; this
//! is a program of our own that follows Microsoft's formulas for them.

pub mod pixel;
pub mod program;

use crate::present::{Copy, Picture, Rect, Shape};
use pixel::{Job, Surface, LINEAR, READS_FROM, READS_TO};

/// `DXGK_RENDERKM_OPERATION`.
const BITBLT: u32 = 1;
const COLOR_FILL: u32 = 2;
const ALPHA_BLEND: u32 = 3;
const STRETCH_BLT: u32 = 4;
const TRANSPARENT_BLT: u32 = 6;
const CLEAR_TYPE_BLEND: u32 = 7;

/// A command without what it says of its place in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    /// Indexes in the allocation list, and the pitch that counts if the surface is not in blocks.
    pub to: (u32, u32),
    pub from: Option<(u32, u32)>,
    pub gamma: Option<u32>,
    pub to_rect: Rect,
    /// In the source. As big as `to_rect` if nothing is stretched.
    pub from_rect: Rect,
    /// Number and address of the rectangles.
    pub parts: (u32, u64),
    op: u32,
    words: [u32; 4],
}

/// The masks of `OP_RASTER` for one of the 256 raster operations with a brush of one colour. The bits of the code: brush 4,
/// source 2, target 1.
fn raster(code: u32, brush: u32) -> [u32; 4] {
    core::array::from_fn(|pair| {
        let bit = |n: usize| if code >> n & 1 != 0 { u32::MAX } else { 0 };
        !brush & bit(pair) | brush & bit(pair + 4)
    })
}

/// Which surfaces an operation with these masks has to read.
fn reads([a, b, c, d]: [u32; 4]) -> u32 {
    let to = if a != b || c != d { READS_TO } else { 0 };
    let from = if a != c || b != d { READS_FROM } else { 0 };
    to | from
}

/// Bytes of the longest command that [`Command::read`] looks at.
const LONGEST: usize = 0x50;

impl Command {
    /// Reads the command at the start of `bytes`: its length, and `None` for one that draws nothing.
    #[inline(never)]
    pub fn read(bytes: &[u8]) -> Option<(usize, Option<Self>)> {
        let mut b = [0; LONGEST];
        let size = u32::from_le_bytes(*bytes.get(4..)?.first_chunk()?) as usize;
        let known = size.min(LONGEST);
        if size < 8 {
            return None;
        }
        b[..known].copy_from_slice(bytes.get(..size)?.get(..known)?);
        let word = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let long = |at: usize| u64::from(word(at)) | u64::from(word(at + 4)) << 32;
        let rect = |at: usize| Rect {
            left: word(at) as i32,
            top: word(at + 4) as i32,
            right: word(at + 8) as i32,
            bottom: word(at + 12) as i32,
        };
        let halves = |at: usize| (word(at) & 0xffff, word(at) >> 16);
        // Without a source: the rectangle of the target.
        let mut c = Self {
            to: (word(0x2c), 0),
            from: Some((word(0x28), word(0x44))),
            gamma: None,
            to_rect: rect(0x18),
            from_rect: rect(8),
            parts: (word(0x30), long(0x38)),
            op: 0,
            words: [0; 4],
        };
        match word(0) {
            BITBLT => {
                let code = match halves(0x40) {
                    (1, _) => 0xcc,
                    (2, _) => 0x66,
                    (3, _) => 0x88,
                    (4, _) => 0xee,
                    (5, code) => code,
                    _ => return Some((size, None)),
                };
                c.to.1 = word(0x48);
                c.words = raster(code & 0xff, 0);
                c.op = pixel::OP_RASTER | reads(c.words);
            }
            COLOR_FILL => {
                let code = match halves(0x2c) {
                    (1, _) => 0xf0,
                    (2, _) => 0x5a,
                    (3, _) => 0xa5,
                    (4, _) => 0x55,
                    (5, _) => 0xa0,
                    (6, _) => 0xfa,
                    (7, code) => code,
                    _ => return Some((size, None)),
                };
                c.to = (word(0x18), 0);
                (c.from, c.to_rect, c.from_rect) = (None, rect(8), rect(8));
                c.parts = (word(0x1c), long(0x20));
                c.words = raster(code & 0xff, word(0x28));
                c.op = pixel::OP_RASTER | reads(c.words) & READS_TO;
            }
            ALPHA_BLEND => {
                let alpha = u32::from(b[0x41] != 0);
                c.words = [word(0x40) & 0xff, alpha, 0, 0];
                c.op = pixel::OP_BLEND | READS_FROM | READS_TO;
            }
            STRETCH_BLT => {
                (c.to.0, c.from) = (word(0x28), Some((word(0x2c), word(0x44))));
                c.words = raster(0xcc, 0);
                c.op = pixel::OP_RASTER | READS_FROM;
            }
            TRANSPARENT_BLT => {
                c.parts.0 = word(0x34);
                let counts = if word(0x40) & 1 != 0 {
                    u32::MAX
                } else {
                    0xff_ffff
                };
                c.words = [word(0x30), counts, 0, 0];
                c.op = pixel::OP_KEY | READS_FROM;
            }
            CLEAR_TYPE_BLEND => {
                let to_rect = rect(8);
                let [x, y] = [word(0x28) as i32, word(0x2c) as i32];
                c.to = (word(0x24), 0);
                c.from = Some((word(0x20), word(0x48)));
                c.to_rect = to_rect;
                c.from_rect = Rect {
                    left: to_rect.left.wrapping_add(x),
                    top: to_rect.top.wrapping_add(y),
                    right: to_rect.right.wrapping_add(x),
                    bottom: to_rect.bottom.wrapping_add(y),
                };
                c.parts = (word(0x38), long(0x40));
                let table = word(0x34);
                c.words = [word(0x30), word(0x4c), table, 0];
                let op = if table < 16 {
                    c.gamma = Some(word(0x1c));
                    pixel::OP_TEXT
                } else {
                    pixel::OP_TEXT_PLAIN
                };
                c.op = op | READS_FROM | READS_TO;
            }
            _ => return Some((size, None)),
        }
        if c.op & READS_FROM == 0 {
            c.from = None;
        }
        Some((size, Some(c)))
    }
}

/// A surface with its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    surface: Surface,
    /// Pixels, or the bytes of a surface that is not in blocks: Windows says with each command how long its rows are.
    size: [u32; 2],
    bytes: u64,
    /// The same surface for the 2D engine.
    picture: Option<Picture>,
}

impl Place {
    /// `None`: not a surface that GDI draws in.
    pub fn new(shape: &Shape, address: u64, pitch: u32) -> Option<Self> {
        let pixel = match shape.format {
            0x24 => 0, // A8
            // The formats with 8 bits for each of the four channels, or 10 for three of them.
            0x07 | 0x87 | 0x88 | 0x09 | 0x0a | 0x89 | 0x8a | 0x20 | 0x58 | 0x59 | 0x35 | 0x36
            | 0x56 => 2,
            _ => return None,
        };
        let [high, deep] = shape.block;
        if address == 0 || shape.samples > 1 || (shape.tiled && (high > 5 || deep != 0)) {
            return None;
        }
        let pitch = match (shape.tiled, pitch) {
            (true, _) | (_, 0) => shape.pitch,
            (_, given) => given,
        };
        Some(Self {
            surface: Surface {
                address,
                pitch,
                layout: pixel << 16 | if shape.tiled { high } else { LINEAR },
            },
            size: [shape.width, shape.height],
            bytes: u64::from(shape.pitch) * u64::from(shape.height),
            picture: Picture::new(&Shape { pitch, ..*shape }),
        })
    }

    fn holds(&self, r: &Rect) -> bool {
        if r.left < 0 || r.top < 0 {
            return false;
        }
        let [right, bottom] = [r.right as u32, r.bottom as u32];
        if self.surface.layout & LINEAR == 0 {
            return right <= self.size[0] && bottom <= self.size[1];
        }
        let row = u64::from(right) << (self.surface.layout >> 16);
        let pitch = u64::from(self.surface.pitch);
        row <= pitch && u64::from(bottom.saturating_sub(1)) * pitch + row <= self.bytes
    }
}

/// The surfaces of a command.
#[derive(Clone, Copy, Debug)]
pub struct Places {
    pub to: Place,
    pub from: Option<Place>,
    pub gamma: Option<Place>,
}

/// Pixels of the source for one of the target, halved, with 48 bits after the point and rounded up. With that the shader gets the same
/// pixel as `(2 * x + 1) * from / (2 * to)`, as long as the target has less than 2^23 pixels.
fn step(from: u32, to: u32) -> Option<u64> {
    if from == 0 || from > 1 << 15 || to == 0 || to >= 1 << 23 {
        return None;
    }
    Some((u64::from(from) << 48).div_ceil(2 * u64::from(to)))
}

/// Part `n` of those that a rectangle is cut into when all its pixels move by `shift` inside of a surface: none is longer than the
/// way, and each reads what only later ones overwrite.
fn band(part: &Rect, shift: [i32; 2], n: u32) -> Rect {
    let cut = |from: i32, to: i32, way: i32| {
        let done = n as i32 * way.abs();
        if way > 0 {
            (from.max(to - done - way), to - done)
        } else {
            (from + done, to.min(from + done - way))
        }
    };
    let mut band = *part;
    if shift[1] != 0 {
        (band.top, band.bottom) = cut(part.top, part.bottom, shift[1]);
    } else {
        (band.left, band.right) = cut(part.left, part.right, shift[0]);
    }
    band
}

fn bands(part: &Rect, shift: [i32; 2]) -> u32 {
    let [length, way] = if shift[1] != 0 {
        [part.bottom.saturating_sub(part.top), shift[1]]
    } else {
        [part.right.saturating_sub(part.left), shift[0]]
    };
    length.max(1).unsigned_abs().div_ceil(way.unsigned_abs())
}

impl Command {
    /// How far the pixels move when the command reads what it overwrites.
    fn shift(&self, places: &Places) -> Option<[i32; 2]> {
        let (f, t) = (&self.from_rect, &self.to_rect);
        let same = |p: &Place| p.surface.address == places.to.surface.address;
        if self.op & 0xff != pixel::OP_RASTER || !places.from.as_ref().is_some_and(same) {
            return None;
        }
        // No surface is as large, and none of the sums from here on overflows.
        let far = |n: &i32| n.unsigned_abs() > 1 << 20;
        let edges = [f, t].map(|r| [r.left, r.top, r.right, r.bottom]);
        if edges.iter().flatten().any(far) {
            return None;
        }
        let way = [t.left - f.left, t.top - f.top];
        let moved = [f.right + way[0], f.bottom + way[1]];
        let overlaps = f.left < t.right && t.left < f.right && f.top < t.bottom && t.top < f.bottom;
        (overlaps && moved == [t.right, t.bottom] && way != [0, 0]).then_some(way)
    }

    /// Such a command for the 2D engine, which copies in the right order. `None` when more than a copy is asked for.
    fn copy(&self, places: &Places) -> Option<Copy> {
        self.shift(places)?;
        let picture = places.to.picture?;
        let copy = Copy {
            from: picture,
            from_address: places.to.surface.address,
            from_rect: self.from_rect,
            to: picture,
            to_address: places.to.surface.address,
            to_rect: self.to_rect,
            to_srgb: false,
        };
        (self.words == raster(0xcc, 0) && copy.is_possible()).then_some(copy)
    }

    /// In how many steps a buffer gets the rectangles of the command.
    pub fn steps(&self, places: &Places, parts: &[Rect]) -> usize {
        match self.shift(places) {
            Some(way) if self.copy(places).is_none() => {
                let part = |part: &Rect| bands(&part.clip(&self.to_rect), way) as usize;
                parts.iter().map(part).sum()
            }
            _ => parts.len(),
        }
    }

    /// What the shader has to do for a rectangle of the target. `None`: nothing.
    #[inline(never)]
    fn job(&self, places: &Places, part: &Rect) -> Option<Job> {
        let part = part.clip(&self.to_rect);
        if part.is_empty() || !places.to.holds(&part) {
            return None;
        }
        let mut job = Job {
            to: places.to.surface,
            at: [part.left as u32, part.top as u32],
            size: [
                (part.right - part.left) as u32,
                (part.bottom - part.top) as u32,
            ],
            op: self.op,
            words: self.words,
            ..Job::default()
        };
        if let Some(from) = places.from {
            let (f, t) = (&self.from_rect, &self.to_rect);
            let length = |from: i32, to: i32| to.checked_sub(from).map(|n| n as u32);
            job.step = [
                step(length(f.left, f.right)?, length(t.left, t.right)?)?,
                step(length(f.top, f.bottom)?, length(t.top, t.bottom)?)?,
            ];
            job.inside = [(part.left - t.left) as u32, (part.top - t.top) as u32];
            job.origin = [f.left, f.top];
            // The first and the last pixel that the shader takes from there.
            let at = |i: usize, n: u32| {
                let middle = 2 * u64::from(job.inside[i] + n) + 1;
                job.origin[i].checked_add(((middle * job.step[i]) >> 48) as i32)
            };
            let taken = Rect {
                left: at(0, 0)?,
                top: at(1, 0)?,
                right: at(0, job.size[0] - 1)?.checked_add(1)?,
                bottom: at(1, job.size[1] - 1)?.checked_add(1)?,
            };
            if !from.holds(&taken) {
                return None;
            }
            job.from = from.surface;
        } else if self.op & READS_FROM != 0 {
            return None;
        }
        if self.gamma.is_some() {
            let tables = Rect {
                left: 0,
                top: self.words[2] as i32,
                right: 512,
                bottom: self.words[2] as i32 + 1,
            };
            job.gamma = places.gamma.filter(|g| g.holds(&tables))?.surface;
        }
        Some(job)
    }
}

/// Methods of the compute class (C5C0), which is bound to subchannel 1.
const SUBCHANNEL: u32 = 1;
const NO_OPERATION: u32 = 0x100;
const WAIT_FOR_IDLE: u32 = 0x110;
const INVALIDATE_SHADER_CACHES: u32 = 0x21c;
const SET_SHADER_SHARED_MEMORY_WINDOW_A: u32 = 0x2a0;
const SET_INLINE_QMD_ADDRESS_A: u32 = 0x318;
const LOAD_INLINE_QMD_DATA: u32 = 0x320;
const SET_SHADER_LOCAL_MEMORY_WINDOW_A: u32 = 0x7b0;

const DATA: u32 = 1 << 4;
const FLUSH_DATA: u32 = 1 << 2;
const CONSTANT: u32 = 1 << 12;

/// Where the shader is in an address space with a context that draws.
pub const PROGRAM_VA: u64 =
    crate::mmu::RAY_TRACING_PAGE + crate::mmu::RAY_TRACING_PAGE_BYTES as u64;
/// Contexts that draw at the same time, each with a page for its descriptors.
pub const CONTEXTS: u32 = 16;
/// The first of these pages. The card writes to a descriptor while its work runs, and Windows maps the DMA buffer without writes.
const DESCRIPTORS_VA: u64 = PROGRAM_VA + PROGRAM_BYTES as u64;
const PROGRAM_BYTES: usize = 0x2000;
const _: () = assert!(size_of_val(&program::PROGRAM) <= PROGRAM_BYTES);
/// Of all that, from [`PROGRAM_VA`] on.
pub const BYTES: usize = PROGRAM_BYTES + CONTEXTS as usize * 0x1000;
const DESCRIPTORS: u32 = 0x1000 / 256;

/// The page of context number `n`.
pub const fn descriptors(n: u32) -> u64 {
    DESCRIPTORS_VA + n as u64 * 0x1000
}

/// Pixels of a group of threads, next to and below each other.
const GROUP: u32 = 8;
/// A run of the shader in the buffer: its descriptor (QMD), as the data of the method that stores it and starts it, and its
/// arguments, as data of a method that does nothing. The arguments are part of a constant buffer that begins with the descriptor.
const RUN_WORDS: usize = 120;
const DESCRIPTOR_WORDS: usize = 64;
const ARGUMENTS: usize = 0x160 / 4;
const JOB_WORDS: usize = size_of::<Job>() / 4;
const _: () = assert!(ARGUMENTS + JOB_WORDS <= RUN_WORDS);
/// A constant buffer begins at 64 bytes.
const ALIGNED_WORDS: usize = 16;
/// With the wait before it, the address of the descriptor, and room for it to begin at the right place.
const RUN_ROOM: usize = 2 + 3 + (ALIGNED_WORDS - 1) + 1 + RUN_WORDS;
const BEGIN_WORDS: usize = 10;
const END_WORDS: usize = 4;
/// Smallest buffer that makes progress.
pub const LEAST_WORDS: usize = BEGIN_WORDS + RUN_ROOM + END_WORDS;

/// Writes the descriptor of a run into zeroed `words`: version 2.3 of the QMD, field by field (first bit, bits, value).
fn descriptor(job: &Job, at: u64, words: &mut [u32]) {
    let groups = job.size.map(|n| n.div_ceil(GROUP));
    let fields = [
        (134, 1, 1),                      // SM_GLOBAL_CACHING_ENABLE
        (189, 1, 1),                      // INVALIDATE_SHADER_DATA_CACHE
        (191, 1, 1),                      // INVALIDATE_SHADER_CONSTANT_CACHE
        (378, 1, 1),                      // API_VISIBLE_CALL_LIMIT: no check
        (384, 32, groups[0]),             // CTA_RASTER_WIDTH
        (416, 16, groups[1]),             // CTA_RASTER_HEIGHT
        (448, 16, 1),                     // CTA_RASTER_DEPTH
        (562, 7, 3),                      // MIN_SM_CONFIG_SHARED_MEM_SIZE: 8 KiB
        (569, 7, 25),                     // MAX_SM_CONFIG_SHARED_MEM_SIZE: 96 KiB
        (576, 4, 3),                      // QMD_VERSION
        (580, 4, 2),                      // QMD_MAJOR_VERSION
        (592, 16, GROUP),                 // CTA_THREAD_DIMENSION0
        (608, 16, GROUP),                 // CTA_THREAD_DIMENSION1
        (624, 16, 1),                     // CTA_THREAD_DIMENSION2
        (640, 1, 1),                      // CONSTANT_BUFFER_VALID(0)
        (648, 9, program::REGISTERS),     // REGISTER_COUNT_V
        (657, 7, 3),                      // TARGET_SM_CONFIG_SHARED_MEM_SIZE
        (1024, 32, at as u32),            // CONSTANT_BUFFER_ADDR_LOWER(0)
        (1056, 17, (at >> 32) as u32),    // CONSTANT_BUFFER_ADDR_UPPER(0)
        (1074, 1, 1),                     // CONSTANT_BUFFER_INVALIDATE(0)
        (1075, 13, RUN_WORDS as u32 / 4), // CONSTANT_BUFFER_SIZE_SHIFTED4(0)
        (1536, 32, PROGRAM_VA as u32),    // PROGRAM_ADDRESS_LOWER
        (1568, 17, (PROGRAM_VA >> 32) as u32),
    ];
    for (first, bits, value) in fields {
        debug_assert!(bits == 32 || value >> bits == 0);
        // No field crosses a word.
        words[first / 32] |= value << (first % 32);
    }
}

fn arguments(job: &Job, words: &mut [u32]) {
    let mut used = 0;
    let mut put = |word: u32| {
        words[used] = word;
        used += 1;
    };
    for s in [&job.to, &job.from, &job.gamma] {
        [
            s.address as u32,
            (s.address >> 32) as u32,
            s.pitch,
            s.layout,
        ]
        .into_iter()
        .for_each(&mut put);
    }
    for step in job.step {
        [step as u32, (step >> 32) as u32]
            .into_iter()
            .for_each(&mut put);
    }
    for pair in [job.at, job.size, job.inside, job.origin.map(|n| n as u32)] {
        pair.into_iter().for_each(&mut put);
    }
    put(job.op);
    job.words.into_iter().for_each(&mut put);
}

/// Writes the commands of a buffer. Its words are at `address` for the card.
pub struct Writer<'a> {
    words: &'a mut [u32],
    used: usize,
    address: u64,
    descriptors: u64,
    /// Runs since the last wait.
    runs: u32,
}

impl<'a> Writer<'a> {
    /// `descriptors` is the page of the context, see [`descriptors`]. `None`: too small, or not at a word.
    pub fn new(words: &'a mut [u32], address: u64, descriptors: u64) -> Option<Self> {
        if words.len() < LEAST_WORDS || address & 3 != 0 {
            return None;
        }
        let mut w = Self {
            words,
            used: 0,
            address,
            descriptors,
            runs: 0,
        };
        // Whatever was drawn before is in memory, and nothing of it in the caches of the shaders.
        w.put(WAIT_FOR_IDLE, &[0]);
        w.put(INVALIDATE_SHADER_CACHES, &[DATA | CONSTANT]);
        // No surface of Windows is that low.
        w.put(SET_SHADER_SHARED_MEMORY_WINDOW_A, &[0, 0xfe00_0000]);
        w.put(SET_SHADER_LOCAL_MEMORY_WINDOW_A, &[0, 0xff00_0000]);
        Some(w)
    }

    fn put(&mut self, method: u32, data: &[u32]) {
        self.head(1, method, data.len());
        self.words[self.used..][..data.len()].copy_from_slice(data);
        self.used += data.len();
    }

    /// Opcode 1: each word goes to the next method, 3: all to the same.
    fn head(&mut self, opcode: u32, method: u32, count: usize) {
        self.words[self.used] =
            opcode << 29 | (count as u32) << 16 | SUBCHANNEL << 13 | method >> 2;
        self.used += 1;
    }

    fn wait(&mut self) {
        self.put(WAIT_FOR_IDLE, &[0]);
        self.runs = 0;
    }

    #[inline(never)]
    fn run(&mut self, job: &Job) {
        if self.runs == DESCRIPTORS {
            self.wait();
        }
        let to = (self.descriptors >> 8) + u64::from(self.runs);
        self.put(SET_INLINE_QMD_ADDRESS_A, &[(to >> 32) as u32, to as u32]);
        while !(self.address / 4 + self.used as u64 + 1).is_multiple_of(ALIGNED_WORDS as u64) {
            // Opcode 4: the data is in the word itself.
            self.head(4, NO_OPERATION, 0);
        }
        self.head(1, LOAD_INLINE_QMD_DATA, DESCRIPTOR_WORDS);
        let start = self.used;
        let at = self.address + start as u64 * 4;
        self.words[start..][..RUN_WORDS].fill(0);
        descriptor(job, at, &mut self.words[start..][..DESCRIPTOR_WORDS]);
        arguments(job, &mut self.words[start + ARGUMENTS..][..JOB_WORDS]);
        self.used += DESCRIPTOR_WORDS;
        self.head(3, NO_OPERATION, RUN_WORDS - DESCRIPTOR_WORDS - 1);
        self.used = start + RUN_WORDS;
        self.runs += 1;
    }

    /// Writes a command from step `first` on. The number of the step that comes next: [`Command::steps`], unless the buffer is full.
    pub fn draw(&mut self, c: &Command, places: &Places, parts: &[Rect], first: usize) -> usize {
        if let Some(copy) = c.copy(places) {
            let end = self.words.len() - END_WORDS;
            let (used, next) = copy.write(parts, first, &mut self.words[self.used..end]);
            self.used += used;
            // It has waited, before and after.
            self.runs = 0;
            return next;
        }
        if let Some(way) = c.shift(places) {
            return self.draw_bands(c, places, parts, way, first);
        }
        let mut next = first;
        let mut waits = self.runs != 0;
        while next < parts.len() {
            if self.words.len() - self.used < RUN_ROOM + END_WORDS {
                break;
            }
            if let Some(job) = c.job(places, &parts[next]) {
                // The commands before this one may have drawn what it reads. The rectangles of one command do not overlap.
                if waits {
                    self.wait();
                    waits = false;
                }
                self.run(&job);
            }
            next += 1;
        }
        next
    }

    fn draw_bands(
        &mut self,
        c: &Command,
        places: &Places,
        parts: &[Rect],
        way: [i32; 2],
        first: usize,
    ) -> usize {
        let mut step = 0;
        for part in parts {
            let part = part.clip(&c.to_rect);
            for n in 0..bands(&part, way) {
                if step >= first {
                    if self.words.len() - self.used < RUN_ROOM + END_WORDS {
                        return step;
                    }
                    if let Some(job) = c.job(places, &band(&part, way, n)) {
                        self.wait();
                        self.run(&job);
                    }
                }
                step += 1;
            }
        }
        step
    }

    /// How many words the buffer has.
    pub fn end(mut self) -> usize {
        self.put(WAIT_FOR_IDLE, &[0]);
        self.put(INVALIDATE_SHADER_CACHES, &[DATA | FLUSH_DATA]);
        self.used
    }
}

#[cfg(test)]
mod tests;
