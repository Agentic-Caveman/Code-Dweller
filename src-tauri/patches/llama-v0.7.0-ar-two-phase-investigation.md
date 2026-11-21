# CUDA Tensor Parallel AllReduce deadlock: device-level diagnosis and candidate

## Scope and status

- Platform: Windows, RTX 5070 Ti 16 GiB plus RTX 3080 10 GiB, PCIe/no NVLink.
- GGUF: Qwen3.8-27B Turbo Fable Cold Fusion Q4_K_M. Model fully offloaded (66/66 layers).
- Reproduced in controller b10705 and dev v0.7.0. Not attributable to Brave: Brave was closed during controller reproduction.
- Original historical concurrent-launch patch: **not modified**. Dev v0.7.0 ports its worker header byte-for-byte, with the required v0.7.0 slot-info type adaptation. Original 1 MiB dispatch threshold preserved.
- Separate experimental patch: `llama-v0.7.0-ar-two-phase-experimental.patch`. It applies *after* `llama-v0.7.0-tensor-concurrent-ar.patch`, defaults **off**, and activates only with `GGML_CUDA_AR_TWO_PHASE=1` on the small-reduction path. It does not modify any installed runtime or the controller tree.
- This candidate is a research result, **not release-certified**. Do not ship/install or silently enable without confirming long-running stability, output equivalence, different tensor sizes/modes, other model architectures, and release gating.

## Decisive CUDA evidence

The original small AllReduce kernel publishes its per-block arrival token in pinned host memory and spins on its peer's matching token. The CPU launch workers guarantee host submission concurrency but cannot guarantee that the two GPUs execute their kernels simultaneously under CUDA/WDDM scheduling.

Optional diagnostic instrumentation in the isolated v0.7.0 research tree captured a stall while processing the target model at 131,072 context, Q8_0 KV, tensor split 0.64/0.36:

| Captured state | RTX 5070 Ti, rank 0 | RTX 3080, rank 1 |
| --- | --- | --- |
| Expected arrival token | 8258 | 8258 |
| Published arrival token in all 8 blocks | 8258 | **8256** (previous reduction) |
| GPU-side phase marker | 8258 × 8 + 3 (entered peer-wait loop) | 8256 × 8 + 5 (previous kernel finished) |
| Host launch worker seq/done | 3940/3939 | 3940/3940 |

The current peer kernel had **not entered** on the 3080 even though its host worker finished submission. The 5070 Ti's kernel was resident, spinning indefinitely, and the subsequent host CUDA event-record call was blocked. A separate event-readiness gate confirmed both preceding compute events completed, yet still deadlocked; simply waiting for predecessor streams is insufficient.

This is a concrete invalid cross-device scheduling dependency, not a proof that VRAM allocation failed. High context/memory pressure makes it more likely. At 96K context Q8_0 KV, the controller's original fast kernel also timed out on repeated request 27 *with about 1 GiB free* on the 5070 Ti. Thus no single minimum-free-VRAM cutoff has been established as a complete fix.

## Two-phase candidate

The optional two-phase small AllReduce uses two independent GPU operations per reduction:

1. Each GPU writes its contribution to its own mapped pinned host staging buffer with `ggml_cuda_ar_stage_kernel`; records a same-device completion CUDA event.
2. Each GPU stream queues a cross-device wait for its peer's stage event, then uses `ggml_cuda_ar_sum_host_kernel` to read and combine the peer's staged values; records the final kernel event used by the existing two-slot ring before it can be recycled.

No GPU thread busy-waits for a different GPU to become scheduled. The original fast kernel and copy-engine mode remain available in the research tree. The new mode is explicitly opt-in via environment variable and is **not** a silent fallback.

## Controlled test evidence

Same synthetic ~17,467-token prompt and 160 generated tokens (sampling/output can vary); 0.64/0.36 tensor split unless stated otherwise.

| Binary / context / KV / AllReduce | Decode | Outcome |
| --- | ---: | --- |
| Controller b10705, 131K, Q8_0, original fast kernel | — | Stalled after 107 tokens; GPU0 busy wait |
| Controller b10705, 131K, Q8_0, forced copy engine | 15.99 t/s | Passed 160/160 |
| Controller b10705, 64K, Q8_0, original fast kernel | 37.50 t/s | Passed 160/160 |
| Controller b10705, 131K, Q4_0, original fast kernel | 23.56 t/s | Passed 160/160, not soak-certified |
| Controller b10705, 96K, Q8_0, original fast kernel | 23.84 t/s | Long prompt passed, repeat soak **failed request 27/30** |
| Research v0.7.0, 131K, Q8_0, first two-phase prototype | 19.08 t/s | Passed 160/160; repeat soak **failed request 19/30** |
| Research v0.7.0, 131K, Q8_0, instrumented two-phase revision | 19.30 t/s | Passed long prompt + 30/30 + 100/100 repeats |
| Research v0.7.0, 131K, Q8_0, same revision, watcher off | 19.25 t/s | Passed long prompt + 100/100 repeats |
| Research v0.7.0, 131K, Q8_0, **clean two-phase** (all diagnostic instrumentation removed) | **19.20 t/s** | Passed 160-token long prompt + **100/100 repeated requests** including streaming, mean repeat latency 1.74 s, max 2.40 s |

The first uninstrumented prototype's failure is important: do not claim all two-phase implementations have proven safe. A later clean candidate removed all diagnostic counters, watcher threads, GPU phase markers, and readiness-gate experiments, then passed the independent 100-request test. It still needs additional cold process launches and broader model/precision coverage before certification.

### Deterministic output equivalence

Against the same cleaned v0.7.0 binary at 64K context, `GGML_CUDA_AR_TWO_PHASE=0` (original fast kernel) and `GGML_CUDA_AR_TWO_PHASE=1` (experimental two-phase) generated **identical complete final-answer and reasoning text** on all three temperature-zero/seed-42 prompts: Mister Rogers' birth name, the first eight Fibonacci numbers, and an explanation of CRC. The corresponding SHA-256 output signatures matched in all three cases:

- `6904389b4a17444543145e2b314b1e5da3f5ebe25fd88d6ede0a4b5c2b020cad`
- `8806f177a31cdf2a4fd4fbe8a72d063fc2132747ab033b71d4cc6e25754d2f9d`
- `303b24dc9851c6f71ff8268596627577bd2decd58a50a8f8383f5c44059957b8`

Per-response decode speed in this 64K comparison was ~24–25 t/s on the original fast path versus ~20–21 t/s on the event-ordered two-phase path. This proves equivalence for the tested outputs, **not** bitwise equality of all intermediate reductions or model classes.

### Patch replay

The independent two-phase patch was generated as the delta **after** the controller-parity v0.7.0 patch, not by modifying the controller patch. It passed forward `git apply --cached --check` against a pristine v0.7.0 index with the controller-parity patch pre-applied, and reverse `git apply --reverse --check` against the research working source. The pre-existing dev/controller patch remains intact; no changes to installed binaries or controller are implied by this experimental artifact.

## Reproduction and safeguards

Isolated build/source: `E:/experimental_data_root/llama070`; benchmark logs and scripts: `build-cd/ar-validation/` inside that tree. The stand-alone `llama-server.exe` tests were run on loopback non-default ports in single-server GPU-exclusive windows; test processes were checked by PID/path/port before termination. Controller installation, installed dev runtime, unrelated dirty files, and published packages were not modified.

Future gates: prove repeat stability across *multiple clean process launches*, verify numerical output equivalence including FP32/BF16 and inactive tensor shards, check larger/chunked reductions, test MTP only after baseline, measure 64K and 131K throughput, and verify source patch application both forward/reverse. The two-phase path prioritizes correctness at tight VRAM where the original kernel cannot be trusted, but currently incurs extra kernel/event launch overhead and does not recover 37+ decoding tokens/s at 131K.
