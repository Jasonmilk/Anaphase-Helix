# ADR-0058：Critical 审批与模型偏好的 Foundation HTTP 合同

- **状态**: Active · 部分取代（2027-01-01；§5 的监听/认证边界由 ADR-0059 取代，其余 HTTP 合同仍有效）
- **日期**: 2026-12-31
- **仓**: anaphase-helix
- **关联**: anaphase:ADR-0056（会话级模型偏好与 FlowModus 纯路由消费）、anaphase:ADR-0057（Foundation `/v1/chat` 契约）、Cellrix:ADR-0051（model selection consumption）、ADR-0041（period 身份）
- **适用实现**: `src/foundation_entry.rs`、`src/runtime/approval.rs`、`src/model_preference.rs`、`src/main.rs`；真实消费端 `Cellrix/live-agent` 与 `Cellrix/cli/src/serve.rs`

## 1. 背景与范围

Critical 审批续接与模型偏好 HTTP 端点已经由 `up` opt-in WebUI 真实链路使用，但此前没有单一 ADR 固定其 JSON 字段、HTTP 状态映射、错误码、安全边界与已知语义限制。本 ADR 以**当前代码与真实 E2E/HTTP 测试实测行为**为准整理草稿，不改变已有实现语义；所有“应然”改动须另开实现卡并更新本文。

范围限定：

- 审批 428 / `/v1/approvals/resume` 只覆盖**显式 Foundation runtime**（`--runtime foundation` 或 `ANAPHASE_RUNTIME=foundation`）；legacy 默认 `/v1/chat` 不产生 428 pending，也不暴露审批用户面。
- 审批续接只执行**原 pending 的单条 Critical 工具调用**并记一条 `approval_resumed` 事件；不是原任务/整计划的自动恢复。原周期保持 `ApprovalPending`，续接周期没有最终回答/终态。
- 模型偏好 HTTP 端点描述的是已保存的用户选择（非路由裁决、非用量记录）；路由消费仍由 FlowModus 读模型按 ADR-0056 决定。
- 不改写 ADR-0056 / ADR-0057 原文；与旧 ADR 冲突处只记录现状并留给 lead 处置。

## 2. Critical 审批创建：`/v1/chat` 返回 428

当显式 Foundation runtime 的 `/v1/chat` 在规划/工具分派阶段遇到 Tentacle Critical 待批状态，返回 `HTTP 428 Precondition Required`，JSON 为公开待批展示（**不含** approval handle / `apv_` / `x-tentacle-approval-handle`）：

```json
{
  "runtime": "foundation",
  "status": "approval_pending",
  "done": false,
  "success": false,
  "pending": true,
  "error": "approval_pending",
  "reason": "approval_pending",
  "approval": {
    "request_id": "req_…",
    "tool": "<tool name>",
    "expires_at_ms": 0,
    "action_fingerprint": "<fingerprint>",
    "critical_reason": "<reason>",
    "operator_hint": "<shell-quoted absolute tentacle-operator command>"
  },
  "request_id": "req_…",
  "tool": "<tool name>",
  "expires_at_ms": 0,
  "action_fingerprint": "<fingerprint>",
  "critical_reason": "<reason>",
  "operator_hint": "<same command>",
  "resume": {
    "method": "POST",
    "path": "/v1/approvals/resume",
    "body": { "request_id": "req_…" }
  }
}
```

字段契约：

| 字段 | 契约 |
|---|---|
| `runtime` | 固定 `"foundation"` |
| `status` / `error` / `reason` | 均为 `"approval_pending"`（无 `approval` 对象的降级分支也保持同一组值） |
| `done` / `success` / `pending` | `false` / `false` / `true` |
| `approval` | 与顶层 `request_id`、`tool`、`expires_at_ms`、`action_fingerprint`、`critical_reason`、`operator_hint` 同值的公开展示对象；**无 handle** |
| `resume` | 固定的续接描述：`POST /v1/approvals/resume`，body 仅 `request_id` |
| 不存在字段 | 428 响应**没有** `period_id`、`model`、`route`、`journal_path`、`reply`、`delta`、`content`、`ok`，也没有任何 handle 字段；调用方不得推断已完成执行 |

`operator_hint` 是给人复制到真实 TTY 的 `tentacle-operator` 命令，Cellrix 只展示/复制文本，不执行、不 eval/shell；它是唯一人工批准入口的提示，不构成 API 侧批准动作。

## 3. 显式续接：`POST /v1/approvals/resume`

### 3.1 请求体

只接受一个 JSON 对象，且**恰好一个 key** `request_id`：

- 非 JSON 对象、多字段/少字段（含 `tool`、`params`、`handle`、`force` 等未知字段）、`request_id` 非字符串/空/超过 256 字节/含控制字符：`HTTP 400`，`error:"bad_request"`，`executed:false`，不触达 Tentacle，不改变注册表。
- 原始 `tool`、规范化 `params`、调用者凭据与 approval handle 只保留在 Anaphase 进程内存中，调用方不能覆盖或伪造。

### 3.2 成功执行（HTTP 200）

当带出 pending 并成功执行原单条工具调用、且 journal 落盘成功：

- `HTTP 200`
- `runtime:"foundation"`，`status:"tool_completed"`，`done:false`，`success:true`，`ok:true`，`resumed:true`，`executed:true`，`pending:false`
- `tool`、`request_id`、`period_id`（续接新建的 period 身份）
- `journal_path`：本次单步 journal 路径
- `result`：`{ok:true, data:<工具原始输出>, error:"", duration_ms:<u64>}`
- 无 `error` / `journal_error` / `detail`
- 不调用 LLM / FlowModus / 重新规划；只执行原 pending 工具并记 `approval_resumed`（event/journal 中可见 `outcome="tool_executed"` 或等价工具结果）。

若工具本身执行失败但 journal 成功落盘，仍为 `HTTP 200` 但不伪造成功：

- `status:"tool_failed"`，`success:false`，`ok:false`，`resumed:true`，`executed:true`，`pending:false`
- `error:"tool_failed"`，`result.ok:false`，`result.error` 保留工具错误。

### 3.3 执行后 journal 写失败（HTTP 500，保留已执行事实）

若工具已经执行，但执行后的单步 journal 写入失败：

- `HTTP 500`
- `status:"approval_resume_journal_failed"`，`error:"approval_resume_journal_failed"`
- `success:false`，`ok:false`，`resumed:true`，`executed:true`，`pending:false`
- 保留 `tool`、`request_id`、`period_id`、`journal_path`、`result`（含工具真实输出）与 `journal_error`
- 与执行前 journal 失败区分：后者由 `ResumeOutcome::Failed` 分支返回 `HTTP 500`、`status/error:"approval_resume_journal_failed"`、`resumed:true`、`executed:false`、`ok:false`、`success:false`、`pending:false`、`detail`，无 `result` / `journal_path` / `journal_error` 字段（字段存在性以代码枚举变体为准）。

### 3.4 未执行/拒绝/不可用映射

`ResumeOutcome::NotResumable`（注册表查找/重复消费）返回 `resumed:false`、`executed:false`、`pending:false`、`done:false`、`success:false`、`ok:false`、`status == error`、`error`、`detail`、`request_id`：

| 场景 | HTTP | `error` / `status` | 关键语义 |
|---|---:|---|---|
| `request_id` 从未存在于本进程、Anaphase 已重启、pending 过期已清理、或 consumed 墓碑过期被清理 | 404 | `approval_continuation_unknown` | 不触达 Tentacle；detail 保留“expired, never issued, or Anaphase restarted”口径；到期清理后由 409 变为 404 |
| 同一 `request_id` 已被消费/终结且仍在保留期 | 409 | `approval_continuation_consumed` | 不重复执行 |
| 同一 `request_id` 已有续接 in-flight | 409 | `approval_resume_in_progress` | 并发冲突，不重复执行 |

`ResumeOutcome::Failed`（已认领/进入续接路径但在执行前失败）返回 `resumed:true`、`pending:false`、`done:false`、`success:false`、`ok:false`、`status == error`、`error`、`detail`、`request_id`，可带 `tool`，`executed` 表示工具是否实际已执行（执行前失败为 `false`）：

| 场景 | HTTP | `error` / `status` | 备注 |
|---|---:|---|---|
| operator deny / expired / invalidated_restart | 403 | `tentacle_approval_denied` | `detail` 保留 Tentacle 具名原因（如 `approval_denied_by_operator`、`approval_expired`、`approval_invalidated_restart`） |
| operator freeze / execution frozen | 403 | `tentacle_execution_frozen` | 不执行；unfreeze 后原 pending 仍可按状态恢复 |
| Tentacle approval 不可用/安全状态不可用 | 503 | `tentacle_approval_unavailable` 或 `tentacle_security_state_unavailable` | fail-closed |
| Tentacle 协议/响应不可解析错误 | 502 | `tentacle_approval_protocol_error` | fail-closed |
| 执行前单步 journal 开始失败 | 500 | `approval_resume_journal_failed` | `executed:false` |
| 其他未具名内部失败 | 500 | 原 `error_code` | 默认内部错误分支 |

“仍为 pending”时（`ResumeOutcome::Pending`）返回 `HTTP 428` 且 payload 与 §2 的公开 pending 展示一致（是否发生此分支由 Tentacle 状态与续接协议决定；真实 E2E 覆盖正常/拒绝/freeze/TTL/重启/invalidated 路径）。

### 3.5 并发与注册表保留（与 ADR 同步的清理契约）

- 注册表是进程内存态；`request_id` 仅能绑定本进程一次。`begin_resume` 对同 `request_id` 单飞（in-flight 时返回 409 `approval_resume_in_progress`），成功后立即进入 consumed 墓碑，重复请求 409 `approval_continuation_consumed`。
- 当前实现常量（2027-01-01 lead 验收）：pending 容量 1024、consumed 容量 4096、consumed TTL 10 分钟；pending 过期以 Tentacle 的 `expires_at_ms` 为准。`remember` 在 pending 满时具名失败 `approval_registry_pending_capacity_exceeded`，不驱逐仍有效的 pending。
- pending 过期（超过 `expires_at_ms`）后不再可续接，不触达 Tentacle；清理后按 404 `approval_continuation_unknown` 语义处理。
- consumed 墓碑有有界 TTL/容量上界；到期或淘汰后同样回落为 404 `approval_continuation_unknown`（不会永久保留 409）。in-flight 条目不被清理，保证正在执行的续接可收口。
- 进程重启丢失所有 pending/consumed（404），这是刻意 fail-closed；不把 handle/审批内容写入磁盘。

### 3.6 已知语义边界（不得误读）

1. 仅执行单条待批工具调用；原周期仍 `ApprovalPending`，原任务不会自动产生最终回答/进入完成态；不得对外宣称“整计划恢复/自动完成”。
2. 只有显式 Foundation runtime 支持 428/续接；`up` 默认 legacy 行为保持原样。
3. 无 API 侧 approve/deny/freeze 动作；唯一批准渠道是真实 TTY 的 `tentacle-operator`。Cellrix WebUI 只展示/复制 `operator_hint`，不执行 shell。
4. 无 handle 泄漏：428、续接响应、journal、事件、HTTP 错误与 operator 输出均不含 `apv_` 或 `x-tentacle-approval-handle`。

## 4. 会话模型偏好：`GET/POST /v1/model-preference`

### 4.1 语义与存储

- 偏好是用户选择 sidecar，不是路由裁决；保存在 `session_events_path/.model_preferences/`：
  - 选中会话：`<conversation_root>.json`（root 必须是合法 period id）；
  - 新会话草稿：`_new.json`，在该新会话首个 period 成为 root 时由 `adopt_draft` 采纳为 root 文件并移除草稿。
- 写入采用同目录临时文件 + rename 原子替换，`updated_at` 为 UTC RFC3339 秒精度；返回的 `preference` 为 `null`（default/无记录/已清除）或记录对象：
  `{ "mode": "auto"|"manual"|"group", "supplier_id"?: string, "model_id"?: string, "group_id"?: string, "updated_at": string }`。
- 偏好读取不做路由；下一 Turn 继续由 FlowModus 路由路径消费（ADR-0056）。GET 不修改文件/不产生路由请求。

### 4.2 `GET /v1/model-preference?conversation_id=<root>`

- `conversation_id` 缺省/空串（trim 后空）：读新会话草稿 `_new.json`，响应 `conversation_id:""`。
- 非空 `conversation_id`：必须是 `<=256 bytes` 且无控制字符（否则 `400 invalid_conversation_id`），且必须存在于 `list_periods/group_into_conversations` 的真实会话 root（否则 `404 unknown_conversation`）；通过后读取该 root 偏好。
- 成功 `200`：`{"ok":true,"conversation_id":"<root 或空>","preference": <记录或 null>}`。
- 失败 `{"ok":false,"error":"...","detail":"..."}`：
  - `400 invalid_conversation_id`：长度/控制字符不合法；
  - `404 unknown_conversation`：会话不存在；
  - `503 model_preference_unavailable`：未配置 `session_events_path` 或无法列出会话事件；
  - `500 model_preference_invalid`：偏好文件损坏或未知 mode（fail-closed，不返回旧值/默认值伪装成功）。

### 4.3 `POST /v1/model-preference`

请求必须是 JSON 对象，允许 key 仅 `mode`、`conversation_id`、`supplier_id`、`model_id`、`group_id`；未知字段或非对象：`400 bad_request`。字符串字段 trim；空串视为缺省（`null` 等同缺省）；长度 >256 bytes 或控制字符：`400`（`mode` 字段为 `invalid_mode`，其余字段为 `bad_request`）。

`mode` 必填，允许值与严格组合（多带无关字段一律 400）：

| `mode` | 必填/禁止字段 | 行为 | 成功响应 `preference` |
|---|---|---|---|
| `default` | 禁止 `supplier_id`/`model_id`/`group_id` | 清除目标偏好文件（不存在也成功） | `null` |
| `auto` | 禁止 `supplier_id`/`model_id`/`group_id` | 保存 `{mode:"auto"}` | 记录对象 |
| `manual` | 必须 `supplier_id` 与 `model_id`，禁止 `group_id` | 保存 `{mode:"manual",supplier_id,model_id}` | 记录对象 |
| `group` | 必须 `group_id`，禁止 `supplier_id` 与 `model_id` | 保存 `{mode:"group",group_id}` | 记录对象 |

`conversation_id` 缺省/空串：写入新会话草稿 `_new.json`（响应 `conversation_id:""`）；非空：先按 §4.2 校验真实会话 root（`404 unknown_conversation`/`503 unavailable`），再写 `<root>.json`。

成功 `200`：`{"ok":true,"conversation_id":"<root 或空>","preference": <记录或 null>,"message":"..."}`（`message` 为人类可读保存/清除提示，不参与机器判定）。错误响应统一 `{"ok":false,"error":"...","detail":"..."}`：

- `400 bad_request`：非对象、未知字段、字段类型/长度/控制字符不合法（除 `mode` 外）；
- `400 invalid_mode`：`mode` 缺失/为空/非字符串/不在 `default|auto|manual|group`；
- `400 invalid_parameters`：模式字段组合不合法；
- `404 unknown_conversation`：`conversation_id` 不存在；
- `503 model_preference_unavailable`：未配置事件目录或无法验证会话 root；
- `500 model_preference_write_failed`：持久化/清除写失败；
- `500 model_preference_invalid` 不在 POST 写入路径中（POST 不加载旧值）；损坏旧文件会在后续 GET/续聊读取时 fail-closed。

### 4.4 边界与限制

- 此端点只保存/回显用户偏好，不保证所选模型/分组存在于 FlowModus contract，也不触发路由；实际模型链路由下一轮 `/v1/chat` 的 FlowModus 纯路由决定。
- `GET/POST` 的 `conversation_id` 校验依赖 `session_events_path` 可读且存在真实会话 root；新会话草稿不会被 `GET` 当作某个 root 的偏好。
- 既有 legacy stdio `set_model_preference` 与 HTTP 端点共用 `model_preference` 持久化实现；不新增独立偏好文件格式。

## 5. 安全边界与认证（必须如实披露）

- **监听与认证现状**：CAP HTTP 监听 `0.0.0.0:<cap_http_port>`（不是仅 loopback）；除 `/v1/bind/` 与 `/v1/health` 外走 `verify_bearer`，但在 bind state **未绑定**时 `verify_bearer` 直接 `Ok(())`（无逐请求认证）；`/v1/health` 始终免鉴权。因此本 ADR 的审批/偏好接口**不宣称对外网络安全**，必须由本机/可信网络部署与 bind 状态兜底；任何加固另开卡。
- 不缓存任何用于审批授权、模型偏好路由、运行时 gate 放行或安全决策的判定；health 缓存仅为 `/v1/health` 展示结果，不供 `gate_ok` 或安全决策使用（见对应清理卡实现）。
- 审批只认 `request_id`，不接收/回显 handle；`operator_hint` 仅供人复制到真实 TTY，WebUI 不得执行/eval；无 approve/deny/freeze HTTP API。
- 所有进入 Cellrix WebUI 的 428/resume 展示字段（`tool`、`critical_reason`、`action_fingerprint`、`operator_hint`、`tool_result` 等）必须按展示层规则做 HTML/文本转义；本 ADR 约束服务端字段不含 handle，不替代前端转义。

> ⚠️ **部分取代（2027-01-01，ADR-0059）**：本节关于“监听 `0.0.0.0:<cap_http_port>`”“未绑定态 `verify_bearer` 直接放行”“`/v1/health` 始终免鉴权”的现状描述已失效（原句按 ADR 规则保留作历史记录）。现行默认是 `127.0.0.1`，未绑定态除 `/v1/health` 与 loopback 最小 `/v1/bind/*` 外一律 401，只有显式 loopback 本地开发模式才未鉴权；完整现行边界见 [ADR-0059](ADR-0059-cap-http-bind-and-unbound-auth.md)。§5 其余不缓存/不泄漏/转义约束与 §2–§4 HTTP 合同不变。

## 6. 后果与未决项

- **正**：审批 pending/resume 与模型偏好有可测试、可核对的状态/字段/错误码单一文字事实源；真实消费端（Cellrix live-agent）与测试可据此对齐；不改变现有行为，降低“证据卡与实现口径漂移”风险。
- **验收与后续**（2027-01-01）：
  - 本 ADR 由 lead 验收转为 Active（2027-01-01，切默认前收尾 A）；不覆盖 ADR-0056/0057 正文，也不改变既有审批/偏好语义。
  - 审批注册表 TTL/容量参数已随本卡实现固定为 §3.5 所列常量；如需配置化或变更，须另开卡并同步 §3.5，不改变安全语义。
  - CAP HTTP 认证/监听边界（§5）是既存安全债务，已登记至 helix-mind 安全总账 SD-09（OPEN）；不在本 ADR 解决。在非可信网络/远程部署前必须修复，或由 Accountable 明确接受本机/可信网络边界。
  - health 探针缓存仅影响 `/v1/health` 展示，不是本 ADR 的 HTTP 契约变更；其边界由验收记录与代码测试约束，`gate_ok` 仍逐次真实探测。

> ⚠️ **后续（2027-01-01）**：上述“SD-09 OPEN / §5 旧监听认证边界”条目已由 [ADR-0059](ADR-0059-cap-http-bind-and-unbound-auth.md) 部分取代，默认网络暴露关闭已在 SD-09 小修中完成；SD-09 当前状态以 helix-mind 安全总账的签收记录为准。
