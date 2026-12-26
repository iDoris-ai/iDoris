# MiniCPM-o 5.5 初步评估（2026-12-26）

> 状态：**暂缓**。等官方放出权重，并且有 oMLX（或其他由 iDoris 托管的引擎）能加载的版本之后，再讨论是否接入。
> 现行默认不变：48 GiB 及以上用 MiniCPM5-15B-A2.5B（v0.7.1，#666），16–48 GiB 用 Qwen3-8B。

## 1. 已核实的事实（来源：官方 GitHub，2026-12-26 查阅）

| 项 | 结论 | 来源 |
|---|---|---|
| 发布 | 2026-12-23 发布，面壁智能与 THUNLP 联合推出，定位为「原生全双工全模态智能体模型」 | OpenBMB/MiniCPM-o README |
| 架构 | 35B-A3B MoE；许可 Apache-2.0（代码和权重） | 同上 |
| 可用形态 | **目前只有云端 API**（面壁开放平台 Realtime API）。README 原文：「model weights, code, and deployment guides are coming soon」 | 同上 |
| 端侧内存 | 「42.4 → 7.58 GiB（−82%）」「P95 帧级决策延迟 2.28 → 0.88 s」。前提是他们自研的 LES 2.0 运行时（前瞻专家调度扩展到 prefill），加上分层专家剪枝和混合量化，在 M4 iPad 上测得 | 同上 |
| CPM-o Desktop | 已开源（Apache-2.0，2026-12-25 仍在更新）。前台语音模型和后台任务模型用异步消息总线解耦；后台可经 ACP 接 Claude Code / Codex；语音模型除 MiniCPM-o 外还支持 GPT-Live、Gemini Live、Qwen-Omni Realtime 等 | OpenBMB/CPM-o-Desktop README |
| 隐私 | CPM-o Desktop 自述：「Audio goes to the voice model endpoint you configure. If that endpoint is remote, your audio leaves the machine.」ASR、唤醒词、声纹和数据库默认在本地 | 同上 |

**未核实**：用户贴来的接入指南里，有几处说法（端到端「1 秒以内」、Vibe Coding「几十分钟生成 Harness」、DuFlex Gallery 的细节）部分出自搜狐、知乎等二手文章，只有和官方 README 对得上的部分才算数。跑分（Omni-StreamingEval、FDB v1.5 超过 Doubao-Seed-Realtime 和 GPT-Live）是厂商自报。

## 2. 问题一：16 GB / 24 GB 以下的机器默认用它？——不建议

1. **没有权重**，本地跑不了。
2. **按 oMLX/MLX 的方式加载放不下**。MLX 基本把权重整份放进内存，35B 的 4-bit 约 20 GB 以上（量级与已删除的 Qwen3.6-35B-A3B-OptiQ-4bit 相当，后者实测 24.7 GB）。16 GiB 机器的模型预算约 10.6 GB，24 GiB 约 15.8 GB（docs/13 §8）。7.58 GiB 只有在 LES 一类专用运行时（llama.cpp-omni）里才可能做到，而 iDoris 目前只托管 oMLX（owner 规则：推理引擎只能由 iDoris 托管），要接需要新增一种引擎类型。
3. **长处不对口**。它强在全双工音视频；小内存机器的默认文字对话，用 MiniCPM5-2B 或 Qwen3-8B 就够了。

## 3. 问题二：大内存机器的分工设想——方向对，有两个问题

owner 设想：常驻 MiniCPM-o 5.5 处理图片、视频、语音和全双工交互，以及简单任务；复杂推理、编程和工具调用交给 Qwen4 等重模型。

这正是 CPM-o Desktop 的架构（前台语音模型 + 后台任务模型）。对应到 iDoris 角色：

| 任务 | 模型 |
|---|---|
| 视频、语音、全双工交互 | MiniCPM-o 5.5（新角色，类似 vision/omni） |
| 简单对话和工具调用 | MiniCPM5-15B，或由 o5.5 兼做 |
| 复杂推理和工具调用 | Qwen4-35B-A3B（deep） |
| 编程 | Claude Code / Codex（外部智能体） |

### 3.1 内存：三个模型同时常驻放不下

64 GiB 机器的模型预算约 42 GB：
- Qwen4-35B-A3B 4-bit：约 20–24 GB。本机只有 754 MB 的 DFlash2 草稿模型，主权重约 32 GB 还没下载。
- o5.5 走 MLX：约 20 GB 以上（权重放出后实测）。
- MiniCPM5-15B：约 10.5 GB（8K 上下文估算）。

前两个加起来就已超出预算。现实的组合是 **o5.5 常驻、Qwen4 按需加载**；如果 o5.5 处理简单文字任务足够好，15B 就多余了。如果 LES 版真能压到约 8 GB，才可能三者共存。

### 3.2 协议：全双工是另一套接口

全双工走 WebSocket，双向持续推流音视频，中途可以插入外部事件和 tool_call。iDoris 现在只支持 OpenAI 兼容的一问一答加 SSE 流（契约 1.4.0）。要接全双工，需要：
- 新的接口契约（实时会话、音视频帧、事件），而且要和 Agent24 双方确认；
- 新的引擎托管（LES 运行时，或支持全双工的 oMLX 版本）；
- 隐私判定：摄像头和麦克风数据默认只能在本机处理，不能走云端 API。

这是一个新里程碑，不是改配置能解决的。另外，CPM-o Desktop 和 Agent24 在功能上大量重叠（前台对话、后台任务、子智能体、记忆），由谁当前台要 owner 决定。

## 4. 重新讨论的触发条件与要做的事

**触发条件**：官方放出权重，并且出现 oMLX（或其他可由 iDoris 托管的引擎）能加载的版本。

到时候：
1. 在 M1 Max 64 GB 上实测 MLX 版（和 LES 版，如果有）的内存、首字延迟、帧级决策延迟、吞吐。
2. 根据实测决定：o5.5 用于哪些内存档位；是否替换 MiniCPM5-15B 常驻；是否给 iDoris 加一个全模态角色。
3. 起草全双工接入 iDoris 和 Agent24 的边界方案，双方确认后再开工。

**可选的低成本试验**（未执行，需要 owner 同意）：在本机跑 CPM-o Desktop，任务模型指向 iDoris 的 OpenAI 兼容端点（MiniCPM5-15B），语音模型接面壁云 API，只用不敏感的内容体验「前台说话、后台干活」。语音模型这一侧需要注册账号，音视频会出本机。
