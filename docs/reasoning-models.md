# Reasoning levels per model

The composer, Settings and Host share [one set of rules](../native/crates/protocol/src/models/reasoning.rs).
The endpoint, protocol and full model ID all matter. For example, Moonshot and Alibaba Cloud expose different
controls for `kimi-k3.1-pro`. The [Host](../native/crates/host/src/agent/llm/) encodes the selected level for
that route. External agents supply their own model capabilities.

The tables describe Rainy's behavior. **Start** is the level Rainy resolves when the chat and profile have no
explicit choice. It usually follows the provider default. Recommendations, preset overrides and approximations
are called out separately. An omitted parameter can behave differently from an explicit level.

**Use model default** leaves the profile's thinking level unset. Rainy resolves the starting level when
selecting a known model. An unknown model with no explicit setting sends no reasoning parameters. When
switching models, the desktop keeps the last 128 previous selections in memory, keyed by execution target,
chat or draft, provider and model. The current selection remains in the chat as before.

## Levels

| Level | Typical wire value | 中文 | English |
|---|---|---|---|
| `off` | `none` or a disabled switch | 关闭 | Off |
| `minimal` | `minimal` | 极低 | Minimal |
| `low` | `low` | 低 | Low |
| `medium` | `medium` | 中 | Medium |
| `high` | `high` | 高 | High |
| `xhigh` | `xhigh` | 超高 | Extra high |
| `max` | `max` | 最高 | Max |

- `low … max` includes low, medium, high, xhigh and max. A switch stores “on” as `high` and displays 开启 (On).
  Fixed reasoning models have no adjustable level. Rainy omits the control field for those models.
- An exact match wins, followed by a provider alias, then the nearest supported non-off level (stronger on ties).
  An unsupported `off` falls back to the weakest available level. Side requests such as commit messages and
  inline completions also use off or the weakest level.
- For compatibility with 3.x and 4.0–4.2, `thinking` in settings and chat files stays within off, low, high and max.
  From 4.3 onward, Rainy stores minimal as low and medium or xhigh as high, keeping the precise value in the
  optional `thinkingLevel` field. It honors that field only while the two values agree under this mapping.

## Where the level goes

| Protocol | Request fields |
|---|---|
| Chat Completions | `reasoning_effort` for named levels. Some services also take a switch or use a different field, listed below. |
| Responses | `reasoning.effort`. Standard requests with reasoning enabled ask for `summary: auto` and include `reasoning.encrypted_content`. Direct Moonshot, MiniMax and graded StepFun requests send only the effort in `reasoning` and omit the include. |
| Anthropic Messages | `output_config.effort` for named efforts, `thinking.type` for switches, `thinking.budget_tokens` for budget models. Claude can also carry effort in a message. |

On Chat Completions, a local or unknown endpoint can use the profile's `openai`, `deepseek` or `qwen` format.
Budget-only models keep their budgets over Messages, DashScope Chat and OpenRouter Chat. On other routes
Rainy retains only the available on/off states. An ungraded “on” sent as `reasoning_effort` uses `high`.

## Families

### xAI Grok

| Models | Levels | Start |
|---|---|---|
| grok-5-beta | low, medium, high, max | medium |
| grok-4.7, grok-4.6 | low, medium, high, xhigh | high |
| grok-4.5, grok-build-latest | low, medium, high | high |
| grok-4.3 | off, low, medium | low |
| grok-4.20 reasoning and multi-agent | fixed reasoning | — |
| grok-3, non-reasoning variants | no control | — |

Rainy uses the [reasoning guide](https://docs.grok.com/developers/model-capabilities/text/reasoning)
where the [4.3 model page](https://docs.grok.com/developers/models/grok-4.3) lists extra values.
4.5 treats xhigh as high. On 4.20 multi-agent, effort changes the number of agents.
Rainy leaves effort unset on xAI's [deprecated Messages endpoint](https://docs.grok.com/developers/rest-api-reference/inference/legacy).

### Ant Ling and Ring (百灵)

| Models | Levels | Start |
|---|---|---|
| Ling 3.0 Tiny, Flash and Flash VL, 3.1 Flash, 3.2 Air and Flash, 3.3 Flash | off, on | on |
| Ling 1T, 2.5 and 2.6 | no control | — |
| Ring-2.6-1T | high, xhigh | high |
| Ring-1T, Ring-2.5-1T | fixed reasoning | — |

Ling uses `thinking.type` (`enabled` or `disabled`) on [Chat](https://developer.ant-ling.com/en/docs/api-reference/chat/openai/)
and [Messages](https://developer.ant-ling.com/zh-CN/docs/api-reference/chat/anthropic/). On the official endpoint,
Rainy limits the 3.3 Flash switch to Chat and offers no Responses controls. [Local Ling](https://huggingface.co/inclusionAI/Ling-3.3-flash)
uses `chat_template_kwargs.enable_thinking` by default. The [Ring effort rules](https://developer.ant-ling.com/en/docs/tutorials/effort)
remain available for saved profiles and other deployments after [retirement](https://developer.ant-ling.com/en/docs/models/deprecation/).

### StepFun (阶跃星辰)

| Models | Levels | Start |
|---|---|---|
| step-5 | low … max | high |
| step-5-preview, step-3.7-flash | low, medium, high | medium |
| step-3.5-flash-2603 | low, high | high |
| step-3.5-flash, step-3 | fixed reasoning | — |

StepFun [recommends](https://platform.stepfun.ai/docs/en/guides/developer/reasoning) high for everyday Step 5
tasks and medium for the three-level models. Rainy chooses high on the 2603 snapshot. These are starting
points. [Chat](https://platform.stepfun.ai/docs/en/api-reference/chat/chat-completion-create),
[Messages](https://platform.stepfun.ai/docs/en/api-reference/chat/messages-create) and
[Responses](https://platform.stepfun.ai/docs/en/api-reference/responses/responses-create) use the named effort
fields above. Direct StepFun Responses uses plain assistant messages and omits reasoning history and the
prompt cache key for these graded models. The DashScope route caps Step 5 at high.

### MiniMax

| Models | Levels | Start |
|---|---|---|
| MiniMax-M4, M4-Highspeed, M3.1-Flash | low … max | max |
| MiniMax-Internal-Model (Messages and Responses) | low … max | max |
| MiniMax-M3 | off, on | on for Chat, off for Messages and Responses |
| MiniMax-M2 series | fixed reasoning | — |
| DeepSeek-Flash hosted by MiniMax | off, low … max | high |

[MiniMax M3](https://platform.minimax.cn/docs/guides/text-models-matrix) accepts a switch without depth
control. Chat and Messages use `thinking.type` of `adaptive` or `disabled`. For [Responses](https://platform.minimax.io/docs/api-reference/responses-create)
Rainy encodes on as `reasoning.effort=high` and off as `none`. The provider documents the off behavior
but gives no specific on value for M3. The other [graded models](https://platform.minimax.io/docs/guides/text-generation)
use named effort fields.

### Moonshot Kimi

| Models | Levels | Start |
|---|---|---|
| kimi-k3.2-flash | low … max | max |
| kimi-k3, kimi-k3.1-pro, kimi-k3.1-pro-highspeed | low, high, max | max |
| kimi-k2.7-code, kimi-k2-thinking, kimi-thinking-preview | fixed reasoning | — |
| kimi-k2.5, kimi-k2.6 | off, on | on |
| Other K2, kimi-latest, moonshot-v1 | no control | — |

[K3](https://platform.kimi.com/docs/guide/use-reasoning-effort) takes only the effort field.
[K2.5 and K2.6](https://platform.kimi.com/docs/api/chat) use `thinking.type` on Chat and Messages.
Local Chat deployments of those two models use `chat_template_kwargs.thinking` by default.

The [Kimi Code subscription endpoint](https://www.kimi.com/en/help/kimi-code/models) uses short IDs.
On `/coding/`, `k3.2-flash`, `k3.1-pro`, `k3.1-pro-highspeed`, `k3` and `k3-256k` offer low, high (default)
and max. `kimi-for-coding` starts at max. `kimi-for-coding-highspeed` has fixed effort. Rainy leaves out
off because the endpoint would reject it or route the request to a different model.

### DeepSeek

The [official service](https://api-docs.deepseek.com/guides/thinking_mode/) offers off, low, high and max for
DeepSeek Flash and V4 Pro. It defaults to high. The Rainy Flash preset explicitly selects max. Chat uses
`thinking.type` and `reasoning_effort`, Messages uses `thinking.type` and `output_config.effort`, and
Responses uses `reasoning.effort` (off is `none`). Rainy maps minimal to low and both medium and xhigh to high.
R1 on other hosts has fixed reasoning. See the MiniMax and DashScope sections for hosted variants.

### Qwen

| Models | Levels | Start |
|---|---|---|
| Qwen4 Max and 35B-A3B | off, low, high, xhigh | high |
| Qwen3.8, qwen3.6-flash on Chat | off, low, medium, xhigh | xhigh |
| Qwen3.8 2.4T-A95B | low, medium, xhigh. DashScope Responses also has off | xhigh |
| Qwen3.7 Max Preview and 2026-05-17 | low, medium, high by budget | high |
| Other hybrid Qwen3–3.7, including 3.7 Max 2026-05-20 and 2026-06-08 | off, low, medium, high by budget | high |
| qwen-plus, qwen-flash, qwen-turbo | same budgets | off |
| QwQ, QVQ, Qwen3 Thinking | fixed reasoning | — |
| Qwen3 Instruct, Qwen3 Coder, qwen-max, Qwen2 | no control | — |

Rainy uses 4,096 and 16,384 tokens as its low and medium budgets. High leaves the budget to the model.
[DashScope](https://help.aliyun.com/zh/model-studio/qwen-api-via-openai-chat-completions) accepts either
`thinking_budget` or `reasoning_effort` in a request. Qwen3.8's explicit xhigh can allow 262,144 tokens,
while omitting both parameters can leave the limit at 131,072.

### Alibaba Cloud Model Studio (DashScope / 百炼)

Use the full deployment ID. [Chat](https://help.aliyun.com/zh/model-studio/qwen-api-via-openai-chat-completions)
normally sends `enable_thinking` only when a model supports off. MiniMax/MiniMax-M3 uses `thinking.type`
instead. Compare [model availability](https://help.aliyun.com/zh/model-studio/deep-thinking/) and the
[Responses reference](https://help.aliyun.com/zh/model-studio/compatibility-with-openai-responses-api).

| Deployment | Levels | Start |
|---|---|---|
| `kimi-k3.1-pro` | off, low, medium, high, max | max |
| `kimi-k3` | off, low, high, max | max |
| `kimi/kimi-k3`, `kimi/kimi-k3.1-pro` and its highspeed variant | max only | max |
| `kimi-k2.5`, `kimi-k2.6` | off, on | off (on with the `kimi/` prefix) |
| `stepfun/step-5`, `stepfun/step-5-preview`, `stepfun/step-3.7-flash` | low, medium, high | high for Step 5, medium for the others |
| `antdigital/ling-3.1-flash`, `antdigital/ling-3.2-air`, `xing/xing4.1-preview` | off, on | on |
| `glm-5.4`, `glm-5.3`, `glm-5.3-prime` | low, high, max | max |
| `glm-5.2`, `glm-5.2-fast-preview`, `deepseek-v4-pro` | off, high, max | high for Chat and Responses, max for Messages |
| `glm-5.1`, `glm-5` on Chat | off, high, xhigh | high |
| `siliconflow/deepseek-v3.2`, `vanchin/deepseek-v3.2-think`, either provider's V3.1 Terminus | off, on | off |

For `deepseek-v4-pro`, a saved xhigh resolves to max. Four-level V4 snapshots such as `deepseek-v4-pro-0813`
resolve xhigh to high on Chat and max on DashScope Responses.

### Anthropic Claude

| Models | Levels | Start | Messages mode |
|---|---|---|---|
| Opus 5.6, Sonnet 5.6, Opus 5.5, Haiku 5.5 | low … max | medium | per-message effort |
| Fable and Mythos 5.2 and 5.1, Opus 5, Sonnet 5.5 | low … max | high | per-message effort |
| Fable 5, Mythos 5 | low … max | high | adaptive |
| Sonnet 5 | off, low … max | high | adaptive |
| Opus 4.8, 4.7 | off, low … max | off | adaptive |
| Opus and Sonnet 4.6 | off, low, medium, high, max | off | adaptive |
| Older supported Claude 4 and 3.7 models | off, low, medium, high, max | off | budgets of 2,048, 8,192, 16,384 and 32,768 tokens, subject to the output limit |

[Anthropic](https://platform.claude.com/docs/en/build-with-claude/effort) defaults to medium for the first row.
Rainy's Opus and Haiku 5.5 presets select high. With [per-message effort](https://platform.claude.com/docs/en/build-with-claude/effort-per-message),
the top-level effort stays high for prompt caching and the final effort message sets the active level.
Rainy keeps adaptive thinking on in that mode. Opus and Sonnet 5.6 reject `thinking.type=disabled`.
Anthropic's [OpenAI compatibility endpoint](https://platform.claude.com/docs/en/cli-sdks-libraries/libraries/openai-sdk)
ignores `reasoning_effort`, so Rainy exposes Claude effort on the official service only over Messages.

### OpenAI

| Models | Levels | Start |
|---|---|---|
| gpt-6.3-astra | low … max on Responses, low through xhigh on Chat | medium |
| gpt-6.2-astra, gpt-6.2-sol, gpt-6.1-sol, gpt-6-astra | low … max | medium |
| gpt-6.1-terra, gpt-6-sol, gpt-6-luna, gpt-5.6 | off, low … max | medium |
| gpt-5.5 | off, low through xhigh | medium |
| gpt-5.5-pro | medium, high, xhigh | high |
| gpt-5.4-pro, gpt-5.2-pro | medium, high, xhigh | medium |
| gpt-5.4 including mini and nano, gpt-5.2 | off, low through xhigh | off |
| gpt-5.3-codex | low through xhigh | medium |
| gpt-5.1 | off, low, medium, high | off |
| gpt-5, gpt-5-mini, gpt-5-nano | minimal through high | medium |
| gpt-5-pro | high only | high |
| o-series, gpt-oss | low, medium, high | medium |
| gpt-4.1, gpt-4o, gpt-5-chat, chat-latest | no control | — |

[OpenAI](https://developers.openai.com/api/docs/guides/reasoning) documents that GPT-6.2 Astra and Sol
reject `none` and GPT-6.3 Astra can reject `max` on Chat. Use Responses for tool calls on GPT-6 Astra and
6.1 Sol. For [models](https://developers.openai.com/api/docs/models) lacking an explicit default,
Rainy uses the starting point of the matching family.

### Google Gemini

| Models | Levels | Start |
|---|---|---|
| gemini-4-neon, gemini-4-hydrogen | low through xhigh | high |
| gemini-helium | minimal through xhigh | high |
| gemini-4-carbon, gemini-3.8-flash | low, medium, high | medium |
| gemini-3.6-flash | minimal through high | medium |
| gemini-3.5-flash-lite, gemini-3.1-flash-lite | minimal through high | minimal |
| gemini-3.1-flash-lite-image | minimal, high | minimal |
| gemini-3-flash-preview | minimal through high | high |
| gemini-3.1-pro-preview | low, medium, high | high |
| gemini-3-pro-preview | low, high | high |
| gemini-2.5-pro | low, medium, high | medium approximates dynamic thinking |
| gemini-2.5-flash | off, low, medium, high | medium approximates dynamic thinking |
| gemini-2.5-flash-lite | off, low, medium, high | off |

The [OpenAI-compatible endpoint](https://aistudio.google.com/docs/openai#thinking) uses `reasoning_effort`.
[Minimal](https://aistudio.google.com/docs/thinking#thinking-levels) can still involve thinking.
Multi-step tool calls on newer Gemini models require [thought signatures](https://aistudio.google.com/docs/thought-signatures).
Rainy's Chat reader does not yet replay `tool_calls[].extra_content.google.thought_signature`.

### Zhipu GLM

| Models | Levels | Start |
|---|---|---|
| GLM-5.4, 5.3 including Flash | low, high, max | max |
| GLM-5.2 | off, high, max | max |
| GLM-5.1, 5, 4.5–4.7 | off, on | on |

[GLM Chat](https://docs.z.ai/api-reference/llm/chat-completion) uses `thinking.type` and sets
`clear_thinking=false` when on. The graded models also take `reasoning_effort`.
[5.4 and 5.3](https://docs.z.ai/guides/capabilities/thinking-mode) always think.

### Other services

| Service | What Rainy sends on Chat |
|---|---|
| [Mistral](https://docs.mistral.ai/resources/release-notes/2026-10-29-mistral-large-4-reasoning-effort-update) | Large 4 accepts low, medium or high and defaults to high. Small Latest and Medium 3 use off or high, starting at high. Magistral has fixed reasoning. |
| [OpenRouter](https://openrouter.ai/docs/guides/best-practices/reasoning-tokens) | The underlying model's levels as `reasoning.effort`, `reasoning.enabled` for on, `reasoning.max_tokens` for budgets |
| [Together AI](https://docs.together.ai/docs/inference/chat/reasoning) | `reasoning.enabled` for switches, `reasoning_effort` for gpt-oss |
| [Cerebras](https://inference-docs.cerebras.ai/capabilities/reasoning) | `reasoning_effort`. Qwen3.8-27B uses off, low, medium or high, starting at high |
| [NVIDIA NIM](https://docs.nvidia.com/nim/large-language-models/1.12.0/reasoning-model.html), local Qwen format | `chat_template_kwargs.enable_thinking`. Local models with named levels also send `reasoning_effort` |
| [Cloudflare Workers AI](https://developers.cloudflare.com/workers-ai/configuration/open-ai-compatibility/) | `reasoning_effort` with the model's levels |

### Unknown models

An unknown model without a configured level gets no reasoning parameter. With a configured level Rainy
uses off, low, medium and high for generic Chat and Responses, starting at medium. On an unknown service
using this fallback, off omits the field, so the server's own default applies. Chat's DeepSeek format uses
off, low, high and max. Switch-only formats offer off and on. Unknown Messages models use the Claude
budget choices and start at off. These fallbacks depend on what the server accepts.
