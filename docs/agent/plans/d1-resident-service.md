# D1：iDoris 作为 Agent24 通用常驻服务（v0.8.0）

状态：2026-12-29 开工。与 Agent24 主会话定稿（双方消息确认），jason 拍板排在本机出图之前。

## 背景

Agent24 内核要删掉专门安装、看管 iDoris 的约 8100 行代码（`agent24-idoris`），改用通用「常驻服务」机制加载 iDoris。内核对任何常驻服务只做以下几件事：

1. 安装 tar.gz，校验 sha256 和签名。
2. 清空环境，只留 `PATH`、`HOME`、`TMPDIR`、`LANG`。
3. 在独立进程组里执行锁里的 `executables[0]`。参数来自锁的 `run.args`，模板变量只有 `{port}`（一个回环端口）和 `{data_dir}`（数据目录，同时是工作目录）。
4. 轮询 `GET /health`，返回 2xx 即视为就绪。
5. 停止时对整组发 TERM，等 `stop_grace_ms` 后发 KILL。

下面的约定按 Agent24 的 `docs/architecture/COMPONENT-SPEC-v1.md`（分支 ab/ui）制定。

## 定稿的约定

### 启动

```
idoris serve --port <n> --data-dir <绝对路径> --launch-secret-stdin
```

- 三个参数必须同时出现，顺序不限，只接受 `--port <n>` 这种空格分隔的写法，不接受 `--port=<n>`。
- 新参数和旧参数（`--launcher-stdin`、`--admin-token-stdin`）不能混用，混用报用法错误。
- 旧的三种形式（`serve`、`serve --admin-token-stdin`、`serve --launcher-stdin`）行为一个字节都不变，D2 再删。
- 新路径不读任何 `IDORIS_*` 环境变量，所有配置固定如下：

| 项 | 新路径的取值 |
|---|---|
| 监听 | `127.0.0.1:<port>`，单端口 |
| 数据库 | `<data_dir>/idoris.sqlite3` |
| 状态目录 | `<data_dir>/state` |
| 组件目录 | `<data_dir>/components`，首次由导入或首次配置生成 |
| catalog、routing-policy | 可执行文件旁的 `config/`（随包） |
| 部署形态 | personal，固定 |
| 订阅 | 和旧路径不设环境变量时的默认行为一致 |
| 加载期限 | 默认 180 秒 |
| 内存预算 | 自己算，见下文 |
| 引擎退出处理 | 退出时停掉自己拉起的引擎（`stop_on_exit = owned`） |

### 启动密钥

- 内核在 stdin 写一行「64 位小写 hex + `\n`」，然后关闭 stdin。iDoris 读到第一个换行就停。复用 `launcher_frame` 的读取限制：10 秒超时、长度上限。格式不对就以用法错误退出，错误信息里不回显密钥内容。
- 密钥只放在内存里，不落库，每次启动都换新。
- 数据面（除 `/health` 外）和 `/admin/*` 都接受 `Authorization: Bearer <密钥>`。数据面同时继续接受库里已有的 virtual key，导入的旧 key 仍然有效。
- `/health` 不鉴权。

### 单端口

- 新路径只监听一个端口：把 `build_admin_app_with_engines` 的路由（本来就挂在 `/admin/` 和 `/admin/api/v1`）并到数据面上。
- 新路径不写发现文件，不做登记 socket。
- 云形态不变。

### 就绪与退出

- `ready_http_path` 用 `/health`。端口一绑定就返回 200。引擎还没起来时，数据面返回 503 `idoris_starting`；Agent24 看到 `phase != "ready"` 就显示「准备中」。
- 每 2 秒检查一次 `getppid()`。父进程变了（变成 1，或者和启动时记下的不一样），就走正常收尾退出，和收到 SIGTERM 时一样。
- 收尾总期限仍是 16 秒，锁里写 `stop_grace_ms: 20000`。

### 内存预算

- 启动时计算 `probed_gpu_available_bytes(current_ram_bytes())`，作为 `allocated_budget_bytes: Some(bytes)` 传给加载账本和 oMLX 的 `--memory-guard-gb`。
- 推荐接口继续传 `None`，保持今天不扣 1 GB 余量的推荐行为。

### 旧状态导入（PR-A）

- 触发条件：新路径启动时，`<data_dir>` 里既没有 `idoris.sqlite3` 也没有 `components/`，并且旧根目录 `$HOME/Library/Application Support/Agent24/idoris` 存在。
- 导入的内容：
  - `data/idoris.sqlite3`：用 `VACUUM INTO` 拷成 `<data_dir>/idoris.sqlite3`。源库以只读方式打开，WAL 也会一并包含进来。
  - `installation.json` 里 `components_dir` 指向的那一代组件卡目录：整目录拷到 `<data_dir>/components/`，其他代不拷。
  - `data/cloud-tier/device.json`（如果有）：拷到 `<data_dir>/cloud-tier/device.json`，权限 0600，目录 0700。
- 不拷的内容：所有 `*.lock`、`run/`、`state/`（引擎所有权记录、加载围栏、omlx-base），以及 Agent24 自己的 consents、transactions、operations.json。
- 旧目录不删。
- 导入在打开数据库之前同步完成，只是本地拷贝，很快。导入失败不影响启动：写一行日志，当作空目录继续启动。
- 拷贝先写到同级临时目录，完成后再 rename 到位，所以导入到一半中断也不会留下半成品，下次启动会重试。

### 改日常/深度模型（PR-B）

`PUT /admin/api/v1/roles/{role}`，`role` 只能是 `daily` 或 `deep`。

- 请求体：`{"model":"<oMLX 模型 id>"}`。
- 执行顺序：
  1. 校验模型 id，并确认已安装。
  2. 先用 Supervisor 加载新模型。
  3. 加载成功后，再切换内存里的绑定（`Arc<RwLock<..>>`，数据面和 Admin 共用一份），然后写回 `<data_dir>/components/omlx.yaml`。
  4. 返回 200：`{"role","model","previous","already_loaded","load_ms"}`。
- 失败一律不改绑定，相当于仍在原模型上：

| 情况 | 返回 |
|---|---|
| role 不对 | 404 |
| 请求体不对 | 400 `unsupported_field` |
| 模型未安装 | 400 `model_not_installed` |
| 已有切换在进行 | 409 `role_switch_in_progress`，不排队 |
| Supervisor 忙 | 503 `supervisor_busy` |
| 加载失败 | 沿用 warmup 的 503/504 |
| 写盘失败 | 500 `role_persist_failed`，内存绑定改回原值 |

- 加载这一段上限 190 秒（到点 504，绑定不变）；切绑定和写盘不受期限取消。客户端超时设 200 秒。
- `GET /admin/api/v1/roles` 增加每个角色当前绑定的模型 id。
- 契约版本升到 1.6.0。

### 首次自动配置（PR-B）

- 触发条件：组件目录里没有托管卡（导入之后再判断）。
- 在打开组件目录、读卡之前同步完成：用进程内的 `setup omlx --managed` 逻辑生成托管卡，写到 `<data_dir>/components`。只写文件、不连引擎（要找到并校验 `omlx-cli`，正常不到 1 秒，签名首次校验约 6 秒，远低于 60 秒就绪时限）。失败（例如没装 oMLX）只记一行日志、不写文件，按现有目录继续启动。
- `daily` 绑定 `recommend_chat` 的结果，前提是这个模型已安装；没安装就不绑。`deep` 留空。没绑上时 `/health` 多一个字段 `daily_unbound_reason`：`model_not_installed`、`recommendation_unavailable`、推荐自己的原因，或首次配置失败时 setup 的错误码；目录里已有非托管的同名卡（`omlx.yaml`、`subscription.yaml`、伴生卡）时不写、不覆盖，报 `unmanaged_cards_present`；绑上了或没跑首次配置时不出现。
- 写好卡后走正常启动，由引擎管理器拉起引擎。iDoris 不下载模型。

### 发布

- 发布说明附上锁片段，Agent24 照抄：`contract: {name:"idoris", major:1, min_minor:6, tested:"1.6.0"}`、`run: {form:"resident", args:["serve","--port","{port}","--data-dir","{data_dir}","--launch-secret-stdin"], ready_http_path:"/health", secret:"stdin"}`、`start:"background"`、`stop_grace_ms:20000`。`provides` 保留 `model-gateway`，`files` 不变。

## 拆分

- PR-A：启动参数、data_dir、单端口、启动密钥、父进程检查、内存预算、导入、保留旧方式，以及接口规范里对应的部分。
- PR-B：`PUT roles`、`GET roles` 返回绑定、首次自动配置、契约升到 1.6.0。
- 两个 PR 都合并后发 v0.8.0。PR-A 合并后，把 `/health` 和 `/admin` 的实际返回形状发给 Agent24。

## 不做

- 不做应用内下载模型。
- 不改 `/health` 的状态码语义。
- 不加新的防护层，见 `feedback-no-over-defense`。
