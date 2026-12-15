# nvdriver-windows Performance Scoreboard

**Target:** `> 2.00x` Avg FPS vs. Stock `nvlddmkm.sys` (`32.0.16.2101`) on **every game** at identical resolution (`1280×800`) and quality.
**Score:** Geometric mean of `(nvdriver Avg FPS / Stock Avg FPS)` across Set A (`goose`, `togges`, `heaven`). Higher is better.

| Date | Commit / Ver | `goose` FPS (vs Stock) | `heaven` FPS | Notes |
|---|---|---:|---:|---|
| 2026-12-15 | Stock `32.0.16.2101` | **31.85** (`1.00x`) | — | Reference NVIDIA WDDM driver (`0.7%` spread) |
| 2026-12-15 | `1bf0733` (`20.0.16.2303`) | 21.72 (`0.68x`) | 8.06 | Pure-Rust `nvdriver_wddm.sys` baseline (`0.3%` spread) |
| 2026-12-15 | Exp 2 (`20.0.16.2306`) | **30.29** (`0.95x`) | **8.11** | **LANDED (+39.5% goose):** zero `100 µs` queue hold + `250 ms` burst window |
| 2026-12-15 | Exp 3 (`20.0.16.2307` / `2310`) | **62.83** (`1.97x`) | **8.12** | **LANDED (+105.8% goose, 2.89x vs baseline):** `Cached` (`0x04`) on CrossAdapter Segment 2 (`0.8%` spread) |
