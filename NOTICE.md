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
