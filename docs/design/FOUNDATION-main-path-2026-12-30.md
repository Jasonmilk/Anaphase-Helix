# Foundation 主入口设计与运维说明（2026-12-30）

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

## 续聊 `job_id` 解析边界

`/v1/chat` 的 `job_id` 为空白（含仅空格）时视为未提供，正常启动新 period。只要 `job_id` 非空，必须通过既有 `session_events::resolve_period(PeriodRef::parse(key))` **唯一解析**，且在 Tuck 可达性探测、adapter 构造、模型调用、安全门查询、Tentacle 行动与新 period 创建之前完成判定；失败直接返回 409，绝不静默当新会话：

| 情况 | HTTP | `error` 码 | 说明 |
|---|---|---|---|
| 找不到匹配 period | 409 | `parent_not_found` | detail 写明 key；不新建 period |
| 匹配到多个 period（歧义） | 409 | `parent_ambiguous` | detail 列出候选 period id；不猜测、不新建 period |
| 解析/读取事件失败 | 409 | `parent_resolution_failed` | detail 含读取/解析错误；不新建 period |
| 唯一解析到旧 period | 409 | `legacy_read_only` | 含 `MissingKernelPayload`；旧文件只读、不修改、不删除 |
| 唯一解析到 kernel period | 409 | `resume_not_supported` | 当前已知限制：不实现 kernel 续聊/跨进程续跑，下一单再处理 |
| 唯一解析到 period 但检查/重放失败 | 409 | `parent_unreadable` | detail 含重放错误；不新建 period |

所有上述错误响应体格式一致：`{"runtime":"foundation","done":false,"success":false,"error":"<code>","detail":"..."}`（`legacy_read_only` / `resume_not_supported` 带 `period_id`）。

## 当前已知限制

- kernel period 续聊、跨进程/崩溃续跑尚未实现（当前返回 409 `resume_not_supported`）。
- 旧 period 只读保留，不自动补写 `data.kernel`。
- foundation 路径仍是显式 opt-in；默认 legacy 与旧实现未删除、未归档。
- 安全审计 / HITL / Tuck 门当前不构成完整权限系统，SD-03 / SD-05 仍 OPEN。
- 端到端测试使用本机契约兼容服务与合成凭据，不依赖付费外部 API key，也不代表已连接 live 生产服务。