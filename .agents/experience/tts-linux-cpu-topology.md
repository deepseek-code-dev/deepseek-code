---
name: tts-linux-cpu-topology
description: Linux dc-server with Candle 0.11 repeatedly parses /proc/cpuinfo during Qwen3-TTS; make Rayon's default explicit before starting the runtime.
---

## Symptom
Warm Release speech synthesis on a Linux Ryzen 7 8745H spent hundreds of milliseconds per codec frame and accumulated millions of read calls without corresponding disk I/O.

## Cause
Candle 0.11.0 calls `get_num_threads()` on each CPU matrix multiplication. Without `RAYON_NUM_THREADS`, `num_cpus::get_physical()` opens and parses `/proc/cpuinfo` every time. Changing only the size of a private Rayon pool does not avoid this lookup.

## Fix
In `crates/server/src/bin/dc-server.rs`, set the Linux server's `RAYON_NUM_THREADS` to `std::thread::available_parallelism()` before starting threads if neither Rayon setting is supplied. Do not mutate the environment from a request handler. This does not change Metal settings.

## Verification
On the same Linux machine, compare the delta of `/proc/thread-self/io` across 1,000 Release Candle F32 matrix multiplications with and without an explicit thread count. Read calls fell from 9,004 to 4 (the measurement itself). For a cached Qwen3-TTS 0.6B model, a seed-42, 10-frame probe returned the same sample hash with default and explicit 16 threads. Compare matching frame counts separately from full requests: autoregressive sampling can also generate a long silent tail.
