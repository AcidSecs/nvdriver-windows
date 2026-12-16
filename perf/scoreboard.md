# nvdriver-windows Performance Scoreboard

## MTT Virtual Display Driver at 1920×1080

### Cyberpunk 2077 2.51, 2026-12-16

Medians were **70.499 FPS on stock** and **20.727 FPS on 2457** (0.294×). Repeat spreads, (maximum average − minimum average) / median, were 0.44% and 0.45% respectively. The game wrote all six reports. Average FPS agrees with frame count divided by elapsed time to within 0.001. Min and max are the game's own statistics. No 1% low was measured.

| Driver | Run | Frames | Seconds | Avg FPS | Min FPS | Max FPS |
|---|---:|---:|---:|---:|---:|---:|
| 621.01 | 1 | 4,530 | 64.247 | 70.509 | 60.999 | 83.292 |
| 621.01 | 2 | 4,510 | 64.247 | 70.197 | 60.505 | 82.477 |
| 621.01 | 3 | 4,529 | 64.242 | 70.499 | 60.793 | 82.647 |
| 2457 | 1 | 1,394 | 67.255 | 20.727 | 12.323 | 29.779 |
| 2457 | 2 | 1,382 | 66.468 | 20.792 | 12.935 | 28.486 |
| 2457 | 3 | 1,393 | 67.303 | 20.698 | 12.438 | 29.372 |

Windows 11 build 26300, 16 GiB guest RAM, RTX 5090, MTT 1920×1080. High preset and textures, FSR 2 quality field 1, sharpness 0.5, fpsClamp −1. VSync, frame generation, dynamic resolution and ray tracing were off. Each run used an unlocked desktop without lab screenshots or ETW capture. The game reported 32,187 MiB for NVIDIA and 30,720 MiB for 2457. All 58 fields outside adapter name, driver version, GPU memory and timing statistics matched. This table uses the later stock control on the same setup. The earlier 70.04 FPS control and diagnostic runs are excluded.

See the [paging audit](../analysis/closed-driver-621/wddm-submission-audit.md) for visual checks. Two sampled runs showed the lighting correction. The data do not establish pixel equivalence or an optimization win.

### Togges tutorial, D3D12, 2026-12-16

Same save, stationary at the first Walk prompt. The rate measures DXGI presents in one simple scene. It does not describe the entire game or frames visible on the 60 Hz desktop.

| Driver | Window 1 | Window 2 | Window 3 | Median FPS | Median 1% low | Spread |
|---|---:|---:|---:|---:|---:|---:|
| 621.01 | 771.53 | 791.11 | 791.78 | 791.11 | 580.79 | 2.56% |
| 2458 | 61.67 | 61.70 | 61.54 | 61.67 | 56.01 | 0.26% |

The ratio of median averages is 0.078×. Each window used PresentMon 2.6.1 for 15 seconds with one process and swap chain. SyncInterval was zero throughout. Average FPS uses 1,000 divided by mean positive MsBetweenPresents. The 1% low uses the mean of the slowest 1% of intervals, rounded up to a whole frame. A foreground check spanned all three windows with screenshots outside the timed section.

Mean time inside Present was 0.17 ms on both drivers. Most of the 16.22 ms average interval on 2458 lies outside that API. These traces alone cannot distinguish GPU work from other waits.

Both drivers ran `-dx12`, 1920×1080, resolution scale 100%, High, quality values 3, VSync off and frame-rate limit zero. Engine.ini disabled frame smoothing and fixed frame rate and set t.MaxFPS and r.VSync to zero. GameUserSettings.ini SHA-256 `fa313b1dd4d2aa14979f0476b3e706989317237b89412dc0be4cb422dfea9567`. Excluded an earlier menu run and a 124 FPS plateau before the engine changes.

## Historical VirtIO baseline at 1280×800

**Target:** `> 2.00x` Avg FPS vs. Stock `nvlddmkm.sys` (`32.0.16.2101`) on **every game** at identical resolution (`1280×800`) and quality.
**Score:** Geometric mean of `(nvdriver Avg FPS / Stock Avg FPS)` across Set A (`goose`, `togges`, `heaven`). Higher is better.

| Date | Commit / Ver | `goose` FPS (vs Stock) | `heaven` FPS | Notes |
|---|---|---:|---:|---|
| 2026-12-15 | Stock `32.0.16.2101` | **31.85** (`1.00x`) | — | Reference NVIDIA WDDM driver (`0.7%` spread) |
| 2026-12-15 | `1bf0733` (`20.0.16.2303`) | 21.72 (`0.68x`) | 8.06 | Pure-Rust `nvdriver_wddm.sys` baseline (`0.3%` spread) |
| 2026-12-15 | Exp 2 (`20.0.16.2306`) | **30.29** (`0.95x`) | **8.11** | **LANDED (+39.5% goose):** zero `100 µs` queue hold + `250 ms` burst window |
| 2026-12-15 | Exp 3 (`20.0.16.2307` / `2310`) | **62.83** (`1.97x`) | **8.12** | **LANDED (+105.8% goose, 2.89x vs baseline):** `Cached` (`0x04`) on CrossAdapter Segment 2 (`0.8%` spread) |
