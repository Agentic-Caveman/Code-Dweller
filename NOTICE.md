# Code Dweller — Notices and Attribution

## First-party software

```text
Copyright (C) 2026 Agentic Caveman
SPDX-License-Identifier: AGPL-3.0-only
```

Agentic Caveman is the public pseudonym of the individual copyright holder.
Code Dweller is the product name. See [LICENSE](LICENSE) for the full license.
The notice above applies only to the first-party software; third-party
components and assets retain their own notices and license terms.

## Third-party components

Code Dweller is mostly first-party code, with a small set of third-party
components it depends on. This file covers the components Code Dweller
**distributes itself or installs at runtime**. The full inventory of libraries
compiled into the app binaries is in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) (generated). The same
attribution is shown to users in-app as curated dependency cards
(`src-tauri/src/deps_install.rs`, `ATTRIBUTIONS`).

## llama.cpp (patched build, self-hosted)

Code Dweller distributes patched builds of
[llama.cpp](https://github.com/ggml-org/llama.cpp) by ggml-org and
contributors through its [runtime download service](https://dl.agenticcaveman.com).
Each supported backend's runtime manifest identifies its upstream version and
commit and includes the corresponding MIT license as `LICENSE.llama.cpp.txt`.
Code Dweller downloads and verifies the notice alongside the runtime binaries.

llama.cpp is used under the MIT License:

```
MIT License

Copyright (c) 2023-2026 The ggml authors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Local inference runtime: separately licensed libraries

Code Dweller's first-party source and application are AGPL-3.0-only. The optional
MIT-licensed llama.cpp runtime runs as a separate executable and communicates
with the application over HTTP. The runtime is installed on demand, outside the
application installer. It is not a copy of a GPU driver or a general-purpose
vendor SDK. The AGPL license does not grant rights to proprietary third-party
binaries, and their terms do not restrict the AGPL rights to Code Dweller itself.

The selected backend may include these separately licensed components:

| Backend/component | Attribution and governing terms |
| --- | --- |
| CUDA: CUDA Runtime, cuBLAS, cuBLASLt (`cudart64_13.dll`, `cublas64_13.dll`, `cublasLt64_13.dll`) | NVIDIA Corporation; [CUDA Toolkit EULA](https://docs.nvidia.com/cuda/archive/13.5.0/eula/index.html). Distributed as unmodified application-runtime redistributables for use with Code Dweller, not as a standalone SDK. The runtime package includes `LICENSE-NVIDIA-CUDA`, `LICENSE-NVIDIA-CCCL` and `LICENSE-NVIDIA-NVTX`. |
| ROCm: HIP, COMGR, kpack and applicable BLAS components and device data | Advanced Micro Devices, Inc. and respective contributors; [ROCm component licenses](https://rocm.docs.amd.com/en/docs-10.0.0/about/license.html). Each component retains its own applicable terms and third-party notices. |
| SYCL: Intel oneAPI compiler runtimes, oneMKL, oneDNN, oneTBB, Unified Runtime, Unified Memory Framework, Thread Control Module, hwloc and Level Zero components where included | Intel Corporation and respective contributors; [Intel Developer Tools EULA](https://www.intel.com/content/www/us/en/content-details/777700/intel-end-user-license-agreement-for-developer-tools-august-2024.html) and [Intel Simplified Software License](https://www.intel.com/content/www/us/en/content-details/749362/intel-simplified-software-license-version-october-2022.html). The compiler redistributable and oneMKL terms and all applicable open-source notices govern the respective binaries, not a single blanket MIT license. |
| Microsoft Visual C++ runtime and OpenMP (`msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`, `vcomp140.dll`) | Microsoft Corporation; [Visual C++ Runtime terms](https://visualstudio.microsoft.com/license-terms/vs2022-cruntime/) and [Visual Studio redistribution conditions](https://learn.microsoft.com/en-us/visualstudio/releases/2022/redistribution). Only unmodified permitted redistributables are eligible. |
| LLVM OpenMP (`libomp.dll` or other applicable LLVM OpenMP runtime) | LLVM contributors; [LLVM license](https://llvm.org/docs/DeveloperPolicy.html#new-llvm-project-license-framework). The applicable license and exceptions are included with the runtime when distributed. |

Before installing, reinstalling or upgrading the managed runtime, review the
exact artifact-specific download agreement and original notices. The managed
installer must transmit affirmative acceptance of that agreement's SHA-256 for
the reviewed immutable manifest. The runtime download gateway requires the same
declaration for proprietary vendor binaries, not for public notices, the
application, source code or independently licensed open-source files. No
account, identity check or new first-party license restriction applies.
Preserve vendor notices and comply with the applicable redistribution grants
and protective downstream terms; those conditions apply only to the separately
licensed vendor materials.
Each new published runtime must carry its exact upstream MIT license, applicable
vendor license texts, copyright and third-party notices, and a component-specific
notice inventory. The installer verifies these files with the binary hashes.
No GPU driver or full development toolkit is distributed by this runtime service.
All trademarks remain the property of their respective owners; no endorsement
is implied.

## sherpa-onnx (voice runtime: Parakeet STT, Kokoro TTS)

Speech recognition and synthesis use
[sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) by the k2-fsa team,
under the Apache License, Version 2.0
(https://www.apache.org/licenses/LICENSE-2.0). Voice models are downloaded at
runtime from upstream sources under their respective model licenses.

## Brand marks and provider logos

Code Dweller ships brand artwork so that models, publishers and integrations
are identifiable at a glance. None of it is Code Dweller's own work.

**Inlined marks** (`src/components/mcc/brandMarks.tsx`) — the Integrations tab.
Monochrome paths, recoloured with each brand's published colour:

- Brave, DuckDuckGo, Google Chrome, WhatsApp, Telegram, Discord — from
  [simple-icons](https://github.com/simple-icons/simple-icons), CC0-1.0
- Tavily, OpenAI — from [lobe-icons](https://github.com/lobehub/lobe-icons)
  (MIT), which still publishes the OpenAI mark that simple-icons removed at
  the trademark holder's request

**Bundled publisher logos** (`src-tauri/resources/logos/*.png`) — the model
lists, so brands resolve offline and without a CDN round-trip. From
[@lobehub/icons-static-png](https://github.com/lobehub/lobe-icons), MIT:
Anthropic/Claude, Gemma, Google, Grok/xAI, Liquid AI, NVIDIA, OpenAI,
OpenRouter, Qwen, Z.ai, Zhipu.

**Fetched at runtime** — a publisher not in the bundled set resolves through
the same lobe-icons CDN, falling back to that publisher's own HuggingFace
organisation avatar. Both are cached locally as images only; the avatars
remain the property of the organisations that uploaded them.

All names and logos above are trademarks of their respective owners. They
appear in Code Dweller to identify the services and models they belong to, and
do not indicate any affiliation with or endorsement by their owners.

## Runtime-installed packages (registry-fetched)

The messaging bridge and voice sidecar install their dependencies at runtime
from the official registries (npm / PyPI), so the authors' projects receive
the download traffic directly. These are not redistributed by Code Dweller:

- [Baileys](https://github.com/WhiskeySockets/Baileys) (@whiskeysockets) — MIT
- [grammY](https://github.com/grammyjs/grammY) — MIT
- [discord.js](https://github.com/discordjs/discord.js) — Apache-2.0
- [OmniVoice](https://pypi.org/project/omnivoice/) — see project
- [pino](https://github.com/pinojs/pino) — MIT

## Application framework

Built with [Tauri](https://github.com/tauri-apps/tauri) (MIT OR Apache-2.0)
and [React](https://github.com/facebook/react) (MIT). See
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for the complete list.
