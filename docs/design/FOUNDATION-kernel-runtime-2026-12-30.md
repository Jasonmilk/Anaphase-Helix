# Kernel + Runtime 地基说明（2026-12-30）

## 一句话

Anaphase 的新运行时地基由两层组成：**Kernel 只做确定性工作状态与事实折叠**，**Runtime 只做真实回路的编排与适配器调用**；两者共用已有的 `SessionEventStream` 作为唯一运行日志，不新增第二套事件/证据/账本存储。

## 归属与依赖方向

```
src/runtime/ (FoundationRuntime + ActionPort)
  ├─ MemoryAdapter   ──▶ 仅 GrpcMindAdapter（Helix-Mind）
  ├─ ReasoningAdapter──▶ 仅 HttpReasoningAdapter（测试用本地 HTTP 替身）
  ├─ ActionPort      ──▶ TentacleAction ──▶ GrpcTentacleAdapter::execute_tool_with_labels
  └─ SessionJournal  ──▶ 已有 SessionEventStream / read_period（唯一事实源）
src/kernel/ (Kernel / JobState / SessionJournal)
  └─ 只依赖 serde、sha2、现有 Clock / Call / EvidenceRecord / LedgerRecord
     不依赖 adapters、run_cycle、pipeline、tonic、reqwest、axum、tokio、LLM、UI
```

- **Kernel 拥有**：Job/Step 状态、状态迁移校验、状态 SHA-256 摘要、checkpoint、定时唤醒（`due_at` 由注入的 `Clock` 判定）、事件折叠与重放校验、证据/账本记录的持有。
- **Runtime 拥有**：一次任务的编排、Prompt 构造、把适配器结果交给 Kernel、输出 `TaskReport`。它不直接写任何事件文件，也不缓存第二份工作状态。
- **Anaphase 拥有**：工作态与运行事实。**Helix-Mind 拥有**：记忆；Runtime 只经 `MemoryAdapter::query` 读，不落第二份记忆。**Tentacle 拥有**：实际执行；所有“做”经 `ActionPort`，带 `trace_id`、身份标签、`seen_entropy_bloom`。**Tuck**：治理边界由适配器端点预留，本切片未接 live Tuck，不宣称为已强制安全。

## 单一事实源与事件结构

- 日志文件仍是 `<session_events_dir>/<period_id>.events.jsonl`，由 `SessionEventStream` 写入/续写，`SessionJournal` 只做适配。
- 每行保留现有 `EventType`（`turn/start`、`user/message`、`context/inject`、`tool/call`、`tool/result`、`assistant/reply`、`verdict/status`、`turn/end`、`framework/note`）及展示摘要，同时在 `data.kernel = {schema: 1, event: {...}}` 携带强类型内核负载。Kernel 重放只认这一份负载；缺负载、schema 不符、行时间与事件时间不符、seq 断裂、checkpoint 不符都会具名报错。
- **Canonical（脱敏后）语义**：Kernel/Journal 边界在事件进入状态机前，用与 `SessionEventStream::emit` 完全相同的 `Redaction::apply_value` 对 `KernelEvent` 做递归脱敏，得到 canonical event；Kernel 在内存中折叠、计算 digest/checkpoint、`TaskReport` 和重放都只使用这份 canonical 表示。`Redaction::new(vec![])` 仍保留基础模式（如 `Bearer `），日志与状态中的凭据形态会变成 `[REDACTED]`，原文不落盘；日志仍经 `SessionEventStream::emit` 走同一脱敏函数，不移除/绕过 redaction。用户交付物 `TaskReport.reply` 取自 Kernel 状态，因此若答复含凭据形态也会显示脱敏后的 `[REDACTED]`——优先不泄露秘密，不提供未脱敏回显旁路，这是本切片的明确取舍。
- 证据直接使用现有 `EvidenceRecord`，判定直接使用现有 `LedgerRecord`/`CheckReport`/`exec_ok`；不定义第二套证据/账本模型。

## 状态机与重放

- `JobStatus`: `New → Running → Completed | Failed`；`StepStatus`: `Pending → Running → Succeeded | Failed | Blocked`。
- 计划步骤按调用顺序生成显式依赖 `s0 → s1 → …`，Kernel 拒绝未满足依赖的 `start_step`、重复证据、错位证据、终态后事件。
- 每次命令先在状态克隆上校验，再向日志追加，追加成功后才采纳新状态；被拒绝的迁移不产生任何行。
- checkpoint 存 `sha256(canonical business state)`（canonical 即已按日志同一套 redaction 脱敏后的状态；checkpoint 列表与时间戳不参与摘要），重放逐条核对；日志里的 checkpoint 与重放状态不一致时返回 `CheckpointMismatch`。**这是一致性校验，不是 tamper-evidence**：当前没有外部锚/签名，能同时改写同一日志内状态与 checkpoint 的人可以构造内部一致的新历史；本单不为此新造安全层。
- 唤醒：`schedule_wakeup` 记录 `due_at`；Runtime 侧不睡眠，Kernel 的 `fire_due_wakeups` 只按注入时钟触发到期项，且只触发一次。

## 真实运行 vs 测试替身

- **真实**：`foundation_run` 二进制、真实 `GrpcMindAdapter`（gRPC）、真实 `HttpReasoningAdapter`（HTTP）、真实 `GrpcTentacleAdapter`（gRPC）与 `TentacleAction`、真实 `SessionEventStream` 落盘与 `Kernel::replay`。
- **受控替身（非 live）**：集成测试在 `127.0.0.1` 启动的 Mock Mind gRPC、Mock Tentacle gRPC、Mock HTTP 推理服务；没有连接真实 Helix-Mind/Tentacle/LLM 服务，也没有使用真实凭据。
- 失败路径：工具 `ok=false` 落 `Unmet` 判定；传输错误落 `ExecutionFailed`；高危调用（`HITLApprover::is_high_risk_call`）在调用 Tentacle 前 `Blocked`；模型/计划无效具名 `JobFailed`。均不静默 fallback。

## 过渡关系与风险（诚实清单）

- 现有 `run_cycle` / `pipeline` 保留原样，仍是 HTTP/stdio 主路径的旧实现；本切片是新地基路径，尚未把旧路径迁到 Kernel 上。旧路径不写 `data.kernel` 的 period 目前不能被 `Kernel::replay` 解码（会返回 `MissingKernelPayload`），这是已命名的过渡缺口，不是已统一。
- 安全：不实现 SD-03 能力声明强制 / SD-05；不把 `HITLApprover` 高危拦截称为完整权限系统；SD-03/SD-05 保持 OPEN。
- 行预算：新增 8 个 `src/` 文件（1452 NOCL）+ `src/lib.rs` 两行（41→43 NOCL）已登记 `FOUNDATION-KR-01` pit、8 个 `[[seed]]` 与 `src/` 的 `split_window`（1454）；2026-12-30 重放/脱敏返修使 net +11 NOCL（`src/trace.rs` +18 已记 `fix_window`，`types_and_stream.rs` -18，kernel 3 文件 +11），`split_window` 调整为 1465（due 2027-06-30）；`ci/ratchet.gen.toml` 未手改/未 broad re-base，预算归属 lead。
- 其他仓（helix-mind / helix-tentacle / Tuck）与旧测试断言未改动；未 push、未合并回 `rs`。