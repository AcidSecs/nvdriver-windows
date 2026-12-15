# nvdriver-windows Performance Handbook

Operating guide for measuring and optimizing `nvdriver_wddm.sys` on Windows 11 x64 (`GeForce RTX 5090`, Blackwell `GB202`).
Modeled on the disciplined `QuixiInfer` `perf/perf.md` methodology.

**Goal:** Beat proprietary NVIDIA `nvlddmkm.sys` (`621.01`) by **>2.0× frames/sec** across all games in the standard suite at identical resolution, settings, and visual quality.

Run a disciplined loop:

1. **Name the bottleneck from counters** before editing code.
2. **Measure a clean baseline** (3 repeats, median decides, track min/max/spread).
3. **Change one factor** at a time (small, reversible).
4. **Keep only verified wins** that pass `.\tools\validate_all.ps1` (6/6) and preserve identical visual quality.
5. **Record every experiment** (win, neutral, or rejected) in `perf/optimization_status.md` so the next pass starts from evidence, not memory.

## Files Under `perf/`

| File | Purpose |
|---|---|
| `perf/perf.md` | Method: metrics, timing rules, decision bars, host reality |
| `perf/optimization_status.md` | Append-only dated experiment notebook (one entry per pass) |
| `perf/findings.md` | Distilled durable truths and rejected ideas (read before proposing) |
| `perf/backlog.md` | Active beam of 5 optimization families ranked by expected gain, with target counters & kill criteria |
| `perf/scoreboard.md` | Hill-climbable score (geometric mean FPS & ratio vs stock) at each landed win |
| `perf/harness/bench.ps1` | Automated 3-repeat PresentMon + klog counter benchmark harness |

## Principles

- **Identical visual quality is the contract.** Never lower resolution, disable effects, skip draw calls, or drop frames. Every landed win must pass `.\tools\validate_all.ps1` (6/6) and visual screenshot verification.
- **The end-to-end FPS & 1% low decide; kernel counters explain.** Measure real PresentMon frame times (`avg FPS`, `median FPS`, `1% low FPS`) across 3 repeats, paired with `klog` submission/completion/TLB/pagewalk counters.
- **Never merge a change unless it improves performance** beyond the repeat spread (or unlocks a concrete bottleneck with zero regression).

## Standard Benchmark Suite (Set A — RTX 5090 / Windows 11 Cross-Adapter)

All runs execute in unlocked interactive Session 1 (`1280×800`, `Audiosrv` stopped/disabled) with **PresentMon 2.6.1** (`--no_track_gpu --no_track_display --timed 15 --terminate_after_timed`), **3 repeats per case**, taking the **median** (and recording min/max/spread %):

| Case | App / Engine | API | Warmup | Timed Window | Primary Metric |
|---|---|---|---:|---:|---|
| `goose` | Untitled Goose Game (Unity) | D3D11 | 20s | 15s | **Avg FPS** (and 1% low FPS) |
| `togges` | Togges (Unreal Engine 4) | D3D11 | 22s | 15s | **Avg FPS** (and 1% low FPS) |
| `heaven` | Unigine Heaven 4.0 (Unigine) | D3D11 | 25s | 15s | **Avg FPS** (and 1% low FPS) |

- **Score:** Geometric mean of `(nvdriver_avg_fps / stock_avg_fps)` across the standard cases (`> 2.00x` target on every individual game and overall!).
- **Spread rule:** Re-run if repeat spread exceeds 10%. Do not accept a win smaller than the repeat spread.

## Decision Rules

**LAND** a change only when ALL hold:
1. `.\tools\validate_all.ps1` passes 6/6 (`cargo fmt`, `clippy -D warnings`, 49/49 tests, PE32+ hygiene gate `<= 1024 B` stack, 0 SIMD/FP, `FORCE_INTEGRITY`).
2. Visual output is verified identical (no corruption, no dropped frames, no black screen, 0 TDRs/faults).
3. Target game(s) improve by **>= 3%** (low-risk change) or **>= 8%** (structural change), and the improvement exceeds the repeat spread.
4. No other standard case regresses beyond its repeat spread.
5. A counter explains why it won.

**REJECT** otherwise — revert the change immediately and record the numbers and reason in `perf/optimization_status.md` and `perf/findings.md`.

## Host Reality

- **GPU:** NVIDIA GeForce RTX 5090 (`GB202`, 32 GiB GDDR7, VFIO passthrough, 575 W limit)
- **Host CPU:** AMD Ryzen 9 9950X (16c/32t)
- **Guest OS:** Windows 11 Pro x64 (`win10` KVM VM, VirtIO GPU DOD cross-adapter display `1280×800`)
- **Stock Reference:** NVIDIA `nvlddmkm.sys` `32.0.16.2101` (`621.01`)
- **Target Driver:** Pure-Rust `nvdriver_wddm.sys` (`kernel-wddm`)
