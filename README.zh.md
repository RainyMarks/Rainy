<div align="center">

<img src="resources/icon.png" width="88" alt="Rainy 标志">

# Rainy

### 会动手的 AI 工作台，为办公、科研和编码而生

能读写文件、执行命令、自己检查成果的 AI 智能体，<br>
连同编辑器、Office 文档预览和 SSH 远程开发，装进一个约 16.4 MB 的 Windows 应用。

<br>

[![下载 Windows 版](https://img.shields.io/github/v/release/RainyMarks/Rainy?style=for-the-badge&label=%E4%B8%8B%E8%BD%BD%20Windows%20%E7%89%88&color=2563eb)](https://github.com/RainyMarks/Rainy/releases/latest)
&nbsp;
[![更新日志](https://img.shields.io/badge/%E6%9B%B4%E6%96%B0%E6%97%A5%E5%BF%97-5.3.1-0f172a?style=for-the-badge)](CHANGELOG.zh.md)

[![Downloads](https://img.shields.io/github/downloads/RainyMarks/Rainy/total?style=flat-square&color=10b981)](https://github.com/RainyMarks/Rainy/releases)
![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078d4?style=flat-square)
[![License](https://img.shields.io/badge/license-GPL--3.0--only-2563eb?style=flat-square)](LICENSE)
[![X](https://img.shields.io/badge/follow-%40RainyMarksqwq-000000?style=flat-square&logo=x)](https://x.com/RainyMarksqwq)

[English](README.md) · **中文**

[实测数据](#numbers) · [功能](#features) · [快速开始](#run) · [连接模型](#connect-a-model) · [隐私与安全](#privacy) · [文档](#docs) · [常见问题](#faq)

</div>

<br>

![Agent 模式：用户说 report.py 少了 12 月，Rainy 读代码、改好一行、重新运行，并报告 12 月的销售额](assets/zh/workbench.png)

<p align="center"><sub>说一句要做什么，Rainy 自己读代码、改文件、运行确认；步骤是一行行浅色文字，改动逐处可保留或撤销。</sub></p>

<br>

<a id="numbers"></a>
## 实测数据

下面每个数字都来自真实模型的对比测试，方法、原始数据和局限写在[上下文对比报告](docs/context-retrieval-research.zh.md)和[验收记录](docs/validation.md)里。

<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/zh/stats-dark.svg">
  <img src="assets/zh/stats-light.svg" width="900" alt="Rainy 5.0 的几个数字：安装包约 17 MB；Claude 长对话每步等到首个输出快 43%；上下文快满时续接花费少 25% 到 30%；长对话里的早期细节 12 次实测全部答对">
</picture>
</p>

<p align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/zh/bench-dark.svg">
  <img src="assets/zh/bench-light.svg" width="900" alt="实测对比：Claude Haiku 5.5 长对话每步首个输出，常见做法 4.2 秒，Rainy 2.4 秒；上下文快满时续接一次的花费，以写摘要为 100，Rainy 在 Haiku 5.5 上是 75、Sonnet 5.5 上是 70、DeepSeek V4.1 Flash 上是 71">
</picture>
</p>

<br>

## 为什么是 Rainy

<table>
<tr>
<td width="33%" valign="top">

**长对话又快又省，细节不丢**

上下文快满时不让模型写摘要，而是留一份索引、需要时查回原文：报错原文和规则条款不走样，花费少 25%–30%。Claude 走官方接口时每步只上传新增内容，首个输出快 43%。

</td>
<td width="33%" valign="top">

**每个模型都用它“老家”的方式**

Claude 用 Anthropic 的提示建议和 Claude Code 的工具，GPT 像在 Codex 里一样用 `apply_patch`，Gemini 按 Gemini CLI 的规则，DeepSeek、Kimi、Qwen 用 Claude Code 的工具；推理强度只列官方档位。

</td>
<td width="33%" valign="top">

**能动手，也守规矩**

未另设权限时，项目新对话默认使用「完全自动」，AI 可以直接运行命令、调用工具和改动项目外的文件。无项目新对话默认使用「询问」，已设为「只读」时仍为只读。可在输入框旁更改权限。

</td>
</tr>
<tr>
<td width="33%" valign="top">

**轻：安装包约 16.4 MB**

原生界面（Rust + GPUI），不带 Electron，也不带 Node。编程工具、Linux 环境和额外字体都在用到时才下载。

</td>
<td width="33%" valign="top">

**服务器当本地用**

连上一台 Linux 服务器，AI、终端和调试器都在代码旁边运行，窗口还是这台电脑上的窗口。

</td>
<td width="33%" valign="top">

**什么文件都能看**

Word、Excel、PPT、PDF、Markdown、图片和音视频直接打开，写论文、整理资料和写代码在同一个窗口里。

</td>
</tr>
</table>

<a id="features"></a>
## 功能

<a id="agent-mode"></a>
### Agent 模式：对话居中，需要时再看代码

- 打开就是 **Agent 模式**：和 AI 的对话在窗口正中，输入框是一条细长的条，模型、权限和上下文占用排在它右下方；输入框旁显示工作位置。发送第一条消息前，可以选择项目或「无项目」。
- 对话里，读文件、跑命令这些步骤和“已思考”一样是一行浅色文字，不抢正文；点一下才展开命令输出和改动。
- 点侧栏的**项目名**进入首页，查看目录、输入框和最多五条对话，置顶对话排在前面。点项目旁的「＋」在该项目新建独立对话。**Ctrl+Shift+N** 在编辑器当前打开的项目里新建对话。
- **在同一窗口里使用多台机器。** 侧栏按「待处理」「运行中」「已置顶」和「最近对话」汇总本机、WSL 和 SSH 会话。点会话标题回到原环境，点项目旁的「＋」直接在那里新建。切换时，已连接环境的任务、终端和端口转发继续运行。
- **Ctrl+Alt+K** 跨环境搜索主机名、项目名、路径和对话标题。输入至少两个字符还可在当前环境检索消息正文。**Ctrl+B** 显示或隐藏侧栏。
- **直接打开文件**。按 **Ctrl+Shift+O** 选文件，按 **Ctrl+O** 查看最近文件、打开文件夹或选项目。只打开文档时，Rainy 不会把所在文件夹加入项目列表。切换项目时，单文件标签仍保留。
- **重启后继续工作**。Rainy 按运行环境恢复可用的对话、草稿和打开的文件。除了当前草稿，还能保留最多 24 份后台草稿，文字和图片可从「草稿」找回。本机[恢复数据](docs/desktop.zh.md#files-and-startup-recovery)由 Windows DPAPI 保护。
- 标题栏右侧的按钮打开**文件**（文件树和编辑器）、**终端**和本对话的**变更**，面板默认在对话左边，和 IDE 模式一样是“文件树、编辑器、对话”的顺序；面板标题上的按钮可以把它换到右边，Rainy 会记住。点工具卡片里的文件或审查一处改动，文件面板会自己打开。窗口变窄时侧边栏和面板先让位，对话始终保持能读的宽度。
- 标题栏左边的两个按钮随时在 Agent 模式和 **IDE 模式**（文件、编辑器和 AI 面板并排的经典布局）之间切换，也可以按 **Ctrl+Shift+A**。切换不打断任何事：选中的对话、草稿、正在运行的任务、打开的文件和终端都原样保留；这台电脑会记住你的选择。
- 在原生窗口用 **Ctrl++** 或 **Ctrl+=** 放大，**Ctrl+-** 缩小，**Ctrl+0** 恢复原始比例。每台电脑单独记住比例，文档预览保留自己的快捷键。

### AI 智能体：放手让它做，结果你说了算

- **真正干活**：读写和搜索项目文件、直接读取 LSP 诊断与符号结构（`lsp_diagnostics`、`symbol_outline`、`module_deps`）、执行命令，用 DeepSeek 联网搜索和读网页，跨对话记住项目要点。
- **权限、安全规则与钩子**：每个对话可选只读、询问或完全自动。**设置 → 安全**管理每个项目的 Allow/Deny 通配规则（Deny 始终优先）、信任工作区以及 `.rainy/hooks.json` 生命周期钩子（`PreToolUse`、`PostToolUse`、`PostEdit`、`Stop`）。
- **逐处审查**：AI 改过的文件列在输入框上方，可在编辑器里按块（hunk）或并排对比差异，一处一处保留或撤销；GBK、UTF-16 文件改完仍是原编码。
- **会自查**：开发服务器放在后台一直跑；改完网页后，AI 在本机预览窗口里打开成果，看页面、控制台报错和失败的请求，再告诉你结果。
- **能分工且过程可见**：费时的查找交给子 Agent，实时步骤卡片在工作时逐条展示进展、完成后收起为一份报告，不占主对话上下文。
- **Git 独立工作区。** 选择「原目录」直接修改项目。主目录位于已有提交的 Git 仓库时，可选「独立工作区」在单独的副本中工作，自动带入未提交改动和 `.worktreeinclude` 文件。完成后可以建分支或通过三路合并交回原项目。
- **外部 CLI Agent 与团队面板**：在 **设置 → 模型**启用 **Codex**（`codex app-server`）、**Antigravity**（`agy acp`）或任意 ACP Agent；实时查看剩余使用额度、斜杠命令，并在 **Swarm** 面板中查看其活跃团队与子 Agent。Antigravity 通过官方命令行的 `agy acp` 接口接入，是 [Antigravity 条款](https://antigravity.google/terms/)第 6 条明确允许的用法（见[常见问题](#faq-antigravity)）。
- **供其他 Agent 调用**：在 **设置 → 模型 → 供其他 Agent 调用**一键把 Rainy 作为 MCP 服务加到 **Claude Code**、**Codex** 或 **Antigravity**，它们就能用 Rainy 的联网搜索、网页读取，以及运行在你所配模型上的只读子代理（`web_search`、`web_fetch`、`list_models`、`subagent`）。调用时不需要打开 Rainy，也可以复制命令手动添加，例如 `claude mcp add --scope user rainy -- "<Rainy 安装目录>\RainyAgent.exe" --rainy-mcp`。
- **编排模式**：在模型菜单里选“A 规划 · B 执行”。当前模型先读代码、写出计划，再交给另一个更快或更便宜的模型改文件、跑测试；执行模型连续出错或发现计划不对时，会把这一轮交回规划模型修订计划。两个模型共用同一段对话。
- **项目协作**。打开文件夹，在普通输入框下方切换「单人 / 协作」，首次选择 2～8 个模型。右下角可以调整成员，Rainy 按项目记住选择。输入 `/collab` 也可以切换。用 `@` 引用项目文件，例如「请一起看 @experiment-log.md，互查数据划分和指标，讨论哪个方向值得继续，先别启动新实验」。
  一条消息会发给全组。成员并行工作，需要确认或交接时在公开答复开头写 `@名字` 联系对方。Codex 可以在运行中接收同伴消息，暂时无法插话的成员完成当前调用后再处理。你可以补充或停止，点「会话」查看工具、审批和改动。切回单人模式不会停止正在运行的工作。
  成员各有独立会话，新会话继承默认权限。公开消息会发给参与的服务并消耗各自额度。每次运行最多自动转交 16 次，重复交接不会继续触发调用。要另开讨论，点项目名旁的「＋」并选择「协作」。调整成员后，下一条任务也会新建成员会话。旧讨论保留在侧栏，点开可以继续。选中顶部的成员可查看详情，点击「返回主会话」回到全组讨论。
- **Swarm**：在输入框写 `/swarm 任务`，协调者会把任务拆给几位有名字的成员（`@parser`、`@tests`……）。成员各开一个对话并行工作，需要时可以各用一份独立工作区。大家在看板上用 @ 互相发消息，成员做完一轮会自动向协调者回报。协调者自己不改文件，只负责拆分、验收和汇报。对话里的看板更新折叠在“蜂群协作”一行，点击可查看原文。侧栏的成员列表默认收起，点击协调者旁的箭头可展开。**Swarm** 面板显示看板和成员状态，点成员跳到它的对话，“全部停止”一键停下所有成员。
- **长对话不丢细节**：点开上下文占比可查看**上下文构成**（系统提示、指令文件、MCP、工具、历史消息、召回）；上下文快满时，先把较早的工具输出移出上下文，再把较早的对话收成一份索引，模型用 `recall` 原样查回之前的任何消息、命令输出或粘贴的文档。
- **自定义提示词与扩展**：**设置 → 提示词**支持按模型家族微调内置提示词、全局提示词以及 `AGENTS.md`/`CLAUDE.md` 规则文件；`.rainy/skills` 放技能，设置里添加 MCP 服务，或一键接入开源的 [Windows-MCP](https://github.com/CursorTouch/Windows-MCP) 操作电脑上的窗口和应用。

![在编辑器里审查 AI 的修改，每处改动旁都有保留和撤销](assets/zh/review.png)

<a id="ssh"></a>
### SSH 远程开发：服务器上的项目，本地般的体验

- 按 **Ctrl+O**，在左栏选择 `~/.ssh/config`（支持 `Include`）中已有的主机，在右栏点「连接」或选择一条历史记录。也可在设置中添加 `user@host`。仅查看「上次记录」不会发起 SSH 连接。
- AI、终端、运行调试和语言服务都在对应服务器上处理文件。切回 Windows 不会停止服务器上的工作。要释放空闲连接，在 **Ctrl+O** 中选择后台环境并点「断开连接」。有任务在运行时，Rainy 会拒绝断开。
- **科研工作台**支持每台主机独立设置持久化 `RAINY_HOME`、目录书签、环境变量和备注。可查看 GPU 与 cgroup 资源、建立 `-L` 端口转发、在文件树上传下载文件（单文件最高 512 MB）。
- **训练跨重启运行。** 退出 Rainy 或 SSH 实际断线可能中断普通任务。长任务请在「实验 → 新建实验」中启动，可指定 `CUDA_VISIBLE_DEVICES`、记录日志并在重连后查看。
- 使用 Windows 自带的 OpenSSH 客户端，密钥、ssh-agent 和 ProxyJump 照常可用。
- 首次连接只需传输约 10 MB 的应用层，安装在服务器的 `~/.rainy-agent`。聊天、终端和脚本可以直接用。需要代码补全、格式化或调试时，在**设置 → 工具 → Linux 编程工具**里安装。

![设置里的 SSH 远程开发卡片，列出了 ~/.ssh/config 中的主机](assets/zh/ssh.png)

### 文档预览：点开就能看，不是一屏十六进制

- **Word** 显示成分页的纸面；**Excel** 和 WPS 表格显示成可切换工作表的表格；**PPT** 与旧版 `.doc` 交给电脑上的 Office 转换，和原软件里看到的一样。
- **Markdown** 打开就是排好版的样子，像 Typora 一样直接编辑（见下一节）。
- **PDF**（包括没有嵌入字体的中文论文）、图片、音视频直接预览；其他二进制文件用十六进制查看。

![PPT 由电脑上的 PowerPoint 转换后直接显示在 Rainy 里](assets/zh/office.png)

### Markdown 写作：像 Typora 一样顺手

- 打开 .md 就是排好版的样子，直接在上面写；**Ctrl+/** 随时切到源码。保存时只改动过的行，其余写法原样保留。
- 侧栏**大纲**跟着阅读位置走，点标题即跳转；**Ctrl+F / Ctrl+H** 在文档里查找替换；按住 Ctrl 单击打开链接。
- 在项目里粘贴截图或拖入图片，Rainy 会把图片存进旁边的 `assets` 文件夹并写好相对路径。单独打开的文档需先保存修改并点「打开所在文件夹」。
- 公式和 **Mermaid** 图表平时只显示渲染结果，点一下才显示源码；YAML 前言单独显示，不会被排成标题。
- Typora 的快捷键：Ctrl+1–6 标题、Ctrl+T 表格、Ctrl+Shift+K 代码块、Ctrl+Shift+M 公式；**F8 专注模式**、**F9 打字机模式**；状态栏显示字数。
- 一键**导出 PDF / HTML**，图片、公式和图表都嵌进文件，发给别人直接能看。

### 编辑器与调试：真编辑器，AI 内置

- 边写边给建议，按 Tab 接受；选中代码按 Ctrl+K 描述改法，新旧对比后再决定保留。
- 原生编辑器，语言服务由 ty、TypeScript 原生编译器和 clangd 提供：补全、悬停提示、转到定义、重命名、诊断、差异对比、未保存内容恢复。
- 运行和调试 Python、JavaScript/TypeScript、C/C++，运行 PHP。
- 全项目搜索替换（替换前逐处预览）、命令面板、Git 面板，提交说明可以让 AI 来写。

![Ctrl+K 给函数加上空密钥检查，新增的行标为绿色](assets/zh/ai-edit.png)

<table>
<tr>
<td width="50%"><img src="assets/zh/search.png" alt="在整个项目里替换一个词，每处匹配都显示替换前后的样子"></td>
<td width="50%"><img src="assets/zh/git.png" alt="Git 面板：一个已暂存的文件和 AI 写好的提交说明"></td>
</tr>
</table>

### 还有这些

| 功能 | 说明 |
|---|---|
| **资源管理器集成** | 可选，默认关闭：打开后右键文件或文件夹“通过 Rainy 打开”；.md 和代码等文本文件的“打开方式”里有 Rainy，也能设为默认应用。 |
| **三种执行环境** | 默认使用 Windows。可同时连接 WSL2 和多台 SSH 服务器。 |
| **文件关系** | IDE 侧边栏显示编辑器里当前文件引用了哪些文件、被哪些文件引用、用了哪些依赖包，点一个文件就跳过去。 |
| **项目记忆** | 开启后在空闲时整理项目要点，新对话开始时自动带上。 |
| **上下文管理** | 实时显示上下文占用；快满时先移出旧的工具输出，再留索引供模型查回原文；Claude 走官方接口时只上传新增内容（message threads），提示词缓存保留一小时。 |
| **字体** | 界面和代码字体可以换：系统自带的微软雅黑、等线、Consolas、Cascadia Code，以及选中时才下载的开源字体 Inter、Geist、思源黑体、霞鹜文楷、JetBrains Mono、Fira Code、Geist Mono、霞鹜文楷等宽。 |
| **轻量** | 安装包约 16.4 MB；编程工具、PHP、Linux 运行环境和额外字体都在用到时才下载。 |
| **适配任意屏幕** | 高缩放（如 225%）和小屏幕上自动适配，换显示器或改缩放后自动调整。 |
| **光学质感** | 在 **设置 → 外观** 打开后，新对话页飘着缓慢变化的字符云，点一下泛起涟漪；输入框背后透出光晕，上方是使用概览（对话、消息、Token、活跃天数、缓存命中率、最常用模型和活跃热力图，全部从本机对话记录统计）和一只会眨眼、散步、被鼠标指到会蹦起来的像素小宠物；推理强度换成星光滑块。窗口在后台、一段时间没有操作或系统关闭了动画效果时，画面静止，不占 CPU。 |

<a id="run"></a>
## 快速开始

1. 下载并安装[最新版 Windows x64 安装包](https://github.com/RainyMarks/Rainy/releases/latest)，无需激活码。
2. 想直接提问，按 **Ctrl+N** 新建无项目对话。想处理文件，按 **Ctrl+O** 打开文件、文件夹或已有项目。
3. 在 **设置 → 模型** 连接一个模型（见[连接模型](#connect-a-model)），然后在窗口中间的输入框里提问（IDE 模式下是右侧的 AI 面板）。

连接 Linux 服务器时，先确认终端里能用 `ssh` 登录。已配置的主机可从 **Ctrl+O** 连接，其他主机可在 **设置 → 运行环境 → SSH 远程开发** 添加。进入该环境后按 **Ctrl+O**，选择「打开文件夹」浏览服务器目录。单独打开远程文件时，按 **Ctrl+Shift+O** 输入服务器上的绝对路径。详见[桌面指南](docs/desktop.zh.md#ssh-remote-development)。

Rainy 会在后台下载稳定版更新，下载完成后可选择 **稍后** 或 **重启安装**。

### 系统要求

| 项目 | 要求 |
|---|---|
| 操作系统 | Windows 10 / 11 x64 |
| 磁盘空间 | 安装后约 53 MB |
| WSL（可选） | WSL2；随附的 Ubuntu 开发工具向导适用于 Ubuntu 26.04 |
| SSH 服务器（可选） | x86_64 Linux，装有 `python3`，glibc 2.17 或更新。装齐编程工具后运行环境约占 110 MB |
| WebView2 | 预览 PDF、Office 和 Markdown 时使用；Windows 11 自带，Windows 10 上没有时按提示安装 |

### 按需下载的组件

| 组件 | 大小 | 何时下载 |
|---|---|---|
| Linux 运行环境 | 应用层约 10 MB，编程工具另约 27 MB | 每个版本首次使用 WSL 或 SSH 时按需下载应用层。已安装的相同版本编程工具可复用 |
| Python 编程工具 | 约 26 MB | **设置 → 工具**：Ruff、ty、debugpy，编辑和调试 Python 时 |
| JavaScript / TypeScript 编程工具 | 约 11 MB | **设置 → 工具**：TypeScript 7、js-debug |
| Ubuntu 开发工具包 | 约 165 MB | 在“准备开发工具”中点击安装时，装好后自动删除 |
| PHP | 约 38 MB | **设置 → 工具** |

<a id="connect-a-model"></a>
## 连接模型

模型自己选，Rainy 不会悄悄换成别的模型。

| 类型 | 说明 |
|---|---|
| **DeepSeek** | 内置 DeepSeek V4.1 Flash 预设；联网搜索也使用你的 DeepSeek 密钥 |
| **Claude** | 内置 Claude Opus 5.5、Claude Haiku 5.5 预设，自适应思考，提示词缓存保留一小时 |
| **兼容接口** | 任意 OpenAI 或 Anthropic 兼容的 Base URL，可自动发现模型；中转服务同样可用 |
| **本地服务** | Ollama 等运行在本机的 OpenAI 兼容服务 |

1. 打开 **设置 → 模型**，点击预设的 **载入**，或填写供应商 ID、Base URL、协议和密钥。
2. 点击 **发现模型**，或手动填写模型 ID。
3. 填写服务实际的上下文窗口和输出上限，保存后运行流式与工具调用检查。

Agent 会按模型家族换上它“老家”的用法：Claude 用 Anthropic 针对各型号的提示建议和 Claude Code 的工具；GPT-5 及以后用 Codex 风格的提示和 `apply_patch`、`update_plan`；Gemini 用 Gemini CLI 的规则和 `write_todos`；DeepSeek、Kimi、GLM、Qwen、MiniMax 这些按 Claude Code 调过的模型用 Claude Code 的工具。模型列的计划在对话里显示成勾选清单。来源和细节见[按模型适配说明](docs/model-adaptation.md)。

长对话会保留完整记录。上下文快满时，先把较早的工具输出移出上下文；还不够时，把较早的一段对话收成检查点。什么都不会删：模型可以用 `recall` 工具原样查回之前的任何消息、命令输出或粘贴的文档。**设置 → 通用 → 上下文快满时**可以选择怎么收：检索原文（默认，只留索引，不额外请求）或写摘要（让模型写一份摘要）。用 Anthropic 官方接口时，Claude 的对话每次只发送上次回复之后新增的内容（Anthropic 的 message threads），长对话开始回答更快。

内置 Agent 用 `read` 读大文件时，默认按工具预算分页。还有内容时，页末会给出下一行的 `offset`。只关心某一段时，可以直接说“读第 300 到 360 行”。指定范围后，工具按 `offset` 和 `limit` 读取，仍受原有行数和大小上限约束。

点输入框下方的模型按钮，选择**推理强度**（思考程度）。新对话可在首次发送前选档，已有对话可单独调整。新设置从下一次模型请求开始生效，已经发出的请求继续使用原设置。开启光学质感后可用星光滑块。外部 Agent 额度低于 20% 时，按钮也会显示剩余额度。

Rainy 按服务地址、协议和完整模型 ID 显示档位。比如 Step 5 直连有五档，百炼托管的 Step 5 有三档，MiniMax M3 只有开关。Grok、百灵、Kimi 等型号的差异见[推理强度说明](docs/reasoning-models.md)。外部 Agent 使用当前环境中 CLI 报告的档位。

在**设置 → 模型 → 兼容与推理**里，选「跟随模型默认」会使用对应型号的起始档位。也可以指定一个固定档位。运行期间在同一会话切回之前用过的模型，Rainy 会恢复该模型上次的选择。不同会话和不同机器的选择互相独立。

所选的 Windows、WSL 或 SSH 环境必须能访问模型服务。通过中转使用 Claude 时，协议保持 `anthropic-messages`，模型 ID 填 Claude 的模型名（如 `claude-opus-5-5`）。想用自己电脑上的模型，先自己运行 llama.cpp、Ollama 这类提供 OpenAI 兼容接口的本地服务，再在 **设置 → 模型 → 自定义模型 → 本地模型** 里填它的地址。

<a id="privacy"></a>
## 隐私与安全

- **密钥只在你的电脑上**：用 Windows 数据保护（DPAPI）加密保存在本机。
- **不收集使用数据**：没有遥测；崩溃记录只保存在本机，需要时由你自己导出。
- **请求只去你指定的地方**：模型请求只发往你配置的服务，可跟随系统代理或使用你设置的代理；更新和按需组件从 GitHub 下载，并逐片校验 SHA-256。
- Rainy 只对外部 CLI 提交的权限请求做决定。「完全自动」按次放行，不替你保存永久授权。外部 CLI 的沙箱和限制仍然有效。
- **外来内容按不可信处理**：AI 回复里的网络图片不会自动加载，文档预览不运行其中的脚本。
- **发行包可验证**：安装文件首次启动时按签名清单逐个校验。

<a id="whats-new"></a>
## 5.3.1 新变化

- **大文件按需读取。** 内置 Agent 默认根据当前工具预算分段读取，保留行号，下一段从提示的位置继续。指定行数时仍按原来的行数和大小上限读取。
- **长对话减少重复工作。** 组装请求时复用未变化的消息与工具定义，流式回复分包到达时只扫描新增字节。工具参数校验失败会指出具体字段，不再回显整段参数。
- **减少无关的 MCP 内容。** 关闭某台服务器上的全部工具后，新一轮对话会省去这台服务器的说明。内置工具无需遍历所有 MCP 服务，MCP 工具在审批和执行前会核对连接与启用状态。

[观看 5.1.0 发布短片 · 轻一点，快一步](https://github.com/RainyMarks/Rainy/releases/download/v5.1.0/Rainy-5.1.0-Launch.mp4)

[查看完整更新日志 →](CHANGELOG.zh.md)

<a id="docs"></a>
## 文档

| 文档 | 内容 |
|---|---|
| [桌面指南](docs/desktop.zh.md) | 可选组件、更新、SSH、模型、项目记忆和已知限制 |
| [安装与构建指南](docs/desktop-setup.zh-CN.md) | 离线安装、编辑与调试、权限与撤销、从源码构建 |
| [更新日志](CHANGELOG.zh.md) | 每个版本的要点 |
| [验收记录](docs/validation.md) | 每个版本完成的构建、安装和运行检查 |
| [架构](docs/architecture.md) | 进程、Host、协议和数据格式，面向开发者 |

<a id="faq"></a>
## 常见问题

<details>
<summary><b>Rainy 收费吗？</b></summary>
<br>
免费。Rainy 自有的代码和文档以 <a href="LICENSE">GNU GPL-3.0-only</a> 协议开源（并附带 <a href="NOTICE">NOTICE</a> 与 <a href="TRADEMARKS.md">TRADEMARKS.md</a> 中的 GPLv3 第 7 条署名、来源与商标条款）。个人、科研和商业场景都可以免费下载和使用，只需为你自己连接的模型服务付费。详见<a href="#license">许可</a>。
</details>

<details>
<summary><b>可以修改 Rainy，或者拿它的代码做自己的项目吗？</b></summary>
<br>
可以，但须遵守 <a href="LICENSE">GPL-3.0-only</a>、<a href="NOTICE">NOTICE</a> 和 <a href="TRADEMARKS.md">TRADEMARKS.md</a>。你可以自由学习、修改和再分发，或基于它开发衍生作品；对外分发时必须按 GPL-3.0-only 开源并提供完整对应源码，保留原作版权和出处声明，明确标注所做修改，且未经 RainyMarks 书面授权不得沿用 Rainy 名称、图标/Logo 或原创像素猫耳宠物形象。欢迎在 <a href="https://github.com/RainyMarks/Rainy/issues">GitHub Issues</a> 反馈问题或提交 Pull Request。
</details>

<details>
<summary><b>我的代码和文件会被上传吗？</b></summary>
<br>
Rainy 不收集使用数据。AI 需要的内容只会发给你自己配置的模型服务；联网搜索只在你有 DeepSeek 密钥且没有关闭时出现。
</details>

<a id="faq-antigravity"></a>
<details>
<summary><b>在 Rainy 里用 Antigravity 符合它的条款吗？</b></summary>
<br>
符合。Rainy 通过官方 agy 命令行的 ACP 接口（<code>agy acp</code>）接入 Antigravity，<a href="https://antigravity.google/terms/">Antigravity 附加服务条款</a>第 6 条明确允许通过 ACP 等受支持的接口，给未经修改的 Antigravity 套上第三方界面。登录由 agy 自己完成，Rainy 不读取它的登录凭据，不修改 agy，也不拿它给 Rainy 自己的智能体当模型用；对话按 Antigravity 原样运行，不加入 Rainy 的系统提示词或内置工具。使用时适用你自己的 Antigravity 账号和条款，对话数据由 Google 按这些条款处理，是否用于改进产品可以在 Antigravity 的设置里关闭。
</details>

<details>
<summary><b>必须安装 WSL 吗？</b></summary>
<br>
不需要。Rainy 默认在 Windows 原生环境运行；项目需要 Linux 时，再切换到 WSL2 或一台 SSH 服务器。
</details>

<details>
<summary><b>支持 macOS 或 Linux 桌面吗？</b></summary>
<br>
桌面端目前只支持 Windows 10 / 11 x64。Linux 可以作为 SSH 远程开发的服务器使用。
</details>

<details>
<summary><b>AI 改错了怎么办？</b></summary>
<br>
AI 改过的文件都列在输入框上方，可以在编辑器里逐处撤销，也可以撤销整轮对话的修改。修改前的内容由 Rainy 自己保存（单个文件 16 MB 以内），撤销不依赖 Git。
</details>

<details>
<summary><b>没有网络能用吗？</b></summary>
<br>
可以连接本机的模型服务（如 Ollama）。完整的离线发行包和安装方法见<a href="docs/desktop-setup.zh-CN.md">安装与构建指南</a>。
</details>

<a id="run-from-source"></a>
## 从源码构建

<details>
<summary>展开构建步骤</summary>
<br>

需要 Node.js `^22.19 || >=24`、pnpm `11.7.0`，以及[构建指南](docs/desktop-setup.zh-CN.md#从源码构建)列出的 Windows/WSL 环境。固定版本的二进制资源由 bootstrap 命令从发行资产恢复，不存放在 Git 中。

```powershell
git clone https://github.com/RainyMarks/Rainy.git
cd Rainy
pnpm install --frozen-lockfile
node scripts/bootstrap-release-inputs.mjs --manifest toolpacks/build-inputs.v1.json
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1 -Distribution Ubuntu -ComponentSource release/offline-5.3.1/environment-components
```

只有 WSL 构建发行版名称不同时，才替换命令中的 `Ubuntu`；`5.3.1` 换成 `package.json` 中的版本号。构建原生界面和 Host 还需要 Rust 的 GNU 工具链（`x86_64-pc-windows-gnu`）、MSYS2 UCRT64、`cargo-zigbuild` 和 Zig。对外分发修改后的构建产物须遵守 `GPL-3.0-only`、[NOTICE](NOTICE) 中的第 7 条声明以及 [TRADEMARKS.md](TRADEMARKS.md) 的品牌与视觉资产边界。

日常开发时，`pnpm run build` 将文档预览页构建到 `dist/renderer`；原生界面和 Host 在 `native/` 里，用 `cd native && cargo build -p rainy -p rainy-host` 一并构建（把 `rainy-host.exe` 拷入 `tmp/dev-resources/windows-host/`），再用 `bash native/scripts/run-ui.sh` 以临时数据目录 `tmp/ui-data` 启动窗口。开发者可从[架构](docs/architecture.md)和 [AGENTS.md](AGENTS.md) 开始。

</details>

## 反馈与支持

- **问题和建议**：提交到 [GitHub Issues](https://github.com/RainyMarks/Rainy/issues)。
- **版本动态**：在 X 上关注 [@RainyMarksqwq](https://x.com/RainyMarksqwq)。
- **觉得好用**：给仓库点个 ⭐，让更多人看到它。

<a id="license"></a>
## 许可

Rainy 自有的代码和文档以 [GNU General Public License v3.0 only（`GPL-3.0-only`）](LICENSE) 开源，并依据 GPLv3 第 7 条附带归属、来源保护与品牌保留条款（详见 [NOTICE](NOTICE) 与 [TRADEMARKS.md](TRADEMARKS.md)）。

- **开源授权（`GPL-3.0-only`）**：无论个人、科研还是商业用途，都可以自由使用、学习、修改和再分发。对外分发二进制或修改后的版本时，须继续按 `GPL-3.0-only` 开源并提供完整对应源码。
- **归属与来源保护（GPLv3 第 7(b)、7(c) 条）**：分发或衍生版本必须保留合理的原作版权声明（`Copyright (c) 2026 RainyMarks`）与项目出处说明；修改版必须明确标注已做改动，不得冒充 RainyMarks 官方发行版。
- **品牌与原创视觉资产保留（GPLv3 第 7(e) 条）**：开源许可不授予 `Rainy`、`RainyMarks`、`RainyAgent`、Rainy 图标/Logo 或原创像素猫耳宠物形象的商标与品牌使用权。允许如实陈述来源（例如“Based on Rainy by RainyMarks”），但未经 RainyMarks 书面授权，修改版或换皮分发版须使用自有名称与视觉素材（详见 [TRADEMARKS.md](TRADEMARKS.md)）。

你用 Rainy 打开、编辑和构建的项目，以及它为你生成的内容，不受这份许可约束。

来自 DeepSeek Harness 的界面代码仍按 [MIT 许可](LICENSE.upstream)授权，第三方组件适用各自的许可（见[第三方声明](THIRD_PARTY_NOTICES.md)）。3.8.0 及更早的版本仍按发布时的 Rainy Source Available License 1.0 授权；那份许可要求保留版权声明、注明修改，不得把修改版说成官方版本，并写明改名、换界面或换品牌不能免除这些义务。完整条款见 [LICENSE](LICENSE)、[NOTICE](NOTICE) 和 [TRADEMARKS.md](TRADEMARKS.md)；以上中文说明只为方便理解，以英文条款为准。

<br>

<div align="center">
<sub>Developed by <a href="https://github.com/RainyMarks">RainyMarks</a></sub>
</div>
