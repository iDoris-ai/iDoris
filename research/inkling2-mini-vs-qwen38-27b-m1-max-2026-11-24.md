# M1 Max 本地选型：Inkling 2 Mini 与 Qwen3.8-27B（2026-11-24）

**决定：保留 Qwen3.8-27B-OptiQ-4bit 为默认，Inkling 2 Mini 仅作备选，不改推荐配置。** Mini 的 MLX 峰值内存少约 2.58 GB，解码快约 37%，但用户等的是完整答案，不是单个 token。本轮没有观察到足以支持替换的端到端优势。

## 方法与结果

Apple M1 Max，64 GiB 统一内存。两个模型各启一个独立进程，使用同一 mlx-lm 环境（PR #2086，`e2b5bbd3bd9d186dea895e60802aa765e70b9d93`），先问中文题，再测工具调用，每题各一次，生成上限 256 tokens。Mini 使用 `mlx-community/Inkling-2-Mini-4bit`、`reasoning_effort=0.0`；Qwen 关闭思考。首 token 自开始生成计时，不含加载，也不一定是可见正文。

| 指标 | Inkling 2 Mini | Qwen3.8-27B |
|---|---:|---:|
| 加载（秒） | 6.27 | 6.30 |
| 中文解释：首 token（秒） / 解码（tok/s） | 5.00 / 22.55 | 3.48 / 16.50 |
| 中文解释：耗时 / 生成 tokens | 16.35 秒 / 256，正文未完 | 7.49 秒 / 66，完整两句 |
| 工具调用：耗时 / 生成 tokens | 4.04 秒 / 76 | 4.31 秒 / 26 |
| MLX 峰值内存（GB，非整机占用） | 17.67 | 20.25 |

中文题要求用两句话解释为何要预留 KV 缓存；Mini 在最低推理强度下仍把大部分预算用于思考。工具题要求查询 42 号工单，两个模型均生成了正确的 `lookup(id=42)`。这里只检查了模型输出，没有实际执行工具，也未测 iDoris/oMLX 服务层解析。单次短提示不足以判断长上下文表现、稳定延迟或总体中文质量。

复测入口（测试机）：`~/.cache/idoris-inkling-ab/bench.py`，同目录下有 `Mini.log` 和 `Qwen3.8-27B-OptiQ-4bit.log`。Inkling 2 Small（594B 总参数，17B 激活）不是本次实测对象；其 MLX oQ4e 权重约 318 GiB，不适合这台机器。
