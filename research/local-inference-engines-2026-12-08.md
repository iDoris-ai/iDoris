> **来源与核对**：正文由 Grok CLI 按任务书做网络调研写成（2026-12-08）。Vibe CLI 同时做了同题调研，收集到 15 份原始资料，但最后输出退化成乱码，没有交报告，只用它的原始资料做了交叉参考。Claude 抽查并确认了以下几项：llama.cpp v1.1.1、Ollama v0.40.21、vllm-metal v0.34.0、SGLang v1.0.0、Lemonade v2026.50.7、LocalAI v5.2.0 的版本与日期；llama-server README 里的 `--models-max`、`--models-memory-margin`、`--sleep-idle-seconds` 和默认端口 9931；SiliconBench（arXiv 2609.19169）摘要原文，其中有「vllm-metal 在并发负载下首 token 延迟低于 omlx」。LM Studio 条款与其他未注明处没有复核。本机实测见 `omlx-0.8.6rc1-splash-eval-2026-12-08.md`。

# 本地 LLM 推理引擎选型（除 oMLX 外）

调研日期：2026-12-08。只做公开网页与 GitHub API 阅读。没有安装或启动任何推理引擎，没有向本机端口发请求，没有连接 oMLX。星标与 `pushed_at` 来自当日 GitHub API（下文写明「API 2026-12-08」）。近三个月的提交条数没有逐仓库统计，活跃度用最近 push 与最近一次 GitHub Release 代替。没有独立复测的吞吐、首字时间一律不写成 iDoris 的预期数字。

iDoris 要托管的是一个子进程：指定地址与端口、可选 API key、按内存预算加载和驱逐模型、把 OpenAI 兼容的 `/v1/chat/completions`（含 SSE）转发出去。下面的「可被托管」就按这几项写。

## 结论

| 环境 | 首选 | 备选 | 不建议作为默认子进程 |
|---|---|---|---|
| macOS Apple Silicon | 继续用 oMLX 跑 MLX；GGUF 与跨平台对齐用 llama.cpp `llama-server` router | `mlx_lm.server`（单模型、官方 MLX）；并发吞吐优先时看 vllm-metal | 把 LM Studio / llmster 打进安装包；Jan 当嵌入引擎；已归档的 cortex.cpp；Exo 当单机宿主 |
| Linux + NVIDIA | vLLM 0.34.0 或 SGLang 1.0.0（单模型、高吞吐） | llama-server router（GGUF、多模型、内存边距）；Ollama（运维简单） | 把 NIM 当可再分发组件；TensorRT-LLM 当多模型热切换 |
| Windows | Ollama，或 llama-server | Lemonade 可嵌入的 `lemond`（尤其 AMD / NPU）；用户自己安装的 LM Studio | KoboldCpp 随产品分发（AGPL-3.0） |
| 仅 CPU / 低内存 | llama-server，单模型或 `--models-max 1` 的 router，GGUF 小量化 | Ollama，`OLLAMA_MAX_LOADED_MODELS=1`；要单文件分发时用 llamafile 0.10.7 | vLLM、SGLang、TensorRT-LLM、NIM |

四种环境都可以先接 OpenAI base URL + SSE。差异在进程模型：oMLX / llama-server router / Ollama / Lemonade 是「一个守护进程、多模型」；vLLM、SGLang、TensorRT-LLM、`mlx_lm.server` 是「一个进程一个模型」，空闲释放靠停进程。

## 基线：oMLX

仓库 [jundot/omlx](https://github.com/jundot/omlx)，主页 <https://omlx.ai>。API 2026-12-08：Apache-2.0，25045 stars，`pushed_at` 2026-12-08。GitHub「latest」指向 [v0.8.6rc1](https://github.com/jundot/omlx/releases/tag/v0.8.6rc1)（发布于 2026-12-07）。该 tag 的 `prerelease` 字段是 false，发行说明写明这是候选版，稳定版用 [v0.8.5](https://github.com/jundot/omlx/releases/tag/v0.8.5)。产物是 macOS wheel 与 DMG（macOS 15 与 macOS 26/27），平台是 Apple Silicon。

它已经覆盖 iDoris 现在依赖的能力：MLX，GGUF 经内置 Splash，OpenAI 与 Anthropic API，连续批处理，菜单栏与 `omlx serve`，模型目录，按需加载，HTTPS 可选（`--tls-port` / `--tls-cert` / `--tls-key`）。0.8.6rc1 说明里的 tok/s 表是作者在 M3 Ultra / M5 Ultra / M2 Max 上对「本版本 DFlash 或 Lightning MTP 相对 0.8.5」的测量（例如 Qwen4-35B-A3B-oQ4e、2 路请求、M3 Ultra：245.7 → 354.4 tok/s）。这是版本内对比，不能当成相对 llama.cpp 或 mlx-lm 的横评。

## 总表

星标为 API 2026-12-08。端口与旗标以正文出处为准。

| 引擎 | 最近发布 | 许可 | 平台与后端 | 格式 | 多模型 / 程序化卸载 | 随产品分发 |
|---|---|---|---|---|---|---|
| llama.cpp `llama-server` | v1.1.1，2026-12-04 | MIT | macOS Metal、Linux CUDA/Vulkan/ROCm、Windows、CPU | GGUF | router：`POST /models/load` 与 `/models/unload`，LRU | 可以 |
| Ollama | v0.40.21，2026-12-04 | MIT | 同上，并有 MLX on Metal 的并行默认 | 自有 blob（底层 GGUF） | `keep_alive`、`ollama ps` | 可以 |
| mlx-lm server | tag v0.32.2，2026-10-16；仓库 2026-12 仍在更新 | MIT | Apple Silicon / MLX | MLX、safetensors | 启动时一个 `--model`；请求里可换本地模型（v1） | 可以；官方写明不建议生产 |
| vLLM | v0.34.0，2026-11-16 | Apache-2.0 | Linux CUDA / ROCm / XPU / CPU；macOS 有 arm64 CPU wheel | HF / safetensors | 典型一进程一模型 | 可以 |
| vllm-metal | 稳定 v0.34.0，2026-11-25；另有每日 dev tag | Apache-2.0 | Apple Silicon，MLX 插件 | 同 vLLM | 同 vLLM | 可以 |
| SGLang | v1.0.0，2026-12-04 | Apache-2.0 | CUDA、ROCm、XPU、CPU；Apple 走 `SGLANG_USE_MLX=1` | HF | 一进程一模型；管理面要单独 admin key | 可以 |
| LocalAI | v5.2.0，2026-12-05 | MIT | darwin-arm64、linux、windows | 多后端，含 GGUF | 一个二进制、多后端 | 可以 |
| LM Studio / llmster | 应用 0.4.30，2026-12-05 | 专有（条款 2026-08-23） | Win / macOS / Linux | GGUF、MLX、Splash | `lms load` / `lms unload`，JIT | 不可再分发、不可做成 SaaS |
| Jan | v0.8.8，2026-10-28 | Apache-2.0（仓库 LICENSE） | Win x64/ARM64、Apple Silicon、Linux | 捆绑 llama.cpp；Mac 上有实验 MLX | 本机 API | 可以；产品形态是桌面应用 |
| cortex.cpp | 无新发布；push 2025-07-04 | Apache-2.0 | — | — | — | 仓库已归档 |
| llamafile | 0.10.7，2026-12-04 | Apache-2.0（仓库 LICENSE） | 单文件，CPU/GPU | GGUF | 典型一个可执行文件一个模型 | 可以 |
| KoboldCpp | v1.126.2，2026-12-04 | AGPL-3.0 | mac arm64、linux x64、Windows CUDA | GGUF | 单机服务，默认 UI 端口 5001 | 改过再分发要遵守 AGPL |
| Exo | v1.0.71，2026-04-23 | Apache-2.0 | 分布式，产物是 macOS dmg | — | P2P 集群，不是内存预算守护进程 | 许可允许，角色不匹配 |
| MLC-LLM | GitHub `releases/latest` 返回 404 | Apache-2.0 | 编译式，历史上 Metal/CUDA/Vulkan/WebGPU | 自有编译格式 | 未核实当前 server 旗标 | 可以，但发版节奏不明 |
| Lemonade | v2026.50.7，2026-12-06 | Apache-2.0 | Ubuntu、Windows、macOS arm64；AMD ROCm vLLM | GGUF（llama.cpp）、Loom、ROCm vLLM | 说明写可 `lemond ./` 当子进程 | 可以 |
| TensorRT-LLM | v1.3.0，2026-11-20 | 主体 Apache-2.0；部分目录是 NVIDIA 软件许可 | 仅 Linux + NVIDIA CUDA | PyTorch / HF | `trtllm-serve`，一模型 | 主体可再分发；cubin 等目录另有协议 |
| NVIDIA NIM | 产品文档，不是上面那个仓库 | 专有；生产要 AI Enterprise | Docker，NVIDIA GPU | 容器内模型 | 用户自己跑容器 | 不要打进 iDoris |

## 分引擎

### llama.cpp / llama-server

仓库 [ggml-org/llama.cpp](https://github.com/ggml-org/llama.cpp)。API 2026-12-08：MIT，138088 stars，push 2026-12-07。Release [v1.1.1](https://github.com/ggml-org/llama.cpp/releases/tag/v1.1.1) 发布于 2026-12-04（说明里提到的 nightly 构建号 b12977 是该说明引用的构建，不是另一个产品版本）。

官方 server README（master，调研当日原文）：<https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md>

- 能力列表写明：OpenAI 兼容 chat completions、responses、embeddings；Anthropic Messages；rerank；连续批处理；函数调用（链到 `docs/function-calling.md`）；多模态。
- `--host` 默认 `127.0.0.1`，`--port` 默认 **9931**（`LLAMA_ARG_PORT`）。Docker 示例把 `LLAMA_ARG_PORT` 设成 8080，所以网上「默认 8080」和「默认 9931」同时出现。以这份 README 的旗标表为准：裸二进制默认 9931。
- `--api-key`、`--api-key-file` 在同一张表里。
- Router：不带模型启动。`--models-dir`、`--models-preset`、`--models-max`（默认 4，0 为不限制）、`--models-memory-margin`（每设备保留的空闲 MiB，默认 0 即关闭）、`--models-autoload` / `--no-models-autoload`（默认自动加载）。
- `GET /models` 带 `status`；`POST /models/load`、`POST /models/unload`。请求用 JSON 的 `model` 字段路由。加载新模型前，router 会按 LRU 卸掉空闲实例，直到新模型的 `min` 能放进「各设备空闲减去 margin」；正在服务请求的模型不会被卸。
- `--sleep-idle-seconds`（默认 -1，关闭）让单模型服务在空闲后睡眠，权重与 KV 卸出内存，下一个请求再加载。`GET /props` 有 `is_sleeping`。

这是和 oMLX 最接近的可托管面：目录、按需加载、显式 load/unload、同时加载上限、内存边距、空闲睡眠、API key、OpenAI SSE。格式是 GGUF，不是 MLX safetensors。Metal、CUDA、Vulkan、ROCm、CPU、SYCL 都在 v1.1.1 的后端范围内（以该 release 说明与仓库文档为准）。

iDoris 适配：拉起 `llama-server`（不带 `-m`），`--host` / `--port`，`--models-dir` 指向目录，`--api-key`。驱逐权只能有一个主人：要么 iDoris 调 `POST /models/unload`，并设 `--models-memory-margin 0`、`--models-max` 足够大；要么把预算交给 `--models-max` 与 `--models-memory-margin`，iDoris 不再对同一进程做第二套 LRU。`GET /models` 的 `status` 可代替 oMLX 的 `/v1/models/status`，字段名不同，要写映射。聊天仍走已有的 `/v1/chat/completions` SSE。

Apple Silicon 相对 oMLX 的独立横评：本次没有找到与 oMLX 同机、同模型、同并发的 llama.cpp tok/s 表。不要用单篇博客里的「某台 M1 中位 tok/s」填这格。

### Ollama

仓库 [ollama/ollama](https://github.com/ollama/ollama)。API 2026-12-08：MIT，189536 stars，push 2026-12-08。Release [v0.40.21](https://github.com/ollama/ollama/releases/tag/v0.40.21) 发布于 2026-12-04。资产包含 darwin、linux amd64（另有 rocm 与 mlx 压缩包）、linux arm64、jetpack6、windows amd64（另有 rocm 与 mlx zip）、windows arm64。这些名为 mlx 的压缩包具体是不是完整 MLX 推理后端，本次没有打开压缩包内的说明，标为未核实；下面 FAQ 对「MLX on Metal」是明确的。

- OpenAI 兼容：<https://docs.ollama.com/api/openai-compatibility>。本地服务默认 `localhost:11434`。官方说明本地请求里的 API key 会被要求出现但被忽略；云端 key 是 `OLLAMA_API_KEY`（ollama.com）。因此 iDoris 不能把「引擎会拒绝错误 key」当成安全边界。
- FAQ（页面时间戳 2026-12-04）：<https://docs.ollama.com/faq>。`OLLAMA_MAX_LOADED_MODELS` 默认是 GPU 数量的 3 倍，CPU 推理为 3。Windows + Radeon 因 ROCm v5.7 的显存报告限制，默认最多 1 个模型。`OLLAMA_NUM_PARALLEL` 未设置或为 0 时，MLX on Metal 按可用内存和缓存需求取保守默认，其他后端默认 1。`OLLAMA_MAX_QUEUE` 默认 512。
- `ollama ps` 列出已加载模型、SIZE、PROCESSOR（100% GPU / 100% CPU / 混合）、UNTIL。模型目录：macOS `~/.ollama/models`，Linux `/usr/share/ollama/.ollama/models`，Windows `%HOMEPATH%\.ollama\models`（同一 FAQ）。`OLLAMA_HOST` 改绑定。原生 API 用 `keep_alive`（默认约 5 分钟；`0` 立即卸载）或 `ollama stop`。本次没有逐字打开「keep_alive 默认 5 分钟」那一页的现行原文，默认时长标为未核实；`0` 表示卸载在多份现行指南里一致，实现前仍应对照 <https://docs.ollama.com> 的 generate/chat API。

可托管程度高：headless `ollama serve`、端口、数据目录、列出占用、空闲卸载、多模型上限。模型不是 oMLX 那种裸目录扫描，要 `ollama pull` 或导入进 Ollama 存储。

Apple Silicon：FAQ 承认 MLX on Metal 这条并行路径。它和 oMLX 谁更快，本次没有可信的同条件表。

### mlx-lm（`mlx_lm.server` / `server_v2`）

仓库 [ml-explore/mlx-lm](https://github.com/ml-explore/mlx-lm)。API 2026-12-08：MIT，7883 stars，push 2026-12-04。最新 tag [v0.32.2](https://github.com/ml-explore/mlx-lm/releases/tag/v0.32.2) 发布于 2026-10-16，早于三个月窗口；main 在 2026-12 仍有 PR（例如 tool parser、server 错误回传）。实现前以 main 或将要锁定的 tag 为准，不要假设 v0.32.2 已包含下面 main 上的文档。

文档（main）：

- <https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/SERVER.md>
- <https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/SERVER_V2.md>

两份文档开头都写：只做了基本安全检查，不建议用于生产。

`mlx_lm.server --model <路径或 HF 仓库>` 听 `localhost:8080`。`/v1/chat/completions` 支持 `stream`。请求字段包含可选 `model`（相对启动目录的本地路径或 HF id）、`adapters`、`draft_model`。`stop` 的说明提到生成文本、推理和 tool call。仓库里有 `mlx_lm/tool_parsers/`（Qwen、GLM、Kimi、Mistral、Gemma 等）以及 `server.py` 的 `ToolCallFormatter`。也就是说 main 上的 server 会解析工具调用；SERVER.md 的请求字段表没有单独列出 `tools`，完整请求 schema 以 `server.py` 为准。Embeddings 端点在这两份 SERVER 文档里没有出现。

`mlx_lm.server_v2` 是实验服务，接口可能随版本变。固定 `--model`，提供 `/v1/chat/completions`、`/v1/completions`、`/v1/models`、`/health`，以及 Anthropic `/v1/messages`。文档明确还不支持：请求里换模型、图像、KV 量化、投机解码。Anthropic 侧也不支持 server tools、`tool_choice` 的 `any`/`tool`、图像与文档。没有 oMLX 式的多模型 LRU。

可托管程度：能 headless、能定端口、能当单模型子进程。没有对等的「列出已加载模型内存 + 空闲卸载 API」。iDoris 要换模型就重启进程，或（仅 v1）在请求里传另一个本地 `model`。不要把 v2 当成已稳定的多模型宿主。

性能：它就是 MLX 参考实现。相对 oMLX 的差距主要在连续批处理、分页 KV、SSD 溢出和多模型调度，不是内核有无。本次没有第三方同机表。

### vLLM 与 vllm-metal

[vllm-project/vllm](https://github.com/vllm-project/vllm)。API 2026-12-08：Apache-2.0，98437 stars，push 2026-12-08。Release [v0.34.0](https://github.com/vllm-project/vllm/releases/tag/v0.34.0) 发布于 2026-11-16。默认面向 CUDA 13，另有 ROCm 10 镜像、XPU、CPU wheel（含 macOS arm64 CPU wheel）。macOS 上的 GPU 路径不是这份主 wheel，而是插件。

OpenAI 服务入口是 `vllm serve` / `vllm-openai`：chat、SSE、tool calling、embeddings 都是这条产品线的正式能力。典型部署是一个进程一个模型（外加 LoRA）。没有 oMLX 那种目录扫描和空闲卸载；释放显存就是停进程。多模型意味着 iDoris 管多个进程，或接受一次只挂一个模型。

[vllm-project/vllm-metal](https://github.com/vllm-project/vllm-metal)，文档 <https://docs.vllm.ai/projects/vllm-metal>。API 2026-12-08：Apache-2.0，2060 stars，仓库创建于 2025-12-12，push 2026-12-08。稳定版 v0.34.0（2026-11-25 前后，与 vLLM 0.34.0 对齐）。每日 dev tag 在变，例如调研当日附近出现过 `v0.34.0.dev20261208000610` 这类名字，不要把某个 dev tag 写成「当前最新稳定版」。README 要求 macOS 15+、arm64、Python 3.12/3.13，后端是 MLX。README 里 v0.2.0 相对 v0.1.0「约 83 倍 TTFT、3.6 倍吞吐」是插件自己的版本间对比，不是相对 oMLX。

独立基准：[SiliconBench](https://arxiv.org/abs/2609.19169)（arXiv 2609.19169，摘要页标注 2026-09-12）。摘要原文的范围是：在统一内存桌面上看九个 Apple Silicon 服务栈的速度、内存和保真度；模型包括 Qwen3、Qwen3.5、Gemma 4；用分类任务对 NVIDIA 参考做质量回归；DGX Spark 作服务性能对照。可直接引用的结论：

- Qwen3-0.6B 上，只有 vllm-metal 在两种负载上把并发从 1 提到 16 时吞吐提高一倍以上。
- 同一批 prompt 上，CUDA 的 vLLM 与 SGLang 并发扩展更强。摘要没有给出 4.3–7.7 倍这类具体倍数；更早笔记里的倍数来自截断片段，本次不以摘要页核对到，不写入建议。
- 更大的 dense 与 MoE 上，vllm-metal 的 packed prefill-decode 在并发负载下的首 token 延迟低于 omlx。
- 显式内存预算不等于还有余量：有两个栈请求都完成了，但内存接近物理容量且吞吐下降。摘要没有点名是哪两个。
- 只有三个栈同时通过完成率、保真度和模型覆盖。摘要没有点名是哪三个。

因此：Apple Silicon 上若目标是「一个 MLX/safetensors 模型、并发、低 TTFT」，vllm-metal 有论文证据，值得作 oMLX 的补充，而不是立刻替换。它没有 oMLX 的多模型目录与空闲卸载。iDoris 适配是：按平台装 vllm-metal 插件，每个模型一个 `vllm serve`，端口与 `--api-key`，健康检查打 `/v1/models`，停进程即卸载。

### SGLang

仓库 [sgl-project/sglang](https://github.com/sgl-project/sglang)。API 2026-12-08：Apache-2.0，39547 stars，push 2026-12-08。Release [v1.0.0](https://github.com/sgl-project/sglang/releases/tag/v1.0.0) 发布于 2026-12-04。发布说明：<https://www.lmsys.org/blog/2026-12-04-sglang-v1/>。CUDA 13 是主路径；镜像覆盖 AMD MI35x/MI30x（ROCm 10）、Intel XPU、Intel Xeon CPU、Arm CPU。文中的吞吐数字是这些数据中心 GPU，不能当成 Apple Silicon 结果。

Apple Metal 文档：<https://docs.sglang.io/docs/hardware-platforms/apple_metal.md>（本次读到的版本写于 2026-10-24 前后）。`SGLANG_USE_MLX=1`，MLX 运行时，macOS 14+，PyTorch 2.13.x，MLX >= 0.32.0。这不是 CUDA 功能全集。SiliconBench 摘要还指出 SGLang 的 MLX 后端有缺口（例如 Qwen3.5 的 hybrid-SSM、Gemma 4 多模态文本加载）。这些缺口以论文和该文档为准，版本更新后可能已变，标为「截至论文与 2026-10 文档」。

OpenAI `/v1/chat/completions` 默认端口 30000，另有 Anthropic `/v1/messages`、embeddings、rerank、`--api-key`。v1.0 的管理路由要单独的 `--admin-api-key`，不能用推理 key 代替。一进程一模型。iDoris 的适配与 vLLM 相同：多进程监督，没有空闲卸载 API。

### LocalAI

仓库 [mudler/LocalAI](https://github.com/mudler/LocalAI)。API 2026-12-08：MIT，50745 stars，push 2026-12-08。Release [v5.2.0](https://github.com/mudler/LocalAI/releases/tag/v5.2.0) 发布于 2026-12-05。二进制有 darwin-arm64、linux amd64/arm64、windows amd64，另有实验性 Android APK。后端含 llama.cpp，以及带 paged KV、连续批处理的 vllm-cpp（Metal/CUDA/Vulkan/CPU）。v5.0（2026-11-18）加了 macOS/Linux 桌面应用。headless 用 `local-ai run`。OpenAI 与 Anthropic 兼容是项目定位。

适合「一个二进制覆盖多种后端」的宿主。模型是 YAML/画廊配置，不是 oMLX 目录扫描。各后端的 load/unload 语义不一样，iDoris 应把 LocalAI 当成一个 OpenAI base URL，内存账本不要假设和 llama-server router 相同。Apple Silicon 相对 MLX 的独立吞吐，本次没有拿到。

当前旗标（`--address`、API key、画廊）在实现前要再读一遍该 tag 的 README。本次只确认了发布资产与项目定位。

### LM Studio（lms / llmster）

没有公开的应用源码仓库。官方：

- 更新日志：<https://lmstudio.ai/changelog/lmstudio>，[0.4.30](https://lmstudio.ai/changelog/lmstudio/lmstudio-v0.4.30) 日期 2026-12-05（Build 2）。0.4.29 的 Mac 说明写了 Splash 可跑兼容的 GGUF 与 MLX。0.4.30 的 Mac 说明写了 Splash 模型的推理 token 预算。
- 0.4.0 博客（2026-01-28）：<https://lmstudio.ai/blog/0.4.0>。`llmster` 是无 GUI 的核心守护进程，面向服务器与 CI；同一模型并行请求与连续批处理；新的有状态 `POST /v1/chat`。
- 开发文档：<https://lmstudio.ai/docs/developer>，headless <https://lmstudio.ai/docs/developer/core/headless.md>，认证 <https://lmstudio.ai/docs/developer/core/authentication>，CLI <https://lmstudio.ai/docs/cli>。`lms daemon up`，`lms server start --port 1234`，`lms load` / `lms unload`，`lms ps`。JIT 加载在文档中。API token 默认关闭。同时有 OpenAI `/v1`、原生 `/api/v1`、Anthropic `/v1/messages`。安装脚本：Mac/Linux `install.sh`，Windows `install.ps1`。

条款 <https://lmstudio.ai/app-terms>，版本日期 **2026-08-23**，甲方 Element Labs, Inc.。许可只覆盖个人和内部业务用途。限制条款写明不得：修改或衍生、把软件再许可或分发、出售、service bureau、应用服务提供商或 SaaS、出租、反向工程（法律强制例外除外）。所以 iDoris 可以在用户已经自行安装 LM Studio / llmster 时去拉起 `lms`，不能把 llmster 打进 Agent24 的安装包，也不能把「iDoris 对外提供推理」建立在转售这份软件上。`lms` CLI、SDK、mlx-engine 是否另有 MIT 许可，本次没有打开那些仓库的 LICENSE，标为未核实。桌面应用条款已经足够否决「随产品分发 llmster」。

相对 oMLX 的性能没有独立公开表。0.4.30 还在跟 Splash 模型，和 oMLX 的 Splash 路径会撞车，没有必要在 Mac 上用它替换 oMLX。

### Jan 与 Cortex

[janhq/jan](https://github.com/janhq/jan)。API 2026-12-08：46509 stars，push 2026-11-23。GitHub API 的 license 字段曾经是 NOASSERTION；本次打开的 `main/LICENSE` 是 Apache-2.0，Copyright 2025 Menlo Research。Release [v0.8.8](https://github.com/janhq/jan/releases/tag/v0.8.8) 发布于 2026-10-28（安全更新），捆绑 llama.cpp 0.7.0 / b11669，落后于上游 v1.1.1。平台：Windows x64/ARM64、Apple Silicon、Linux AppImage/deb。本地 API 默认 `http://127.0.0.1:1337/v1`，可选 API key；0.8.8 加了 Trusted Hosts。发行说明提到退出时停掉残留的 MLX server，说明 Apple Silicon 上有实验 MLX 引擎。`jan serve` 的端口在二手文档里写成 6767，本次没有打开 docs.jan.ai 核对，标为未核实。

它是桌面产品，最后一次发版距调研约六周，嵌入 llama.cpp 又偏旧。可以当用户已安装时的 OpenAI 端点，不适合做 iDoris 默认引擎。

[janhq/cortex.cpp](https://github.com/janhq/cortex.cpp) 已归档。API：Apache-2.0，2745 stars，最后 push 2025-07-04。不要为它写适配。继任者是 Jan。

### llamafile

仓库已在 [mozilla-ai/llamafile](https://github.com/mozilla-ai/llamafile)（自 Mozilla-Ocho 迁出）。API 2026-12-08：26806 stars，push 2026-12-07。GitHub license 字段曾是 NOASSERTION；`main/LICENSE` 是 Apache-2.0，Copyright 2023 Mozilla Foundation。Release [0.10.7](https://github.com/mozilla-ai/llamafile/releases/tag/0.10.7) 发布于 2026-12-04。说明写该版本把内置 llama.cpp 更新到 v0.8.0（PR 1077）。这是 llamafile 自己捆绑的 llama.cpp，不是 ggml-org 的 v1.1.1。

单文件 = GGUF + llama.cpp server，带 OpenAI API，跨平台 CPU/GPU。0.10.7 说明提到 API server 与内置工具的文档，以及在沙箱前用 `--host` 或 Unix socket 绑定。典型是一个可执行文件一个模型。适合「低内存、要一个文件拷走就能跑」，不适合 oMLX 式目录与热切换。iDoris 适配就是按模型启动一个进程、代理 `/v1/chat/completions`。

### KoboldCpp

[LostRuins/koboldcpp](https://github.com/LostRuins/koboldcpp)。API 2026-12-08：AGPL-3.0，12472 stars，push 2026-12-07。Release [v1.126.2](https://github.com/LostRuins/koboldcpp/releases/tag/v1.126.2) 的 `published_at` 为 2026-12-04。资产：`koboldcpp.exe`（Windows CUDA）、nocuda、oldpc、linux-x64 及 nocuda/oldpc、`koboldcpp-mac-arm64`。默认 UI `http://localhost:5001`。AMD 走 nocuda 构建里的 Vulkan；滚动的 ROCm 二进制另发。GGUF。

主 API 历史上是 KoboldAI。发行说明提到向 Ollama 兼容和工具能力靠拢。是否与 `/v1/chat/completions` 完全同构，本次没有逐段读 README，标为未核实。

AGPL-3.0 是网络 copyleft。iDoris 若修改并把服务分发给用户，要准备按 AGPL 提供对应源码。不作为随产品分发的首选。

### Exo

[exo-explore/exo](https://github.com/exo-explore/exo)。API 2026-12-08：Apache-2.0，48727 stars，push 2026-11-06。最新 Release 仍是 [v1.0.71](https://github.com/exo-explore/exo/releases/tag/v1.0.71)，发布于 2026-04-23，资产只有 `EXO-1.0.71.dmg`。说明提到 Claude / Responses API 与工具调用。仓库在 2026-11 还有 push，但发版停了约七个月。

它是多机集群，不是单机内存预算守护进程。不要做成 iDoris 的默认子引擎。

### MLC-LLM

[mlc-ai/mlc-llm](https://github.com/mlc-ai/mlc-llm)。API 2026-12-08：Apache-2.0，23517 stars，push 2026-11-21。`GET /repos/mlc-ai/mlc-llm/releases/latest` 返回 404，本次不写版本号。历史上是 TVM 编译栈，Metal/CUDA/Vulkan/WebGPU，曾经有类 OpenAI 的 server。编译成本高，发版状态不明。只观察，不进默认矩阵。当前 server 的 load/unload 与 API key：未核实。

### Lemonade（AMD 及可嵌入二进制）

[lemonade-sdk/lemonade](https://github.com/lemonade-sdk/lemonade)，主页 <https://lemonade-server.ai/>。API 2026-12-08：Apache-2.0，6376 stars，push 2026-12-08。Release [v2026.50.7](https://github.com/lemonade-sdk/lemonade/releases/tag/v2026.50.7) 发布于 2026-12-06。

发行说明里的托管相关事实：

- 「Embeddable Lemonade」：便携二进制，对 Ubuntu x64/arm64、Windows x64、macOS arm64 可以 `lemond ./` 当子进程跑。另有 MSI、Darwin pkg、deb、rpm、Launchpad PPA。安装文档：<https://lemonade-server.ai/docs/guide/install/>。
- `lemonade pull`：Qwen4-35B-A3B-Loom（Strix Halo / R9700）与 Qwen4-35B-A3B-GGUF（llama.cpp，全平台）。
- AMD ROCm 上的 vLLM 现在覆盖 Instinct MI300X 与 MI350，走 portable device-all 包。破坏性变更：`vllm.rocm_bin` 不再接受旧的 `lemonade-sdk/vllm-rocm` GitHub tag，改为 builtin。

OpenAI API 是该项目的既有定位。API key、程序化 unload、已加载模型内存字段，本次没有读完现行文档，实现前标为未核实，不要假设有 `/models/unload`。

这是 Windows、以及 Linux 上 AMD GPU（尤其 Strix Halo 与 MI300/MI350）的强候选。macOS arm64 包存在，但它不是 MLX 对等物，不能替换 oMLX 的性能路径。

### TensorRT-LLM

[NVIDIA/TensorRT-LLM](https://github.com/NVIDIA/TensorRT-LLM)。API 2026-12-08：15217 stars，push 2026-12-08。Release [v1.3.0](https://github.com/NVIDIA/TensorRT-LLM/releases/tag/v1.3.0) 发布于 2026-11-20。

`main/LICENSE` 开头写明：本项目除另有说明外使用 Apache-2.0。下列目录使用 NVIDIA Software License Agreement 及 NVIDIA AI 产品的 Product Specific Terms（cubin、部分 kernel 库）：

- `cpp/tensorrt_llm/kernels/trtllmGenKernels/fmha/lib`
- `cpp/tensorrt_llm/kernels/internal_cutlass_kernels`
- `cpp/tensorrt_llm/kernels/contextFusedMultiHeadAttention/cubin`
- 以及 fmha / batchedGemm / gemm / gemmGatedAct 下若干 cubin 与 export 目录

协议链接：<https://www.nvidia.com/en-us/agreements/enterprise-software/nvidia-software-license-agreement/> 。随产品分发二进制之前，要让法务看这些目录是否打进了你发出去的包。仅依赖公开的 Python/PyTorch 路径不能自动等于「整仓 Apache、随便再分发」。

v1.3.0 说明：PyTorch 是唯一后端；TensorRT engine 后端已移除（不再有 `trtllm-build`）；CUDA Toolkit 13.4.1；Python 3.10 与 3.12；PyTorch 2.14.0；基镜像 `nvcr.io/nvidia/pytorch:26.09-py3`。只支持 Linux + NVIDIA GPU。遥测默认开启，用 `TRTLLM_NO_USAGE_STATS=1` 或 `--no-telemetry` 关掉。

OpenAI 服务：<https://nvidia.github.io/TensorRT-LLM/commands/trtllm-serve.html>。`trtllm-serve` 提供 `/v1/models`、`/v1/completions`、`/v1/chat/completions`。文档示例客户端使用 `http://localhost:8000/v1`，示例 `api_key` 字符串是 `"tensorrt_llm"`，那是示例，不是安全模型。v1.3.0 另有 `/v1/embeddings`、Anthropic `/v1/messages`、tool parser、`--served_model_name`。一进程一模型。

iDoris 适配：`trtllm-serve <model> --host --port`，代理 OpenAI，停进程释放 GPU。不要期待目录扫描或空闲卸载。适合已经锁定 NVIDIA 数据中心 GPU、要最高吞吐的单模型，不适合四种环境里的默认开关。

### NVIDIA NIM

NIM 不是 TensorRT-LLM 仓库。本地形态是 Docker，OpenAI 兼容，文档里常见端口 8000（NVIDIA NIM 配置文档，例如 1.12.0 配置页；精确页版本会变）。托管 API `https://integrate.api.nvidia.com/v1` 是云，不是本机。

二手文章引用 NVIDIA FAQ（FAQ 最后修改日被引为 2026-08-06）称：NVIDIA Developer Program 可在最多 16 张 GPU 上为研究、开发和测试自托管 NIM；生产使用需要 NVIDIA AI Enterprise。本次没有打开那份 FAQ 原文，生产许可范围标为未核实。无论条款细节如何，NIM 都是用户自备的容器和 NGC 凭据。iDoris 最多在用户已经跑起来之后，把 base URL 接进去。不要把镜像打进产品。

## 2026 年出现、但分量还不够进默认矩阵的项目

- **vllm-metal** 与 **SGLang MLX 后端**已经写在上面。它们是 2025 末到 2026 年 Apple 服务栈里真正有分量的新增，不是边角仓库。
- [Ar9av/mlx-lm-server](https://github.com/Ar9av/mlx-lm-server)：Rust + PyO3 + MLX，MIT。GitHub About 显示约 5 stars。README 自称空闲约 8 MB、冷启动约 16 ms。这是项目自述，没有独立复测。有现成的 Apple Silicon 压缩包和 `run.sh`，仍依赖本机 Python 3.13。只观察。
- [azerozero/saragossa](https://github.com/azerozero/saragossa)：纯 Rust / Metal，不经 MLX，Apache-2.0。About 显示约 8 stars。`saragossa serve` 提供 chat、STT、TTS，可用 `SARAGOSSA_API_KEY`。README 列了 Qwen3.5/3.6/3.8、Gemma 4、Llama 3.1、Mistral 7B。和 mlx-lm 的对比是作者自己的活动，未独立复核。值得跟踪「无 Python 的 Metal 引擎」，现在不能当 iDoris 后端。
- [mlx-node/mlx-node](https://github.com/mlx-node/mlx-node)：页面 About 约 173 stars（本次未再调 API）。Node 侧 OpenAI Responses 与 Anthropic Messages，原生层是 Rust/C++ 加 MLX，号称运行时不需要 Python。LICENSE 说明项目代码是 MIT，个别界面文件是 Arc Pro。最新 release 未核实。

## 四种环境：适配要点

共同部分：子进程的 host/port、就绪检查打 `/v1/models` 或该引擎的 `/health`、SSE 透传保持不变、模型 id 做一层别名。API key 只在引擎真的校验时才由 iDoris 注入。

### macOS Apple Silicon

首选仍是 oMLX。理由是它已经接进 iDoris，Apache-2.0，多模型、目录、状态、Splash GGUF、连续批处理都在，而且 2026-12 仍在发版。GGUF 生态和 Linux/Windows 对齐时，加 llama-server router，而不是换掉 oMLX。

备选：

- 只跑一个 MLX 模型、要跟官方 mlx-lm 行为一致：`mlx_lm.server`。接受「不建议生产」和没有 LRU。
- 并发首 token 延迟比多模型调度更重要：vllm-metal。依据是 SiliconBench 摘要里「并发下 TTFT 低于 omlx」这一句，同时记住论文没有给出可抄进 SLA 的 tok/s，也没有说它能替换多模型宿主。

适配：

- oMLX：保持现有拉起、内存预算、`/v1/models/status`、SSE 转发。
- llama-server：见上文「驱逐权只有一个主人」。默认端口按 9931 写进适配器，允许配置覆盖。
- mlx-lm：一个模型一个进程，端口 8080 可改；不要实现「空闲卸载」调用，改为停进程。
- vllm-metal：检测插件是否安装；未安装则不要假装可用。一模型一进程。
- LM Studio：仅当 `lms` 已在 PATH。检测到缺失就跳过，不要下载专有安装包当作产品的一部分。

### Linux + NVIDIA

首选 vLLM 0.34.0 或 SGLang 1.0.0。两者都是 Apache-2.0、headless、OpenAI、SSE、工具调用与 embeddings，发版在调研前几周。选哪个取决于团队已经会运维哪一个；本次没有在同一张 NVIDIA 表上重新跑它们。SGLang 1.0 的管理面 key 与推理 key 分开，适配器不要混用。

备选：

- 模型是 GGUF、要一个进程里热切换：llama-server router。
- 希望用户用熟悉的 `ollama pull`：Ollama。本地不校验 API key，这点要写进威胁模型。
- 单模型极致性能、能接受 NVIDIA 栈和遥测开关：TensorRT-LLM `trtllm-serve`。先确认发出去的包是否含 LICENSE 里那些非 Apache 目录。
- 一张安装里要很多模态：LocalAI。
- GPU 其实是 AMD Instinct MI300X/MI350 或 Strix Halo：这不是「Linux+NVIDIA」桶，应走 Lemonade 的 ROCm vLLM 或 llama.cpp GGUF，而不是 vLLM 的 CUDA 镜像。

NIM 只作为「用户已经买了企业许可并自己起了容器」的上游 URL。

### Windows

首选 Ollama 或 llama-server。两者都有官方 Windows 构建、MIT、OpenAI、能 headless。Ollama 的 Windows+Radeon 默认只加载 1 个模型（FAQ），适配器不要假设能同时挂 3 个。llama-server 用同一套 router 旗标，端口默认仍是 README 里的 9931，除非 Windows 构建另有说明（本次没有看到 Windows 专用默认端口，未核实是否与 master README 一致）。

备选：

- AMD 核显、NPU、或希望一个可嵌入目录：Lemonade v2026.50.7 的 Windows x64 `lemond`。先读安装文档再写 unload。
- 用户自己装了 LM Studio：`lms daemon up` + `lms server start --port`。
- 多后端一个 exe：LocalAI 的 windows amd64。

KoboldCpp 有 `koboldcpp.exe`，许可是 AGPL-3.0，不放进默认分发。

### 仅 CPU / 低内存

首选 llama-server：一个 GGUF，或 router 加 `--models-max 1`，必要时 `--sleep-idle-seconds`。量化档位由模型供应决定，本报告不指定具体 Q 值。

备选：Ollama，`OLLAMA_MAX_LOADED_MODELS=1`，缩短 `keep_alive`。要单文件交给别人：llamafile 0.10.7（Apache-2.0），接受一模型一进程，以及它捆绑的 llama.cpp 是 v0.8.0 而不是 v1.1.1。

不要在这一档默认 vLLM、SGLang、TensorRT-LLM 或 NIM。MLC-LLM 没有可引用的最新 Release。Exo 的最新 Release 是 2026-04 的 Mac dmg，不是低内存单机方案。

## 未核实与故意不写的数字

- 没有在任何机器上复测 TTFT 或 tok/s。oMLX 0.8.6rc1 发行说明里的 tok/s 只代表该项目自己的前后对比。
- SiliconBench 摘要没有给出可引用的绝对 tok/s，也没有点名「哪三个栈通过全部门控」。
- llama.cpp 近三个月的提交次数、Ollama `keep_alive` 的现行默认秒数、LocalAI v5.2.0 的完整 CLI、Lemonade 的 unload API、Mistral 之外 mlx-lm embeddings 是否存在：未逐页核实的都已在上文标明。
- Ollama v0.40.21 那些名为 `mlx` 的 linux/windows 压缩包，内容未打开。
- MLC-LLM 没有 latest release，不编版本号。
- NIM 生产许可只见到二手引用，未打开 NVIDIA FAQ 原文。
- `lms` CLI / mlx-engine 的 MIT 说法未对照那些仓库的 LICENSE。桌面应用不可再分发这一条是对照过条款原文的。
- Jan 的 `jan serve` 端口 6767 未对照 docs.jan.ai。
- KoboldCpp 与 OpenAI `/v1/chat/completions` 的字段级兼容未对照 README。
- 默认端口冲突只发生在二手文章与 Docker 示例之间；llama-server master README 写的是 9931。

## 主要出处

- oMLX：<https://github.com/jundot/omlx> ，<https://github.com/jundot/omlx/releases/tag/v0.8.6rc1>
- llama.cpp server README：<https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md> ，release <https://github.com/ggml-org/llama.cpp/releases/tag/v1.1.1>
- Ollama FAQ：<https://docs.ollama.com/faq> ，OpenAI 兼容：<https://docs.ollama.com/api/openai-compatibility> ，release <https://github.com/ollama/ollama/releases/tag/v0.40.21>
- mlx-lm：<https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/SERVER.md> ，<https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/SERVER_V2.md>
- vLLM：<https://github.com/vllm-project/vllm/releases/tag/v0.34.0> ，vllm-metal：<https://github.com/vllm-project/vllm-metal>
- SiliconBench：<https://arxiv.org/abs/2609.19169>
- SGLang：<https://github.com/sgl-project/sglang/releases/tag/v1.0.0> ，<https://www.lmsys.org/blog/2026-12-04-sglang-v1/> ，<https://docs.sglang.io/docs/hardware-platforms/apple_metal.md>
- LocalAI：<https://github.com/mudler/LocalAI/releases/tag/v5.2.0>
- LM Studio：<https://lmstudio.ai/changelog/lmstudio/lmstudio-v0.4.30> ，<https://lmstudio.ai/blog/0.4.0> ，<https://lmstudio.ai/app-terms>
- Jan LICENSE：<https://github.com/janhq/jan/blob/main/LICENSE> ，release <https://github.com/janhq/jan/releases/tag/v0.8.8>
- llamafile：<https://github.com/mozilla-ai/llamafile/releases/tag/0.10.7> ，LICENSE <https://github.com/mozilla-ai/llamafile/blob/main/LICENSE>
- KoboldCpp：<https://github.com/LostRuins/koboldcpp/releases/tag/v1.126.2>
- Exo：<https://github.com/exo-explore/exo/releases/tag/v1.0.71>
- Lemonade：<https://github.com/lemonade-sdk/lemonade/releases/tag/v2026.50.7> ，<https://lemonade-server.ai/docs/guide/install/>
- TensorRT-LLM：<https://github.com/NVIDIA/TensorRT-LLM/releases/tag/v1.3.0> ，<https://nvidia.github.io/TensorRT-LLM/commands/trtllm-serve.html> ，仓库 `LICENSE`
- MLC-LLM：<https://github.com/mlc-ai/mlc-llm> （`releases/latest` 为 404）
