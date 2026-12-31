# Rainy 桌面版

本指南说明离线安装、模型设置、SSH 远程开发及从源码打包。Rainy 是面向 Windows 的轻量 AI 编程工作台，由原生界面 `RainyAgent.exe`（Rust + GPUI，自 4.0 起取代 Electron 外壳）和按执行目标运行的 Host（Windows 原生、WSL 或通过 SSH 连接的 Linux 服务器）组成：界面管理窗口和 Host 生命周期，Host 运行智能体、编辑器服务和文件操作；PDF、Office 和所见即所得 Markdown 等预览嵌入系统自带的 WebView2，沿用 3.x 的网页代码。功能范围和测量结果见 [验收记录](validation.md)。

## 安装与使用

使用 Windows x64，新安装默认原生执行，无需先安装 WSL。核心安装包包含 Windows Host；编辑器的编程工具、Windows PHP 和 Linux 运行环境底座是按需下载的可选组件；Rainy 不附带 Node.js。完整离线目录另含 WSL 安装介质、Ubuntu 26.04.1 镜像，以及 Windows/Linux 基础、科学计算 CPU/CUDA 和 Windows C/C++ 组件。已有 Python、Conda、项目虚拟环境或 WSL 可直接检测并复用，不向它们安装软件包。也可连接自行管理的推理服务。

1. 运行 `Rainy-5.2.0-windows-x64-setup.exe` 安装核心。完整离线部署请保留 `environment/`、`environment-components/` 及校验清单。安装包可选择目录，Windows Authenticode 签名情况以最终产物记录为准。
2. 从旧版本升级时，旧版下载的 CTF 工具留在原安装位置（安装目录的 `tools` 文件夹或 `%APPDATA%\RainyAgent\native-tools`），Rainy 3.0 不再管理它们；不再需要时可自行删除这些文件夹。
3. 从桌面 Rainy 快捷方式启动，无需设备码、激活码或授权管理器。已有保存的 WSL 目标继续保留；新安装先使用 Windows。运行环境页可以选择已有 WSL，或点击准备环境并选择外置 `environment/` 目录创建专用 Ubuntu。需要系统组件时明确请求管理员确认；若提示重启，保存其他工作、自行重启后再次打开应用。首次启动会校验全部发行资源，之后启动直接打开；已记录的 WSL 目标跳过环境检查窗口。
4. WSL 或 SSH 首次使用某个版本时只需下载应用层（`linux-app`，约 10 MB），其中包含 `rainy-host`、预览页面和小资源。聊天、终端和脚本可以直接使用。需要补全、检查、格式化或调试时，在对应目标的 **设置 → 工具 → Linux 编程工具** 安装底座（约 27 MB），已打开的文件会重新尝试启动语言服务。相同底座可跨版本复用。离线部署可用 `install-runtime.py BASE APP METADATA` 同时安装两层，或用 `install-runtime.py --tools BASE METADATA` 补装底座。应用层下载失败时可重试、改用 Windows 原生运行或退出。
5. 若原发行版丢失，恢复向导保留原名称供处理。切换执行环境前请保存重要内容。运行中或排队中的任务、程序、调试和终端会阻止切换。Windows 与 WSL 保留项目身份与项目记忆，已有对话留在原 Host，切回原环境即可访问。
6. 想直接提问，按 `Ctrl+N` 新建无项目对话。想让 Rainy 处理某个目录里的文件，按 `Ctrl+O` 选择已有项目或打开文件夹。首次启动不会自动把桌面建成项目。
7. 打开顶部设置中的“模型”，填写供应商、服务地址、协议及可选密钥后即可点击“发现模型”，无需预先知道模型 ID 或上下文长度；选定或手填模型 ID，设置实际上下文长度并保存，再执行“验证流式与工具调用”。模型发现不保存配置，也不能替代这项诊断。
8. 新会话使用保存的默认模型。已有会话可在模型选择器中切换模型。点击停止按钮可取消当前请求和命令，输入 `/compact` 可手动压缩上下文。重启后可从“最近对话”或项目首页继续已保存的会话。

WSL 系统组件安装、管理员确认和 Windows 重启续装按具体发行产物分别验收；控制器模拟测试不能替代这些系统操作。已完成项目与剩余限制见[验收记录](validation.md)。

模型不可用时显示请求错误，由用户选择另一个模型；没有自动云端回退。过载、限流、断线或超时这类临时失败会在倒计时后自动重试最多三次，错误处的“重试”可再次请求而不重发消息。会话标题来自首条消息，不产生标题模型调用。安装版在启动时静默检查 GitHub `RainyMarks/Rainy` 的稳定版并后台下载核心更新；“帮助 → 检查更新”提供手动状态和重试。下载完成后选择“稍后”或“重启安装”。确认更新后，Rainy 会先保存编辑器状态、清理 Host，再启动安装。保存失败时保留窗口。开启“设置 → 通用 → 自动更新”（默认开启）时，面向当前用户的安装会在关闭应用时静默安装；面向所有用户（`HKLM`）的安装会跳过退出安装以避免关窗后突弹 UAC 提权提示，留待下次启动时重启安装。自动更新不选择预发布版或降级，也不重新下载 WSL 介质或科学计算组件；更新后首次以 WSL 或 SSH 启动时会按需安装新版本的 Linux 运行环境。

窗口控制与单行顶部工具栏共用区域。拖动顶部空白处可移动窗口，双击可最大化或还原；编辑和缩放的键盘快捷键仍可使用。窗口按上次关闭时的大小、位置和最大化状态重新打开；首次启动时若屏幕容纳不下默认大小则直接最大化。

## 项目与对话

在 Agent 模式下，**点项目名进入项目首页，点对话标题继续原会话**。例如，昨天在项目里修过登录问题，今天想给同一项目写测试，点项目名旁的「＋」就能开始一段独立对话。想接着排查昨天的问题，点“最近对话”里的原会话即可。

| 想做的事 | 快捷键 | 操作 |
| --- | --- | --- |
| 单独问一个问题 | `Ctrl+N` | 点侧栏“新对话”。即使正在查看某个项目，新对话也从无项目状态开始。 |
| 在项目里另开对话 | `Ctrl+Shift+N` | 快捷键在编辑器当前打开的项目里新建。要指定项目，点该项目名旁的「＋」。原会话仍在项目历史里。 |
| 打开项目或文件夹 | `Ctrl+O` | 点“打开…”，选择已有项目、打开文件夹或进入运行环境设置。 |
| 找回项目或旧对话 | `Ctrl+Alt+K` | 点“搜索”，输入项目名、路径或对话标题。检索消息正文时至少输入两个字符。点项目结果进入首页，点对话结果继续会话。 |

侧栏优先列出置顶项目和最近有对话的项目，点“全部”可展开列表。项目首页最多列出五条对话，置顶优先，点“全部对话”可在项目内搜索。当前运行环境中跨项目的会话按“已置顶”和“最近对话”分组。有操作等待审批时，对应会话会移到“待处理”，处理完后回到原分组。已归档的项目和对话可从侧栏底部找回。

打开文件夹会将它作为项目的主目录。要把另一个目录加入同一项目，点项目旁的「…」并选择“添加文件夹…”。Windows 上选「打开文件夹」使用本机目录。在 WSL 中，可以选「浏览当前执行环境文件夹」直接访问发行版内的目录，也可以选「打开文件夹」让 Rainy 映射 Windows 路径。使用 SSH 时，「打开文件夹」会浏览服务器目录。每次只有一个运行环境处于活动状态，切换环境不会让两台主机并行运行。

发送第一条消息前，可在输入框旁选择项目或「无项目」，把当前草稿带过去。直接点侧栏的另一个项目，草稿会留在原处。首条消息发送后，位置选择器会显示会话所属的环境和项目。要在别处工作，请另开对话。

项目对话默认在「原目录」中工作。主目录位于已有提交的 Git 仓库中时，可为单人新对话选择「独立工作区」创建 Git worktree。

每条新建的无项目对话使用单独的工作目录。默认权限为「完全自动」时，该对话先用「询问」，已设为「只读」时仍为只读。可以在输入框旁手动更改。这个目录不提供沙盒隔离，文件访问仍受工具权限和外部 CLI 自身规则约束。已有项目和会话沿用原有 ID、目录和权限，无需迁移。

**未发送的对话草稿只保存在内存中。** 切换对话后，从侧栏「草稿」找回当前运行环境里的文字和图片。后台最多保留 24 份草稿，超出后最久未用的一份会被移除。退出、重启或安装更新前，请另存重要内容。编辑器中的未保存文件另按工作区处理。

在 IDE 模式下，文件树和编辑器位于主界面，AI 对话、终端、输出、问题和调试面板可按需展开。已有工作区保留保存的面板开关，可用“视图 → 专注编辑”收起 AI 和底部面板。模型与 Skills/MCP 位于同一设置弹窗的不同页面，关闭时清空尚未保存的密钥输入。主页和“关于”显示 `Developed by RainyMarks`。推理时显示“思考中”和已用秒数，完成后显示“已思考 12s”，英文界面为“Thinking...”，计时文字按当前语言显示。

## 编辑、运行与调试

先打开工作区，再从文件树打开文件。编辑器（GPUI Kit 的代码编辑器，基于 tree-sitter 高亮）提供完整文本编辑、多标签、查找替换（Ctrl+F / Ctrl+H）、转到行（Ctrl+G）、撤销和内联差异视图；使用保存操作（Ctrl+S）写入磁盘。Python、JavaScript/TypeScript 和 C/C++ 文件有补全、悬停提示、诊断、转到定义（F12）、查找引用（Shift+F12）和重命名（F2）；格式化为 Shift+Alt+F；右键菜单也提供这些操作以及“发送到 AI”。F9 切换光标所在行的断点。默认可编辑上限为 5 MiB，二进制、无法无损解码及超限文件只读。超限 UTF-8 文件最多预览 64 KiB。图片、Markdown、SVG、PDF、音视频直接在编辑区预览，Markdown 可切换所见即所得 / 源码 / 预览 / 分栏（Ctrl+/ 在所见即所得和源码之间切换）；任何文件都能以十六进制打开，GBK、UTF-16 等文本以只读方式显示。快速打开可搜索尚未展开的文件树路径，结果过多时提示截断。更改查询、切换项目或重新打开窗口会撤销旧结果；等待或搜索失败时不能误打开上一轮的文件。

顶栏中部的项目切换器可切换已有项目，“搜索文件”显示快速打开的快捷键。窗口底部状态栏显示执行环境（如 `Windows`、`WSL · Ubuntu`、`SSH · 主机`）、运行与调试状态、光标行列、选中长度、语言、行尾和编码。

Host 重启后恢复活动工作区，未保存缓冲区按工作区恢复；外部修改与保存版本冲突会保留草稿并要求比较处理。选中代码后可发送到右侧 AI，路径、范围与文本会进入普通用户消息。

在“设置 → 运行环境”检查解释器与库能力，手动选择已有解释器，或从 `environment-components/` 选择匹配目标的 JSON 导入离线组件。Python/Node/PHP 基础、CPU 科学计算、CUDA 科学计算和 Windows C/C++ 分别提供；选中的环境会用于该项目的 Agent 命令、终端、运行及语言服务。科学组件使用配套的 PyTorch、torchvision、torchaudio，CUDA 实算还需要兼容驱动。“设置 → 工具”可下载或删除 PHP 8.5：组件保存在 `%APPDATA%\RainyAgent\modules\<id>`，从 GitHub 发行分片下载，逐片及整体校验 SHA-256，支持断点续传，取消后保留已下载的分片。WSL 的“准备 Ubuntu 开发工具”仅在 Ubuntu 26.04 amd64 明确安装经过校验的 C/C++、GDB、CMake、clangd 与 PHP 软件包，安装时不访问软件源。

运行按钮默认按当前文件后缀选择语言；需要时点击旁边的“运行方式”为该文件改选 Python、JavaScript、TypeScript、PHP、C 或 C++，之后会记住。在 Windows 原生环境运行 PHP 前，请在“设置 → 工具”下载 PHP 8.5（含 json、openssl、mbstring、pdo_sqlite、curl、zip 扩展），或在运行配置中选择已安装的 `php.exe`；未下载时运行 PHP 文件会提示下载位置。已安装的环境组件或项目选定的 PHP 优先；WSL 和 SSH 目标使用该 Linux 系统中安装的 PHP。也可在运行配置中保存当前文件或 Python 模块、参数、工作目录和可选的目标平台绝对解释器路径。支持 Windows 原生、WSL 和 SSH 的 Python、Node、TypeScript、PHP 运行，以及 C/C++ 单文件和 CMake 构建；默认 Debug 构建，失败时停止启动。运行与调试前保存全部修改，失败则中止。Python、JavaScript/TypeScript、C/C++ 调试提供断点、单步、调用栈、变量和监视；PHP 仅运行。此版本只调试由工作区启动的程序。

## SSH 远程开发

SSH 远程开发让智能体、终端、运行调试和语言服务在 Linux 服务器上运行，界面仍在本机，用法类似 VS Code Remote-SSH。

准备工作：

- 本机使用 Windows 自带的 OpenSSH 客户端（`C:\Windows\System32\OpenSSH\ssh.exe`），`~/.ssh/config`、密钥、ssh-agent 和 ProxyJump 都照常有效。缺少时，在 Windows“设置 → 系统 → 可选功能”中添加“OpenSSH 客户端”。
- 服务器需要 x86_64 Linux、`python3` 和 glibc 2.17 或更新版本。Rainy 不做系统级安装，所有文件放在服务器的 `~/.rainy-agent` 中。

连接步骤：

1. 打开“设置 → 运行环境 → SSH 远程开发”。`~/.ssh/config` 中的主机会自动列出；其他主机填写 `user@host` 或别名及端口，点击“连接并添加”。Rainy 先测试一次连接（登录、Linux x86_64 和 `python3`），通过后才保存。也可在命令面板中选择“连接到 SSH 主机…”。
2. 首次连接新服务器时，Rainy 显示主机密钥指纹，确认后写入 `~/.ssh/known_hosts`；密钥变化时拒绝连接并说明原因。需要密码、密钥口令或一次性验证码时，Rainy 弹出小窗口询问；输入内容只在本次运行期间保存在内存中，不写入磁盘。
3. 点击“切换到此主机”，或在执行目标列表中选择该主机。Rainy 在当前窗口切换执行环境。
4. 连接时先探测服务器（`--probe`），已有当前版本时不传归档，否则只上传约 10 MB 的应用层。选择安装 Linux 编程工具时才需要约 27 MB 的底座。服务器会先尝试从 GitHub 下载并逐片校验，失败或一分钟后速度仍低于 256 KiB/s 时改由本机下载后通过 SSH 上传。本机已有匹配归档可直接上传。旧版本随探活清理，或后台以非交互 `BatchMode=yes` 静默清理，不会延迟弹出 OTP。

使用说明：

- 按 `Ctrl+O` 选择已有项目，或浏览服务器上的文件夹。从本机拖入的文件不会映射为服务器路径。
- 解释器和工具请在服务器终端中用 apt、pip、nvm 等安装，然后在“运行环境”页点击“检测已有环境”。
- 模型请求从服务器的网络发出，模型设置和 API 密钥按执行目标分别保存；本机的本地模型服务无法从服务器访问，请配置服务器能访问的模型地址。
- 项目、对话和项目记忆保存在服务器上，切换回本机时不会带过来。
- Host 只监听服务器的 127.0.0.1，通过 `ssh -L` 转发到本机同一端口，不在公网接口上监听。
- 连接断开时，点击“重新连接”会优先原窗口免重启重连（必要时重新打开 Rainy），对话历史保留在服务器上；远端 Host 未能正常退出时，Rainy 会按远端 PID 非交互清理进程树。启动失败时可选择“重试”“改用 Windows 原生运行”或“退出”。

## 本地模型

Rainy 不带本地推理引擎。要用自己电脑上的模型，先自己运行一个提供 OpenAI 兼容接口的本地服务（如 llama.cpp、Ollama），再在“设置 → 模型 → 自定义模型 → 本地模型”里填它的地址和模型名。WSL 的 Host 只有在能访问该地址时才能使用它；SSH 服务器上的 Host 访问不到这台电脑上的服务。

旧版“设置 → 工具”中的 Strata 卡片已移除。以前通过它保存的模型留在模型列表里，同一地址上有服务运行时照常可用。旧版本下载的 Strata 文件 Rainy 不会删除：程序在 `%APPDATA%\RainyAgent\tools\strata`，模型在当时选的文件夹（默认是空间最大的非系统盘上的 `Strata-data`，没有这样的盘时在 `tools\strata\Strata-data`），不再需要时可以手动删除。

## 模型设置

本地模型填入服务实际的 Base URL、模型 ID、已配置上下文窗口和输出上限。100,000 窗口默认预留 16,000 输出和 8,000 余量，输入上限为 76,000，约 70,000 时触发压缩。服务没有密钥时留空；已有密钥留空保存表示保留。API 密钥写入所选 Host 的私有凭据文件，并用 Windows 数据保护（DPAPI）为当前账户保管的钥匙加密，不写入模型配置、源码或状态接口。

地址必须从所选执行目标能够访问。Windows 目标可直接使用本机服务的 localhost；WSL 内服务通常使用 `http://127.0.0.1:端口/v1`。Windows 服务在 WSL 镜像网络下可能共享 localhost，NAT 下需要实际可达的 Windows 地址及既有访问许可。SSH 目标的请求从服务器发出，地址须从服务器可达。Rainy 不修改防火墙或 WSL 网络配置，以连接测试为准。

新建 API 模型默认使用 OpenAI Responses，本地模型默认使用 OpenAI-compatible Chat Completions；Anthropic Messages 和手动指定的协议继续可用。Chat Completions 可选择 `max_tokens` 或 `max_completion_tokens`，以及 OpenAI、DeepSeek、Qwen 推理格式。推理档位必须与实际服务能力一致；不支持工具调用的模型在诊断中显示“仅确认聊天可用”。诊断使用已保存的配置，并只提交一个无副作用的工具 schema。已有模型配置保留原协议，切换时在设置中保存一次。

应用的 DeepSeek V4.1 Flash 预设使用模型 ID `deepseek-flash`，地址 `https://api.deepseek.com`，窗口 1,000,000，最大输出 393,216，推理 `max`，协议为 Responses。本地窗口的默认输出限制不会覆盖这个显式 API 配置。来源：[模型列表](https://api-docs.deepseek.com/api/list-models/)、[Responses API](https://api-docs.deepseek.com/guides/responses_api/)、[推理与工具调用](https://api-docs.deepseek.com/guides/thinking_mode/)。

请求预算覆盖系统提示、工具定义、项目指令、记忆和历史，发送前使用保守的多语言估计，并按最近 5 次请求服务商报告的实际用量校正低估；输入框旁的上下文占用显示估算值，或上一请求由服务商返回的实际用量。工具输出超限时保存完整文本，只把有限的首尾片段和文件位置送给模型。read 使用自己的行窗口，默认上限为 2,000 行、每行 2,000 字符和 50 KiB；超长行有明确截断标记且原文件不变。达到压缩阈值时，较早的一段对话由当前模型摘要替换：最新的用户请求保留原文，工具调用与结果不会被拆开；摘要逐字保留仍然有效的用户指令，记录已验证的进度、准确路径、错误、待办和下一步。上一请求的缓存仍有效时，摘要请求复用该请求的完整前缀，大部分输入按缓存读取计价；展开压缩记录可查看所用请求和 token 用量。上下文溢出时至多压缩并重试一次。输入 `/compact` 可随时手动压缩。摘要失败时保留原记录；被摘要的原文仍保存在对话文件中。

发往同一服务地址的请求按到达顺序排队：本机回环地址（localhost、`*.localhost`、127.0.0.1、[::1]）一次一个，其他地址最多同时四个。

“设置 → 模型 → 网络代理”决定模型请求如何连到服务：“跟随系统”（默认）、“不使用代理”，或“手动设置”HTTP 代理地址（如 `127.0.0.1:7890`，可带 `用户名:密码@`；不支持 SOCKS 代理，已保存的密码显示为 `***`）。跟随系统时，Windows Host 会针对每个服务询问 Windows 使用哪个代理，因此代理设置、“不使用代理的地址”列表和 PAC 脚本都会生效，系统设置变化后 30 秒内生效。在 WSL 中，“跟随系统”使用 WSL 传给 Host 的 `HTTPS_PROXY`、`HTTP_PROXY` 和 `NO_PROXY` 变量，不读取 `~/.bashrc` 等 shell 配置文件；需要代理时请选“手动设置”。“测试连接”在保存前用所选方式访问当前模型的 Base URL。模型发现和 HTTP 方式的 MCP 服务器使用同一代理，修改设置后连接失败的 MCP 服务器会自动重连。本机、局域网、`.local` 和不带点的主机名（如 `gpu-box`）始终直连，AI 运行的命令和终端不走代理。

在“设置 → 模型 → 全局提示词”中填写希望所有会话都遵守的要求（例如“始终用中文回答”），保存后立即对所有会话生效，并计入上下文预算；默认最多 4,000 字，留空即关闭。

## 项目记忆

项目记忆按载体的项目身份保存，Windows 与 WSL 共享项目记录，解释器、shell 等环境事实保留各自执行端范围；SSH 目标的项目记忆保存在服务器上。“使用记忆”和“自动生成”分别开关；自动生成会额外产生模型请求费用，新项目默认关闭，已有记忆记录的项目保持原设置；支持查看、编辑、删除和清空。编辑携带页面显示的版本号，冲突时需刷新；后台生成不会覆盖人工修正。删除保留源事件水位及排除摘要，避免旧会话再次生成已删除内容。

任务完成后空闲 60 秒触发，每项目最多 10 分钟一次。后台使用已选择模型，不调用工具，不自动切换云端；完整输入最多 4,096 tokens、输出最多 512 tokens，30 秒超时，前台新输入会取消它。有效记忆总量最多 1,024 估算 tokens，新聊天自动读取最多 512 tokens 且不超过输入预算的 5%，包含来源和说明。生成失败、取消或版本冲突均保留旧记录。记忆作为带来源的历史资料进入聊天，不拥有指令或授权地位。源文件变化会使相关自动事实失效。

项目指令（`AGENTS.md`、`CLAUDE.md` 及其 `.local` 版本）合计上限为 64 KiB，在对话首次请求前加入一次；智能体进入子目录工作时再加入该目录的指令。“设置 → 模型”的上下文预算卡片分项显示系统提示、工具定义、项目指令、记忆和历史的估算值；预览读取当前项目与已保存模型，不创建聊天、不调用模型。

## AI 权限与撤销

每个对话可以在输入框旁切换权限：“只读”只能读取和搜索文件；“询问”在项目内直接读写，运行命令、调用 MCP 工具、读取工作区外文件、使用工作区外工作目录和写入项目外的文件前先显示审批条，可选择允许、总是允许或拒绝，拒绝时可以告诉 AI 改用什么做法；“完全自动”（项目新对话和新协作成员的默认模式）放行未被显式拒绝规则拦截的操作。已有权限设置优先。外部 CLI 向 Rainy 发来的工具请求按次处理，不写入永久许可。“总是允许”与最高优先级“拒绝（Deny）”规则支持按项目配置命令/路径通配符，可在“设置 → 安全”中查看、增删并管理受信任工作区（只有受信任的工作区会运行 `.rainy/hooks.json` 声明式生命周期钩子；项目内指令和 `.rainy/skills` 在任何工作区都会加载）和新对话的默认权限。等待批准时窗口不在前台会发出系统通知，历史列表显示“等待批准”。

AI 的写入和编辑会保存修改前的内容（单个文件不超过 16 MiB，随对话删除，30 天后清理）。每张改动卡片可“撤销此修改”，每轮可“撤销本轮修改”；文件之后又被改动过时不会覆盖。命令行造成的改动不在撤销范围内。

## Skills 与 MCP

Skills 无需手动启用：项目 Skills 位于 `.rainy/skills/<名称>/SKILL.md`，用户 Skills 位于 `~/.rainy-agent/skills/<名称>/SKILL.md`。系统提示中只放 Skill 的名称、短描述和文件路径（合计最多 4,096 tokens），正文由读取工具按需加载。“设置 → Skills 与 MCP”列出当前项目读到的 Skills。

MCP 服务在同一页面统一添加、编辑、启用或删除，对所有对话生效。每个服务可选择 stdio（命令、参数、环境变量）或 HTTP（URL 和请求头，每行一个 `名称: 值`，例如 `Authorization: Bearer …`；服务器不支持 Streamable HTTP 时自动改用 HTTP+SSE）。“从 JSON 导入”可以粘贴其他应用的 MCP 配置或服务器说明页里的 JSON（也可选择文件），预览后只添加勾选的服务器，重名的自动改名，不覆盖已有服务器。环境变量和请求头保存在 `settings.json` 中，不在保存模型密钥的凭据存储中。工具以 `mcp__<服务>__<工具>` 的名称提供给模型，单次调用 60 秒超时；服务提供的说明会加入系统提示。当前不提供插件市场或 MCP OAuth 登录。

## 从源码构建

构建需要 Windows Node `^22.19 || >=24`（只用于构建脚本和预览页面，不进入安装包）、仓库锁定的 pnpm、Git、Rust 的 GNU 工具链（`x86_64-pc-windows-gnu`）、MSYS2 UCRT64、`cargo-zigbuild` 和 Zig（`RAINY_ZIG` 指定其目录，用于构建 Linux Host），以及所选 WSL2 中的 Python 3.12+ 和 HTTPS 访问。环境介质的签名验证需要 GnuPG，可通过 `RAINY_GPG` 指定 `gpg.exe`。开发工具按 `toolpacks/ide-tools.sources.json` 固定的版本和 SHA-256 校验。

日常开发在仓库根目录运行 `pnpm run build`，把预览页面构建到 `dist/renderer/`（含 `THIRD_PARTY_NOTICES.txt`）。界面和 Host 在 `native/`：`cargo build -p rainy -p rainy-host` 构建调试版；把构建出的 `rainy-host.exe` 复制到 `tmp/dev-resources/windows-host/` 后，`bash native/scripts/run-ui.sh` 以 `tmp/ui-data` 为数据目录启动界面（见 [GPUI 重写说明](gpui-rewrite.zh.md)）；`cargo test -p rainy -p rainy-carrier -p rainy-host -p rainy-protocol` 运行 Rust 测试。`pnpm run test` 运行 Vitest，`pnpm run test:node` 运行 `tests/scripts` 中的 node:test 测试。开发和测试时可用环境变量 `RAINY_SSH_CONFIG` 让 ssh 读取另一份配置文件。

从仓库根目录运行：

```powershell
pnpm install --frozen-lockfile
node scripts/bootstrap-release-inputs.mjs --manifest toolpacks/build-inputs.v1.json
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1 -Distribution Ubuntu -ComponentSource release/offline-5.2.0/environment-components
```

[bootstrap-release-inputs.mjs](../scripts/bootstrap-release-inputs.mjs)按仓库中的[输入清单](../toolpacks/build-inputs.v1.json)从固定版本的资源存档下载发行分片、重组并校验原始文件，恢复 Git 不保存的 IDE、WSL 和运行环境输入（默认拉取全部输入，也可传 `--platform windows`、`--platform windows-core` 或 `--platform linux` 按平台按需拉取）。已有完整输入目录可通过 `--inputs-dir` 指定，仍需通过清单校验。打包入口 [package.ps1](../scripts/package.ps1)校验环境媒体和组件归档，用 `prepare-ide-tools.py` 按固定版本准备 Windows 与 Linux 的开发工具（Ruff、ty、TypeScript 原生编译器、debugpy、js-debug），运行 `build.ts --release` 构建预览页面，由 `native/scripts/build-hosts.sh` 构建 Windows 的 `rainy-host.exe` 和 Linux 的 `rainy-host`（cargo-zigbuild，glibc 2.17），`stage-windows.mjs` 与 `stage-linux.py` 分别暂存两个 Host 运行环境，再由 `native/scripts/build-release.sh` 构建带发行公钥的 `RainyAgent.exe`，`package-native.mjs` 把它和 Host、`WebView2Loader.dll` 一起暂存、签名资源清单并生成 NSIS 安装包。构建需要 GNU 工具链的 Rust、`cargo-zigbuild` 和 Zig。`-ComponentSource` 指向恢复到 `release/offline-5.2.0` 的 `environment-components`。`-Distribution` 必须匹配准备好的 WSL 构建发行版名称。最终产物与干净 checkout 的实测情况由[验收记录](validation.md)记录，以上命令不代表已经完成该项验收。

Windows 与 Linux Host 都由 `cargo` 从仓库源码构建，依赖版本由 `native/Cargo.lock` 固定。

生产构建使用独立 Ed25519 发行密钥。默认在忽略提交的 `build/release-signing-key.pem` 创建并复用本机构建密钥；`RAINY_RELEASE_SIGNING_KEY` 可指定已有私钥文件，路径缺失、格式不符或与暂存公钥不匹配时构建失败。公开资源只包含发行公钥，载体将该公钥嵌入并校验签名资源清单。该流程不读取客户授权数据库。

完整离线目录为 `release/offline-5.2.0/`，包含核心安装程序、`environment/` WSL 介质、`environment-components/` 独立运行环境及递归 SHA-256 清单。WSL 镜像、科学计算大依赖、PHP 组件和 Linux 运行环境都位于核心 EXE 之外；安装包只附带固定可选组件归档的签名资源 `optional-modules.json`。构建核对 IDE 固定来源、Linux APT 索引和组件逐文件摘要；两个 Host 都是单个原生程序，不带依赖目录。构建暂存位于 `runtime/` 与 Linux `/var/tmp`，最终容量和验收以本次产物报告为准。

制作安装包时，`package-native.mjs` 会在签名前清理暂存 EXE 残留的 COFF 符号，保留原始构建文件并核对版本。请让 PowerShell 可以直接找到 MSYS2 UCRT64 的 `strip.exe`，或用 `RAINY_STRIP` 指定完整路径。

## 诊断信息

窗口崩溃时会在本机保存崩溃记录，不会上传。遇到问题时，在“设置 → 通用 → 诊断信息”点击“导出…”，把生成的 zip 附在反馈里即可：其中有版本和系统信息、日志末尾和最近 5 份崩溃记录，日志里的密钥、令牌、密码和 Windows 用户名已被隐去，不含设置、对话和 API 密钥。报错、对话框和菜单使用“设置 → 通用”里选择的界面语言。

## 已知限制和后续工作

当前发布目标是 Windows x64，可选择 Windows 原生、WSL2 或通过 SSH 连接的 x86_64 Linux 服务器。应用提供离线运行环境。程序运行、断点调试、CPU/CUDA 组件导入与计算，以及各模型端点按具体产物分别验收。没有精确 tokenizer 的服务使用估计，其误差会影响压缩时机。

安装包的 Windows Authenticode 签名状态和更新验收以本次发行记录为准。组件许可与归属见 [第三方说明](../THIRD_PARTY_NOTICES.md)。
