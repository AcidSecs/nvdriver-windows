//! WDDM paging DMA for the GB202 copy engine. Build uses the CPU cursor.
//! Relative descriptors acquire their GPU base at SubmitCommandVirtual.
//! 621.01 141994e80, 14194ab60, 141995660, 140e3807c and 140e2ff30.
pub mod residency;

use crate::channels::{GpEntry, HostFormat};
// 621.01 14194abb7. Independent of the UMD inline list size.
pub const DESCRIPTORS: usize = 384;

pub const DMA_SIZE: u32 = 0x20000;
pub const PRIVATE_SIZE: usize = 0x1190;
const TABLE: usize = 0x590;
const STRIDE: u64 = 0xffff_f000;
const MASK: u64 = (1 << 40) - 1;
const _: () = assert!(TABLE + DESCRIPTORS * 8 == PRIVATE_SIZE);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Full,
}

#[derive(Debug, Clone, Copy)]
pub enum Command {
    /// Ordinary 4-byte raw memory. This also represents the all-zero
    /// bit pattern independent of pixel interpretation.
    Fill {
        dst: u64,
        bytes: u64,
        pattern: u32,
    },
    Transfer {
        src: u64,
        dst: u64,
        bytes: u64,
        direction: u32,
    },
    Signal {
        dst: u64,
        value: u64,
    },
}

fn checked_range(va: u64, bytes: u64) -> Result<(), Error> {
    if va == 0
        || bytes == 0
        || (va | bytes) & 3 != 0
        || va.checked_add(bytes).is_none_or(|end| end > 1 << 47)
    {
        Err(Error::Invalid)
    } else {
        Ok(())
    }
}

#[inline(never)]
fn encode(command: Command, out: &mut [u32]) -> Result<usize, Error> {
    // Admission checks precede every write. Slot 4 already holds CAB5.
    match command {
        Command::Fill {
            dst,
            bytes,
            pattern,
        } => {
            checked_range(dst, bytes)?;
            if out.len() <= 256 {
                return Err(Error::Full);
            }
            let rows = u32::try_from(bytes / STRIDE).map_err(|_| Error::Invalid)?;
            let tail = (bytes % STRIDE) as u32;
            let address = |va: u64| {
                [
                    0x2004_8100,
                    (va >> 32) as u32,
                    va as u32,
                    (va >> 32) as u32,
                    va as u32,
                ]
            };
            // 1419999d0..141999b7d, remap one 32-bit component from
            // CONST_A. The full row and the remainder have separate launches.
            out[..5].copy_from_slice(&address(dst));
            out[5..9].copy_from_slice(&[0x2003_81c0, pattern, 0, 0x0003_0004]);
            let mut n = 9;
            if rows != 0 {
                let stride = STRIDE as u32;
                out[n..n + 7].copy_from_slice(&[
                    0x2004_8104,
                    stride,
                    stride,
                    stride / 4,
                    rows,
                    0x2001_80c0,
                    0x0400_0786,
                ]);
                n += 7;
            }
            if tail != 0 {
                out[n..n + 5].copy_from_slice(&address(dst + bytes - u64::from(tail)));
                n += 5;
                out[n..n + 7].copy_from_slice(&[
                    0x2004_8104,
                    tail,
                    tail,
                    tail / 4,
                    1,
                    0x2001_80c0,
                    0x0400_0586,
                ]);
                n += 7;
            }
            Ok(n)
        }
        Command::Transfer {
            src,
            dst,
            bytes,
            direction,
        } => {
            checked_range(src, bytes)?;
            checked_range(dst, bytes)?;
            if direction > 2 {
                return Err(Error::Invalid);
            }
            if out.len() <= 36 {
                return Err(Error::Full);
            }
            // 141999110..141999522, ordinary copy. Both pitches are
            // fixed even when the last line is shorter than STRIDE.
            let rows = u32::try_from(bytes / STRIDE).map_err(|_| Error::Invalid)?;
            let mut n = 0;
            let tail = (bytes % STRIDE) as u32;
            for (offset, length, count) in
                [(0, STRIDE as u32, rows), (bytes - u64::from(tail), tail, 1)]
            {
                if count == 0 || length == 0 {
                    continue;
                }
                let (s, d) = (src + offset, dst + offset);
                out[n..n + 11].copy_from_slice(&[
                    0x2008_8100,
                    (s >> 32) as u32,
                    s as u32,
                    (d >> 32) as u32,
                    d as u32,
                    STRIDE as u32,
                    STRIDE as u32,
                    length,
                    count,
                    0x2001_80c0,
                    0x0400_0186 | (u32::from(count > 1) << 9),
                ]);
                n += 11;
            }
            Ok(n)
        }
        Command::Signal { dst, value } => {
            checked_range(dst, 8)?;
            if dst & 7 != 0 {
                return Err(Error::Invalid);
            }
            if out.len() <= 10 {
                return Err(Error::Full);
            }
            // 14199c40f, 140e1ec40. CE 64-bit semaphore release.
            out[..7].copy_from_slice(&[
                0x2004_8090,
                (dst >> 32) as u32,
                dst as u32,
                value as u32,
                (value >> 32) as u32,
                0x2001_80c0,
                0x0800_004c,
            ]);
            Ok(7)
        }
    }
}

fn get32(p: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(p[i..i + 4].try_into().unwrap())
}
fn get64(p: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(p[i..i + 8].try_into().unwrap())
}

/// The miniport stores offsets in its private block, never CPU pointers.
/// A 4 KiB aligned CPU cursor denotes a new buffer. Padding keeps a
/// continuation from being misidentified as a new buffer.
#[inline(never)]
pub fn build(
    command: Command,
    cursor: usize,
    gpu_base: u64,
    out: &mut [u32],
    private: &mut [u8],
) -> Result<usize, Error> {
    if private.len() < PRIVATE_SIZE || cursor & 3 != 0 || gpu_base & 3 != 0 || gpu_base > MASK {
        return Err(Error::Invalid);
    }
    let first = cursor & 4095 == 0;
    let (offset, index) = if first {
        (0, 0)
    } else {
        let n = get32(private, 0xf0) as usize;
        let pos = get32(private, 4) as usize;
        if n == 0 || pos & 4095 != cursor & 4095 || get64(private, 0x38) != gpu_base {
            return Err(Error::Invalid);
        }
        (pos, n)
    };
    // Flush before exceeding the 384-entry stock private table.
    if index >= DESCRIPTORS {
        return Err(Error::Full);
    }
    let available = (DMA_SIZE as usize)
        .checked_sub(offset)
        .ok_or(Error::Invalid)?
        / 4;
    let room = out.len().min(available);
    if gpu_base + u64::from(DMA_SIZE) > MASK + 1 {
        return Err(Error::Invalid);
    }
    let n = encode(command, &mut out[..room])?;
    let bytes = n * 4;
    let mut end = offset + bytes;
    if end & 4095 == 0 {
        out[n..n + 2].fill(0);
        end += 8;
    }
    if first {
        private[..PRIVATE_SIZE].fill(0);
        // Our own private address mode, initialized by this KMD.
        // A zero-base descriptor remains relative up to submission.
        private[0x10] = if gpu_base == 0 { 1 } else { 2 };
        private[0x38..0x40].copy_from_slice(&gpu_base.to_le_bytes());
    }
    let entry = (gpu_base + offset as u64) | ((n as u64) << 42);
    let slot = TABLE + 8 * index;
    private[slot..slot + 8].copy_from_slice(&entry.to_le_bytes());
    private[4..8].copy_from_slice(&(end as u32).to_le_bytes());
    private[0xf0..0xf4].copy_from_slice(&((index + 1) as u32).to_le_bytes());
    Ok(end - offset)
}

/// Validate all ranges before the caller publishes the queue slot.
/// Never execute a buffer with gaps, a truncated range or stale metadata.
#[inline(never)]
pub fn resolve(
    private: &[u8],
    base: u64,
    size: u32,
    gp: &mut [u64; DESCRIPTORS],
) -> Result<usize, Error> {
    if private.len() < PRIVATE_SIZE || size > DMA_SIZE || size != get32(private, 4) {
        return Err(Error::Invalid);
    }
    checked_range(base, u64::from(size))?;
    let count = get32(private, 0xf0) as usize;
    let built = get64(private, 0x38);
    let mode_ok = match private[0x10] {
        1 => built == 0,
        2 => built == base,
        _ => false,
    };
    if !(1..=gp.len()).contains(&count) || !mode_ok {
        return Err(Error::Invalid);
    }
    let mut cursor = 0u64;
    for (i, slot) in gp[..count].iter_mut().enumerate() {
        let raw = get64(private, TABLE + 8 * i);
        let bytes = (raw >> 42) as u32 * 4;
        if (raw & ((1 << 42) - 1)) != built + cursor
            || bytes == 0
            || cursor + u64::from(bytes) > u64::from(size)
        {
            return Err(Error::Invalid);
        }
        *slot = GpEntry::encode(
            HostFormat::Hopper { segment_base: 0 },
            base + cursor,
            bytes,
            false,
        )
        .map_err(|_| Error::Invalid)?
        .0;
        cursor += u64::from(bytes);
        if cursor & 4095 == 0 {
            cursor += 8;
        }
    }
    if cursor != u64::from(size) {
        return Err(Error::Invalid);
    }
    Ok(count)
}

/// VidMm reuses a fixed private block and reports a cursor delta at submit.
/// Keep only an opaque allocation identity. In particular, never dereference
/// the submit pointer with an inferred extent when the reported size is zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub context: usize,
    pub private: usize,
    pub base: u64,
}

#[derive(Clone, Copy)]
struct Batch {
    id: Identity,
    size: u32,
    count: usize,
    submitted: [u64; DESCRIPTORS / 64],
    gp: [u64; DESCRIPTORS],
}

/// Per-adapter, zero-initialized, serialized by the WDDM state lock.
/// Build state survives a partial flush. Retire individual ranges on
/// submission. Reuse starts a new generation at offset zero.
/// A DMA buffer remains owned by VidMm until the submitted fence retires.
pub struct Batches<const N: usize>([Batch; N]);

impl<const N: usize> Batches<N> {
    /// Resolve while the WDK guarantees both extents. The two-segment
    /// profile maps the entire paging buffer at build time. A missing
    /// mapping must fail here, before handing a nonempty cursor to VidSch.
    #[inline(never)]
    pub fn append(
        &mut self,
        id: Identity,
        offset: u32,
        command: Command,
        cursor: usize,
        out: &mut [u32],
        private: &mut [u8],
    ) -> Result<usize, Error> {
        if id.context == 0
            || id.private == 0
            || id.base == 0
            || id.base & 4095 != 0
            || private.len() < PRIVATE_SIZE
            || cursor & 4095 != offset as usize & 4095
        {
            return Err(Error::Invalid);
        }
        // Reinitializing the same allocation supersedes a cancelled build.
        let existing = self
            .0
            .iter()
            .position(|b| b.count != 0 && b.id.private == id.private);
        let i = if offset == 0 {
            existing
                .or_else(|| self.0.iter().position(|b| b.count == 0))
                .ok_or(Error::Full)?
        } else {
            let i = existing.ok_or(Error::Invalid)?;
            let b = &self.0[i];
            if b.id != id
                || b.size != offset
                || offset & 4095 == 0
                || get32(private, 4) != offset
                || get32(private, 0xf0) as usize != b.count
            {
                return Err(Error::Invalid);
            }
            i
        };
        let batch = &mut self.0[i];
        if offset == 0 {
            batch.count = 0;
            batch.submitted.fill(0);
        }
        let n = build(command, cursor, id.base, out, private)?;
        let end = offset + n as u32;
        batch.count = 0;
        let count = resolve(private, id.base, end, &mut batch.gp)?;
        batch.id = id;
        batch.size = end;
        batch.count = count;
        Ok(n)
    }

    #[inline(never)]
    pub fn take(
        &mut self,
        id: Identity,
        size: u32,
        private_used: u32,
        out: &mut [u64; DESCRIPTORS],
    ) -> Result<usize, Error> {
        if private_used != 0 && (private_used as usize) != PRIVATE_SIZE {
            return Err(Error::Invalid);
        }
        // SubmitCommandVirtual carries the slice start, not necessarily
        // the allocation base. VidMm may flush between two appends without
        // retiring the buffer (dxgmms2 1400b5865..899, 1400b5a11..ac6).
        let b = self
            .0
            .iter_mut()
            .find(|b| b.count != 0 && b.id.context == id.context && b.id.private == id.private)
            .ok_or(Error::Invalid)?;
        let start = id.base;
        let end = start.checked_add(u64::from(size)).ok_or(Error::Invalid)?;
        if size == 0 || start < b.id.base || end > b.id.base + u64::from(b.size) {
            return Err(Error::Invalid);
        }
        // Absolute descriptors at 140e3802b..075. A submission starts
        // and ends at build boundaries. Padding belongs to the preceding
        // command's byte span but is never fetched by a GP descriptor.
        let entries = &b.gp[..b.count];
        let first = entries
            .iter()
            .position(|v| v & MASK == start)
            .ok_or(Error::Invalid)?;
        let last = if end == b.id.base + u64::from(b.size) {
            b.count
        } else {
            entries
                .iter()
                .position(|v| v & MASK == end)
                .ok_or(Error::Invalid)?
        };
        if last <= first {
            return Err(Error::Invalid);
        }
        let n = last - first;
        if (first..last).any(|i| b.submitted[i / 64] & (1u64 << (i % 64)) != 0) {
            return Err(Error::Invalid);
        }
        out[..n].copy_from_slice(&entries[first..last]);
        for i in first..last {
            b.submitted[i / 64] |= 1u64 << (i % 64);
        }
        Ok(n)
    }

    pub fn discard_context(&mut self, context: usize) {
        for b in &mut self.0 {
            if b.id.context == context {
                b.count = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const FILL: Command = Command::Fill {
        dst: 0x1_0040_0000,
        bytes: 4096,
        pattern: 0,
    };
    const COPY: Command = Command::Transfer {
        src: 0x1_0001_0000,
        dst: 0x2_0002_0000,
        bytes: 8192,
        direction: 0,
    };
    const FENCE: Command = Command::Signal {
        dst: 0x3_0000_8000,
        value: 0x4_0000_0042,
    };
    #[test]
    fn zero_build_va_is_relocated_at_submit() {
        let mut p = [0x55; PRIVATE_SIZE];
        let mut w = [0x1234_5678; 512];
        let mut gp = [0; DESCRIPTORS];
        let n = build(FILL, 0x5000, 0, &mut w, &mut p).unwrap();
        assert_eq!(n, 84);
        assert_eq!(
            &w[..21],
            &[
                0x20048100, 1, 0x400000, 1, 0x400000, 0x200381c0, 0, 0, 0x30004, 0x20048100, 1,
                0x400000, 1, 0x400000, 0x20048104, 4096, 4096, 1024, 1, 0x200180c0, 0x04000586
            ]
        );
        assert_eq!(get64(&p, TABLE), 21 << 42);
        assert_eq!(build(COPY, 0x5054, 0, &mut w[21..], &mut p), Ok(44));
        assert_eq!(
            &w[21..32],
            &[
                0x20088100, 1, 0x10000, 2, 0x20000, 0xfffff000, 0xfffff000, 8192, 1, 0x200180c0,
                0x4000186
            ]
        );
        assert_eq!(build(FENCE, 0x5080, 0, &mut w[32..], &mut p), Ok(28));
        assert_eq!(
            &w[32..39],
            &[0x20048090, 3, 0x8000, 0x42, 4, 0x200180c0, 0x0800004c]
        );
        assert_eq!(w[39], 0x12345678);
        assert_eq!(resolve(&p, 0x2_0004_0000, 156, &mut gp), Ok(3));
        assert_eq!(
            &gp[..3],
            &[
                (21 << 42) | 0x2_0004_0000,
                (11 << 42) | 0x2_0004_0054,
                (7 << 42) | 0x2_0004_0080
            ]
        );
        assert_eq!(resolve(&p, 0, 156, &mut gp), Err(Error::Invalid));
        assert_eq!(resolve(&p, 0x10000, 152, &mut gp), Err(Error::Invalid));
        p[0x10] = 2;
        assert_eq!(resolve(&p, 0x10000, 156, &mut gp), Err(Error::Invalid));
        p[0x10] = 1;
        p[TABLE + 8] ^= 4;
        assert_eq!(resolve(&p, 0x10000, 156, &mut gp), Err(Error::Invalid));
    }

    #[test]
    fn no_partial_publication_on_full_or_invalid() {
        let mut w = [42; 300];
        let mut p = [17; PRIVATE_SIZE];
        for (op, threshold) in [(FILL, 256), (COPY, 36), (FENCE, 10)] {
            assert_eq!(
                build(op, 4096, 0, &mut w[..threshold], &mut p),
                Err(Error::Full)
            );
        }
        assert_eq!(
            build(FILL, 4096, 0, &mut w, &mut p[..PRIVATE_SIZE - 1]),
            Err(Error::Invalid)
        );
        assert_eq!(
            build(
                Command::Transfer {
                    src: 4096,
                    dst: 8192,
                    bytes: 4,
                    direction: 3
                },
                4096,
                0,
                &mut w,
                &mut p
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            build(
                Command::Fill {
                    dst: u64::MAX - 3,
                    bytes: 4,
                    pattern: 0
                },
                4096,
                0,
                &mut w,
                &mut p
            ),
            Err(Error::Invalid)
        );
        assert_eq!(p, [17; PRIVATE_SIZE]);
        assert_eq!(w, [42; 300]);
        for i in 0..DESCRIPTORS {
            assert_eq!(build(FENCE, 4096 + i * 28, 0, &mut w, &mut p), Ok(28));
        }
        assert_eq!(
            build(FILL, 4096 + DESCRIPTORS * 28, 0, &mut w, &mut p),
            Err(Error::Full)
        );
        assert_eq!(get32(&p, 0xf0), DESCRIPTORS as u32);
    }

    #[test]
    fn private_addresses_and_padding_are_bounded() {
        let mut gp = [0; DESCRIPTORS];
        let mut p = [0; PRIVATE_SIZE];
        let mut w = [42; 300];
        let base = 0x80000;
        build(FILL, 4096, base, &mut w, &mut p).unwrap();
        assert_eq!(resolve(&p, base, 84, &mut gp), Ok(1));
        assert_eq!(gp[0], base | (21 << 42));
        assert_eq!(resolve(&p, base + 4096, 84, &mut gp), Err(Error::Invalid));
        // 43 fills, 11 copies = 4096 bytes. Padding is outside the GP spans.
        let mut cursor = 84;
        for i in 1..54 {
            cursor += build(
                if i < 43 { FILL } else { COPY },
                4096 + cursor,
                base,
                &mut w,
                &mut p,
            )
            .unwrap();
        }
        assert_eq!(cursor, 4104);
        assert_eq!(&w[11..13], &[0, 0]);
        assert_eq!(resolve(&p, base, cursor as u32, &mut gp), Ok(54));
    }

    #[test]
    fn full_row_and_tail_cross_the_high_dword() {
        let mut p = [0; PRIVATE_SIZE];
        let mut w = [42; 300];
        let cmd = Command::Fill {
            dst: 0x2_0000,
            bytes: STRIDE + 4096,
            pattern: 0,
        };
        assert_eq!(build(cmd, 4096, 0, &mut w, &mut p), Ok(112));
        assert_eq!(w[15], 0x04000786);
        assert_eq!(&w[16..21], &[0x20048100, 1, 0x1f000, 1, 0x1f000]);
        assert_eq!(w[27], 0x04000586);
    }
    fn empty<const N: usize>() -> Batches<N> {
        Batches(
            [Batch {
                id: Identity {
                    context: 0,
                    private: 0,
                    base: 0,
                },
                size: 0,
                count: 0,
                submitted: [0; DESCRIPTORS / 64],
                gp: [0; DESCRIPTORS],
            }; N],
        )
    }
    #[test]
    fn paging_private_cursor_is_not_a_capacity() {
        let mut batches = empty::<2>();
        let id = Identity {
            context: 1,
            private: 2,
            base: 0x180000,
        };
        let mut w = [0; 512];
        let mut p = [0; PRIVATE_SIZE];
        let mut gp = [0; DESCRIPTORS];
        let missing = Identity { base: 0, ..id };
        // 2453 KD 0x119. Missing base fails before any cursor advancement.
        assert_eq!(
            batches.append(missing, 0, FILL, 4096, &mut w, &mut p),
            Err(Error::Invalid)
        );
        assert_eq!(batches.take(missing, 84, 0, &mut gp), Err(Error::Invalid));
        assert_eq!(batches.append(id, 0, FILL, 4096, &mut w, &mut p), Ok(84));
        assert_eq!(batches.take(id, 84, 4, &mut gp), Err(Error::Invalid));
        assert_eq!(batches.take(id, 80, 0, &mut gp), Err(Error::Invalid));
        for other in [
            Identity { context: 3, ..id },
            Identity { base: 4096, ..id },
            Identity { private: 4, ..id },
        ] {
            assert_eq!(batches.take(other, 84, 0, &mut gp), Err(Error::Invalid));
        }
        p.fill(0xcc);
        assert_eq!(batches.take(id, 84, 0, &mut gp), Ok(1));
        assert_eq!(gp[0], id.base | (21 << 42));
        assert_eq!(batches.take(id, 84, 0, &mut gp), Err(Error::Invalid));
    }

    #[test]
    fn fixed_batches_preserve_ranges_and_drop_cancelled_work() {
        let mut batches = empty::<1>();
        let id = Identity {
            context: 1,
            private: 2,
            base: 0x180000,
        };
        let mut w = [0; 512];
        let mut p = [0; PRIVATE_SIZE];
        let mut gp = [0; DESCRIPTORS];
        assert_eq!(batches.append(id, 0, FILL, 4096, &mut w, &mut p), Ok(84));
        assert_eq!(
            batches.append(id, 80, COPY, 4176, &mut w, &mut p),
            Err(Error::Invalid)
        );
        assert_eq!(batches.append(id, 84, COPY, 4180, &mut w, &mut p), Ok(44));
        let other = Identity { private: 3, ..id };
        assert_eq!(
            batches.append(other, 0, FILL, 4096, &mut w, &mut p),
            Err(Error::Full)
        );
        assert_eq!(batches.take(id, 128, 0, &mut gp), Ok(2));
        assert_eq!(gp[..2], [id.base | (21 << 42), (id.base + 84) | (11 << 42)]);
        assert_eq!(batches.append(id, 0, FILL, 4096, &mut w, &mut p), Ok(84));
        assert_eq!(batches.append(id, 0, COPY, 4096, &mut w, &mut p), Ok(44));
        assert_eq!(batches.take(id, 84, 0, &mut gp), Err(Error::Invalid));
        batches.discard_context(id.context);
        assert_eq!(batches.take(id, 44, 0, &mut gp), Err(Error::Invalid));
        assert_eq!(batches.append(other, 0, FILL, 4096, &mut w, &mut p), Ok(84));
    }
    #[test]
    fn two_fills_across_a_partial_flush_replay_both_2456_dumps() {
        for submit_first in [true, false] {
            let mut b = empty::<1>();
            let id = Identity {
                context: 1,
                private: 2,
                base: 0x420000,
            };
            let mut p = [0; PRIVATE_SIZE];
            let mut gp = [0; DESCRIPTORS];
            let mut w = [0; 512];
            let fill = Command::Fill {
                dst: 0x440000,
                bytes: 0x100000,
                pattern: 0,
            };
            assert_eq!(b.append(id, 0, fill, 0x10000, &mut w, &mut p), Ok(84));
            if submit_first {
                assert_eq!(b.take(id, 84, 0, &mut gp), Ok(1));
            }
            let next = Identity {
                base: id.base + 84,
                ..id
            };
            assert_eq!(
                b.append(id, 84, fill, 0x10054, &mut w[21..], &mut p),
                Ok(84)
            );
            if !submit_first {
                assert_eq!(b.take(id, 84, 0, &mut gp), Ok(1));
            }
            assert_eq!(gp[0], id.base | (21 << 42));
            assert_eq!(b.take(id, 168, 0, &mut gp), Err(Error::Invalid));
            assert_eq!(b.take(next, 84, 0, &mut gp), Ok(1));
            assert_eq!(gp[0], next.base | (21 << 42));
            assert_eq!(b.take(next, 84, 0, &mut gp), Err(Error::Invalid));
        }
    }

    #[test]
    fn disjoint_slices_preserve_padding_and_exact_full_capacity() {
        let mut b = empty::<1>();
        let id = Identity {
            context: 1,
            private: 2,
            base: 0x420000,
        };
        let mut p = [0; PRIVATE_SIZE];
        let mut gp = [0; DESCRIPTORS];
        let mut w = [0; 512];
        let mut offset = 0;
        for i in 0..64 {
            let cmd = if i < 43 { FILL } else { COPY };
            let step = b
                .append(id, offset, cmd, 4096 + offset as usize, &mut w, &mut p)
                .unwrap();
            offset += step as u32;
            if i == 53 {
                assert_eq!(offset, 4104);
            }
        }
        assert_eq!(b.take(id, 4096, 0, &mut gp), Err(Error::Invalid));
        assert_eq!(
            b.take(
                Identity {
                    base: id.base + 4096,
                    ..id
                },
                8,
                0,
                &mut gp
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            b.take(
                Identity {
                    base: id.base + 4104,
                    ..id
                },
                440,
                0,
                &mut gp
            ),
            Ok(10)
        );
        assert_eq!(b.take(id, 4104, 0, &mut gp), Ok(54));
        assert_eq!(gp[53], (id.base + 4052) | (11 << 42));
        for i in 0..384 {
            b.append(id, i * 84, FILL, 4096 + i as usize * 84, &mut w, &mut p)
                .unwrap();
        }
        assert_eq!(
            b.append(id, 384 * 84, FILL, 4096 + 384 * 84, &mut w, &mut p),
            Err(Error::Full)
        );
        assert_eq!(b.take(id, 384 * 84, 0, &mut gp), Ok(384));
    }
}
