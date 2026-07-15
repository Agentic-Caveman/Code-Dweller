# llama.cpp patches

Code Dweller ships a **patched fork** of llama.cpp, not stock upstream. The
compiled binaries (`llama.dll`, `llama-server-impl.dll`, …) carry the patch;
this directory preserves the **source diff** so the build is reproducible
instead of a one-of-a-kind artifact.

## `llama-kv-cache-reuse.patch`

- **Base:** llama.cpp build **9660** (the PR #24411 KV-cache regression).
  Last known-good pre-regression build was 9351.
- **Applies to:** `tools/server/server-context.cpp`
- **What it fixes:** every tool-loop continuation / checkpoint resume was
  reprocessing the whole prompt from scratch ("why is this taking forever").
  llama.cpp was rejecting a completed reusable prompt-prefix checkpoint under a
  `cur.pos_max > pos_next` guard even when it could safely be reused.
- **The two changes (both in this diff):**
  1. Relax the invalid-rejection guard so a completed reusable checkpoint is
     accepted when `n_swa == 0` (non-SWA). The SWA guard is left intact — this
     is a narrow allowance, not a blanket "ignore cache positions" hack.
  2. Mark the completed non-SWA prompt checkpoint as reusable (FULL/RS
     checkpoint condition) **before** decode begins, so the next continuation
     reuses the already-evaluated prefix instead of rebuilding it.

## Applying

```
git clone https://github.com/ggml-org/llama.cpp
cd llama.cpp && git checkout <build-9660 commit>
git apply /path/to/src-tauri/patches/llama-kv-cache-reuse.patch
# build the CUDA variant, then stage the resulting DLLs/exes for the R2 bundle
```

> IMPORTANT: downloading **stock** upstream llama.cpp (any version, including a
> stock 9660) does **not** include these patches and will regress the fix. The
> opt-in install flow must fetch Code Dweller's own patched build from
> `dl.agenticcaveman.com`, never a `ggml-org/llama.cpp` release.
