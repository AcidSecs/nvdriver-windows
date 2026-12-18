# Compare R620 queue traffic

The [Python module](compare_gpu_messages.py) accepts an existing read-only DMA reader and a cursor sampler. It does not open a device, change a mapping or submit work. It compares a bounded subset of traffic on one adapter. Run the portable synthetic fixtures with `python tools/test_compare_gpu_messages.py`.

## Evidence required from the caller

Confirm the driver image, adapter, queue incarnation, CPU-to-DMA address translation and ownership independently for each observation. Use the same workload and verify its result. Repeat within each installation first. An interval covers all activity on that adapter. Pair this result with [the process-scoped DxgKrnl comparison](compare_dxgkrnl.md). A matching histogram does not establish matching order, payload contents, physical completion, game coverage or the absence of background clients.

`discover(read, table)` expects a proven DMA address of a candidate page table. The reader receives an address and a byte count and must reject any untranslated or out-of-scope range. The self-reference, unique page addresses, two independent queue headers and consistent capacity are mandatory. The supported subset has a single table page, 256 KiB command queue and 4 KiB page-aligned RX entries. It includes both 63/63 and 63/127 entries. A boot parameter block may disappear. Descriptors alone cannot prove activity.

For each run, require a stable empty start and finish. Use counters in the order TX head, TX tail, RX head, RX tail. Pass the two previous consumed positions as `old`, the current four counters as `sample` and an independent reread as `resample`. Keep intermediate bytes in memory only.

```python
from compare_gpu_messages import Window, compare, discover

layout = discover(read, table)
old = start[1::2]
window = Window()
for sample in samples:
    for direction, data in layout.drain(read, old, sample, resample):
        window.accept(direction, data)
    old = sample[1::2]
window.validate()
# After the second, independently validated run
differences = compare(reference, window)
```

Discard the **whole** interval on any exception, generation change, reset, inaccessible page, ambiguous wrap, observation loss or unpaired reply. Also reject any interval whose endpoints or health cannot be verified. Polling cannot exclude an unpublished overwrite, an entire missed counter cycle or a replacement at the same addresses. Never interpret a missing queue, opaque framing, unstable sample or empty window as zero differences.

## What survives comparison

The caller may keep the two coverage summaries and changed buckets. Matched bytes, IDs, addresses, private words and traces do not belong in reports. A paired RPC bucket contains the kind, function, control number or allocation class, request length and flags, response length, RPC result, inner status field and response flags. An inner field of −1 means unclassified. Pairing uses function and sequence within a single queue generation and checks the same local owner for CONTROL, ALLOC and FREE. The private result contributes only to a coverage count. A nonzero field is evidence to investigate. Caller status also depends on RM postprocessing and copyback.

The module compares ordinary unfragmented 25h RPCs only. Events in the 1003h–102Dh range are counted by code and length separately. The event code does not prove the handler ran. Unsupported framing, continuations, truncated data, altered ownership and unmatched identities invalidate comparisons. Respect the 65,536-message bound. Each pending entry retains a small comparison key, never a full reply.

## 621.01 anchors

- 1406482A0, 1401C0A20, 14095BF90 and 14095BD50 establish table order and directional header geometry.
- 140647F90 and 140647C60 publish and consume transport pages. Each consumed position counts, including repeated bytes. The receive marker changes before release.
- 1401B3550 and 1401B2670 assign and correlate RPCs. 1401B1480 separates the event table and restricted filter.
- 1402FD4C0, 1402FA050, 1402FE1D0 and 1402FD810 establish the typed layouts. 1402E3ED0 also handles fragmentation, outside this comparison.

## Compare a paging submission in memory

The [Rust example](../src/nvidia/examples/compare_paging.rs) runs the core scheduler against a mock ring. It accepts a pipe from a verified observer on the ordinary type-zero 621.01 copy path. Run the independent 364-byte fixture and its corruption tests with `cargo test -p nv-win-core --example compare_paging --locked`. Build the reader with `cargo build -p nv-win-core --release --example compare_paging --locked`. Connect the observer directly to the reader's standard input. Disable transcript logging and core dumps. It needs no device access.

Each line is a sequence of space-separated unsigned decimal integers. Supply the following blocks in order. Counts of words are in DWORDs. GP entries are QWORDs.

| Block | Fields in wire order |
|---|---|
| Format | Version 1 |
| Layout | Node count, engine count, member count, mapped semaphore capacity in DWORDs |
| Engine | Role, class, descriptor flags, preferred (0/1), capability bits 0 through 63, capability 66 (0/1) |
| Channel | Node, member, controller flags, registered semaphore GPU base, reserved target, reserved count, tracking GPU base |
| Ring | GP capacity, first slot, PB GPU base, pre-reservation cursor in DWORDs from PB start, usable PB DWORDs |
| Request | Scheduler ticket, low 40 bits of submitted VA, byte length, private descriptor count at submission, then that many ordered entries |
| Observed PB | Word count, then the scheduling prefix and suffix words in execution order |
| Observed GP | Entry count, then the entire published group in logical order, including any wrap |

Derive the request from the scheduler record and the private table under the same submission identity. Require the absolute-address mode, a positive type-zero descriptor count, the tracking sentinel, no preamble, no secondary counter signal and a stable mapping. Exclude a recycled table unless a stable copy was taken while the record owned it. Check the table against its mapping, record endpoints, GP boundary continuity and final ticket independently. Never reconstruct the input table from the published GP list. Do not send CPU pointers, staged data, application command bytes or register dumps.

The example selects executable entries by address, builds the semaphore layout and scheduling methods, and compares every GP entry and scheduling word. Output is aggregate coverage, difference counts and the first relative indices only. An empty run, rejected row or difference returns nonzero. Count rejected observations separately upstream. Sampling may miss intermediate PUTs. This comparison does not validate the work command contents, real register writes, GPU execution, interrupts or fence retirement. See [the investigation log](../parity.md) for the measured scope.

### Optional method checks

For each stable work command from the **same** submission, the observer may also pipe a type 2 line. Do not forward application commands, a staged page table, arbitrary buffers or the output of an anonymous ring scan. Check the owning channel, allocation lifetime, private descriptor and DMA extent independently before reading. Recheck both the mapping and the table after reading. Skip recycled observations and count those exclusions separately.

| Position | Field |
|---|---|
| 0 | 2 |
| 1 | Low 40 bits of the command address in the private descriptor |
| 2 | Staged bytes before this command, excluding any verified 8-byte page pad on the preceding operation |
| 3 | Tracking header GPU base from the channel owner |
| 4 | Expected channel counter **before** this command |
| 5 | Independently declared allocation element width in bytes, or zero if unknown. Use zero for table and flush commands |
| 6 onward | Exact command DWORDs from the owned DMA window |

Supported commands are the 16-DWORD ordinary table copy or clear, 22-DWORD extended local-root invalidation with four tracking rows, and 21-DWORD single-pass zero-pattern virtual fill. The packet and position arrays are ordered copy, clear, invalidate, fill. Position masks use bit zero for the first word. Width arrays are ordered 1, 2, 4, 8 bytes per element. The reader returns failure for unsupported rows, unresolved fills, a declared-width mismatch or any compared difference. Type 1 rows are still required. Upstream must account for excluded commands, missed groups, and incomplete intervals.

The method check is conditional. It reconstructs table destinations, clear counts, flush ranges and roots, and fill destinations and lengths from the supplied command. The report counts words used as inputs. It tests the other fields and relationships against the driver encoders. Unknown fill widths require a unique exact match among the four supported alternatives. These matches are counted in `unique_widths`. Inferring a width from the command cannot verify allocation selection. A nonzero declared width always selects the comparison, even if another width fits better. The reader never sees page-table contents and cannot validate the memory translation or show that commands completed on the GPU.
