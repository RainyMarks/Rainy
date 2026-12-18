# Rainy attribution

Rainy is an independent desktop application developed by RainyMarks. It is not an official DeepSeek product. The interface primitives under `src/renderer/ui/`, the design tokens under `src/renderer/theme/` that say so, and the other files marked as derived from DeepSeek Harness keep that project's copyright notice and MIT license ([LICENSE.upstream](LICENSE.upstream)). Rainy-specific code is licensed under the GNU General Public License v3.0 only ([LICENSE](LICENSE)) with additional attribution, origin, and trademark notices in [NOTICE](NOTICE) and [TRADEMARKS.md](TRADEMARKS.md); those terms do not replace third-party licenses.

The Windows application `RainyAgent.exe` is a native Rust program built with GPUI and GPUI Kit (Apache License 2.0), and since 4.1 the Host, `rainy-host` for Windows and Linux, is a Rust program as well; Rainy contains no Node.js. Its model requests and agent loop are Rainy's own, written after the behavior of [pi-ai and pi-agent-core](https://www.npmjs.com/package/@earendil-works/pi-ai) (MIT), which earlier versions used. The Rust crates both programs link and their license texts are appended to the `THIRD_PARTY_NOTICES.md` shipped with the installer. Document previews and the agent's browser run in the Microsoft Edge WebView2 runtime that comes with Windows, loaded through `WebView2Loader.dll` from the Microsoft WebView2 SDK under its BSD-style license, whose text is included there too. Text search uses ripgrep's directory walker (`ignore`, Unlicense or MIT) and the `regex` crate (MIT or Apache License 2.0), linked into the Host.

The agent's per-model guidance ([Per-model agent adaptation](docs/model-adaptation.md)) adapts text from the model instructions of [OpenAI Codex](https://github.com/openai/codex) and the core mandates of [Gemini CLI](https://github.com/google-gemini/gemini-cli), both Copyright their authors under the Apache License 2.0; the `apply_patch` tool implements Codex's patch format, its Lark grammar and its tool descriptions, and the plan tools take Codex's `update_plan` and Gemini CLI's `write_todos` arguments. The Rainy versions are modified: shortened, rewritten for Rainy's tools and combined with Anthropic's published prompting guidance for Claude.

Rainy adds no official account, telemetry, marketplace or automatic cloud fallback service. The desktop application queries GitHub for stable Rainy releases and downloads core application updates; update checks do not attach project files, chats or model credentials. Model requests go to the endpoint explicitly selected by the user. When web search is on and a DeepSeek model has an API key, the agent's web_search and web_fetch calls send the search terms or page URL to DeepSeek's Search and Fetch APIs with that key; DeepSeek bills them to the user's account. The optional model diagnostic makes a real request to that selected endpoint. Rainy's own updater checks each downloaded installer against the SHA-512 in `latest.yml` and the release's Ed25519 signature before it runs it.

The document previews and the Markdown editor, which the Host serves into WebView2, bundle React, react-markdown, KaTeX, highlight.js, docx-preview (Apache License 2.0), Milkdown Crepe 7.22.3 (MIT, the rich Markdown editor, with CodeMirror for its code blocks), Mermaid 12.2.0 (MIT, diagrams in Markdown; the build leaves out its optional ELK layout engine, so diagrams use Mermaid's default layout), SheetJS Community Edition 0.20.3 (Apache License 2.0, from the SheetJS CDN), JSZip (MIT) and their dependencies; the build writes their full license and notice texts to `dist/renderer/THIRD_PARTY_NOTICES.txt`. The [IDE source definition](toolpacks/ide-tools.sources.json) records the downloads and digests of the editor tools Rainy offers for Windows and Linux: Ruff 0.16.9 and ty 0.0.85 (MIT), TypeScript 7.0.2's native compiler (Apache License 2.0), debugpy 1.8.22 (MIT) and js-debug 1.140.0 (MIT); on Windows they are the downloadable components `ide-python` and `ide-web`, which carry their licenses, and the Linux runtime keeps them with their licenses under `resources/ide`. The standalone js-debug distribution receives a local `package.json` declaring its CommonJS module format. The offline Ubuntu development packages retain their packaged copyright files; `resources/ide/system-packages/manifest.json` records their versions, hashes and APT index evidence.

The PDF viewer uses [pdf.js](https://github.com/mozilla/pdf.js) 2.16.105 (`pdfjs-dist`), whose two browser files ship in `resources/pdfjs/` with its Apache License 2.0 text, together with its character maps (`cmaps/`, Adobe's license in `cmaps/LICENSE`) and standard fonts (`standard_fonts/`: Foxit fonts under `LICENSE_FOXIT`, Liberation fonts under the SIL Open Font License in `LICENSE_LIBERATION`).

## Fonts downloaded on request

Rainy's installer carries no fonts of its own. Settings → Appearance offers open-source fonts that are downloaded only when the user chooses one, from Rainy's [fonts-v1](https://github.com/RainyMarks/Rainy/releases/tag/fonts-v1) release, which holds each font file unmodified (only renamed) with its license, and are checked against the size and SHA-256 recorded in the application: Inter, Geist and Geist Mono, JetBrains Mono, Fira Code and Noto Sans SC from [google/fonts](https://github.com/google/fonts), and LXGW WenKai and LXGW WenKai Mono 1.530 from [lxgw/LxgwWenKai](https://github.com/lxgw/LxgwWenKai). All are under the SIL Open Font License 1.1; Copyright their authors as stated in each `OFL-*.txt`. They are kept in `<user data>\fonts` and loaded only while a preference names them.

## Offline environment

The offline environment media include Microsoft WSL and the Ubuntu WSL image from the recorded Microsoft and Ubuntu release locations. Their upstream license and notice files remain with the corresponding distributions. `runtime/environment/media-verification.json` records the environment download locations and digests. These records identify the packaged components and do not make a licensing determination.

## Lobe Icons

The embedded OpenAI and Gemini marks come from [Lobe Icons](https://github.com/lobehub/lobe-icons), `@lobehub/icons-static-svg` 1.107.0. The marks belong to their respective owners.

MIT License

Copyright (c) 2023 LobeHub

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
