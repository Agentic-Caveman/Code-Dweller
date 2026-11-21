# llama.cpp patches

Code Dweller ships a **patched fork** of llama.cpp, not stock upstream. The
compiled binaries (`llama.dll`, `llama-server-impl.dll`, …) carry the patch;
this directory preserves the **source diff** so the build is reproducible
instead of a one-of-a-kind artifact.

## `llama-v1.0.0-cuda-ar.patch` (current development rebase)

- **Base:** upstream `v1.0.0`, commit `b1b770d90d94cad9e9ea5b993bdbc383a522fb28`.
- **What it carries:** concurrent CUDA tensor AllReduce launch workers and their
  worker header. The rejected experimental two-phase path is not included.
- **Source:** the patch is generated against the unmodified upstream release;
  the original v0.8.0 patch files remain available for rollback.
- **Build:** `powershell -File scripts/build-llama-v100-dev.ps1` (CUDA 13.3,
  architectures 86/89/120/121). It compiles into ignored `.llama-v1/`, outside
  Vite's disposable `dist/` output.
- **Dev install:** `bun scripts/install-llama-v100-dev.mjs`, after validating
  the built binaries. It verifies CLI and file hashes and retains the previous
  runtime as a sibling backup. Experimental testing requires the explicit
  `--data-root E:\experimental_data_root\.codedweller --allow-experimental`
  opt-in. Controller and published lanes remain excluded.

The public five-lane v0.8.0 manifest locks are **not** changed by this local
source rebase. Releasing v1.0.0 publicly requires separately building and
verifying every backend's artifacts before replacing those locks.

## `llama-kv-cache-reuse.patch`

- **Base:** upstream release `b10868` (`304665fe7`, 2026-09-09). Rebased from
  `b10705` — 163 commits, applies clean. **Two** commits touched this file, and
  unlike every previous rebase one of them lands *inside the mechanism this patch
  modifies*: `server : apply checkpoint min-step eviction only when the checkpoint
  list is full` (#28302) rewrites eviction in `create_checkpoint()`. It does not
  subsume the patch — measured, see *Rebase to b10868*. The regenerated diff
  differs from the previous one *only* in its `index` line and its seven shifted
  `@@` headers — zero content change, same 42 added / 3 modified lines, same call
  sites. **Built and A/B-verified on this base.** Not staged or published.
- **Previous base:** upstream release `b10705` (`257813839`, 2026-08-30). Rebased from
  `b10472` — 233 commits, applies clean with **zero conflicts**. Nine commits
  touched this file (ctx-per-slot, `--video-*` args, a `json.h` abstraction, a
  sleep/metrics refactor, mtmd placeholders) and none go near the checkpoint or
  prompt-cache machinery. Built and A/B-verified on this base — see
  *Rebase to b10705*. Never staged or published.
- **Previous base:** upstream release `b10472` (`60eeeb608`, 2026-08-17). Rebased from
  `9d57ce4` — 34 commits, applies clean. The only intervening change to this file
  was a `yield_to_queue` threading redesign around speculative decode
  (`server: re-design yield_to_queue thread model` #27133), which does not touch
  the checkpoint/prompt-cache mechanism this patch modifies.
- **Previous base:** upstream `master` at `9d57ce4` (2026-08-14). Rebased from `e031d95`
  (161 commits) with a 3-way apply; two hunks conflicted because the metrics
  refactor (`server: refactor + correctness fixes for metrics` #26920) moved
  `n_prompt_tokens_cache` and `n_prompt_tokens_processed` off `server_slot` into
  `slot.stats` — both were *context* lines, not patch content, so the resolution
  was to drop them and keep the additions. The patch itself is unchanged in
  substance: same 42 added / 3 modified lines, same call sites.
- **Previous base:** `e031d95` (2026-08-05), itself rewritten from the original
  build-9660 diff, which no longer applied — six of its nine hunks failed against
  the refactored checkpoint code (`server : refactor prompt cache state
  ownership` #25649, `evict checkpoints within min-step` #25472, `respect
  min-step when splitting prompt batches` #25420, `create checkpoints at every
  user message` #24176).
- **Applies to:** `tools/server/server-context.cpp`
- **What it does:** adds an *adaptive checkpoint-placement* heuristic. When a
  continuation is forced to reprocess the whole prompt because no checkpoint
  covered the reusable prefix, it remembers that offset and places a checkpoint
  there, so a later request diverging at the same point restores instead of
  reprocessing. Measured on b10705: 0% prompt reuse on every round → 43.6% from
  the third round on, prompt processing 530 ms → 306 ms.
- **What it does *not* do.** It is reactive, not preventive: the first occurrence
  still pays the full reprocess (measured — round 2 of the A/B reprocessed all
  2,481 tokens at 509 ms), and the payoff needs the *same* boundary to recur.
  An earlier version of this file claimed it fixed "every tool-loop continuation".
  That is wrong, and the A/B measured it as wrong: the ordinary tool-loop shape —
  append a tool result at the end — diverges near the prompt end, where upstream
  already checkpoints, and produced **zero resets and patched-identical-to-stock**
  results. What this patch helps is a rewrite of an *early* region at a stable
  offset: context compaction, a re-summarised preamble, a changed system prompt,
  a re-rendered file block. Real, but a subset. **Untested:** every A/B round here
  rewrote the identical region at the same offset — the most favourable case
  constructible. A divergence point that *moves* between turns has not been
  measured, and the armed checkpoint would be at the wrong offset for it.

### Why the guard is unjustified for non-SWA models — and why that changes nothing

Upstream marks the cause itself, in `create_checkpoint`:

```cpp
// [TAG_CHECKPOINTS_FIX_POS_MIN]
// TODO: here we incorrectly deterimne that the saved checkpoint data covers the [pos_min, pos_max] range
//       this is not true for SWA models: .../pull/24411#issuecomment-4677983225
```

The recorded range is inaccurate **for SWA models**, because sliding-window
eviction means older cells are genuinely gone. For non-SWA models the range
covers what it claims, so the rejection is unjustified there.

> **That reasoning is sound but does not imply a benefit, and the difference was
> never checked until the b10705 A/B.** "This rejection is unjustified" is true;
> "this rejection is costing us reuse" does not follow. Immediately after the
> guard sits `cur.pos_min < pos_min_thold`, and for the guard to be the deciding
> vote a checkpoint must be rejected by the guard yet accepted by that clause —
> `pos_min < thold <= pos_max`, a straddle. No non-SWA model produces one, so the
> guard only ever rejects checkpoints the next line rejects anyway. See
> *Change 1 (the guard relaxation) is dead code*.

### The two changes

1. **Relax the guard to `cur.pos_max > pos_next && n_swa > 0`.** The SWA path is
   left exactly as it was; this is a narrow allowance, not a blanket "ignore
   cache positions" hack. **Measured inert — it changes no decision on any model
   class tested.** Kept as a defensive correctness fix, not an optimisation.
2. **Arm a reusable-prefix checkpoint when a reset happens anyway.** If no
   checkpoint covered the reusable prefix, remember that boundary
   (`pos_min_thold`), break the prompt batch there while re-processing, and
   create a checkpoint at exactly that point — so the *next* continuation has
   something to restore rather than repeating the same reset. Gated on non-SWA,
   completion tasks, and a memory type that supports the checkpoint
   (`FULL` / `RS`). **This is the change that carries the patch — all measured
   benefit comes from here.** Note it works by exempting itself from
   `checkpoint_min_step` and the user-start / near-prompt-end placement filter:
   a deliberate trade of memory (~50 MiB per checkpoint on the tested model) for
   reuse at one known-valuable offset.

### Upstream status

Not fixed upstream as of the base commit above. The guard is still present on
master verbatim, and the underlying defect is an open `TODO`. Issue
[#21831](https://github.com/ggml-org/llama.cpp/issues/21831) — open since
2026-04, still active — collects reports of the same symptom; its recent
comments are specifically about **non-SWA** models (Qwen 3.6) and agentic
clients that rewrite the tail of the conversation between turns.

> Treat "which is exactly this case" — as an earlier draft of this file put it —
> with care. A tail rewrite landing on a *message boundary* measured as a complete
> no-op here (zero resets, patched identical to stock), because upstream already
> checkpoints at every user-message start. Whether the issue's reporters hit the
> boundary-aligned shape or the mid-message shape has **not** been checked against
> their repro. Do not cite that issue as validation without checking.

Intended for submission upstream from Agentic-Caveman once Code Dweller is
public. If it merges, this directory and the custom build both go away.

## `llama-tensor-concurrent-ar.patch`

- **Base:** upstream release `b10868` (`304665fe7`, 2026-09-09) — same base as the
  KV-cache patch. Applies cleanly alongside it; they touch different files.
  `allreduce.cu` has now gone **396 commits** without an upstream change — none in
  the 233 from `b10472` to `b10705`, none in the 163 from `b10705` to `b10868` — so
  this patch file is *still* byte-identical to the `b10472` one, `index` hashes
  included. Nothing was regenerated because nothing could differ. **Built, soaked
  and protocol-tested on this base** — 240 tensor+MTP requests, zero hangs,
  throughput within 1.4% of `b10705`. See *Rebase to b10868*.
- **Previous base:** upstream release `b10705` (`257813839`, 2026-08-30). Built and
  soaked on this base — 120 tensor+MTP requests, zero hangs, throughput unchanged
  from `b10472`. See *Rebase to b10705*.
- **Previous base:** upstream release `b10472` (`60eeeb608`, 2026-08-17). Applied
  cleanly alongside the KV-cache patch. `allreduce.cu` is byte-identical between
  `9d57ce4` and `b10472`, so that rebase was mechanical too.
- **Applies to:** `ggml/src/ggml-cuda/allreduce.cu` (133 added / 1 modified)
- **What it fixes:** `--split-mode tensor` combined with MTP speculative decoding
  (`--spec-type draft-mtp`) **deadlocks** partway into generation. One GPU sits at
  99% utilisation drawing idle-level power; the other sits at idle clocks. The
  request never completes and never errors.

### The defect

The small-reduction ("chunked kernel") AllReduce path synchronises *inside* the
kernel: each GPU publishes an arrival token to pinned host memory then busy-waits
for its peer's token, in an unbounded loop with no timeout
(`ggml_cuda_ar_kernel`, phase 2). **Both kernels must be resident for either to
finish.**

Upstream submits them sequentially from the calling thread — `cudaSetDevice`,
launch, `cudaSetDevice`, launch. That cannot guarantee co-residency. Once the
first kernel is resident and spinning, the next CUDA call the calling thread
makes can block for ~10 seconds (measured on both `cudaEventRecord` and
`cudaSetDevice`), so the peer's kernel is never submitted and the resident kernel
waits forever on a token nothing will publish.

Whether it happens depends on **which physical GPU goes first**, which no correct
implementation should depend on. Measured with a 2x2 crossover over
`CUDA_VISIBLE_DEVICES` x launch order, physical tensor distribution held constant:

| CUDA_VISIBLE_DEVICES | launch order | physical order | result |
|----------------------|--------------|----------------|--------|
| `0,1` | forward | 5070 Ti (display) first | deadlock |
| `0,1` | reverse | 3080 (headless) first  | stable |
| `1,0` | forward | 3080 (headless) first  | stable |
| `1,0` | reverse | 5070 Ti (display) first | deadlock |

The failure follows the physical GPU, not the CUDA ordinal.
`cudaDevAttrKernelExecTimeout` is `1` on **both** devices, so the OS-watchdog
property does not distinguish them and cannot be used to pick a "safe" order.

### The change

Submit each peer's kernel from a **persistent device-bound host worker** — one
thread per participating device, each calling `cudaSetDevice` once at startup and
never switching again. The dispatch submits to all workers, then waits for all.

Two properties make this order-independent, and they are why this is a fix rather
than a heuristic: no device switch is needed in the launch window, and no
submission is ordered behind an already-resident spinning kernel. Nothing
references display attachment, device index, or architecture.

The spin kernel itself is **unchanged**. No timeout, no retry, no fallback to the
copy-engine path, no disabling of tensor split or MTP.

Handoff is two `std::atomic<uint64_t>` sequence counters with a bounded spin then
`yield()`. A `std::mutex`/`condition_variable` version also fixed the deadlock but
cost ~20 t/s: this fires ~7.4k times/second during generation, and a kernel-level
wait per all-reduce is more expensive than the submission it guards. Counters are
64-bit deliberately — 32 bits would wrap in about a week of accumulated
generation. `done` is advanced on every path including exceptions, so a failing
job can never leave the caller spinning.

### Measured effect

Nine configurations, 14/14 long requests (1200 tokens over a ~13.7k-token
prompt), zero hangs. Acceptance-matched, since MTP draft acceptance swings
throughput hard (0.48 → ~53 t/s, 0.88 → ~81 t/s independent of this patch):

| configuration | throughput |
|---------------|------------|
| tensor + MTP, stock | deadlocks |
| tensor + MTP, forced copy path (`GGML_CUDA_AR_COPY_THRESHOLD=1`) | ~48 t/s |
| layer + MTP | 63.8–64.4 t/s |
| **tensor + MTP, this patch** | **81–84 t/s** |

Also verified no regression: tensor without MTP, layer+MTP, single-GPU
(`--split-mode none`, never creates an AR pipeline), q8_0 and f16 KV, 128K
context, and repeated requests against one loaded server (cache reuse /
checkpoint restore).

### Idle CPU, and why the worker parks

A first cut left workers in a `yield()` loop while waiting. That never blocks, and
a loaded-but-idle server burned **3.95 CPU cores** continuously (four workers:
target and draft pipelines, two devices each) against 0.00 for layer split. A
resident model is the normal state for a desktop app, so that could not ship.

Getting the wait right took several attempts, all of which measured worse than
the plain spin-then-yield they replaced:

| wait strategy | throughput |
|---------------|------------|
| spin, yield, sleep — escalating by iteration count | ~0.5 t/s |
| spin, yield, sleep — escalating by wall clock | ~1 t/s |
| as above, clock sampled every 256th iteration | ~38 t/s |
| pure spin, never yields | ~84 t/s |
| **spin → yield → park on a condition variable** | **~90 t/s, 0.00 idle cores** |

Which specific part of the escalating-backoff machinery was responsible was never
established, so the code does not claim a cause. What is established: the hot path
must stay a plain atomic spin-then-yield with no clock reads and no blocking, and
the condition variable belongs only on the idle path where latency is irrelevant.

The spin budget was swept (64 / 256 / 1024 / 4096 / 16384) and makes no measurable
difference under load — acceptance-matched throughput stayed within 80.5-83.1 t/s
and CPU within 4.69-4.82 cores across the whole range, because a waiter under load
never reaches the yield tier at all. It is kept only as the threshold before
parking.

Lost-wakeup safety: the worker sets `parked` and re-checks `seq` while holding
`park_mtx`, and the submitter takes that same lock to notify. So either the
submitter's bump is visible before the worker waits, or the worker is already
inside `wait()` and the notify reaches it. The fast path pays one atomic load of
`parked` (false whenever the worker is spinning) and never takes the lock.

### Protocol tests

`tests/ar-worker-test.cpp` + `tests/run-ar-worker-test.ps1`.

These compile against the **production** header the patch installs
(`ggml/src/ggml-cuda/ar-worker.hpp`) rather than a copy, which is why the patch
injects the CUDA device binding as a callback — the state machine carries no CUDA
dependency and runs standalone, no GPU required. Seconds to run.

```
.\src-tauri\patches\tests\run-ar-worker-test.ps1 -LlamaSrc E:\_llamabuild
```

Covers: bind runs once on the worker thread; the full job capture is published
before the worker observes the sequence; `done` never precedes job completion; a
throwing job still advances `done` and is reported as failure; 300 park/unpark
cycles at varying arrival offsets; 200 submissions aimed deliberately at the park
transition; shutdown while parked and after completed work; and sequence
progression across 2^32 (the reason the counters are `uint64_t` — 32 bits would
wrap in about a week of accumulated generation).

Run this after rebasing the patch onto a new llama.cpp base. Note the race tests
are corroboration, not proof: they construct the dangerous interleaving and repeat
it, but a pass means it did not fire in 500 attempts, not that it cannot. The
correctness argument is the lock discipline above.

### Rebase to b10472 (2026-08-17)

Validated against the new base rather than assumed. Controlled A/B — identical
work per run (`n_predict=512`, `ignore_eos`, `cache_prompt=false`, temp 0,
tensor+MTP), five runs each, same machine session:

| base | median | runs | tokens | draft accept |
|------|--------|------|--------|--------------|
| `9d57ce4` | 88.87 t/s | 88.6 / 90.2 / 89.4 / 88.7 / 88.9 | 512 | 0.9141 |
| `b10472`  | 88.11 t/s | 88.2 / 88.2 / 87.7 / 88.0 / 88.1 | 512 | 0.9141 |

Performance-neutral. The ~0.9% gap is not distinguishable from clock/thermal
drift with A-then-B ordering and five samples, and is not worth chasing.

Also re-verified on `b10472`: both markers present, tensor+MTP clean across both
CUDA enumeration orders (6/6 long requests, zero hangs), idle CPU 0.01 cores, and
the worker protocol tests pass against the `b10472` header.

> Earlier throughput comparisons in this session let the model choose its own
> output length, and measured t/s correlated with that length (525 tok -> ~87 t/s,
> 580 tok -> ~95 t/s). The reason was never established -- `n_gen_tps()` divides by
> `t_gen_ms()`, the generation-phase timer, so "longer runs amortise prompt
> processing" is *not* the mechanism. Fixing `n_predict` with `ignore_eos` removes
> the variable. Note also that temperature 0 does not guarantee identical
> execution here: prompt-cache reuse and speculative decoding both vary batch
> composition, which perturbs logits numerically. Hence `cache_prompt=false`.

### Rebase to b10705 (2026-08-30)

Both patches were regenerated against `b10705` and apply to a pristine checkout
with **zero hunk offsets**. Built with MSVC / CUDA 13.3, arches 86/89/120/121, in
an isolated worktree (`E:\_llama10705`); all three log markers are present in the
resulting binaries (`armed reusable-prefix checkpoint` and `created
reusable-prefix checkpoint` in `llama-server-impl.dll`, `AllReduce launch worker`
in `ggml-cuda.dll`).

The KV patch was then **A/B tested against stock `b10705`**, and the tensor patch
**soaked under the tensor+MTP configuration that deadlocks on stock** — both below.

Nothing is staged or published. *Runtime lane assembly* below still refers to
`b10472` packages.

#### KV patch A/B on b10705

Model: `Qwopus3.5-9B-Coder-MTP-Q8_0` — arch `qwen35`, **`n_swa = 0`** confirmed in
the load log, so the patch's non-SWA gate is live. Note this model loads a
recurrent component (`llama_memory_recurrent: RS buffer size = 201.00 MiB`), i.e.
it is a hybrid — which is one of the two cases upstream's own reset message blames
for lost cache data. Single GPU (`CUDA_VISIBLE_DEVICES=0`), `-c 16384`,
`-ctxcp 32`, `-lv 4`. The **only** difference between the two runs is
`llama-server-impl.dll`: `ggml-cuda.dll` was left in place, so the tensor patch is
present in both arms and the KV patch is the sole variable.

Workload: five rounds of the same ~2.5k-token prompt with a small varying region,
`temperature 0`, `cache_prompt` on. Metric is
`usage.prompt_tokens_details.cached_tokens` (server-side `n_prompt_cached`).

**Divergence buried mid-message** (varying text inside a long system block, so the
reusable boundary sits below every checkpoint):

| round | stock cached | patched cached | stock prompt_ms | patched prompt_ms |
|-------|--------------|----------------|-----------------|-------------------|
| 1 | 0 | 0 | 530.6 | 498.1 |
| 2 | 0 | 0 | 528.9 | 509.4 |
| 3 | 0 | **1081** | 529.6 | **308.0** |
| 4 | 0 | **1081** | 524.5 | **306.0** |
| 5 | 0 | **1081** | 533.1 | **306.9** |

Stock reprocesses all 2,480 prompt tokens on **every** round — 0% reuse, forever.
That is the "why is this taking forever" pathology this patch exists for. The
patched build resets once (round 2), arms a checkpoint at the reusable boundary,
and restores it from round 3 on: 43.6% of the prompt reused, prompt processing
**530 ms → 306 ms (-42%)**.

The event counts confirm the mechanism rather than inferring it from timing:

| log event | stock | patched |
|-----------|-------|---------|
| `forcing full prompt re-processing` | 4 | 1 |
| `restored context checkpoint`       | 0 | 3 |
| `armed reusable-prefix checkpoint`  | 0 | 1 |
| `created reusable-prefix checkpoint`| 0 | 1 |

Both `reusable-prefix` strings fired at `n_tokens = 1081`, which is exactly the
`pos_min_thold` the stock run was rejecting every checkpoint against
(`checking checkpoint with [1962, 1962] against 1081` … all rejected).

#### Tensor patch soak on b10705

Ran `cuda-soak.ps1` (from the 2026-08-17 batch, repointed at the b10705 build
tree — server args, run count, request shape and 90 s hang timeout unchanged) on
the patched build. Model `Qwen3.8-27B-Fable-Distill-Q4_K_M`, both GPUs,
`--split-mode tensor --tensor-split 0.67,0.33`, `--spec-type draft-mtp`.

**Three runs, 40 requests each, 120 total: zero hangs.** `initialized AllReduce
pipeline: 2 GPUs` appears twice per run (target + draft pipelines), so the patched
path genuinely executed rather than merely being linked in.

Throughput, with `b10472` built from the same tree and flags as a control:

| run order | base | median t/s | mean |
|-----------|------|-----------|------|
| 1st | `b10705` | 68.56 | 68.50 |
| 2nd | `b10472` | 71.13 | 71.40 |
| 3rd | `b10705` | **71.00** | 71.05 |

**The two bases are indistinguishable** — 71.00 vs 71.13, a 0.18% difference.
Draft acceptance was identical to four decimals in all three runs (mean 0.5722,
min 0.5172, max 0.6800), which is expected at temperature 0 with fixed prompts and
means the speculative path did bit-identical work in every arm. So the rebase costs
nothing measurable.

#### Throughput on the production workload

The soak above uses 26-token prompts, which is not the shape the `b10472` rebase
was measured on. `rebase-bench.ps1` was re-run for that: the 13.7k-token
`xover-payload` prompt, `n_predict=512`, `ignore_eos`, `cache_prompt=false`,
temperature 0, five runs per arm, tensor + MTP. Adapted only to run each build
**in place** (the original staged DLLs into the live installed runtime at
`~\.codedweller\deps\llama-runtime\llama\cuda13`, which a benchmark should not
overwrite) and to run three arms instead of two.

| arm | median t/s | runs |
|-----|-----------|------|
| `b10705` (first) | 88.23 | 88.2 89.3 87.5 86.6 89.0 |
| `b10472` | 89.36 | 89.1 89.5 89.6 89.4 86.8 |
| `b10705` (last) | 89.11 | 88.7 89.4 89.0 89.3 89.1 |

All fifteen runs fall between 86.6 and 89.6, draft acceptance is **0.9141** in
every arm — the same value recorded on 2026-08-17 — and the two bases differ by
about 1%, inside the spread. **The rebase is performance-neutral on the production
workload**, consistent with the 88.11 / 88.87 figures in the table above.

> **A whole benchmark pass can be quietly wrong.** The first attempt at this
> produced 72.06 / 69.01 / 74.66 — every arm ~16% low, with wild per-run scatter
> (47.0, 54.6, 46.0, 57.3) in the first two arms. The third arm looked *clean*:
> 74.3 / 75.7 / 74.7 / 74.9 / 74.5, a tight spread with no outliers, and it was
> taken as the settled value. It was not — the identical binary measured 89.11 on
> the next pass. **Low variance is not evidence of a correct measurement**; a run
> can be tightly clustered around the wrong number. Machine state on this box
> (desktop apps holding the GPU — Wallpaper Engine, browsers, several Electron
> apps) moves absolute throughput by 15%+ while leaving acceptance and per-run
> spread untouched. Repeat the whole pass, not just an arm, and treat any absolute
> number that disagrees with a prior session as suspect until it reproduces.

> **Method note — discard the first soak of a session on this machine.** Run 1
> came in 3.5% low and was initially mistaken for an upstream regression; the
> re-run at position 3 matched the control. Within-run drift is also visible
> (first half 71.94 → second half 70.87). A single A-then-B comparison at this
> scale cannot separate a ~3% effect from cold start — interleave, or repeat the
> first arm last.
>
> This also retires an earlier suspicion that the *assembled lane* is faster than
> a full local build (73.15 on 2026-08-17 vs ~71 today). That comparison crosses
> days, and a 2.9% gap is inside the cold/warm swing just measured. Not
> established either way.

Still not covered, and not claimed: only the **native** CUDA enumeration order was
run (the 2026-08-17 `accept-matrix.ps1` also covered the swapped order, which
matters because the original failure depended on which physical GPU went first),
no idle-CPU measurement was taken, and there is **no stock arm** — nothing here
shows unpatched `b10705` *would* hang, only that the patched build does not.

#### Where the patch does nothing — measured, not assumed

Two earlier workload shapes produced **byte-identical** results on stock and
patched (2168 cached / 357 processed on rounds 2-5, same 12 checkpoints, same
zero resets). Both put the rewritten region at a **message boundary**, and
upstream already creates a checkpoint at every user-message start (#24176) — so a
checkpoint sat at exactly the divergence, was accepted, and no reset ever
happened.

So the patch's value is real but *shaped*: it pays off when the rewritten region
falls below every existing checkpoint (long stable preamble, edit in the middle),
and it is inert when the rewrite lands on a message boundary.

#### Change 1 (the guard relaxation) is dead code

Of *The two changes* above, **only the second one — the reusable-prefix arming —
produces any measured effect.** The one-line guard relaxation
(`cur.pos_max > pos_next` → `... && n_swa > 0`) never changed an accept/reject
decision in any run. It cannot: the guard can only decide something when a
checkpoint *straddles* the threshold (`pos_min < thold <= pos_max`), and no
reachable model class produces that.

Measured across the three classes, on b10705:

| model class | example | checkpoint search entered? | ranged checkpoints? | guard can bite? |
|---|---|---|---|---|
| pure attention | `qwen3moe` (Qwen3-Coder-REAP-25B) | **never** | n/a | no |
| hybrid recurrent | `qwen35` (Qwopus3.5-9B, ornith-1.0-9b) | yes | **0 of 10** — all points | no |
| SWA | `gemma4` | yes | yes | **excluded by the patch itself** |

Each "no" is structural, not incidental:

- **Pure attention.** `llama_kv_cache` keeps the whole prefix, so
  `llama_memory_seq_pos_min` is 0 and the entry condition `pos_min >= pos_min_thold`
  is false. The checkpoint machinery is never entered at all — measured: 0 searches,
  0 checkpoints created, 0 restores, 0 resets, while ordinary prefix reuse still
  delivered 43.6% from round 2. Checkpoints are irrelevant to this class, and so is
  this patch.
- **Hybrid recurrent.** `llama_memory_recurrent` tracks a single position, so every
  checkpoint records `pos_min == pos_max`. With `n_swa = 0` the threshold reduces to
  `pos_min_thold == pos_next`; stock rejects iff `P > pos_next` while acceptance
  needs `P < pos_next`, so anything the guard rejects already fails acceptance.
  Redundant by construction.
- **SWA.** `n_swa > 0` preserves stock behaviour exactly — that is the patch's own
  gate. It cannot differ there by definition.

This is worth knowing before submitting upstream: a reviewer will ask what the
guard change buys, and the honest answer is *nothing measurable on any model class
tested*. The patch could be reduced to the arming mechanism alone without changing
any observed behaviour. Retaining the guard change is defensible only as a
correctness argument about a case not reachable here — not as an optimisation.

> Not proved for every possible model, only for the three classes above. A hybrid
> whose memory reported a genuine `[min, max]` range would revive the guard; both
> hybrids measured reported points, and the recurrent memory's single-position
> tracking is the reason, so that is a structural expectation rather than a
> two-sample coincidence.

**Both defects are confirmed still unfixed upstream at `b10705`**, checked in the
source rather than assumed:

- `server-context.cpp:3331` still rejects reusable checkpoints under a bare
  `if (cur.pos_max > pos_next)`, with no SWA qualification.
- The `[TAG_CHECKPOINTS_FIX_POS_MIN]` TODO that motivates the fix is still present
  verbatim at `server-context.cpp:2332`, original typo included.
- `allreduce.cu:905` still does a sequential `ggml_cuda_set_device(p->devices[i])`
  inside the chunked launch loop — the exact shape that deadlocks.

**What a build on this base must re-verify.** None of it is patch risk; both items
are packaging/substitution risk. *Both were re-checked on `b10868` and both hold —
see* Rebase to b10868:

1. **OpenMP provenance changed.** #26678 switched the Windows CI from Microsoft's
   non-redist *debug* libomp to LLVM's release OpenMP, license included. That is
   exactly the seam described under *Runtime lane assembly* (our monolithic
   `ggml-cpu.dll` needs `vcomp140.dll`; upstream's dispatched variants use
   `libomp140.x86_64.dll`). Re-check the bundle file list — and note this is a
   fresh third-party attribution item for `THIRD_PARTY_NOTICES.md`.
2. **Version bumped `0.1.1` → `0.3.0`**, and `LLAMA_BUILD_UI` now defaults to
   `OFF` upstream. The "generic layer is byte-identical across every lane" claim
   below was hash-verified on `b10472` packages specifically; it must be re-hashed
   on whatever release is pinned, because that identity is the whole basis for
   substituting one patched `llama-server-impl.dll` into all five lanes.

**Checked and cleared — do not re-derive these:**

- `server: add ctx-per-slot (--kv-unified-per-slot)` (#24124) reads like it lands
  in KV territory. It does not. It adds an opt-in `--kv-unified-per-slot N` cap
  (`common/arg.cpp`: *"default: unset, behavior unchanged"*) and refactors
  `get_slot_n_ctx()` — which returned `slots.back().n_ctx` — into a computed
  `n_ctx_slot()`. With the flag unset that is
  `min(llama_n_ctx_seq(ctx_tgt), llama_model_n_ctx_train(model_tgt))`, which is
  precisely what the old inline cap computed. No KV allocation, layout, or
  checkpoint behaviour changes, and this patch never reads `slot.n_ctx` — its only
  `n_ctx`-shaped reference is `params_base.n_ctx_checkpoints`, an unrelated
  parameter the commit does not touch.
- `--kv-unified`, which `sidecar.rs` passes, still exists in `common/arg.cpp` at
  `b10705` (`-kvu` / `--kv-unified`). No CLI break.
- `--tensor-read-lazy` was renamed to `--lazy-mode` / `-lzm` (#27969). Code
  Dweller does not pass it.

### Rebase to b10868 (2026-09-09)

Both patches were regenerated against `b10868` and apply to a pristine checkout.
The KV patch's hunks shift +27 lines; the tensor patch applies at zero offset.
Diffing old against regenerated with `index` and `@@` lines stripped shows **zero
content change in either patch** — the tensor patch file is byte-identical, the KV
patch file differs in exactly eight lines, all of them headers.

Built with MSVC / CUDA 13.3, arches 86/89/120/121, in a worktree
(`E:\_llama10868`), both configurations: `build-dl` (the lane-assembly artifacts,
`GGML_BACKEND_DL=ON`) and `build` (what the soak and A/B run). 17.5 minutes each.
`llama.cpp 0.4.0-dev`, `ggml 0.23.0`. All three log markers present in both.

**Published 2026-09-09** — all five lanes, 164 objects, see *Published runtime
lanes*. This is the first base since `b10472` to reach R2.

#### The one commit that lands inside the mechanism

Two commits touched `server-context.cpp` in this range, and `5d806aa25` (#28302)
is the first upstream change since this patch was written that modifies the same
machinery. It rewrites eviction in `create_checkpoint()`: the min-step spacing
rule now applies only once the checkpoint list is full, and a checkpoint at the
same `n_tokens` is superseded rather than duplicated. Its stated motivation
overlaps this patch's — *"hybrid/recurrent models re-prefill from the previous
checkpoint instead"*.

That is close enough to this patch's territory to be worth taking seriously, and
`checkpoint_min_step` defaults to **8192**, so on any prompt shorter than that the
stock arm previously kept only the oldest checkpoint and now keeps them all. The
b10705 A/B numbers therefore could not be carried forward. They were re-measured.

**#28302 does not subsume this patch.** Stock `b10868` still reprocesses the whole
prompt on every round — 0% reuse, unchanged from stock `b10705`.

The interaction that *does* exist is in this patch's favour: with eviction gated
on a full list, an armed reusable-prefix checkpoint on a short prompt can no
longer be erased by the spacing rule on a later request.

`allreduce.cu` had **no** commits in the range, so the tensor patch carried no
rebase risk at all.

#### KV patch A/B on b10868

Model: `Qwen3.8-27B-Fable-Distill-Q4_K_M` — arch `qwen35`, **`n_swa = 0`** and
`llama_memory_recurrent` both confirmed in the load log, so the non-SWA gate is
live and the hybrid/recurrent class is the one under test. `-c 16384`, `-ctxcp 32`,
`-lv 4`. The **only** difference between the arms is `llama-server-impl.dll`;
`ggml-cuda.dll` is left in place, so the tensor patch is present in both and the
KV patch is the sole variable.

> The b10705 A/B used `Qwopus3.5-9B-Coder-MTP-Q8_0`, which was deleted from disk
> along with the rest of `E:\AI\models\local` on 2026-09-08. The replacement is
> the same architecture, which is the property the patch gates on, but it is a 27B
> at Q4 across both GPUs rather than a 9B at Q8 on one — so the **absolute
> milliseconds are not comparable across the two rebases**. The event counts and
> the reuse fractions are.

Workload: five rounds of the same ~2.1k-token prompt, `temperature 0`,
`cache_prompt` on, with the varying region buried mid-message so the reusable
boundary sits below every checkpoint. Metric is
`usage.prompt_tokens_details.cached_tokens`.

| round | stock cached | patched cached | stock prompt_ms | patched prompt_ms |
|-------|--------------|----------------|-----------------|-------------------|
| 1 | 0 | 0 | 1341.3 | 1294.3 |
| 2 | 0 | 0 | 1291.8 | 1468.0 |
| 3 | 0 | **1069** | 1282.8 | **885.8** |
| 4 | 0 | **1069** | 1277.0 | **891.9** |
| 5 | 0 | **1069** | 1315.1 | **904.0** |

Stock reprocesses all 2,129 prompt tokens on **every** round. The patched build
resets once, arms a checkpoint at the reusable boundary, and restores it from
round 3 on: 50.2% of the prompt reused, prompt processing **~1290 ms → ~894 ms
(-31%)**.

| log event | stock | patched |
|-----------|-------|---------|
| `forcing full prompt re-processing` | 4 | 1 |
| `restored context checkpoint`       | 0 | 3 |
| `armed reusable-prefix checkpoint`  | 0 | 1 |
| `created reusable-prefix checkpoint`| 0 | 1 |

Note round 2: the patched arm is **slower than stock** (1468 vs 1292 ms). That is
the patch paying for the reset it uses to arm the checkpoint, and it is the
"reactive, not preventive" behaviour described above showing up as a cost, not a
contradiction. A workload that never repeats a divergence offset would pay that
and collect nothing.

The A/B is now a script (`kv-ab.ps1` in the build tree) rather than a sequence of
hand-run commands. The b10705 A/B was run by hand and nothing was kept, which is
why reproducing it here started by reconstructing it from this file's prose.

#### Tensor patch soak on b10868

`cuda-soak-b10868.ps1`, unchanged from the b10705 script except for paths. Model
`Qwen3.8-27B-Fable-Distill-Q4_K_M`, both GPUs, `--split-mode tensor --tensor-split
0.67,0.33`, `--spec-type draft-mtp`, 90 s hang timeout.

**Three runs, 40 requests each, 120 total: zero hangs.** `initialized AllReduce
pipeline: 2 GPUs` appears twice per run (target + draft), so the patched path
executed rather than merely being linked in.

`tests/run-ar-worker-test.ps1` was run against this tree as the patch's own
instructions require: **all 12 assertions pass, 0 failures**, including the 300
park/unpark cycles, the 200 submissions aimed at the park transition, and the
2^32 sequence-wrap case.

Throughput, `b10705` built from the same tree and flags as the control, arms
ordered so the first is repeated last:

| run order | base | median t/s | mean | min | max | draft acceptance |
|-----------|------|-----------|------|-----|-----|------------------|
| 1st | `b10868` | 71.67 | 72.30 | 68.43 | 79.99 | 0.5684 |
| 2nd | `b10705` | 70.31 | 70.72 | 66.34 | 77.95 | **0.5722** |
| 3rd | `b10868` | **71.24** | 71.53 | 67.81 | 78.14 | 0.5684 |

Another **120 requests, zero hangs** — 240 across both soak sessions on this base.
The two `b10868` arms land 0.6% apart, and `b10868` is ~1.4% *ahead* of `b10705`,
which is inside this box's own swing and not a claim of improvement. **The rebase
costs nothing measurable.**

The control arm reproduces the b10705 session's draft acceptance **exactly** —
mean 0.5722, min 0.5172, max 0.6800, the same three numbers recorded on
2026-08-30. That is the check this file asks for after a whole benchmark pass came
out 16% low and tightly clustered: an absolute number that disagrees with a prior
session is suspect until it reproduces, and this one reproduced.

**Acceptance is *not* identical across bases, though.** `b10868` gives
0.5684 / 0.5172 / 0.6733 against the control's 0.5722 / 0.5172 / 0.6800 — same
floor, lower ceiling, mean down 0.67%. Both `b10868` arms agree to four decimals
with each other, so this is a real behavioural difference between the bases rather
than run-to-run noise: the speculative path did **not** do bit-identical work, as
it did across the `b10472` → `b10705` rebase. Several commits in the range could
account for it (#27621 extends MoE fusion to speculative decode, #28390 changes
the single-device drafter, #27310 fuses the DFlash encoder into KV injection);
which one was not chased, because throughput is equal-or-better and nothing here
touches the AllReduce path. Recorded so the next rebase does not read a shifted
acceptance figure as a broken measurement.

> **The soak scripts never recorded throughput.** `cuda-soak-*.ps1`,
> `cuda-soak-b10472bt.ps1` and `soak-assembled.ps1` all pipe the response to
> `Out-Null` and report only ok/failed — the t/s tables on this page were
> reconstructed from server logs afterwards, which is why the first soak run of
> this rebase produced three clean 40/40s and no speeds at all.
> `cuda-soak-tput.ps1` keeps the hang check identical and additionally records
> each request's `predicted_per_second` plus the acceptance figures, so one run
> answers both questions. Use it.

#### Both b10705 re-verify items are closed

The b10705 notes listed two packaging/substitution risks a build on that base had
to re-check. Both were re-checked here, on `b10868` packages:

1. **Generic layer is still byte-identical across all five Windows lanes.**
   Re-hashed `llama-server-impl.dll`, `llama-common.dll`, `llama.dll`,
   `ggml-base.dll`, `ggml.dll`, `mtmd.dll` and `llama-server.exe` across
   cpu/vulkan/cuda/sycl/rocm: one hash each. That claim had been carried on
   `b10472` evidence through two rebases, and the range moved the version
   `0.3.0` → `0.4.0` (#28386) and embedded UI assets through CMake (#28445),
   either of which could have perturbed a binary. It holds. Script:
   `generic-layer-check.ps1`.
2. **Bundle file lists are unchanged from b10705** — zero files added or removed
   in any of the five lanes, ROCm included, even though its runtime moved
   **7.14 → 10.0** (#27803). So `pack-llama-runtime.mjs`'s allowlist needs no
   change this time. The release *asset name* did change; `fetch-lanes-b10868.ps1`
   carries `rocm-10.0` or it 404s.

Also re-checked, since a rename here breaks the sidecar silently: **all 38 CLI
flags `sidecar.rs` passes still exist** in `common/arg.cpp` at `b10868`.

And two CUDA commits that read as relevant and are not: #28198 (concurrent streams
per split for multi-GPU) only activates under `GGML_CUDA_GRAPH_OPT=1`, which Code
Dweller does not set; #28177 deletes `GGML_CUDA_PEER_MAX_BATCH_SIZE`, an unused
CMake option.

#### Lanes assembled and the CUDA lane verified running

`assemble-lanes-b10868.ps1` produced all five lanes — same file list and counts as
the b10705 assembly, KV marker present in all five, AR marker in cuda only:

| lane | files | size | artifact identity |
|------|-------|------|-------------------|
| cpu    | 25 | 34 MB   | `cpu-d7e4fbc1f892`    |
| vulkan | 26 | 89 MB   | `vulkan-12f0e1f58ed6` |
| sycl   | 46 | 344 MB  | `sycl-3e2914883fb0`   |
| cuda   | 29 | 680 MB  | `cuda-d4eb88bcd19d`   |
| rocm   | 29 | 1061 MB | `rocm-1136a04052df`   |

> **These identities are not the ones this table listed when first written**
> (`cpu-a7caf45af822` and friends), and the difference was a bug, not a rebuild.
> `Get-LaneIdentity` in `assemble-lanes` and `artifactIdentity()` in
> `pack-llama-runtime.mjs` both claim to be "sha256 over sorted relpath + file
> hash" and were **two different functions**: the PowerShell side sorted
> case-insensitively and terminated each row with CRLF (`AppendLine`), the Node
> side sorts ordinally and terminates with LF. Same bytes, different digest — the
> build-side manifest and the published version disagreed for every lane ever
> assembled.
>
> Found by brute-forcing the eight sort/terminator/case combinations against the
> recorded value rather than by guessing at line endings, which was the first and
> wrong hypothesis. The packer's is the identity that reaches R2 and
> `.dep-installed.json`, so the PowerShell side moved to match it: ordinal sort,
> forward-slash paths, LF terminators. The two now agree, which is checkable in
> one line — the assembler's reported identity and the packer's `version` must be
> the same string.

The assembled CUDA lane was then started and driven: 4/4 requests at 70.6-79.2
t/s, `initialized AllReduce pipeline: 2 GPUs` twice, and **no**
`LLAMA_SPLIT_MODE_TENSOR needs >= 1 devices`. That last absence is the point of
the check — a backend DLL missing the DL registration entry loads fine, registers
zero devices, and silently runs on CPU. Confirmed by export table on this build:

| binary | exports | `ggml_backend_init` |
|--------|---------|---------------------|
| `build-dl/bin/ggml-cuda.dll` | 11 | yes |
| `build/bin/ggml-cuda.dll`    | 10 | **no** |
| upstream `lanes-b10868/cuda/ggml-cuda.dll` | 11 | yes |

So `build`, not just `build-dl`, still exists in the tree and is still the wrong
directory to assemble from. The assembly script points at `build-dl` for this
reason.

#### Method notes

- **Reverting one file is how the control arm is built.** `impl-stock.dll` comes
  from reverting `server-context.cpp` alone and rebuilding the
  `llama-server-impl` target — the tensor patch stays applied, so it cannot become
  a second variable. `build-stock-impl.ps1` re-applies the patch and rebuilds
  afterwards, and asserts the marker on all three DLLs at the end, so the tree is
  never left quietly stock and no arm is identified by trusting the sequence of
  steps.
- **The build is not reproducible bit-for-bit.** Rebuilding identical source
  produced `llama-server-impl.dll` hashes `ab93f11e…` and `6ff87bd4…`. Both carry
  the marker; the difference is embedded build state. So an arm must be pinned to
  a *saved* DLL, not to whatever is currently in `build/bin`, and a hash mismatch
  between two builds of the same commit is not by itself evidence of a source
  difference.

### Runtime lane assembly (2026-08-17)

Code Dweller does **not** need to build every backend. Upstream ships one generic
server/core layer plus a per-lane backend DLL, and the generic layer is
**byte-identical across every lane** -- verified by hash on the `b10472` Windows
packages (**not** re-verified on `b10705`; see the rebase note above):

| file | cpu | vulkan | rocm | sycl | cuda |
|------|-----|--------|------|------|------|
| `llama-server-impl.dll`, `llama-common.dll`, `llama.dll`, `ggml-base.dll`, `ggml.dll`, `mtmd.dll`, `llama-server.exe` | identical across all five |

So one patched `llama-server-impl.dll` substitutes into every lane, and only the
CUDA lane additionally needs our patched `ggml-cuda.dll`:

```
every lane : upstream b10472 bundle + patched llama-server-impl.dll   (KV patch)
cuda lane  : ...additionally         patched ggml-cuda.dll            (Tensor fix)
```

**CUDA dependency coverage.** The upstream CUDA + cudart packages fully cover what
Code Dweller ships. Only two current files are absent upstream, both artifacts of
our build config rather than requirements: our monolithic `ggml-cpu.dll` (upstream
ships 14 dispatched variants instead) and `vcomp140.dll` (MSVC OpenMP, needed only
by our `ggml-cpu.dll`; upstream's variants use `libomp140.x86_64.dll`, which
upstream ships). Verified by import table: our `ggml-cuda.dll` needs only
`ggml-base.dll` + `cublas64_13.dll` + CRT.

**Backends must be built with `GGML_BACKEND_DL=ON`.** Upstream loads backends
dynamically; a backend DLL without the DL registration entry point is silently
ignored. Our first assembled CUDA lane failed with
`LLAMA_SPLIT_MODE_TENSOR needs >= 1 devices` -- upstream's `ggml-cuda.dll` exports
11 symbols including the DL entry, ours exported 10 with none, so it registered
zero devices. `build-cd.ps1` must therefore match upstream's flags for any binary
that has to load inside an upstream bundle.

**Compiler seam.** Upstream builds with Clang 20.1.8; Code Dweller builds with
MSVC 19.43. Substitution works because Clang-on-Windows targets the MSVC C++ ABI
and STL, and it is confirmed by running (Vulkan and CPU lanes generate correctly
with our DLL substituted). Worth re-checking whenever either toolchain moves.

### Published runtime lanes

Each backend is packaged and published separately, so a user downloads only the
runtime their hardware resolves to. A combined bundle would be ~2 GB.

Read back from the live manifests after publishing on 2026-09-09, not copied from
what was intended to land.

| lane | artifact identity | upstream | files | manifest |
|------|-------------------|----------|-------|----------|
| cpu    | `cpu-d7e4fbc1f892`    | `b10868` | 25 | `dl.agenticcaveman.com/llama/cpu/manifest.json` |
| vulkan | `vulkan-12f0e1f58ed6` | `b10868` | 26 | `dl.agenticcaveman.com/llama/vulkan/manifest.json` |
| sycl   | `sycl-3e2914883fb0`   | `b10868` | 46 | `dl.agenticcaveman.com/llama/sycl/manifest.json` |
| cuda   | `cuda-d4eb88bcd19d`   | `b10868` | 29 | `dl.agenticcaveman.com/llama/cuda/manifest.json` |
| rocm   | `rocm-1136a04052df`   | `b10868` | 29 | `dl.agenticcaveman.com/llama/rocm/manifest.json` |

164 objects, zero failures. Verified beyond "the upload returned 0": the CUDA
lane's `llama-server-impl.dll` and `ggml-cuda.dll` were **fetched back from the
CDN** and are byte-identical to the local `build-dl` outputs, with both patch
markers present in the downloaded files.

> **There is no longer a flat `llama/manifest.json`.** It was deleted on
> 2026-09-09 rather than refreshed, because refreshing it would have restored a
> path that cannot work: its `dest` entries are the pre-lane `llama/cuda13/...`
> layout, while `runtime_binaries_dirs` probes the installed component with the
> per-lane `llama/<lane>/...` layout. Anything installed through it lands where
> nothing looks, the install reports success, and the sidecar silently falls
> through to the bundled binaries. `deps_install.rs` no longer has a fallback to
> reach for; a machine that resolves no lane now fails with a message saying so.
> The old objects stay under `llama/impl-7355456230b7/` and the manifest that
> pointed at them is kept at `E:\_llama10868\flat-manifest-impl-7355456230b7.backup.json`.

> **Before this publish, this table was wrong in every row.** It listed the
> identities published on 2026-08-17 (`cpu-c6828ea9c7c6`, `vulkan-f772bf2ff554`,
> `sycl-dcf1a2b1ebd1`, `cuda-08f3e4c26773`, `rocm-ad9cce568e52`, file counts
> 24/25/45/28/25), but all five lanes had been re-published afterwards — still from
> `b10472`, with file counts 25/26/46/29/29, i.e. a re-substitution that picked up
> the corrected exclude logic. The two local data roots disagreeing is how it was
> noticed: the Tauri root held `cuda-08f3e4c26773` from 2026-08-20, the Electron
> root `cuda-99742acec4c6` from 2026-09-01.
>
> `b10705` was never published; its CUDA assembly identity was `f5e03066b971` (old
> scheme) and appears nowhere on R2.

Object keys are `llama/<lane>/<artifact-identity>/<file>`, so lanes are published
and rolled back independently. Files over 280 MB are split into parts the
installer reassembles and verifies.

**Resolution path.** `deps_install.rs` asks `runtime_lanes::resolved_lane_label()`
for the lane this machine settled on *after probe and fallback* -- not the
preferred lane -- and fetches that lane's manifest. Installing the preferred lane
would download a 679 MB CUDA runtime onto a machine that had already fallen back
to Vulkan.

```
NVIDIA  -> CUDA -> Vulkan -> CPU
AMD     -> ROCm -> Vulkan -> CPU
Intel   -> SYCL -> Vulkan -> CPU
other   ->         Vulkan -> CPU
```

`RuntimeLane::artifact_name()` maps lane to artifact and is **not** `as_str()`:
the three CUDA tiers share one package, and the CPU lane's label is `cpu-only`
while its artifact is `cpu`. A unit test asserts this contract -- it was written
against `as_str()` first, which is how the mismatch was found before publishing
(the installer would have requested `llama/cuda-blackwell/manifest.json` and 404'd
on every NVIDIA machine).

Lane resolution is covered by `cargo test --lib lane_resolution`: five tests
exercising the *failure* paths, not just the happy ones -- preferred backend
missing, all GPU backends dead, every CUDA tier unavailable -- asserting both the
chosen lane and the recorded rejection trail.

### Not yet done

- CUDA-error propagation from the worker. `CUDA_CHECK` aborts the process rather
  than throwing, so the `catch` covers C++ exceptions only. This is upstream's
  fatal-error design, not something this patch changes; what matters here is that
  the worker cannot strand a caller, which the protocol tests cover.
- ~~**Packaging provenance is loose.**~~ **Fixed.**
  `scripts/pack-llama-runtime.mjs` used to walk
  `src-tauri/binaries/llama/cuda13/` and publish *whatever was in it*, so a stale
  file could ride into R2 indefinitely. It now carries a `REQUIRED` list and an
  `ALLOWED_PATTERNS` allowlist and refuses anything unlisted rather than shipping
  it, and it packs from an assembled lane passed as `--src`. The staging tree it
  used to walk no longer exists — it was deleted in `b6181015`. The allowlist has
  since earned its keep twice: it caught upstream's OpenMP swap at `b10705`
  (#26678, `libomp140.x86_64.dll` → `libomp.dll` plus its licence) and ROCm's new
  `rocm_kpack.dll`, both of which were checked before being added rather than
  waved through.

  > An earlier draft of this file claimed the shipped runtime "was built with
  > different CMake flags" because it contains `ggml-cpu-x64.dll`, which neither
  > `build-cd.ps1` nor a pristine build emits. That was wrong. The file is
  > **byte-identical** to `ggml-cpu.dll` (same MD5) — it is a duplicate, kept
  > because `sidecar_backend_path()` (`sidecar.rs:2627`) probes for that exact
  > name to set `GGML_BACKEND_PATH` on the bundled-sidecar path. No unusual build
  > configuration is involved. Swapping in the full pristine DLL set also
  > measured identical (90.16/91.02 vs 89.85/90.99 control), so there was never a
  > performance question either.
- ~~Not staged to R2.~~ First published 2026-08-17 as five per-lane artifacts,
  re-published from `b10472` at some point before 2026-09-01, and **published
  from `b10868` on 2026-09-09** — which is what is live now (see above). The
  caveat this bullet used to carry, that existing installs still read the flat
  `llama/manifest.json` so publishing was purely additive, no longer applies: that
  manifest is gone and the per-lane path is the only one.
- One unexplained event: during assembled-CUDA testing a single request hung
  after checkpoint creation. Unreproduced across 46 subsequent attempts (6/6
  acceptance + 40/40 soak) including the exact failing shape. Recorded as
  unexplained rather than resolved.
- Not submitted upstream.

### Checking a binary carries the patch

```
strings ggml-cuda.dll | grep "AllReduce launch worker"
```

> `strings` is not installed on this machine. `grep -ac "AllReduce launch worker"
> ggml-cuda.dll` does the same job on the raw binary and needs no extra tooling.

Only this patch emits that string. Note it lives in `ggml-cuda.dll`, not
`llama-server-impl.dll` where the KV-cache patch's marker is.

## Applying

```
git clone https://github.com/ggml-org/llama.cpp
cd llama.cpp && git checkout b10868
git apply /path/to/src-tauri/patches/llama-kv-cache-reuse.patch
git apply /path/to/src-tauri/patches/llama-tensor-concurrent-ar.patch
# build with GGML_BACKEND_DL=ON (see Runtime lane assembly), then assemble the
# lanes from upstream's bundles and pack each one for R2
```

> IMPORTANT: downloading **stock** upstream llama.cpp (any version) does **not**
> include this patch and will regress the fix. The opt-in install flow must fetch
> Code Dweller's own patched build from `dl.agenticcaveman.com`, never a
> `ggml-org/llama.cpp` release.

## Verification status

> **Historical — this section describes the `9d57ce4` build, which no longer ships
> anywhere.** It was reached through the flat `llama/manifest.json`, which was
> deleted on 2026-09-09; the only published runtime is now `b10868`, on all five
> lanes (see *Published runtime lanes* and *Rebase to b10868*). The measurements
> below are kept because they are the evidence for that build, not because they
> describe the current one.

Compiled and staged. Rebased onto `9d57ce4` and built against it on 2026-08-14
with MSVC (CUDA 13.3, arches 86/89/120/121), then staged into
`src-tauri/binaries/` and `binaries/llama/cuda13/` as `impl-7355456230b7`.

Verified on that build, not assumed:

- both patch log strings are present in `llama-server-impl.dll` (see below)
- the server starts on GPU, loads a model, and completes a request
- prompt-prefix reuse still works across a tail rewrite — a second turn over the
  same 1.2k-token prompt restored 698 cached tokens, which is the agentic
  rewrite-the-tail case this patch exists for

**Live on R2 as of 2026-08-15**, and this is what a fresh install now fetches:
`dl.agenticcaveman.com/llama/manifest.json` reads `impl-7355456230b7`, and all 18
published objects were verified present with sizes matching the staged files.
Also copied by hand into both local data roots the same day (marker
`9d57ce4-msvc` — the same build; the `impl-<sha>` form is what the installer
stamps when it fetches from R2).

Previous shipping build was `impl-9833c2506785` (base `e031d95`, live on R2
2026-08-11 → 2026-08-15). Its objects remain under their own versioned keys, so
rolling back means republishing the older `manifest.json`, not re-uploading
binaries.

### Checking a binary carries the patch

The patch adds one log line that nothing else emits, so the answer is greppable
rather than a matter of trust:

```
strings llama-server-impl.dll | grep "armed reusable-prefix checkpoint"
```

A build without the patch has no such string. Worth using before staging
anything — a stock upstream build is otherwise indistinguishable from a patched
one by size, date or `--version`, and it silently regresses the fix.

> This section previously read "It has **not** been compiled — that needs the full
> tree and the CUDA toolchain, and is the next step before staging any binaries."
> That was true when written and stayed on the page for six days after it stopped
> being true, which cost a real investigation into whether the shipped runtime had
> lost the patch. The grep above is here so the next such question is answered in
> one command instead of by reading this file.

## Experimental v0.6.0 optional expert features (2026-10-05)

`llama-moe-cache-and-async-cpu.patch` ports only expert caching and asynchronous CPU scheduling from thecodacus/perf (`27c54b4`) onto llama.cpp v0.6.0 (`d81235049`). Apply it to the runtime source alongside the existing checkpoint and CUDA AllReduce patches. It does not include TurboQuant or the fork's unrelated optimizations.

Defaults preserve ordinary inference: empty cache profile, zero slots, single-GPU cache placement, and asynchronous CPU scheduling off. The cache requires both a routing CSV and positive slots. Zero slots remains zero when saving a Code Dweller profile.

Advanced model settings map to:

- MoE Cache Profile / MoE Cache Slots: `--moe-cache-profile` and `--moe-cache-slots`.
- Distribute MoE Cache Across GPUs: `--moe-cache-multi-gpu`, emitted only when caching is enabled. Whole layer packs are assigned across selected physical GPUs according to free memory; individual packs are not split.
- Asynchronous CPU Scheduling: `--sched-async-cpu`, independently opt-in. No CPU worker is created when disabled.

Cache graph support is scoped to separate, unscaled SILU expert tensors in qwen35moe, qwen4exp, deepseek2, and laguna. Tensor-parallel meta devices and incompatible/clamped/LoRA graphs retain the ordinary path. Cache capacity competes with KV and compute buffers, which are allocated afterward; placement is not a guarantee that the complete context fits.

This is a private experimental CUDA candidate, not a change to published runtime manifests or controller installations. Build, allocation and opt-out evidence is recorded in `E:/_llama060/audit/FEATURE-PORT.md`.
