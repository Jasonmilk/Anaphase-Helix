# Foundation 主入口设计与运维说明（2026-12-30，2.5 切换就绪）

## 当前定位

Anaphase 的真实 HTTP 入口 `POST /v1/chat` 支持显式切换到已验收的 Foundation Kernel/Runtime；**默认仍是 legacy**。旧 `run_cycle` / `pipeline` 尚未归档，仍作为默认可回退路径保留。当前新路径仍是显式 opt-in，**不宣称完整权限系统**；SD-03 / SD-05 仍 OPEN。

## 开关

- 显式启用：启动 `anaphase` 时传 `--runtime foundation`，或设置环境变量 `ANAPHASE_RUNTIME=foundation`（`--runtime` 写入同一 env）。
- 默认：不设置或设为 `legacy`（空值等同）时走原 legacy 路径。
- 未知值：启动校验失败，进程以 `exit 2` 退出，**不会静默当 legacy**。
- foundation 模式下，`/v1/chat` 在所有旧路径装配前进入 `foundation_entry::http_chat` 并直接返回；任何错误都在 foundation 路径具名返回，不落回旧 `run_cycle` / `pipeline`。
- 只读辅助端点：`GET /v1/runtime/info`、`GET /v1/runtime/period?id=<period_id>`。

## foundation 模式配置与部署层契约

启用 foundation 模式时 `/v1/chat` 要求以下配置非空（缺失返回 `503 foundation_unavailable`）：

- `session_events_path`：事件/唯一事实源目录（`SessionEventStream` 日志）
- `mind_endpoint`：Helix-Mind gRPC 记忆服务
- `tentacle_endpoint`：Tentacle gRPC 行动服务
- `reasoning_endpoint`：模型上游 HTTP 端点（单凭据边界仍由既有配置管理）
- `tuck_endpoint`：Tuck 端点；安全门 URL 默认由它派生（`/v1/security/gate`），也可用 `ANAPHASE_SECURITY_GATE_URL` 显式覆盖

模型路由走既有 FlowModus 契约/路由配置（如 `flowmodus_contract_endpoint`）与路由消费链；路由成功才写 RouteSlot，失败具名 `model_route_failed`，不回落旧模型路径。

部署层环境变量（不写入仓库或事件日志）：

- `ANAPHASE_SAFETY_AUDIT_URL`：安全审计服务地址。请求为 `POST {"action":"execute","content":"<tool>"}`，成功响应 `2xx` 且 JSON `{"allow":true|false}`。**未配置、不可达、非 2xx、响应无效一律视为审计不可用 → Block（D2=A fail-closed）**，不存在自动放行或隐式降级。
- `ANAPHASE_SECURITY_GATE_TOKEN`（可选）：设置后在 `/v1/security/gate` 请求带 `Authorization: Bearer <token>`；Tuck 的 401/403/503/200 拒绝保持独立具名语义（`gate_auth_failed` / `gate_insufficient_scope` / `gate_unavailable` / `gate_reject` / `gate_hitl_required`）。
- 安全审计适配器是部署层契约；仓库内不包含生产安全审计后端。

## 主入口预检限定（重要）

真实主入口在分流到 foundation 之前，仍会对 Tuck 做一次既有的 **TCP 可达性预检**（`health::gate_ok`）：**Tuck 不可达时先返回既有 `503 {"error":"tuck unreachable", ...}`**，尚未进入 `foundation_entry` 的父引用解析。因此下文“父引用拒绝零副作用”的精确范围是：**Tuck TCP 可达之后**，父引用解析与检查发生在 foundation 内适配器构造、HTTP 安全门查询、模型调用、安全审计、Tentacle 行动与新 period 创建之前；这些拒绝不会新增/改写事件文件，也不产生 LLM/门/审计/FlowModus/Tentacle 执行请求。该 TCP 探测本身不是一次 HTTP 安全门请求。

## 续聊语义：新 period + 父子 lineage + journal 历史

当 `job_id` 唯一解析到已存在的 kernel period 时，**不延长已完成 period，也不返回 409**；本轮启动一个新的 kernel period，并在其 journal 中记录续接关系：

- 新 period 的首个事件写入 `ContinuationRecorded { parent_period_id }`（kernel 事件 kind `continuation_recorded`，事件类型 `context/inject`；行顶层 `data.resume_from` 为父 period id）。既有 `session_events` 的 `/v1/sessions` 分组与 lineage 读取因此自然把链上的 period 归到同一会话 root。
- Kernel 状态 `JobState.parent_period_id` 记录直接父 period；旧 period 为 `None`，其摘要序列化字节与旧 checkpoint 保持兼容。
- 新 period 的 replay/checkpoint 仍从自身 journal 确定性重放成立（`Kernel::replay` 校验 checkpoint）；lineage 从事件流可读、可重放，不依赖内存或第二 store。
- 前序对话历史**只从既有 kernel journal 的祖先链确定性读取**（`runtime::period::conversation_history`）：最多最近 8 轮（`MAX_HISTORY_TURNS=8`），每条用户/助手字段最多 800 字符（`HISTORY_TURN_CHARS=800`），祖先遍历上限 32 次；遇到循环、非 kernel 祖先或读取/重放错误即失败并映射为 `parent_unreadable`，不把坏链静默当新会话。历史块进入 plan/continue/final prompt，但**不写入新 kernel state、不建第二份会话/状态/证据**；父 journal 已脱敏，读取不会改写其字节。
- 本轮响应 `job_id` 返回**新 period 的唯一 `period_id`**（即使重复相同 message 也不会与其他轮次歧义），可直接作为下一轮续聊锚点；派生的 replay job id 保留在 `replay_job_id`。至少三轮（首轮 → 第二轮 → 第三轮）已由真实二进制测试覆盖。

### `job_id` 解析边界

`/v1/chat` 的 `job_id` 为空白（含仅空格）时视为未提供，正常启动新 period。只要 `job_id` 非空，必须通过既有 `session_events::resolve_period(PeriodRef::parse(key))` **唯一解析**；除主入口既有的 Tuck TCP 预检外，检查发生在 adapter 构造、模型调用、HTTP 安全门查询、安全审计、Tentacle 行动与新 period 创建之前；失败直接返回 409，绝不静默当新会话：

| 情况 | HTTP | 行为 / `error` 码 | 说明 |
|---|---|---|---|
| 找不到匹配 period | 409 | `parent_not_found` | detail 写明 key；不新建 period |
| 匹配到多个 period（歧义） | 409 | `parent_ambiguous` | detail 列出候选 period id；不猜测、不新建 period |
| 解析或读取事件失败 | 409 | `parent_resolution_failed` | detail 含读取/解析错误；不新建 period |
| 唯一解析到旧 legacy period | 409 | `legacy_read_only` | 含 `MissingKernelPayload` 与 `period_id`；旧文件只读、不修改、不删除、不补写 `data.kernel` |
| 唯一解析到 kernel period | 200 | 正常续聊 | 新 period + `continuation_recorded` lineage；用返回的 `job_id` 可继续下一轮 |
| 唯一解析到 period 但检查/重放失败 | 409 | `parent_unreadable` | detail 含 `inspect referenced period` 与重放/历史抽取错误；带 `period_id`；不新建 period、零副作用 |

所有上述 409 错误响应体格式一致：`{"runtime":"foundation","done":false,"success":false,"error":"<code>","detail":"..."}`（`legacy_read_only` / `parent_unreadable` 带 `period_id`；`parent_not_found` / `parent_ambiguous` / `parent_resolution_failed` 不带）。

## 模型 identity 与工具目录（共享单一来源）

- 新增库模块 `src/identity_prompt.rs`，从 legacy `main.rs` 抽出同一套 L0 身份（gene lock 文本 + `Lineage Name` 指令）与 L1 工具目录拼装（Tentacle `list_tools` 的 manifest 工具名/签名/描述 + 内置工具 + source discipline + runtime environment）。
- legacy 与 Foundation 共用该模块；Foundation 将拼装结果作为 system prompt 传给 `HttpReasoningAdapter`，因此模型请求中可观察到 gene lock identity、`Lineage Name` 指令、Tentacle 工具签名（如 `tool numbers(expression) — test arithmetic`）与 `[tools available` 块。**不在 prompt 硬编工具列表**，工具目录始终来自 Tentacle 清单与既有内置拼装。
- 探测失败时保持 legacy 降级边界（省略缺失段、回退内置工具/源纪律，不崩溃），但不再静默：降级原因写入 kernel 事件 `IdentityAssembled { observation }`（kind `identity_assembled`，observation-only 不进 DigestView），并随响应返回 `identity_degraded` 数组。原因取值：`gene_lock_not_configured`、`gene_lock_unreadable: ...`、`gene_lock_empty: ...`、`tentacle_endpoint_not_configured`、`tentacle_endpoint_empty`、`tentacle_tools_unavailable: ...`、`tentacle_tools_empty`。

## 真实消费端字段兼容（以 `Cellrix/live-agent` 只读源码对照）

`POST /v1/chat` 在 `Accept: text/event-stream` 下返回单帧 `data: <JSON>\n\n`；JSON 响应体同构。已按 `Cellrix/live-agent/src/main.rs` 的解析函数语义逐项核对（本单未启动 live-agent 进程，见“未覆盖项”）：

| live-agent 读取 | Foundation 响应字段 | 语义 / 实测 |
|---|---|---|
| `job_of` | 顶层 `job_id` 字符串 | 返回本轮新 period 的 `period_id`，作为下一轮 `job_id` 锚点；`replay_job_id` 额外保留派生 digest |
| `reply_of` | 顶层 `reply` 字符串 | 最终回复（同时保留 `delta` 兼容字段） |
| `model_of` | 顶层 `model` 字符串 | 路由/配置解析出的模型名 |
| `memory_of` | 顶层 `memory` **JSON 字符串** | 内含 `nodes`（整数，记忆命中节点数）、`newest`（可选 ISO 时间，无则显示 `-`）、`colloid`、`tools`；live-agent 显示格式 `记忆 {nodes} · {clock}` |
| `tools_of` | 从 `memory` JSON 字符串解析 `tools` 数组 | 每项 `{"tool": "...", "ok": bool, "ms": number, "source": "..."}`；live-agent 显示 `<tool> ✓/✗ <ms>ms`，空数组不显示 |

`memory` 摘要由既有单一来源 `run_cycle::memory_summary(nodes, evidence)` 生成（本单 `TaskReport` 增加 `memory_summary` 字段并在 controlled 路径填充）；同时保留 `period_id`、`parent_period_id`、`route`、`evidence_ids`、`memory_node_ids`、`memory_degraded`、`checkpoints`、`journal_path` 等既有字段。无工具证据时仍生成合法空摘要，不静默缺字段。

## 当前已知限制与未覆盖项

- **本单不实现跨进程/崩溃续跑或并发续聊抢占**；续聊是新 period 的持久 lineage 链，重放与历史读取均基于已落盘 journal。
- 旧 period 只读保留，不自动补写 `data.kernel`；所有不存在/歧义/失败/旧 period 拒绝均不改写旧文件。
- foundation 路径仍是显式 opt-in；默认 legacy 与旧 `run_cycle` / `pipeline` 未删除、未归档。
- 本单未在本机启动 `Cellrix/live-agent` 进程做真实两轮进程联调；真实消费端契约通过其源码解析器语义在真实二进制 `/v1/chat` 响应上逐字段断言（含三轮续聊）。若后续需要进程级联调，应作为单独验证项由 lead 决定。
- 安全审计 / HITL / Tuck 门当前不构成完整权限系统，SD-03 / SD-05 仍 OPEN。
- 端到端测试使用本机契约兼容服务与合成凭据，不依赖付费外部 API key，也不代表已连接 live 生产服务。