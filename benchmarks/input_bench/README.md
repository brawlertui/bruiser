# Bruiser Linux input benchmark

This standalone Linux benchmark measures Bruiser's terminal input reader through a real pseudo-terminal (PTY). It can be built against the current checkout (Jab on Linux, 0.1.1+) or against Bruiser 0.1.0 (Crossterm 0.29) to compare them under identical conditions.

## What it measures

1. **Single-key round-trip latency:** 200 warm-up keys followed by 1,000 measured `'a'` key round trips over a PTY (`p50`, `p95`, `p99` in microseconds).
2. **Plain ASCII throughput:** 20 bursts of 1,000 bytes (20,000 keys; or 1,000 bursts / 1,000,000 keys with `--long`), acknowledged per burst so Crossterm's 1024-byte edge-triggered `mio` read drains cleanly.
3. **CSI sequence throughput:** 20 bursts of 300 Up-Arrow sequences (900 bytes per burst; or 1,000 bursts / 300,000 keys with `--long`).
4. **Idle CPU usage:** 20 calls to `poll_event(50 ms)` (~1.0 s total), reading `/proc/self/stat` CPU ticks (10 ms resolution on Linux).
5. **Memory:** `VmRSS` and peak `VmHWM` from `/proc/self/status`.
6. **Unpaced 20 KB burst (`--burst`):** writes 20,000 `'x'` bytes in a single write instead of 1,000-byte paced bursts.

## How to run

### Current checkout (Jab)

From the repository root:

```sh
cargo run --manifest-path benchmarks/input_bench/Cargo.toml --release -- jab
cargo run --manifest-path benchmarks/input_bench/Cargo.toml --release -- jab-long --long
cargo run --manifest-path benchmarks/input_bench/Cargo.toml --release -- jab-burst --burst
```

### Baseline comparison against Bruiser 0.1.0 (Crossterm 0.29)

Create a temporary copy of `benchmarks/input_bench` pointing `bruiser` at a `v0.1.0` checkout (or `version = "0.1.0"`), build in `--release`, and interleave runs with the Jab binary. Wrap `--burst` in `timeout 5` because Crossterm 0.29 stalls on the unpaced 20 KB write:

```sh
timeout 5 ./target/release/bruiser-input-bench crossterm-burst --burst
```

## Representative results

Independently measured on a ThinkPad T490s running Arch Linux (`rustc 1.100.1`, `--release`, interleaved 6 paced runs, 3 long runs, and 2 unpaced burst runs):

| Workload | Jab (0.1.1 RC) | Crossterm 0.29 (0.1.0) | Verdict |
| --- | --- | --- | --- |
| Paced ASCII throughput (20k keys) | ~29.5M–32.8M keys/s | ~7.4M–12.7M keys/s | **Confirmed:** Jab is ~2.5–3x faster |
| Long ASCII throughput (1M keys) | ~25.6M–32.2M keys/s | ~8.9M–9.6M keys/s | **Confirmed:** Jab is ~2.5–3x faster |
| Unpaced 20 KB ASCII burst (`--burst`) | ~18.9M–32.6M keys/s | Stalls (5 s timeout) | **Confirmed:** Jab drains cleanly; Crossterm stalls |
| Paced CSI Up-Arrow throughput | ~11.2M–12.5M keys/s | ~4.5M–9.5M keys/s | Jab ahead in measured runs |
| Single-key latency (`p50`) | ~7.7–9.4 µs | ~7.2–8.1 µs | **No improvement claimed** (Crossterm often slightly ahead) |
| Idle CPU over 1.0 s | 0.00 ms | 0.00 ms | **Too close to call** (10 ms tick resolution) |
| Peak memory (`VmHWM`) | ~2,808–2,868 KiB | ~2,804–2,856 KiB | **Too close to call** |

Only plain ASCII throughput (~2.5–3x faster) and unpaced 20 KB burst handling (no stall) are claimed as confirmed performance improvements.
