# oMLX 0.8.6rc1 升级与 Splash 评估（2026-12-08）

机器：M1 Max，64 GB，macOS 26.7.3。所有请求只经 iDoris v0.7.0 托管模式（`setup omlx --managed`，引擎端口 19001、独立 base），没有直连任何 oMLX 端口。同机还跑着 Agent24 随包的 iDoris 0.7.0 及其托管 oMLX（端口 19000，空闲约 1.8 GB），测量期间未停它，数字有一定噪声。

## 结论

1. **oMLX 已从 0.8.4 升到 0.8.6rc1**（GitHub 标为 Latest，发行说明自称候选版；稳定版是 0.8.5）。签名团队 PSK5Q5T46L、Apple 公证通过。iDoris v0.7.0 托管兼容：`setup` 能识别版本，拉起、就绪、`/v1/models`、按需加载与驱逐、非流式与流式聊天都正常，日志无告警。0.8.4 已备份，可随时回退。
2. **Splash 在本机明显更快，代价是首次加载慢和要装一个非官方二进制。**
   - Qwen3.6-35B-A3B：解码约 1.4–1.8 倍，4K 冷 prefill 快约 2.6 倍。
   - Qwen3.8-27B：解码约 1.5 倍，prefill 基本持平。
   - 内存多 1–3 GB（DFlash2 草稿模型）。
   - 每个模型第一次启动要校准：Qwen3.6 51 秒，Qwen3.8 162 秒。以后重载 12 秒和 35 秒（MLX 13 秒和 8 秒）。
3. **M1/M2 上只能用社区移植版 `splash-m1`**（paperniuk/splash，Apache-2.0，353 stars）。官方 Splash（incoai）只支持 M3 及以上。这个移植版只做了 ad-hoc 签名，没有 Developer ID，也没有公证。**不建议 iDoris 默认为 M1/M2 用户自动安装它**。M3 及以上可以考虑官方 `brew install incoai/tap/splash`，待在 M3+ 机器上复测。
4. **Qwen4-35B-A3B 这次没测成**：4bit 权重 32 GB，当时网速 0.2–3 MB/s，当晚下不完。它的 Splash 草稿（RadixArk/Qwen4-35B-A3B-Dflash2）已经下好，权重补齐后可以直接测。
5. 顺带发现两个 iDoris 问题，见文末。其中 `disable_thinking` 不生效会直接影响 Agent24。

## 测量数据

方法：`bench.py`，SSE 流式经 iDoris，`chat_template_kwargs.enable_thinking=false`，贪心采样（iDoris 不放行 temperature）。
- 短提示：41 tokens 输入，最多输出 400 tokens。
- 长提示：3959 tokens 输入，最多输出 200 tokens。
- 每项跑 3 次。长提示从第二次起命中 oMLX 的前缀缓存，所以「4K 冷 TTFT」只取第一次。
- 内存用 `footprint` 统计引擎进程树的 `phys_footprint` 之和。RSS 严重低估 Splash，不用 RSS。

| 模型（本地 OptiQ 4bit） | 引擎 | 首次加载+首字 | 重载+首字 | 短提示 TTFT | 短提示解码 tok/s | 4K 冷 TTFT | 长提示解码 tok/s | 内存 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Qwen3.6-35B-A3B | oMLX MLX | 16.2 s | 13.4 s | 0.10–0.75 s | 34–80（波动大） | 9.0 s | 58–70 | 22.5–23.6 GB |
| Qwen3.6-35B-A3B | splash-m1 | 51.3 s（含校准） | 11.6 s | 0.05–0.12 s | 81–86 | 3.4 s | 101–110 | 24.4 GB |
| Qwen3.8-27B | oMLX MLX | 9.4 s | 8.3 s | 0.28–0.88 s | 13.7–16.3 | 20.9 s | 14–16 | 20.5–21.5 GB |
| Qwen3.8-27B | splash-m1 | 162 s（含校准） | 34.8 s | 0.20–0.44 s | 20–23 | 18.9 s | 25–35 | 24.4 GB |

原始数据见 scratchpad：`eval/r-*.jsonl`。在同一台机器上，作为对照的 Qwen3-8B-4bit 跑 MLX 解码约 65 tok/s。

## iDoris 托管下的兼容性

- `setup omlx --managed` 识别到 `version: 0.8.6rc1`，引擎可执行文件路径不变（`/Applications/oMLX.app/Contents/MacOS/omlx-cli`）。
- 拉起、就绪、`/v1/models`、按需加载与预算驱逐都正常。停止 iDoris 时，自有引擎随之退出。
- **Splash 在托管模式下可用**：每个模型的 `external_engine: "splash"` 写在 iDoris 自己 base（`<状态目录>/omlx-base/model_settings.json`）里。进程链是 iDoris → omlx-server → 看门狗 shell → splash。oMLX 用看门狗把 Splash 的寿命绑在自己身上，停 iDoris 后 Splash 也被清理（已核实没有残留进程）。
- Splash 需要每个模型家族的 DFlash2 草稿放在模型目录里。草稿缺 `config.json` 时 Splash 识别不了（这次 hf-mirror 漏下了小文件，改从 huggingface.co 补齐）。
- 生成的组件卡里 `version_pin` 仍写 `omlx@0.6.4`，是模板值，和实际引擎版本无关。不影响 key 注入判断（只看前缀 `omlx@`）。

## 发现的 iDoris 问题（未改代码，等你定）

1. **`disable_thinking: true` 对 oMLX 不生效**（0.8.4 和 0.8.6rc1 都一样）。oMLX 只认顶层 `enable_thinking` 或 `chat_template_kwargs.enable_thinking`。iDoris 把 `disable_thinking` 原样透传，oMLX 直接忽略，模型照样思考。实测 `1+1=?只回答数字` 加 `disable_thinking:true` 时，40 个 token 全花在 reasoning 上；改用 `chat_template_kwargs.enable_thinking:false` 时立刻答「2」。如果 Agent24 是靠 `disable_thinking` 关思考，它的每次请求都在白白多耗 token 和时间。修法二选一：
   - iDoris 在转发给 oMLX 时，把 `disable_thinking:true` 翻译成 `chat_template_kwargs.enable_thinking:false`；
   - 或者在契约里写明只认 `chat_template_kwargs`，让 Agent24 改。
2. **本地模型扫描漏掉 OptiQ 模型**。`Qwen3.8-27B-OptiQ-4bit` 和 `Qwen3.6-35B-A3B-OptiQ-4bit` 的架构名是 `…ForConditionalGeneration`，但没有 `vision_config`，`idoris models local` 把它们判成 Unknown 后丢掉。推荐接口因此看不到这两个本机最强的 chat 模型。oMLX 自己能正常列出和加载它们。

## 文件与回退

- oMLX 0.8.4 备份：scratchpad `omlx-dl/oMLX-0.8.4.app`（重启或清理后会消失；也可以从 GitHub 重新下载 v0.8.4）。
- splash-m1：`~/Library/Application Support/Splash-M1/`，启动器在 `~/.local/bin/splash-m1`。卸载用其发布页的 `uninstall-m1.sh`。
- 新下载的模型（`~/.omlx/models/`）：`Qwen3.6-35B-A3B-DFlash2`（1.05 GB）、`Qwen3.8-27B-DFlash2`（3.85 GB）、`Qwen4-35B-A3B-Dflash2`（0.79 GB）。都是 Splash 用的草稿模型。
- 用户自己的 `~/.omlx/model_settings.json` 没改。Splash 设置只写在评估用的独立 base 里，所以用户手动打开 oMLX.app 时仍走 MLX 引擎。
