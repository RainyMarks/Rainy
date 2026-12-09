# autosci 接入 Rainy：接口说明

版本 1（2026-12-08；同日按 Rainy 会话对照 Rainy 源码提的 12 条意见修订，又按 Rainy 的实现（main 分支提交 b1dc136556）核对了第 3 节；之后为科研流水线面板加了 `run --model` 和 rainy 后端的默认模型规则，第 2 节按面板的启动方式改写）。本文是 autosci（全自动科研流水线）和 Rainy 之间的约定，双方按这里的字段实现；有改动直接改本文并注明。

## 1. 分工

| 部分 | 谁做 | 说明 |
|---|---|---|
| 编排程序 `autosci` | autosci | 纯标准库 Python 包（3.11+），与后端无关。负责六阶段状态机、实验执行与核验、完整性审计、断点续跑 |
| 可选模块下载入口 | Rainy | 设置 → 工具里加“全自动科研”，按需下载。可选模块 id `autosci`，kind `directory`，跟 Rainy 版本走，复用 `runtime/optional-modules.json` 的签名和摘要校验 |
| `--rainy-run` 无界面单次调用 | Rainy | 见第 3 节。Rainy 已实现（提交 b1dc136556，随 5.0.13 发布）；autosci 的 `rainy` 后端是 `autosci/llm.py` 的 `RainyRun` |
| “科研流水线”面板 | Rainy | 只读 run 目录下的文件（第 4 节），写 `control.json` 请求暂停 |
| 远程实验接口 | Rainy（以后） | 见第 5 节。在那之前 autosci 用本机执行器或 serverhub 执行器 |

## 2. Rainy 怎么调起 autosci

模块位置：Rainy 仓库顶层 `autosci/`。可选模块的压缩包里放 `autosci/`（Python 包）、`examples/`、`docs/`、`README.md`、`README.zh.md`，不放 `tests/`；打包时把 `autosci/__init__.py` 里的 `__version__` 写成 Rainy 版本。

两个解释器分开：
- **编排程序**只需标准库。Rainy 先用基础环境组件里的托管 CPython 3.12，没有就用 PATH 上的 `python`（跳过 WindowsApps 里的商店占位程序），启动前检查版本不低于 3.11（要用 `tomllib`）。
- **实验代码**跑在用户项目自己的环境里（torch 等）。本机执行时，评测命令经 Git 自带的 bash 运行，`python` 取 PATH 上的那个，不是编排程序的托管 CPython；要用别的环境就写任务配置的 `compute.env_prefix`，例如 `source .venv/Scripts/activate &&`。服务器执行时用服务器上配好的环境。玩具任务的实验要 numpy。

命令：

```
<python> -X utf8 -m autosci init   <任务目录>
<python> -X utf8 -m autosci run    <任务目录> --run <运行名> --backend rainy [--model provider/model] [--budget-usd X] [--budget-tokens N] [--runner local|serverhub] [--server S]
<python> -X utf8 -m autosci status <运行目录>
<python> -X utf8 -m autosci pause  <运行目录>
<python> -X utf8 -m autosci doctor --backend rainy [--task <任务目录>] [--model provider/model] [--code]
```

面板启动 `run` 的方式（Rainy 只在 Windows 上启动 autosci）：
- 作为脱离 Rainy 的后台进程，关掉 Rainy 研究也继续。进程的 stdout 和 stderr 追加写进 `<运行目录>/console.log`，程序崩溃时的 traceback 在这里。
- 工作目录是任务目录。
- 环境变量：
  - `PYTHONPATH=<模块目录>`，放在已有值前面；
  - `PYTHONUTF8=1`、`PYTHONIOENCODING=utf-8`；
  - `PYTHONDONTWRITEBYTECODE=1`，让模块目录保持干净；
  - `RAINY_AGENT_EXE=<当前 RainyAgent.exe 的绝对路径>`。任务配置里 `backend.rainy_cmd` 留空时 autosci 用它，再找不到才查 PATH；
  - Rainy 以 `--user-data-dir` 启动时，另设 `RAINY_USER_DATA_DIR`，让 `--rainy-run` 用同一份配置。autosci 调 `--rainy-run` 时把环境变量原样传下去。

  这些环境变量也会传给实验命令，`PYTHONPATH` 里多出的模块目录只带来一个叫 `autosci` 的包。

运行的状态：
- 运行目录固定为 `<任务目录>/runs/<运行名>`。同名再跑一次就是从断点继续，面板的“继续”就是重新执行同一条 `run` 命令。`run` 启动时如果 `control.json` 里是 `{"pause": true}`，会先清掉再继续。
- 面板的“暂停”写 `control.json`（第 4 节）。
- `run` 的退出码：0 表示完成（`result.status == "done"`），2 表示按规则停止或暂停（看 `state.json` 的 `result`），1 表示程序异常。
- 进程是否在跑看 `state.json`：`run` 一启动就把 `pid` 换成自己的进程号，并去掉上次留下的 `result`，结束时再写入 `result`。所以 `pid` 对应的进程还在、又没有 `result`，就是在跑；进程不在了也没有 `result`，就是异常退出，看 `console.log`。Windows 会复用进程号，建议同时核对这个进程是 python。

模型：
- `run --model <provider/model>` 把 text、review、code 三个角色都设成它，任务配置 `agent_models` 里给单个智能体的指定仍然生效。面板的“模型”下拉框列出 Rainy 里配好的模型，选了就带这个参数，选“按 task.toml”就不带。
- 用 rainy 后端时，如果某个角色（或 `agent_models` 里某个智能体）的模型名不是 `provider/model` 写法、Rainy 里也没有这个名字（比如没写 `[models]` 时的默认值 sonnet、opus），就改用 Rainy 里设为默认的模型（`op: "models"` 里 `default` 为 true 的那个），并在 `run.log` 里写一行说明。所以用户什么都不配，也能从面板跑起来。要换却没有默认模型，或者取模型列表失败，运行以 `paused_error` 停下，`result.reason` 写明原因。
- `doctor` 按同样的规则取模型，再用 `op: "models"`（3.4 节）核对：在不在、有没有存密钥、价格是否已知、推理档位支不支持。
- 任务配置里写模型的示例：

```toml
[backend]
kind = "rainy"            # rainy_cmd 留空：由 Rainy 启动时用 RAINY_AGENT_EXE

[models]                                 # 以下为示例，按用户在 Rainy 里配好的模型填
text = "anthropic/claude-sonnet-5-5"     # 局限、想法、规划
review = "<另一家的 provider/model>"      # 评审类，建议用和写作不同家族的模型，减少自评偏差
code = "anthropic/claude-opus-5-5"       # 编码、实验、写论文

[budget]
total_usd = 0          # 自定义或中转模型拿不到价格时，用 token 预算
total_tokens = 2e8
```

查新检索、论文全文（仅 arXiv）、参考文献核验都有只用标准库的内置实现（`autosci/literature.py`）。用户想换成自己的脚本时，写在用户级配置 `~/.autosci/config.toml`（或环境变量 `AUTOSCI_CONFIG` 指向的文件）的 `[paths]` 里；`skills_dir`（科研方法文档）没配置时提示词不引用。代码里不含任何个人路径。

## 3. `RainyAgent.exe --rainy-run`

一次调用就是一个智能体的完整一轮：模型可以多步使用工具，直到通过“提交结果”工具交出结构化结果，或碰到上限。这条路径直接跑 Rainy 的智能体循环，不经过 MCP 的 subagent 工具。

### 3.1 请求（stdin，一个 JSON 对象，UTF-8）

| 字段 | 类型 | 说明 |
|---|---|---|
| `version` | int | 协议版本，目前为 1 |
| `op` | string | `"run"`（默认，省略即是）或 `"models"`（见 3.4）。下面的字段都只对 `run` 有意义 |
| `cwd` | string | 工作目录（绝对路径） |
| `addDirs` | string[] | 额外的只读目录（绝对路径）。智能体要读的产物、论文、技能文件都在这些目录里 |
| `prompt` | string | 本次任务（用户消息） |
| `appendSystemPrompt` | string \| null | 追加的公共规则（安全底线、评测约定、研究方法），每次调用都会带 |
| `model` | string | `provider/model`，Rainy 设置里的写法 |
| `mode` | `"read"` \| `"auto"` | 见 3.2 |
| `schema` | object \| null | JSON Schema（3.5 节的子集）。非空时 Rainy 提供一个“提交结果”工具，参数就是这个 schema；后端校验，不合格就把错误告诉模型让它重交；最终结果放在响应的 `result` |
| `maxCostUsd` | number \| null | 本次花费上限（只在 Rainy 价格表认识该模型时生效） |
| `maxTokens` | number \| null | 本次等效 token 上限，口径和 autosci 账本相同：输入 + 缓存写入 + 输出 + 0.1 × 缓存读取 |
| `maxSteps` | int \| null | 本次模型轮数上限；null 或 0 用 Rainy 默认（`read` 40，`auto` 200）。autosci 的 `backend.max_steps.<档位>` 为 0 时传 null |
| `maxMinutes` | number \| null | 本次墙钟时间上限（分钟，可以是小数），由 Rainy 自己计时；null 或 0 用默认 30 分钟。autosci 传 `timeouts.<档位>` 秒数除以 60 |
| `web` | bool | 默认 false。为 true 时加上联网工具 `web_search` 和 `web_fetch`，两种模式都一样。这两个工具要用 DeepSeek 的密钥：Rainy 里没有存了密钥的 DeepSeek 模型时一个都不提供，并在 `warnings` 里说明。autosci 目前只给查新智能体开 |
| `effort` | string \| null | 推理强度：`off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max`。模型没有这一档时用最接近的档位；Rainy 里没设推理档位的模型（`op: "models"` 里 `reasoning` 为空）不支持推理，effort 被忽略。这两种情况都在 `warnings` 里说明（`off` 不说明）。null 用用户在 Rainy 里的默认 |
| `resume` | null | v1 必须为 null，非 null 直接报错。留作以后让工程智能体接着编码智能体的上下文干 |

### 3.2 两种模式能做什么

- `read`：只有读文件、列目录、搜索文本的工具（`web` 为 true 时加联网工具），不能写文件、不能执行命令。可读范围是 `cwd` 和 `addDirs`。
- `auto`：Rainy 的“完全自动”。文件工具只能写 `cwd` 里的文件；可读 `cwd`、`addDirs` 和 Rainy 存放超长工具输出的目录。**shell 命令不在沙箱里**，命令本身可以读写 `cwd` 以外的位置。

所以编码类智能体能不能改受保护文件、能不能动工作区以外的东西，不能靠工具权限来保证。autosci 的防线是事后核验：受保护文件在基线复现后记下 SHA-256，每次评测前后核对，改动即判违规并恢复；每个想法的代码改动都是 git 提交，审计时逐段对照基线的 diff。这和 claude 后端的 `bypassPermissions` 模式处境相同。建议让编码智能体在专用目录、专用账户、虚拟机或实验服务器上运行，不要在存有重要资料的电脑上无人值守地跑。

系统提示由三部分组成：Rainy 的基础工具说明、`cwd` 下的 `AGENTS.md`（若有）、`appendSystemPrompt`。不加载 Rainy 的全局提示词和项目记忆。注意 `cwd` 是想法的工作区，基线仓库自带的 `AGENTS.md` 会被读进去。

### 3.3 响应（stdout，最后一行是一个 JSON 对象）

| 字段 | 类型 | 说明 |
|---|---|---|
| `version` | int | 协议版本，目前为 1 |
| `result` | object \| null | 按 schema 校验过的结构化结果；没有 schema 或没交出时为 null |
| `text` | string | 模型最后的文字回复 |
| `usage` | object | `{"input": int, "output": int, "cacheRead": int, "cacheWrite": int}` |
| `costUsd` | number \| null | 价格表不认识该模型时为 null |
| `sessionId` | string | Rainy 内部的会话 id。无界面调用不出现在 Rainy 的对话列表里。请求被拒时为空串 |
| `transcriptPath` | string \| null | 本次调用完整记录（每一步的工具调用和输出）的文件路径，在 Rainy 数据目录的 `native-home/runs/` 下。请求被拒或记录文件建不起来时为 null。autosci 记进 `ledger.jsonl` 和 `call_end` 事件，面板用它打开记录 |
| `stopReason` | string | `submitted`（交了结果）/ `end_turn`（没有 schema 时正常结束）/ `budget`（碰到花费或 token 上限）/ `steps`（碰到轮数上限）/ `timeout` / `cancelled` / `error` |
| `error` | string \| null | 出错说明。给了 schema 但模型被催两次仍不交结果，也是 `stopReason: "error"` 加说明 |
| `warnings` | string[] | 不影响运行的提醒：推理档位换成了最接近的或被忽略、`web` 没有可用的联网工具、模型没有价格所以 `maxCostUsd` 不生效、`AGENTS.md` 读不了 |
| `model` | string | 实际用的 `provider/model` |
| `effort` | string \| null | 实际用的推理档位，模型不支持推理时为 null |
| `steps` | int | 模型轮数 |
| `toolCalls` | int | 工具调用次数 |

请求被拒（坏请求、未知模型、schema 不合格等）时只有前 10 个字段，`stopReason` 为 `error`，`warnings` 为空数组。

退出码：只要写出了响应 JSON 就以 0 退出，失败原因看 `stopReason` 和 `error`；非 0 只表示连响应都没写出来。反过来不成立：安装程序结束正在跑的调用时，没有响应，退出码却是 0。所以 autosci 以有没有响应 JSON 为准，没有就算这次调用失败并重试。5.0.13 起，每个 `--rainy-run` 进程运行期间持有命名互斥量 `Local\RainyAgentRun`，有调用在跑时 Rainy 里的“重启并安装”会被拒绝；用户手动运行安装包时，正在跑的调用仍会被结束。超时由 Rainy 按 `maxMinutes` 处理；Rainy 用作业对象保证退出时后台子进程一起结束。autosci 这边另设 `maxMinutes` 加 2 分钟的硬超时作兜底。

autosci 的判定：退出码非 0、没有响应 JSON、`error` 非空、`stopReason` 为 `error`/`timeout`/`budget`/`steps`/`cancelled`，或给了 schema 但 `result` 不是对象，都算这次调用失败；失败会按配置重试（默认 2 次），每次重试前先看有没有暂停请求，有就以 `paused_user` 结束；重试完仍失败则整次运行以 `paused_error` 暂停，重跑即续。`warnings` 不算失败：每次调用的提醒都记进 `ledger.jsonl` 和 `call_end` 事件，`run.log` 里同一条提醒只写第一次。

### 3.4 `op: "models"`

请求 `{"version": 1, "op": "models"}`，响应最后一行：

```json
{"version": 1,
 "models": [{"model": "anthropic/claude-sonnet-5-5", "default": true, "local": false, "hasKey": true,
             "priceKnown": true, "reasoning": ["off", "low", "medium", "high", "max"]}],
 "webSearch": true, "error": null}
```

每项模型：
- `model`：请求里可以直接用的 `provider/model`；
- `default`：是不是用户在 Rainy 里选中的模型；
- `local`：本地模型，不需要密钥；
- `hasKey`：可以调用（本地模型，或这个提供方存了密钥）；
- `priceKnown`：价格表认识它，不认识时 `costUsd` 为 null，`maxCostUsd` 不生效，预算要改用 token；
- `reasoning`：这个模型支持的推理档位，空数组表示不支持推理。

顶层的 `webSearch` 表示 `web: true` 时有没有联网工具（Rainy 里有没有存了密钥的 DeepSeek 模型）。

`autosci doctor --backend rainy` 用它做检查，先按第 2 节的规则替换不是 `provider/model` 写法的模型名：
- 给了 `--task` 时，逐个核对任务要用的模型：在不在、能不能调用、价格是否已知，配置的推理档位这个模型支不支持；查新要联网而 `webSearch` 为 false 时也会提示。
- 没给 `--task` 时，列出所有模型。
- 最后用 text 角色的模型（带 `--code` 时用 code 角色的）试调用一次。没写 `[models]` 也没给 `--model` 时，就是 `default` 为 true 的那个。

`run` 用 rainy 后端时，启动时也调一次 `op: "models"`，用来替换模型名。

### 3.5 JSON Schema 子集

Rainy 只接受这些关键字：`type`、`properties`、`required`、`items`、`enum`、`minimum`、`maximum`、`additionalProperties`，以及不参与校验的 `description`、`title`、`default`。顶层必须是 `{"type": "object", ...}`。别的关键字（`$ref`、`oneOf`、`anyOf`、`allOf` 等）一律拒绝：请求直接以 `stopReason: "error"` 返回，`error` 里写明出问题的位置，例如 `` schema: /x: `anyOf` is not supported ``。

autosci 的 25 个智能体的 schema 顶层都是对象，只用了前七个关键字（见 `autosci/agents.py`，`tests/test_rainy_protocol.py` 会检查）。

### 3.6 进度（stderr，每行一个 JSON）

每行 `{"t": 秒级时间戳, "kind": ..., ...}`，常见的 kind：

| kind | 其他字段 |
|---|---|
| `start` | `sessionId`、`model`、`effort`、`mode`、`transcriptPath` |
| `tool` | `name`，以及截短后的 `args` |
| `toolError` | `name`、`text`（截短） |
| `usage` | `step`、`usage`、`costUsd` |
| `text` | `text`（模型这一轮说的话，截短） |

autosci 目前不实时显示这些行，排查看 `transcriptPath`（账本里每次调用都有）。Rainy 没写出响应 JSON 就退出时，autosci 从 `start` 行取 `sessionId` 和 `transcriptPath`，并把 stderr 的末尾当作错误说明写进日志。

### 3.7 并发

autosci 目前串行调用，同一时间只有一个 `--rainy-run` 进程。以后并行跑多个想法时，同时最多 4 个。

## 4. run 目录（面板读取）

所有文件 UTF-8。面板只读，唯一会写的是 `control.json`。

| 路径 | 内容 |
|---|---|
| `state.json` | 整体状态，结构见 4.1。每次变化后原子替换（先写 `.tmp` 再改名），读到的总是完整 JSON |
| `run.log` | 人读的进度日志，一行一条，`[月-日 时:分:秒] 内容` |
| `events.jsonl` | 结构化事件流，见 4.2，只追加 |
| `ledger.jsonl` | 每次智能体调用一行，见 4.3，只追加 |
| `control.json` | 面板写 `{"pause": true}` 请求暂停。编排程序在每次智能体调用（包括失败后的每次重试）和每次评测之前检查，看到后以 `paused_user` 结束进程；正在进行的调用或评测会先做完。重试中途暂停不算这次调用失败，续跑时从头重做这次调用。继续：重新执行同一条 `run` 命令 |
| `calls/NNNN_<智能体>.prompt.md` / `.json` | 每次调用的完整提示词和输出，`NNNN` 与事件里的 `stem` 对应 |
| `artifacts/` | 中间产物：`problem.md`、`paper.md`、`diagnosis.md`、`limitations.json`、`traces.json`、`ablation_*.json`、`reviews_v*.json`、`audit_report.json`、`eval_logs/`、`diffs/` |
| `ws/` | 各想法的代码工作区（每个都是本地 git 仓库，基线打了 `autosci-baseline` 标签） |
| `paper_v<N>/` | 第 N 版论文（`main.tex`、`references.bib`、`figures/`、`revision_notes.md`） |
| `final/` | 结束时导出：`summary.md`（中文总结）、`paper/`、`code/`、`reports/` |

### 4.1 `state.json`

```jsonc
{
  "schema": 1,
  "stage": "想法实验与进化",            // 当前阶段的中文名
  "pid": 12345,                          // 编排程序进程号
  "created": 1796700000.0, "updated": 1796700100.0,
  "result": {"status": "done", "reason": ""},   // 运行结束后才有，续跑开始时去掉。status：done / stopped / paused_budget / paused_error / paused_user
  "info": {
    "task": "toy-noisy-labels",
    "contract": {                        // 评测约定
      "subset_cmd": "...", "full_cmd": "...", "metrics_file": "results/metrics.json",
      "primary_metric": "mean_acc", "higher_is_better": true,
      "protected": ["data.py", "eval_protocol.py"], "sota_reported": [{"metric": "...", "value": 0.9, "source": "Table 2"}]
    },
    "baseline": {"subset": {"指标": 数值}, "full": {"指标": 数值}},
    "best": {"id": "S0_1", "ws": "...", "metrics": {"指标": 数值}},
    "paper_v0": {"dir": "...", "scores": [6, 8], "meta": "accept", "best": "S0_1"},
    "audit": {"I1_复现核验": true, "I2_规范核验": true, "I3_参考文献核验": true, "I4_方法代码一致": true}
  },
  "ideas": {
    "S0_1": {
      "id": "S0_1", "origin": "seed",    // seed / evolved / refined
      "parents": [],
      "idea": {"title": "...", "claim": "...", "mechanism": "...", "...": "..."},
      "novelty": {"novelty_score": 8, "verdict": "novel", "closest_work": "...", "overlap": "..."},
      "status": "good",                  // pending / good / bad / violation / duplicate
      "reason": "...", "feedback": "...",
      "subset": {"指标": 数值}, "full": {"指标": 数值}, "ws": "..."
    }
  },
  "steps": {}                            // 内部断点记录，面板不要依赖
}
```

指标字典是展平后的：`{"datasets/blobs_asym/acc_mean": 0.84, "mean_acc": 0.935}`。

### 4.2 `events.jsonl`

每行 `{"t": 秒级时间戳, "kind": ..., ...}`：

| kind | 其他字段 |
|---|---|
| `stage` | `stage` |
| `call_start` | `key`、`agent`、`mode`、`model`、`stem` |
| `call_end` | `key`、`agent`、`stem`、`cost_usd`（可为 null）、`usage`、`session_id`、`transcript`（rainy 后端的 `transcriptPath`，其他后端为空）、`steps`（模型轮数）、`warnings`（后端提醒，字符串数组）、`seconds` |
| `eval` | `key`、`ok`、`primary`、`violation`（受保护文件被改时为列表）、`seconds`、`where` |
| `idea` | `id`、`status`、`reason` |
| `result` | `status`、`reason` |

### 4.3 `ledger.jsonl`

每行：`t`、`key`、`agent`、`model`、`cost_usd`（可为 null）、`usage`（`input`/`output`/`cache_read`/`cache_write`）、`seconds`、`is_error`、`stop_reason`、`session_id`、`transcript`、`steps`、`warnings`、`stem`。重试的每一次都各占一行。

预算按两样记：美元（模型有价格时）和等效 token（输入 + 缓存写入 + 输出 + 0.1 × 缓存读取）。任一超过 `budget.total_usd` / `budget.total_tokens`（0 表示不限）就以 `paused_budget` 暂停。

## 5. 以后：rainy 执行器

Rainy 把 `experiments.start/list/stop/tail` 和 GPU 状态开放到同一个无界面入口后，autosci 加一个 `compute.runner = "rainy"`。执行器需要的操作：

| 操作 | 输入 | 输出 |
|---|---|---|
| 同步工作区到目标 | 目标（本机 / WSL / SSH 配置名）、本地目录、远端目录 | 远端路径 |
| 启动实验 | 目标、`cwd`、`command`、`cudaVisibleDevices`（或 auto）、`env`、`logPath`、`name` | 实验 id |
| 查询 | 目标、实验 id | 状态（running / done / failed / killed）、退出码 |
| 日志末尾 | 目标、实验 id、行数 | 文本 |
| 停止 | 目标、实验 id | — |
| 取回文件 | 目标、远端路径、本地目录 | — |
| GPU 状态 | 目标 | 每张卡的利用率、显存、占用进程 |

建议也走 `--rainy-run` 的 `op` 字段，例如 `{"version": 1, "op": "experiment_start", ...}`。autosci 现有的 `ServerHubRunner` 就是这套流程（上传 → 后台启动 → 轮询 → 取回指标文件），换成 Rainy 的接口即可。

未确认：Rainy 的远程后端目前有没有“同步工作区”和“取回文件”这两种传输操作。没有的话，这一节要等它们补上才能做。

## 6. 查新怎么联网

查新智能体（`novelty_checker`）的检索有两路：
1. 编排程序先自己检索，把结果放进提示词：默认用内置的 OpenAlex + arXiv 检索；用户配置了 `[paths].search_papers` 时用该脚本。这一路不依赖后端的联网工具。OpenAlex 对不带密钥的请求按出口 IP 共享每日免费额度，用完后只剩 arXiv 的结果；用户可以把自己的免费密钥放进环境变量 `OPENALEX_API_KEY`。请求头只带 `autosci/<版本>`，不带邮箱。
2. 智能体自己搜：请求里 `web` 为 true，Rainy 里有存了密钥的 DeepSeek 模型时有 `web_search` 和 `web_fetch`；没有就两个都没有，查新只能靠第 1 路的结果和模型已有的知识。`doctor --task` 会提示这种情况。

## 7. 已定事项（2026-12-08）

- autosci 放进 Rainy 仓库顶层 `autosci/`，随 Rainy 按 GPL-3.0-only 公开，不单独设版本号（`__version__` 由打包脚本写入 Rainy 版本）。由 Rainy 会话复制和提交，复制时排除 `runs/`、`results/`、`__pycache__/`、`*.pyc`。本文跟着 autosci 放在 `autosci/docs/`。
- Rainy 这边：`NOTICE` 第 1 节加上 `autosci/`；CI 加一步 `python -m unittest discover -s autosci/tests`；`optional-modules` 加 id 为 `autosci` 的条目。这三项和 `--rainy-run` 一起进 5.0.13。面板做成中英双语。
- 运行时输出（日志、报告、提示词）暂时只有中文，以后再做双语；README 有英文 `README.md` 和中文 `README.zh.md`。
- `--rainy-run` 已在 Rainy main 分支实现（提交 b1dc136556），正式版要等 5.0.13 发布。联调用调试版时，要么带 `--user-data-dir <临时目录>`，要么给 autosci 进程单独设 `APPDATA` 指向临时目录，不能读写用户的真实配置。同日已用调试版加假模型服务联调：`doctor` 的两种模式、模型和推理档位核对、提醒的显示，以及完整 `run` 在模型不交结果时的重试和暂停都正常。
