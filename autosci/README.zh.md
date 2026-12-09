# 全自动科研系统（autosci）

[English](README.md) | 中文

给它一个科学问题和现有最好方法的代码，它自动走完一轮研究：
1. 复现基线，并实测基线在哪些条件下失败。
2. 提取现有方法的局限，生成想法并查新。
3. 先在子集、再在全集上实验，用实验轨迹进化想法。
4. 对最好的想法做消融和机制干预实验。
5. 写论文，模拟审稿，按审稿意见补实验。
6. 元审稿，不过就回头改方法。
7. 最后做完整性审计。

流程照 Google 的 ScientistTwo（[arXiv:2609.19644](https://arxiv.org/abs/2609.19644)，2026-09）复现。论文没有公开代码和提示词，这里按论文第 3 节和附录 A.2 自己实现，提示词是自己写的。论文核实结论、和论文的对照与差异见 [docs/设计说明.md](docs/设计说明.md)。autosci 是 Rainy 的可选组件，和 Rainy 的接口约定见 [docs/rainy-integration.md](docs/rainy-integration.md)。

运行时的日志、报告和提示词目前只有中文；生成的论文正文和代码是英文。

## 快速开始

需要 Python 3.11+（只用标准库）、git，以及一个模型后端：Rainy（`--rainy-run`）或 Claude Code 命令行（`claude`）。

先检查后端能不能用（`--code` 会让模型在临时目录里写一个文件并运行它）：

```powershell
python -X utf8 -m autosci doctor --backend claude --model sonnet --code
```

在 Claude 桌面应用的会话里启动时，子进程拿不到终端里的登录或中转配置，这一步要在普通 PowerShell 窗口里运行。

用 Rainy 后端时，`doctor` 会列出 Rainy 里配好的模型，并用默认模型试调用一次；加 `--task <任务目录>` 可以核对这个任务要用的模型、推理档位和联网工具：

```powershell
python -X utf8 -m autosci doctor --backend rainy
```

不花钱地看一遍完整流程（模拟后端，玩具任务约一分钟跑完）：

```powershell
python -X utf8 -m unittest discover -s tests -v
```

用真实模型跑玩具任务（带标签噪声的分类，只依赖 numpy；预算在 `task.toml` 里设成 30 美元，到了就暂停）：

```powershell
python -X utf8 -m autosci run examples/toy_noisy_labels --run try1
```

```powershell
python -X utf8 -m autosci status examples/toy_noisy_labels/runs/try1
```

用 Rainy 后端时加 `--backend rainy`。`--model <provider/model>` 让 text、review、code 三个角色都用这个模型（`agent_models` 里单独指定的智能体除外）；不加时，任务配置里没写成 Rainy 模型名的（比如默认的 sonnet、opus）改用 Rainy 里设为默认的模型，`run.log` 里会写明。

## 用在自己的课题上

```powershell
python -X utf8 -m autosci init D:/research/my_task
```

然后：
1. 把现有最好方法的代码放进 `my_task/baseline/`（会被复制，原目录不改）。
2. 在 `problem.md` 里写清问题、基准、指标和约束。
3. 在 `task.toml` 里填论文（本地文本或 arXiv 链接）和评测约定（可以留空，由基线复现智能体决定）。
4. 把评测协议和数据划分文件填进 `protected`，这些文件不许智能体改。
5. 设好预算。

运行中可以随时 `python -m autosci pause <运行目录>`；中断、暂停、预算用尽后，重跑同一条 `run` 命令即从断点继续。

### 文献工具

查新、下载论文、核验参考文献都有内置实现，只用标准库：

| 功能 | 内置实现 | 说明 |
|---|---|---|
| 查新检索 | OpenAlex + arXiv | OpenAlex 对不带密钥的请求按出口 IP 共享每日免费额度，同一网络的人多了会用完；可以去 openalex.org 申请免费密钥，放进环境变量 `OPENALEX_API_KEY` |
| 论文全文 | arXiv 的 HTML 版 | 只支持 arXiv；别的来源请把全文存成文本，`task.paper` 填本地路径 |
| 参考文献核验（审计 I3） | 按标题查 Crossref、OpenReview、arXiv | 每条约 5 到 10 秒 |

请求头只带 `autosci/<版本>`，不带邮箱等个人信息。`[literature] enabled = false` 可以关掉内置检索和核验。

想换成自己的工具，在用户级配置 `~/.autosci/config.toml`（或环境变量 `AUTOSCI_CONFIG` 指向的文件）里写路径，所有任务共用：

```toml
[paths]
skills_dir = "D:/my/skills"                         # 科研方法文档（research-ideation、experiments、paper-writing 各有 SKILL.md），提示词里会引用
search_papers = "D:/my/scripts/search_papers.py"    # 自定义查新检索
fetch_bibtex = "D:/my/scripts/fetch_bibtex.py"      # 自定义 BibTeX 获取与核验
paper_fetch = "D:/my/scripts/paper_fetch.py"        # 自定义论文下载，输出一行 TEXT_FILE=<文本路径>
```

`python -m autosci doctor` 会列出每项用的是哪个。

### 放到 GPU 服务器上跑

装了 serverhub 命令行（通过 SSH 在服务器上管理后台任务的工具）时，可以把实验放到服务器上：

```toml
[compute]
runner = "serverhub"
server = "<服务器名>"   # serverhub 的 servers.json 里配的名字
```

serverhub 不在 PATH 上时，在用户级配置的 `[compute] serverhub` 里写完整路径。系统会把工作区上传、后台运行、轮询、取回指标文件。服务器上要先准备好实验环境：例如在 servers.json 里给这台服务器配好激活 conda 环境的 env，或在 `task.toml` 的 `data_note`、`compute.remote_note` 里写明用哪个解释器。注意有的服务器系统 Python 叫 `python3`，而且没装实验依赖。

## 安全与可信

- **数字只认系统自己跑的**：每个想法的结果都由编排程序重新运行评测命令、读指标文件得到，不采信智能体的自述。
- **防刷分**：受保护文件在基线复现后记下哈希，任何想法改动它们都直接判为违规淘汰并恢复文件；最后还有审计智能体逐段检查代码改动。
- **编码智能体能执行任意命令**：claude 后端用 `bypassPermissions`；Rainy 后端的“完全自动”模式下，文件工具只写工作目录，但 shell 命令不在沙箱里。防刷分靠的是上面的事后核验，不是权限限制。建议在专用目录、专用账户、虚拟机或实验服务器上运行，不要在存有重要资料的电脑上无人值守地跑。
- **完整性审计**（论文的四项）：
  - I1：从提交记录干净克隆一份重新跑全集，核对数字。
  - I2：规范核验。
  - I3：参考文献逐条联网核验。
  - I4：论文方法描述和代码逐项对照。
- **预算**：美元和等效 token 两种上限，任一到达即暂停。
- **网络底线**：智能体的公共规则里写明不改任何代理和网络设置、不启动 WSL；执行器只用 Git 自带的 bash，不会调用 `System32\bash.exe`。

## 花费

论文报告每个课题平均约 3765 美元（含虚拟机）、2.5 天，用的是 Gemini 3.6 Flash 加 Claude Opus 4.8。本系统的默认配置：
- 规划类智能体用 sonnet，评审和编码用 opus；
- 循环次数取论文的值；
- 默认总预算 150 美元，到了就暂停，按需加大。

真实课题的花费主要在编码和实验智能体上，和实验本身的耗时成正比。目前只实测过单次调用：文本模式约 0.03 美元，编码模式的小任务约 0.09 美元。整轮花费还没有实测。

## 目录

```
autosci/            编排程序
  pipeline.py         六阶段主流程
  agents.py           25 个智能体的模式、模型档位和输出格式
  prompts/            每个智能体的提示词（_common.md 是公共规则）
  llm.py              模型后端：rainy / claude / mock
  runner.py           实验执行：本机 / serverhub
  literature.py       内置文献工具：查新检索、arXiv 全文、参考文献核验
  integrity.py        工作区版本、受保护文件
  state.py            断点续跑、日志、事件流、账本、暂停控制
  config.py           默认配置（循环次数取自论文附录 A.2）
examples/toy_noisy_labels/   玩具任务
tests/              流程测试（模拟后端）、Rainy 协议测试、文献工具测试，都不联网
docs/               设计说明、Rainy 接口说明
```
