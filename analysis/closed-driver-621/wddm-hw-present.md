# Hardware queue Present and fence packets in 621.47 (#153)

Target: x64 `nvlddmkm.sys`, SHA-256
`65d6a3f5d8af3955a3e7026fe650343c9c3101b94c14224164a9d27af6e03774`,
image base `0x140000000`. See the [callback inventory](wddm-callback-inventory.csv)
and WDK 10.0.28000.0 `shared/d3dkmddi.h:242–285,5724–5745`.

## Present dispatch [A]

`DxgkDdiPresentToHwQueue` (slot `+0x488`, `0x14189ae30`) checks the queue
and its context at `queue+0x38` before dispatch. At `0x14189af22–0x14189af35`
it passes the context, `DXGKARG_PRESENT` and queue to context slot `+0xe8`.
Constructor `0x141915a80` installs table `0x140ec3160` at `0x141915ac9`.
For that table the slot points to `0x141918650`; ordinary Present (`+0xe0`)
points to `0x141917a00`. A derived table can change dispatch.

The queue method reads `PrivateDriverDataSize` (`+0x98`) and
`pPrivateDriverData` (`+0xa0`). Zero size or a null pointer skips the header
check. Otherwise the size must be `0x1c` or `0xc7`. Both require dword
`0x4e564441` at `+0`, word `1` at `+6`, the supplied size at `+8` and a
nonzero dword at `+0xc`. Rejection returns `0xc000001d`. The fourth argument
to `0x141917af0` is zero on the short and absent paths (`0x1419186a0`),
or the payload at header `+0x10` on the long path (`0x1419186dd`).

## DMA private record and continuation [A]

`0x141917d49–0x141917e55` checks `pDmaBufferPrivateData` (`+0x10`) and
the low 12 bits of `pDmaBuffer`. With a record and a page-aligned cursor,
it clears `0x590` bytes and writes these fields, among others:

| Record offset | Source |
| --- | --- |
| `+0`, `+0x2c` | Dwords `2` and `3` respectively |
| `+8`, `+0x30`, `+0x38` | Present arguments `+0`, `+0x20`, `+0x88` |
| `+0x228` | Dword at context `+0x6c` |
| `+0x350`, `+0x358` | Results of virtual calls through slots `+0x110`, `+0x118` on the object stored at record `+0x148` |

At `0x141918538` the method calls `0x1419cc120` on the object at
context `+0x50`, passing `&MultipassOffset` (`+0x34`) in R9. Dispatch
inside that helper includes `0x1419d3230`, `0x1419c50b0` and `0x1419cad80`
at `0x1419ccd99`, `0x1419ccda3` and `0x1419ccdc9`. A zero result leads to
another call through object slot `+0x18` at `0x14191855c`. For the table
`0x140ec0c80` installed by `0x1419cc090`, that slot jumps via `0x1419d8150`
to `0x1419cd320`, which stores `0x04000000` through R9 and returns zero.
The same table's `+0xa0` entry (`0x1419d8570`) alone cannot establish
which copy engine or command sequence this Present uses.

On the cursor update path (`0x1419185e0–0x141918611`), the method advances
`pDmaBuffer`, subtracts the byte delta from `DmaSize`, adds it to record
`+4` when present, and publishes `pPatchLocationListOut` (`+0x28`).
The exact allocation checks, packet selection and partial-copy retry
conditions still need verification.

## SignalMonitoredFence [A]

Slot `+0x480` calls `0x14191ad50` at `0x14189cad1`. Type 0 takes the
paging path. Types 1 (RenderGdi) and 2 (PresentBlt) share the release
encoder. Other types return `0xc000000d`. A fresh page-aligned signal
with a private record initializes `0x590` bytes with type **5** before
checking space. A signal appended within the page preserves the preceding
header. The capacity check requires more than ten whole dwords; failure
returns `0xc01e0001` (`0x14191af6a`). The encoder reads the queue mode
at `+0xe24`; `0x140e44b7d` derives wide release support from bit 26 of
the second capability qword. A release ending on a 4 KiB boundary gets
two zero dwords before the used count and cursor updates.

## Offline packet comparison [E]

Unicorn 2.1.4 emulation of `0x140e44c50` through its return matched
[`monitored_fence::encode`](../../src/nvidia/src/scheduler/monitored_fence.rs)
on 56 vectors, including cursor advancement and untouched surrounding words.
To reproduce, use the Windows x64 calling convention: RCX points to a zeroed
writer with a writable output cursor at `+0x238` (page offset `0x100`) and
the width bit at `+0x240`. Cross EDX modes 1–4 with R8 addresses `0x10000`
and `0x123456789ab0` and R9 values `0`, `0x76543210`, `0xffffffff` for
both widths, adding `0x123456789abcdef0` for wide releases only.

This comparison covers the inner encoder. Page padding, header initialization,
and callback dispatch above are static findings. No GPU execution, completion
ordering, or safe reuse after reset was established.
