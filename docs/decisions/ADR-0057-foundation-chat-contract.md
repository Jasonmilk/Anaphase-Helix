# ADR-0057：Foundation 模式 `/v1/chat` 接口契约与双路径恢复口径

- **状态**: Active（2026-12-30，Accountable 确认；lead 验收通过；跨仓 consumer alignment 已完成）
- **日期**: 2026-12-30
- **仓**: anaphase-helix
- **关联**: ADR-0026（D2b 会话线程化）、ADR-0041（§7.2 / §7.6 双身份裁定）、ADR-0048（join 键用 `period_id`）、`docs/design/FOUNDATION-main-path-2026-12-30.md`

## 1. 背景

Foundation 主路径在显式 opt-in 模式下新增了 kernel period 连续续聊：`/v1/chat` 的响应把本轮新 period 的 `period_id` 放进了 `job_id`，把原派生的内容摘要放进 `replay_job_id`。既有 ADR 的文字是相反口径：

- ADR-0026 D2b：`/v1/chat` 的 done 事件携带 `job_id = derive_job_id(input)`，客户端将其设为下一轮锚点。
- ADR-0041 §7.2 / §7.6：保留两个身份——`job_id` 保确定性 replay / 重放句柄，`period_id` 保身份；跨来源 join 键改用 `period_id`。
- legacy 模式 `/v1/chat` 仍按上述旧约定返回 `job_id = derive_job_id(input)`、`period_id = 唯一 period id`。

同时，真实消费端 `Cellrix/live-agent` 存在两条不同的输入来源：直接 chat 路径把 `/v1/chat` 返回的 `job_id` 回传作为下一轮锚点；会话列表恢复路径 `fetch_session_jobs` / `resume_session` 从 `/v1/sessions` 的 `job_id` 取值并设为锚点。`/v1/sessions` 当前仍返回 `job_id = 派生摘要`、`period_id = 分配身份`，而 `period_id` 才是唯一身份。若把两者混写，会误以为“live-agent 全路径兼容”，也会让重复输入的恢复路径在不知情时撞上歧义。

本 ADR 只记录并固定显式 Foundation 模式的接口契约；不重写续聊/历史/identity 实现，不改变 legacy 默认行为，也不改其他仓。

## 2. 决策

### 2.1 Foundation 模式 `/v1/chat` 字段契约

仅在显式 Foundation 模式（`--runtime foundation` 或 `ANAPHASE_RUNTIME=foundation`）的 `/v1/chat` 生效；legacy 模式字段语义保持原样。

| 字段 | 契约 | 说明 |
|---|---|---|
| `job_id` | 字符串，**唯一续聊锚点** | 本轮新 period 的 `period_id`；不是内容摘要。客户端原样回传到下一轮 `/v1/chat` 的 `job_id` 即可续聊；相同输入重复执行也得到不同值，不会歧义 |
| `replay_job_id` | 字符串，内容摘要 | `derive_job_id(input)` 的确定性 replay 句柄；同输入重复执行会相同，**不得**作为 Foundation 续聊/恢复锚点 |
| `period_id` | 字符串，分配身份 | 本轮新 period 的唯一 `period_id`；成功响应中与 Foundation 模式的 `job_id` 相等，是跨来源 join 与恢复的首选键 |
| `parent_period_id` | 字符串或 `null` | 本轮若由已存在的 kernel period 续接而来，为其直接父 period id；新会话根为 `null` |
| `memory` | **JSON 字符串** | 沿用单一来源 `run_cycle::memory_summary`：解析后为 `{"nodes": 整数, "newest": 可空时间字符串, "colloid": 数值, "tools": [{"tool": 字符串, "ok": bool, "ms": 数值, "source": 字符串}]}`；无工具证据时仍返回合法空摘要，不省略字段 |
| `identity_degraded` | 字符串数组 | identity/工具目录探测降级原因（如 `gene_lock_not_configured`、`tentacle_tools_empty`）；无降级为空数组 |
| `reply` / `delta` / `model` / `route` | 既有字段 | 最终回复与兼容增量字段、模型名、路由观测；不因本 ADR 改变 |
| `runtime` / `done` / `success` / `reason` / `failure_reason` | 既有字段 | `runtime` 为 `"foundation"`；成功 `done=true, success=true`；错误返回同构 JSON（非 2xx 时 `done=false, success=false` 并带具名 `error` / `detail`） |
| `evidence_ids` / `memory_node_ids` / `memory_degraded` / `checkpoints` / `journal_path` | 既有字段 | 证据/记忆/降级读数、checkpoint 标签与 journal 路径；保持兼容 |

传输形态：

- `Accept: text/event-stream` 时返回**单帧** `data: <上述同一 JSON>\n\n`；非 SSE JSON 响应体与单帧内 JSON **同构**（同一 `report_payload`）。客户端不得依赖多帧/增量事件。
- 成功时 `job_id == period_id`；`replay_job_id` 独立保留摘要语义。失败响应不承诺这组字段，但 409 父引用错误保持 `runtime:"foundation"`、`done:false`、`success:false`、`error`、`detail`（相关时带 `legacy_read_only` / `period_id`）。
- 续聊拒绝边界不在本 ADR 重定义：空白 `job_id` 视为未提供；非空 `job_id` 唯一解析，旧 legacy period 为只读 409，找不到/歧义/读取失败/`parent_unreadable` 均为具名 409；延迟到后续实现变更时另行修订。

### 2.2 与 ADR-0041 双身份及 ADR-0026 D2b 的关系

- **双身份保留**：`period_id` 仍是身份与 join 键；内容摘要仍存在，只是 Foundation `/v1/chat` 把它放在 `replay_job_id`。因此 ADR-0041 §7.2 / §7.6 的双身份原则未被推翻，join 键仍是 `period_id`。
- **为何把 `job_id` 改为 period 身份**：真实消费端把 `/v1/chat` 的 `job_id` 直接当作下一轮锚点；相同输入重复执行时摘要相同，若继续用摘要作锚点会在“续聊哪一次执行”上歧义（旧实现同一摘要还会覆盖事件文件命名语义，Foundation 则为多 period）。把唯一 `period_id` 作为这个消费面锚点，使直接 chat 的续聊在重复输入下确定性成立；原确定性 replay 句柄不丢失，放在 `replay_job_id`。
- **范围限定**：本 ADR 只覆盖显式 Foundation 模式的 `/v1/chat` 响应字段命名；不修改 ADR-0026 / ADR-0041 的原文与状态。legacy `/v1/chat` 仍遵守 ADR-0026 D2b 的 `job_id = derive_job_id(input)`。若 lead 在验收本 ADR 时认为需要对旧 ADR 标注 `部分取代`，由 lead 按 `docs/decisions/README.md` 规则处理；本 ADR 不代签，也不改写旧 ADR 正文。
- **`GET /v1/sessions` 不变**：每个 `PeriodSummary` 仍返回 `job_id = 派生摘要`、`period_id = 分配身份`（并含 `parent` / `conversation_id` 等既有字段）；不得把 `/v1/chat` 的新 `job_id` 语义反推到 `/v1/sessions`。

### 2.3 两条恢复路径的消费契约（不得混用）

1. **直接 chat 续聊路径（已验证）**：调用 `POST /v1/chat`，取最终响应（或 SSE 单帧）顶层的 `job_id`（Foundation 下即 `period_id`），下一轮 `POST /v1/chat` 原样传 `job_id`。该路径在相同输入多次执行时每轮锚点仍唯一。
2. **会话列表恢复路径（当前消费端有已知缺口）**：客户端从 `GET /v1/sessions` 取条目时，条目里的 `job_id` 仍是**派生摘要**，`period_id` 才是该次执行的**唯一身份**。因此：
   - 面向 Foundation `/v1/chat` 的恢复应优先使用 `period_id` 作为 `job_id` 锚点（即传 `{"job_id": <period_id>}`）；`parent` / `conversation_id` 用于展示与 lineage。
   - 若消费者继续把 `/v1/sessions` 的 `job_id`（摘要）回传作为 Foundation 锚点：当同一输入只执行过一次时可唯一定位；当同一输入执行过多次时，多个 period 共享该摘要，`/v1/chat` 会返回 `409 parent_ambiguous` 而不是猜测某一 period。
   - 截至本 ADR 首版，`Cellrix/live-agent` 的 `fetch_session_jobs` / `resume_session` 仍取 `/v1/sessions` 的 `job_id`；这是当时未在本仓修复的消费端缺口。**2026-12-30 后续已由跨仓小单关闭**：见 §2.3.1；仍使用摘要锚点的旧消费者会落入上面的 `parent_ambiguous` 说明。

#### 2.3.1 跨仓消费面核对与 live-agent 修复（2026-12-30 lead 验收）

- **CI-144 stdio**：Anaphase `resume_session` 使用 `conversation_id` + `period_id`（`src/main.rs:1350`），不读取 `/v1/chat` 响应的 `job_id`；不直接受 Foundation `job_id` 字段映射影响。
- **helix-window**：使用 `/v1/chat` 响应的 `period_id` 作为续聊锚点；不直接受影响。
- **`Cellrix/live-agent`**：跨仓小单 commit `567e416`（已合入 `Cellrix rs@567e416`）已让直接 chat 续聊与会话列表恢复都只使用 `period_id`；`/v1/chat` 的入参字段名仍是 `job_id`，值为 `period_id`；缺失 `period_id` 时具名失败，不回退 `job_id`/`replay_job_id` 摘要。四个真实二进制集成测试覆盖 legacy/Foundation、重复摘要、缺失字段与不回落。
- **统一口径**：跨仓消费者的唯一身份/恢复句柄是 `period_id`；Foundation `/v1/chat` 的 `job_id` 是直接 chat 的兼容锚点别名，`replay_job_id` 是派生摘要。`/v1/sessions` 的 `job_id` 仍为摘要、`period_id` 仍为身份。

### 2.4 `GET /v1/runtime/period` 只读响应契约

`GET /v1/runtime/period?id=<period_id>` 是只读诊断端点，不写事件流、不启动推理。响应在既有字段之外包含 `input` 与 `parent_period_id`（均为外部可见字段，本 ADR 明确固定其含义，不静默改名）：

| 字段 | 类型 | 契约 |
|---|---|---|
| `ok` | bool | 找到并检查成功为 `true`；参数/目录错误/不存在返回对应非 2xx 与 `ok:false` |
| `legacy_read_only` | bool | `status == "legacy_read_only"` 的布尔便捷字段 |
| `missing_kernel_payload` | bool | 旧 period 的 `reason` 是否含 `MissingKernelPayload` |
| `period_id` | 字符串 | 被查询 period id |
| `status` | 字符串 | `"kernel"` 或 `"legacy_read_only"` |
| `job_status` | 字符串或 `null` | kernel replay 的终态/状态；legacy 为 `null` |
| `input` | 字符串或 `null` | **只读**回显 kernel journal 已落盘的本轮输入（沿用既有写前脱敏；不引入新数据源）；legacy 为 `null` |
| `reply` | 字符串或 `null` | 本轮回复；未完成/legacy 为 `null` |
| `failure_reason` | 字符串或 `null` | 具名失败原因；无失败/legacy 为 `null` |
| `parent_period_id` | 字符串或 `null` | kernel 直接续聊父 period id；新根/legacy 为 `null` |
| `reason` | 字符串或 `null` | 旧 period 的只读原因（如 `legacy_read_only: MissingKernelPayload at ...`）；kernel 为 `null` |
| `rows` | 整数 | 事件流行数（只读统计） |
| `journal_path` | 字符串 | 对应 journal 文件路径（只读） |

如后续出于隐私需要收窄 `input`（例如仅返回长度/摘要或移除），应另立契约变更并明确版本/兼容窗口，不得静默改变字段含义；本 ADR 保持现字段与含义。

## 3. 理由

- **单一事实源**：`/v1/chat` 成功响应的 `job_id` 直接取唯一 `period_id`，客户端不需要拼接/猜测，也不需要第二个状态源；摘要只作为 replay 句柄保留在显式命名字段。
- **运行事实优先**：真实消费端直接 chat 路径把 `job_id` 原样回传；让该字段成为唯一锚点，重复输入不会断链。旧 ADR 的 `job_id=摘要` 仍对 legacy 与 `/v1/sessions` 成立，不掩盖模式差异。
- **解耦**：`/v1/sessions` 与 `/v1/chat` 两个面各自契约明确；消费者恢复优先 `period_id`，把“摘要碰撞导致 `parent_ambiguous`”显形而不是静默猜测。
- **可验收**：本轮用真实二进制三轮续聊 + 重复同输入回归 + `/v1/runtime/period` 字段断言锁定字段；未验证的 `/v1/sessions` 恢复路径与 `Cellrix/live-agent` `resume_session` 缺口在设计与报告中具名。

## 4. 后果

- **正面**：Foundation 直接 chat 的续聊/恢复锚点唯一且可验证；ADR 索引可回答“为何 Foundation 的 `job_id` 与 legacy 不同”；`/v1/runtime/period` 的 `input`/`parent_period_id` 成为显式契约而非隐式新增。
- **代价/已知缺口**：两种模式的 `/v1/chat` `job_id` 语义不同，消费者应统一使用 `period_id` 作为恢复/身份键（`/v1/chat` 入参字段名仍为 `job_id`）；`Cellrix/live-agent` 的原恢复缺口已由 `567e416` 关闭，见 §2.3.1；仍使用 `/v1/sessions.job_id` 摘要的旧消费者在重复输入下会命中 `parent_ambiguous`。本 ADR 于 2026-12-30 由 Accountable 确认转 `Active`；是否需对旧 ADR 作部分取代标注，留待后续按规则处理，不篡改旧 ADR 原文。
- **回退**：不改变默认 runtime；关闭 Foundation 显式开关即回 legacy 语义。未新增状态存储，不引入回退迁移。

## 5. 状态

`Active`：方向由 lead 在 2026-12-30 返修单中确定；lead 验收通过、跨仓消费面对齐已完成（§2.3.1）；Accountable 于 2026-12-30 确认转 `Active`。后续如需变更，按本仓 ADR 规则另立记录，不覆写本 ADR。
