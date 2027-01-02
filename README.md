<div align="center">

<img src="resources/icon.png" width="88" alt="Rainy logo">

# Rainy

### The AI workbench that gets things done, for office work, research and code

An agent that edits your files, runs commands and checks its own work,<br>
with an editor, Office previews and SSH remote development, in one ~16.4 MB Windows app.

<br>

[![Download for Windows](https://img.shields.io/github/v/release/RainyMarks/Rainy?style=for-the-badge&label=Download%20for%20Windows&color=2563eb)](https://github.com/RainyMarks/Rainy/releases/latest)
&nbsp;
[![Changelog](https://img.shields.io/badge/Changelog-5.3.1-0f172a?style=for-the-badge)](CHANGELOG.md)

[![Downloads](https://img.shields.io/github/downloads/RainyMarks/Rainy/total?style=flat-square&color=10b981)](https://github.com/RainyMarks/Rainy/releases)
![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078d4?style=flat-square)
[![License](https://img.shields.io/badge/license-GPL--3.0--only-2563eb?style=flat-square)](LICENSE)
[![X](https://img.shields.io/badge/follow-%40RainyMarksqwq-000000?style=flat-square&logo=x)](https://x.com/RainyMarksqwq)

**English** · [中文](README.zh.md)

[Numbers](#numbers) · [Features](#features) · [Quick start](#run) · [Connect a model](#connect-a-model) · [Privacy](#privacy) · [Docs](#docs) · [FAQ](#faq)

</div>

<br>

![Agent mode: asked why report.py misses December, Rainy read the code, fixed one line, ran it again and reported December's total](assets/workbench.png)

<p align="center"><sub>Say what you need: Rainy reads the code, edits the files and runs them to check; each step is one quiet line, and every change can be kept or undone.</sub></p>

<br>

<a id="numbers"></a>
## Measured, not claimed

Every number below comes from comparisons with real models; the method, raw results and limits are in the [context comparison](docs/context-retrieval-research.zh.md) (Chinese) and the [validation record](docs/validation.md).

<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/stats-dark.svg">
  <img src="assets/stats-light.svg" width="900" alt="Rainy 5.0 in numbers: a ~17 MB installer; 43% less wait for each step's first output in long Claude chats; 25 to 30% lower cost of carrying on when the context is full; early details of long chats answered correctly in 12 of 12 runs">
</picture>
</p>

<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/bench-dark.svg">
  <img src="assets/bench-light.svg" width="900" alt="Measured: wait for each step's first output in a long Claude Haiku 5.5 chat, 4.2 s the usual way against 2.4 s in Rainy; cost of carrying on once the context is full, summary = 100, Rainy at 75 on Haiku 5.5, 70 on Sonnet 5.5 and 71 on DeepSeek V4.1 Flash">
</picture>
</p>

<br>

## Why Rainy

<table>
<tr>
<td width="33%" valign="top">

**Long chats stay fast, cheap and exact**

When the context fills up the model writes no summary: Rainy keeps an index and the model reads the record back, so error lines and rules stay word for word at 25–30% less cost. Claude on Anthropic's API uploads only what is new, for a 43% faster first output.

</td>
<td width="33%" valign="top">

**Every model works the way its maker tuned it**

Claude gets Anthropic's prompting guidance and Claude Code's tools, GPT edits with `apply_patch` as in Codex, Gemini follows Gemini CLI's rules, and DeepSeek, Kimi and Qwen get Claude Code's tools; reasoning levels are the official ones.

</td>
<td width="33%" valign="top">

**Hands-on, and on a leash**

New project chats default to Full auto unless you choose another mode. This allows commands, tool calls and changes outside the project without prompting. New chats with no project start in Ask or keep your Read-only default. Change permissions beside the message box.

</td>
</tr>
<tr>
<td width="33%" valign="top">

**Light: a ~16.4 MB installer**

A native interface (Rust and GPUI) with no Electron and no Node. Editor tools, the Linux runtime and extra fonts download only when you use them.

</td>
<td width="33%" valign="top">

**A server that feels local**

Connect to a Linux server and the agent, terminals and debugger run next to your code, in the same window on your PC.

</td>
<td width="33%" valign="top">

**Opens everything you work with**

Word, Excel, PowerPoint, PDF, Markdown, images and media open in place, so papers, reports and code share one window.

</td>
</tr>
</table>

<a id="features"></a>
## Features

<a id="agent-mode"></a>
### Agent mode: the conversation first, the code when you need it

- Rainy opens in **Agent mode**: the conversation with the AI fills the middle of the window, the message box is one slim bar below it, and the model, the permission mode and the context use sit under its right end. The message box shows where the chat will run. Choose a project or **No project** before sending the first message.
- In the conversation, steps such as reading a file or running a command are one muted line, like "Thought", so they never crowd the answer; a click opens the output and the change.
- Click a **project name** in the sidebar to see its folder, message box and up to five chats, pins first. Click **+** beside a project to start a separate chat there. **Ctrl+Shift+N** starts one in the project open in the editor.
- **Work on several machines in one window.** The sidebar brings Windows, WSL and SSH chats together under **Needs approval**, **Running**, **Pinned** and **Recent chats**. Click a chat to return to its host, or click **+** beside a project to start there. Tasks, terminals and port forwards on other connected hosts keep running.
- **Ctrl+Alt+K** searches host names, project names, paths and chat titles across environments. Enter at least two characters to search message text on the current host. **Ctrl+B** toggles the sidebar.
- **Open a file directly** with **Ctrl+Shift+O**, or use **Ctrl+O** for recent files, folders and projects. Opening a document leaves its parent folder out of your project list. Single-file tabs stay open when you switch projects.
- **Pick up where you left off.** On restart, Rainy restores the last available conversation or draft and open files for that environment. The current draft and up to 24 background drafts can include text and images. You can find them in **Drafts**. Windows DPAPI protects the local [recovery data](docs/desktop.md#files-and-startup-recovery).
- The buttons at the right of the title bar open the **Files** (the file tree and the editor), the **Terminal** and the chat's **Changes** in a panel, on the left of the conversation by default so the order is the same as in IDE mode: file tree, editor, chat. A button on the panel's header moves it to the right, and Rainy remembers. A file you open from a tool card or a change you review opens the files panel by itself. In a narrow window the sidebar and the panel make room first, so the conversation stays readable.
- The two buttons at the left of the title bar switch between Agent mode and **IDE mode** (the classic layout with the files, the editor and the AI pane side by side) at any time, as does **Ctrl+Shift+A**. Nothing is interrupted: the selected chat, its draft, running work, open files and terminals stay as they are, and this computer remembers your choice.
- Use **Ctrl++** or **Ctrl+=** to zoom in, **Ctrl+-** to zoom out and **Ctrl+0** to restore the original scale. Rainy remembers the setting on this computer. Document previews keep their own shortcuts.

### An AI agent: let it work, keep the final say

- **Real work**: reads, searches and edits project files, inspects LSP diagnostics (`lsp_diagnostics`, `symbol_outline`, `module_deps`), runs commands, searches the web and reads pages through DeepSeek, and remembers the project across chats.
- **Permissions, security rules and hooks**: each chat can use Read-only, Ask or Full auto. **Settings → Security** manages per-project Allow/Deny wildcard rules (Deny always wins), trusted workspaces and `.rainy/hooks.json` lifecycle hooks (`PreToolUse`, `PostToolUse`, `PostEdit`, `Stop`).
- **Review every change**: the files it changed are listed above the message box; review changes hunk by hunk or side by side, and keep or undo each change in the editor. GBK and UTF-16 files keep their encoding.
- **Checks its own work**: development servers keep running in the background; after changing a web app, the agent opens it in a local preview, reads the page, console errors and failed requests, and tells you what it saw.
- **Delegates with live steps**: a long search goes to a sub-agent whose live card shows each step as it works and folds into its report when done, keeping the main conversation focused.
- **Git worktrees.** Choose **Original folder** to edit the project directly. When the primary folder belongs to a Git repository with a commit, you can choose **Worktree** for a separate copy with your uncommitted changes and `.worktreeinclude` files. Create a branch or hand the changes back with a three-way merge.
- **External CLI agents & teams**: enable **Codex** (`codex app-server`), **Antigravity** (`agy acp`) or any ACP agent in **Settings → Models**; view their remaining usage quotas, slash commands and active teams/sub-agents live in the **Swarm** panel. Antigravity runs through the official CLI's `agy acp` interface, a use that section 6 of the [Antigravity terms](https://antigravity.google/terms/) expressly permits (see the [FAQ](#faq-antigravity)).
- **Use Rainy from other agents**: in **Settings → Models → Use from other agents**, add Rainy as an MCP server to **Claude Code**, **Codex** or **Antigravity** with one click, and they can use Rainy's web search, page reading and read-only sub-agents on your own models (`web_search`, `web_fetch`, `list_models`, `subagent`). Rainy does not need to be open. You can also copy the command, such as `claude mcp add --scope user rainy -- "<Rainy folder>\RainyAgent.exe" --rainy-mcp`.
- **Orchestrator**: pick "A plans · B executes" in the model menu. The current model reads the code and writes a plan, then hands it to a faster or cheaper model that edits files and runs the tests; when the executor keeps failing or finds the plan wrong, it hands the turn back for a revised plan. Both share the same conversation.
- **Project collaboration**. Open a folder and choose **Solo** or **Collaborate** below the composer. Pick 2–8 models on first use. The member picker at the bottom right edits the team. Rainy remembers the mode and team per project. You can also type `/collab`. Use `@` to reference project files, for example “Check the data split and metrics in @experiment-log.md together. Discuss which idea to pursue before starting any new experiments.”
  Your message goes to the whole team. Members work concurrently and can start a public reply with `@name` to ask a question or hand off work. Codex can receive peer updates while working. Members without live steering pick them up after their current turn. Add an update, stop the team or open a member chat to review tools, approvals and changes. Switching to Solo leaves ongoing work running.
  Members have separate chats starting with your default permissions. Public posts go to participating services and use their quotas. A run allows up to 16 automatic handoffs and ignores duplicate requests. To start a separate discussion, click **+** beside the project and select team mode. Changing the team also starts fresh member chats with the next message. Reopen earlier discussions from the sidebar and use the tabs above a conversation to switch between the team and its members.
- **Swarm**: type `/swarm <task>` and the chat becomes a coordinator. It splits a large task among named workers (`@parser`, `@tests`, …), each working in a separate chat, optionally in its own worktree. Everyone talks over one board with @mentions. Workers automatically report to the coordinator at the end of each turn. The coordinator splits, checks and reports without editing files itself. Expand the **Swarm** row in the chat to read board updates or the arrow beside the coordinator in the sidebar to see its workers. The **Swarm** panel shows the board and member status. Click a member to open its chat, or **Stop all** to stop every member at once.
- **Long chats keep every detail**: click the context meter for a per-segment **context breakdown** (system, instructions, MCP, tools, history, recall); when the context fills up, older tool outputs leave it first, then an earlier span is folded into an index that `recall` reads back verbatim.
- **Customizable prompts & extensions**: **Settings → Prompts** customizes the built-in prompts per model family, global prompt and `AGENTS.md`/`CLAUDE.md` files; add skills in `.rainy/skills`, MCP servers in Settings, or one-click computer use via [Windows-MCP](https://github.com/CursorTouch/Windows-MCP).

![Reviewing the agent's changes in the editor, with Keep and Undo beside each change](assets/review.png)

<a id="ssh"></a>
### SSH remote development: the server's project, a local feel

- Press **Ctrl+O**, select a host from `~/.ssh/config` (including `Include` entries) on the left, then click **Connect** or choose a saved item on the right. You can also add `user@host` in Settings. Browsing **Cached** entries leaves SSH disconnected.
- The agent, terminals, debugger and language services run on the server. They keep working when you return to Windows. To release an idle connection, press **Ctrl+O**, select the background host and click **Disconnect**. Rainy refuses to disconnect a busy host.
- **Research workbench** includes per-host profiles (persistent `RAINY_HOME`, bookmarks, environment variables and notes), GPU/cgroup monitoring, `-L` port forwarding and file-tree transfers up to 512 MB per file.
- **Long-running training.** Quitting Rainy or losing an SSH connection can interrupt ordinary jobs. Use **Experiments → New experiment** to start a detached run, set `CUDA_VISIBLE_DEVICES` and inspect its logs after reconnecting.
- It uses the OpenSSH client built into Windows, so your keys, ssh-agent and ProxyJump just work.
- The first connection installs the application layer in `~/.rainy-agent` on the server (about 10 MB to transfer). Chat, terminals and scripts work immediately. For completion, formatting or debugging, install **Settings → Tools → Linux development tools**.

![The SSH remote development card in Settings, listing hosts from ~/.ssh/config](assets/ssh.png)

### Document previews: open a file, see the document

- **Word** as paginated paper; **Excel** and OpenDocument spreadsheets as tables with a tab per sheet; **PowerPoint** and legacy `.doc` converted by the Office on your PC, so they look as they do there.
- **Markdown** opens formatted and is edited in place, like Typora (see the next section).
- **PDF** (including Chinese papers without embedded fonts), images, audio and video in place; other binaries in a hex view.

![A PowerPoint deck converted by PowerPoint on the PC and shown in Rainy](assets/office.png)

### Markdown writing: as smooth as Typora

- A .md file opens formatted and you write right on it; **Ctrl+/** switches to the source at any time. Saving rewrites only the lines you changed.
- The **outline** in the side pane follows your reading and jumps to any heading; **Ctrl+F / Ctrl+H** finds and replaces in the document; Ctrl+click opens links.
- In a project, paste a screenshot or drop an image to save it to an adjacent `assets` folder and insert a relative link. For a standalone document, save your changes and choose **Open containing folder** first.
- Math and **Mermaid** diagrams show their rendering until you click them; front matter gets its own box instead of becoming a heading.
- Typora's shortcuts: Ctrl+1–6 headings, Ctrl+T table, Ctrl+Shift+K code block, Ctrl+Shift+M math; **F8 focus mode**, **F9 typewriter mode**; a word count in the status bar.
- **Export to PDF or HTML** with images, math and diagrams embedded, ready to send.

### Editor and debugger: a real editor with AI built in

- Suggestions as you type (Tab accepts); select code, press Ctrl+K and describe the change, then compare and keep it.
- A native editor with completion, hover, go to definition, rename, diagnostics, diffs and recovery of unsaved work, backed by ty, TypeScript's native compiler and clangd.
- Run and debug Python, JavaScript/TypeScript and C/C++; run PHP.
- Project-wide search and replace with a preview of every change, a command palette, and Git with AI-written commit messages.

![Ctrl+K adding an empty-key check to a function, with the new lines in green](assets/ai-edit.png)

<table>
<tr>
<td width="50%"><img src="assets/search.png" alt="Replacing a word across the project, each match showing its before and after"></td>
<td width="50%"><img src="assets/git.png" alt="The Git panel with a staged file and an AI-written commit message"></td>
</tr>
</table>

### And more

| Feature | What it does |
|---|---|
| **Explorer integration** | Optional, off until you turn it on: right-click a file or folder for "Open with Rainy"; Rainy is listed under "Open with" for .md, code and other text files and can be their default app. |
| **Three execution environments** | Rainy starts on Windows by default. Rainy can also keep WSL2 and multiple SSH servers connected at once. |
| **File relations** | The IDE side pane lists which project files the file open in the editor imports, which import it and the packages it uses; click a file to go there. |
| **Project memory** | When turned on, collects a project's key facts while idle and brings them into new chats. |
| **Context management** | Shows how full the context is; before it runs out, older tool outputs leave it and an index lets the model read the record back. Claude on Anthropic's API uploads only what is new (message threads), and its prompt cache lasts an hour. |
| **Fonts** | Change the interface and code fonts: Windows' Segoe UI, Microsoft YaHei, DengXian, Consolas and Cascadia Code, and open-source fonts downloaded when chosen: Inter, Geist, Noto Sans SC, LXGW WenKai, JetBrains Mono, Fira Code, Geist Mono and LXGW WenKai Mono. |
| **Light** | A ~16.4 MB installer; editor tools, PHP, the Linux runtime and extra fonts download only when needed. |
| **Any screen** | Fits high scaling (such as 225%) and small screens, and adjusts when you change displays or scaling. |
| **Optical look** | Turn it on in **Settings → Appearance**: a new chat shows a slowly changing cloud of characters that ripples where you click, a glow behind the composer, a usage overview above it (chats, messages, tokens, active days, cache hit rate, most used model and an activity map, all counted from your own chat history) and a pixel pet that blinks, strolls and hops when you point at it; reasoning is set with a starry slider. Nothing moves, and no CPU is used, while the window is in the background, after a while without input, or when Windows' animation effects are off. |

<a id="run"></a>
## Quick start

1. Download and install [the latest Windows x64 installer](https://github.com/RainyMarks/Rainy/releases/latest). No activation code is required.
2. Press **Ctrl+N** to start a chat without a project. Use **Ctrl+O** to open a file, a folder or an existing project.
3. Connect a model in **Settings → Models** (see [Connect a model](#connect-a-model)), then ask in the message box in the middle of the window (the AI pane on the right in IDE mode).

To work on a Linux server, first check that `ssh` logs in from a terminal. Use **Ctrl+O** to connect to a configured host or add a host under **Settings → Runtime → SSH remote development**. Once connected, press **Ctrl+O** and choose **Open folder** to browse the server. To open one remote file, press **Ctrl+Shift+O** and enter its absolute path. See the [desktop guide](docs/desktop.md#ssh-remote-development).

Rainy downloads stable updates in the background and then offers **Later** or **Restart and install**.

### System requirements

| Item | Requirement |
|---|---|
| Operating system | Windows 10 / 11 x64 |
| Disk space | About 53 MB installed |
| WSL (optional) | WSL2; the bundled Ubuntu development tools wizard supports Ubuntu 26.04 |
| SSH server (optional) | x86_64 Linux with `python3` and glibc 2.17 or later. Allow about 110 MB with development tools installed |
| WebView2 | For PDF, Office and Markdown previews; Windows 11 includes it, Windows 10 installs it when asked |

### Components downloaded on demand

| Component | Size | When |
|---|---|---|
| Linux runtime | About 10 MB for the app, plus 27 MB for optional tools | The first WSL or SSH connection downloads the app for that version as needed. Matching tools are reused across updates |
| Python tools | about 26 MB | **Settings → Tools**: Ruff, ty and debugpy, for editing and debugging Python |
| JavaScript / TypeScript tools | about 11 MB | **Settings → Tools**: TypeScript 7 and js-debug |
| Ubuntu development packages | about 165 MB | When you install the development tools; deleted once installed |
| PHP | about 38 MB | **Settings → Tools** |

<a id="connect-a-model"></a>
## Connect a model

Bring your own model; Rainy never switches to another one behind your back.

| Kind | Notes |
|---|---|
| **DeepSeek** | DeepSeek V4.1 Flash preset; web search uses your DeepSeek key too |
| **Claude** | Claude Opus 5.5 and Claude Haiku 5.5 presets, adaptive thinking, an hour of prompt cache |
| **Compatible APIs** | Any OpenAI- or Anthropic-compatible Base URL, with model discovery; relays work too |
| **Local servers** | Ollama and other OpenAI-compatible servers on your machine |

1. Open **Settings → Models** and select **Load** on a preset, or enter a provider ID, Base URL, protocol and key.
2. Select **Discover models**, or enter the model ID.
3. Set the service's actual context window and output limit, save, then run the streaming and tool-call check.

The agent adapts to each model family the way its vendor's own agent does: Claude gets Anthropic's per-model prompting guidance and Claude Code's tools, GPT-5 and later get Codex-style guidance with `apply_patch` and `update_plan`, Gemini gets Gemini CLI's rules and `write_todos`, and DeepSeek, Kimi, GLM, Qwen and MiniMax, tuned for Claude Code, get Claude Code's tools. The model's plan shows in the chat as a checklist. [Per-model agent adaptation](docs/model-adaptation.md) lists the sources.

Long chats keep their full record. When the context fills up, older tool outputs leave it first; when that is not enough, an earlier span is folded into a checkpoint. Nothing is deleted: the model reads any earlier message, command output or pasted document back verbatim with its `recall` tool. **Settings → General → When the context fills up** picks how a span is folded: Read back (the default: an index, no extra request) or Summary (the model writes one). With Anthropic's own API, Claude chats send only what was added since the previous reply (Anthropic's message threads), so long chats start answering sooner.

The built-in agent's `read` tool pages through large files using the active tool budget. Each partial page gives the next `offset`. If you only need one section, ask for a range such as “read lines 300 through 360.” The usual line and size limits still apply when the agent specifies a `limit`.

Click the model button below the composer to choose **Reasoning effort** before the first message or adjust it in an existing chat. A change applies to the next model request. Requests already in flight keep their original setting. Optical look offers a slider. The button also shows an external agent’s remaining quota when it drops below 20%.

Rainy matches the endpoint, protocol and full model ID. For example, Step 5 offers five levels on StepFun and three on Alibaba Cloud, while MiniMax M3 offers an on/off switch. See [Reasoning levels](docs/reasoning-models.md) for Grok, Ant Ling, Kimi and other models. External agents use the levels their CLI reports on that host.

Under **Settings → Models → Compatibility and reasoning**, select **Use model default** for the model's starting level or choose a specific level. While Rainy is running, switching back to a model in the same chat restores its last choice. Different chats and hosts keep their choices separate.

The selected Windows, WSL or SSH environment must reach the model service. Through a relay, keep the `anthropic-messages` protocol and the Claude model ID (for example `claude-opus-5-5`). To use a model on your own PC, run a local server with an OpenAI-compatible API yourself (llama.cpp or Ollama, for example), then enter its address in **Settings → Models → Custom model → Local model**.

<a id="privacy"></a>
## Privacy and security

- **Keys stay on your PC**, encrypted with Windows data protection (DPAPI).
- **No telemetry**: crash reports stay on your machine until you export them yourself.
- **Requests go only where you say**: model requests go to the services you configured, through the system proxy or one you set; updates and on-demand components come from GitHub, each piece checked by SHA-256.
- Rainy can decide only on permission requests that external CLIs send to it. Full auto grants individual operations without saving permanent authorizations. External sandbox restrictions still apply.
- **Outside content is untrusted**: web images in replies are not loaded automatically, and document previews do not run the scripts inside them.
- **Verifiable releases**: on first start the installed files are checked one by one against a signed manifest.

<a id="whats-new"></a>
## What's new in 5.3.1

- **Read large files in pages.** The built-in agent uses the active tool budget for each page and keeps line numbers and the next offset. Explicit line ranges retain the existing line and size limits.
- **Reuse long chat history.** Rainy reuses unchanged messages and tool definitions when preparing requests. Stream parsing scans newly arrived bytes once. Tool validation errors identify the fields to correct without repeating the full input.
- **Keep MCP context relevant.** Turn off every tool on a server and its instructions leave the next turn's prompt. Built-in tools skip the MCP inventory. MCP calls check the connection and enabled state before approval and execution.

[Watch the 30-second launch film in Chinese · Rainy 5.1](https://github.com/RainyMarks/Rainy/releases/download/v5.1.0/Rainy-5.1.0-Launch.mp4)

[Read the full changelog →](CHANGELOG.md)

<a id="docs"></a>
## Documentation

| Document | Covers |
|---|---|
| [Desktop guide](docs/desktop.md) | Optional components, updates, SSH, models, project memory and known limits |
| [Setup and build guide (Chinese)](docs/desktop-setup.zh-CN.md) | Offline installation, editing and debugging, permissions and undo, building from source |
| [Changelog](CHANGELOG.md) | Highlights of each release |
| [Validation](docs/validation.md) | The build, installation and runtime checks completed for each release (Chinese) |
| [Architecture](docs/architecture.md) | Processes, the Host, the protocol and data formats, for developers |

<a id="faq"></a>
## FAQ

<details>
<summary><b>Is Rainy free?</b></summary>
<br>
Yes. Rainy's own code and documentation are free and open-source software under the <a href="LICENSE">GNU GPL-3.0-only</a> license (with GPLv3 Section 7 attribution, origin and trademark notices in <a href="NOTICE">NOTICE</a> and <a href="TRADEMARKS.md">TRADEMARKS.md</a>). You can download and use Rainy for personal, academic or commercial work at no cost; you only pay the model services you configure. See the <a href="#license">license</a> section for details.
</details>

<details>
<summary><b>Can I modify Rainy or build my own project on its code?</b></summary>
<br>
Yes, under the terms of <a href="LICENSE">GPL-3.0-only</a>, <a href="NOTICE">NOTICE</a> and <a href="TRADEMARKS.md">TRADEMARKS.md</a>. You may study, modify and redistribute Rainy or create derivative works, provided you distribute your changes under GPL-3.0-only with complete corresponding source code, preserve copyright and origin notices, clearly mark modifications, and do not use the Rainy name, icon/logo or original pixel cat-ear pet artwork without written permission from RainyMarks. Bug reports, ideas and pull requests are welcome on <a href="https://github.com/RainyMarks/Rainy/issues">GitHub</a>.
</details>

<details>
<summary><b>Is my code uploaded anywhere?</b></summary>
<br>
Rainy collects no usage data. What the agent needs goes only to the model services you configured; web search appears only when you have a DeepSeek key and have not turned it off.
</details>

<a id="faq-antigravity"></a>
<details>
<summary><b>Is using Antigravity in Rainy allowed by its terms?</b></summary>
<br>
Yes. Rainy connects to Antigravity through the ACP interface of the official agy CLI (<code>agy acp</code>), and section 6 of the <a href="https://antigravity.google/terms/">Antigravity Additional Terms of Service</a> expressly permits putting a third-party UI on the unmodified Antigravity through a supported interface such as ACP. agy handles sign-in itself; Rainy never reads its credentials, never modifies agy and never uses it as a model for Rainy's own agent. Conversations run as Antigravity runs them, without Rainy's system prompts or built-in tools. Your own Antigravity account and terms apply, and Google handles conversation data under those terms; you can turn off its use for product improvement in Antigravity's settings.
</details>

<details>
<summary><b>Do I need WSL?</b></summary>
<br>
No. Rainy runs natively on Windows by default; switch to WSL2 or an SSH server when a project needs Linux.
</details>

<details>
<summary><b>Is there a macOS or Linux desktop app?</b></summary>
<br>
The desktop app runs on Windows 10 / 11 x64 only. Linux works as the server for SSH remote development.
</details>

<details>
<summary><b>What if the agent gets something wrong?</b></summary>
<br>
Every file it changed is listed above the message box: undo single changes in the editor, or a whole turn at once. Rainy keeps the earlier content itself (files up to 16 MB), so undo does not depend on Git.
</details>

<details>
<summary><b>Does it work offline?</b></summary>
<br>
Yes, with a model server on your machine (such as Ollama). The full offline release and its installation are described in the <a href="docs/desktop-setup.zh-CN.md">setup guide</a>.
</details>

<a id="run-from-source"></a>
## Build from source

<details>
<summary>Show the build steps</summary>
<br>

Building the Windows release requires Node.js `^22.19 || >=24`, pnpm `11.7.0`, and the Windows/WSL prerequisites in the [build guide](docs/desktop-setup.zh-CN.md#从源码构建). Pinned binaries are restored from release assets by the bootstrap command rather than stored in Git.

```powershell
git clone https://github.com/RainyMarks/Rainy.git
cd Rainy
pnpm install --frozen-lockfile
node scripts/bootstrap-release-inputs.mjs --manifest toolpacks/build-inputs.v1.json
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1 -Distribution Ubuntu -ComponentSource release/offline-5.3.1/environment-components
```

Replace `Ubuntu` only when your WSL build distribution has another name, and `5.3.1` with the version in `package.json`. The native interface and the Host also need Rust's GNU toolchain (`x86_64-pc-windows-gnu`), MSYS2 UCRT64, `cargo-zigbuild` and Zig. Any redistribution of modified builds must follow `GPL-3.0-only`, the Section 7 notices in [NOTICE](NOTICE), and the trademark and visual asset boundaries in [TRADEMARKS.md](TRADEMARKS.md).

For development, `pnpm run build` builds the viewer pages into `dist/renderer`; the native interface and Host live in `native/`: `cd native && cargo build -p rainy -p rainy-host` builds both (copy `rainy-host.exe` into `tmp/dev-resources/windows-host/`), and `bash native/scripts/run-ui.sh` starts the window with the scratch data folder `tmp/ui-data`. Developers can start with the [architecture](docs/architecture.md) and [AGENTS.md](AGENTS.md).

</details>

## Feedback and support

- **Bugs and ideas**: open an issue on [GitHub Issues](https://github.com/RainyMarks/Rainy/issues).
- **Release news**: follow [@RainyMarksqwq](https://x.com/RainyMarksqwq) on X.
- **Like it?** A ⭐ on this repository helps others find it.

<a id="license"></a>
## License

Rainy's own code and documentation are open-source software licensed under the [GNU General Public License v3.0 only (`GPL-3.0-only`)](LICENSE), with additional attribution, origin and trademark notices under GPLv3 Section 7 in [NOTICE](NOTICE) and [TRADEMARKS.md](TRADEMARKS.md).

- **Open-source (`GPL-3.0-only`)**: you may freely use, study, modify and redistribute Rainy for personal, academic or commercial purposes. If you distribute binaries or modified versions, you must license the derivative work under `GPL-3.0-only` and provide the complete corresponding source code.
- **Attribution & origin protection (GPLv3 Section 7(b) & 7(c))**: you must preserve reasonable copyright notices (`Copyright (c) 2026 RainyMarks`) and project attribution notices, clearly mark any modified version as changed, and never misrepresent a modified build as an official RainyMarks release.
- **Brand & visual assets reserved (GPLv3 Section 7(e))**: the open-source license grants no rights to use `Rainy`, `RainyMarks`, `RainyAgent`, the Rainy icon/logo, or the original pixel cat-ear pet artwork. Truthful origin statements (such as "Based on Rainy by RainyMarks") are permitted, while re-skinned or modified distributions must use their own name and artwork unless authorized in writing by RainyMarks. See [TRADEMARKS.md](TRADEMARKS.md) for details.

Projects you open, edit or build with Rainy, and output it produces for you, are not covered by these terms.

Interface code derived from DeepSeek Harness stays under its [MIT license](LICENSE.upstream), and third-party components keep their own licenses (see [third-party notices](THIRD_PARTY_NOTICES.md)). Rainy 3.8.0 and earlier releases remain under the Rainy Source Available License 1.0 they were published with; it requires keeping copyright notices, identifying modifications and not presenting a modified version as an official release, and states that changing the name, interface or branding does not remove those conditions. See [LICENSE](LICENSE), [NOTICE](NOTICE) and [TRADEMARKS.md](TRADEMARKS.md) for full terms.

<br>

<div align="center">
<sub>Developed by <a href="https://github.com/RainyMarks">RainyMarks</a></sub>
</div>
