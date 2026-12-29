# Kernel + Runtime 地基实施计划（2026-12-30）

- **执行**：db-agent
- **工作树**：`.foundation-kernel-runtime/anaphase-helix`，分支 `db-agent/foundation-kernel-runtime`（基线 `anaphase-helix@325246f`）
- **依据**：`db-agent-handoff-kernel-runtime-foundation-2026-12-30.md`、JW-Zen v4、Anaphase VISION / SESSION-DAG-IS-THE-CENTER。
- **切口**：只在 Anaphase 落内核 + runtime 地基；不碰其他三仓、不碰 live 服务/端口/凭据、不实现 SD-03/SD-05、不做自动续跑/多 worker 抢占/UI。行预算按清晰结构新增文件，并在 `ci/baseline.toml` / `ci/ratchet.gen.toml` 做有据登记，交付时逐项说明。

## 目标与归属（先定界）

1. **Kernel（纯确定性，无 LLM/无界面/无网络）**
   - 拥有：Job/Step 状态、状态流转校验、时钟戳、定时唤醒（due/到期触发）、checkpoint（状态 SHA-256）、证据与账本记录的持有、事件折叠与重放校验。
   - 单一事实来源：已有 `SessionEventStream`（`<period_id>.events.jsonl`）作为运行日志；不新建第二 store、不新建并行账本/证据文件。Kernel 事件以现有 `EventType` 行承载，在 `data.kernel` 放版本化强类型负载，行同时保留现有投影字段供既有读者使用。
   - 依赖：只依赖 `serde`、已有 `Clock`、`EvidenceRecord`、`LedgerRecord`、`Call` 等本仓数据契约；**禁止**依赖 `adapters`、`run_cycle`、`tonic`、`reqwest`、`axum`、`helix_mind_api`、`tentacle_api`。
2. **Runtime（真实回路，把内核跑起来）**
   - 拥有：一次任务编排，只通过适配器契约访问外部能力：
     - 记忆：`MemoryAdapter`（真实实现 `GrpcMindAdapter`，只走 Helix-Mind；失败具名降级，不伪造记忆）。
     - 推理：`ReasoningAdapter`（真实实现 `HttpReasoningAdapter`；测试用本地 HTTP 替身）。
     - 行动：新增小端口 `ActionPort`（`GrpcTentacleAdapter::execute_tool_with_labels` 的唯一 runtime 出口，携带 trace_id / identity_labels / seen_entropy_bloom），所有“做”经 Tentacle。不改变现有 `ToolAdapter` 契约。
     - 持久化：仅通过 `kernel::SessionJournal` 写入已有 `SessionEventStream`；runtime 不直接碰文件系统写事件。
   - 显式失败：非法状态迁移、坏日志、缺 payload、checkpoint 不符、未知事件均在 kernel 具名报错；工具/模型失败具名落盘，不静默回退。
   - 与旧路径关系：现有 `run_cycle`/`pipeline` 保留原样，不削弱断言；本切片是新地基路径，旧路径标为“过渡/待迁移”，不假装已统一。
3. **安全诚实**：不实现 SD-03 权限强制；runtime 复用现有 `HITLApprover::is_high_risk_call` 高危拦截并写 `LedgerRecord::Blocked`；不宣称为强制权限或安全沙箱。SD-03/SD-05 保持 OPEN。

## 增量顺序

1. **P0 计划与基线**：写本计划；四仓基线与干净状态留证。
2. **P1 Kernel**（`src/kernel/{mod,state,journal,engine}.rs`）
   - `KernelEvent` 强类型事件 + `JobState` / `StepState` / `Wakeup` / `Checkpoint`。
   - 纯 `apply(event)` 校验并推进状态；状态摘要 `sha256(canonical digest view)`。
   - `Kernel::commit`：先在状态克隆上校验，再写 `SessionJournal`，成功后才更新内存状态（日志为源）。
   - `Kernel::replay`：逐行读取已有 period 文件，校验 `seq` 连续、时间单调、checkpoint 哈希、终态后无事件。
   - `SessionJournal`：`create` / `replay` / `resume` 包装已有 `SessionEventStream` 与 `read_period`；事件映射到现有 `EventType` 行并带 `data.kernel`（版本、kind、payload）。
3. **P2 Runtime + 可运行纵向切片**
   - `FoundationRuntime::run_task`：发任务 → Memory（Mind gRPC）→ Reasoning（HTTP/适配器）→ 解析计划 → 逐 Step 经 Tentacle 执行（高危先拦）→ `EvidenceRecord` 入内核 → 终答 → `LedgerRecord` 判定 → 完成/失败；每个阶段落 checkpoint。
   - `src/bin/foundation_run.rs`：真实 CLI 入口，装配真实 `GrpcMindAdapter` / `HttpReasoningAdapter` / `GrpcTentacleAdapter`，输出 JSON `TaskReport`，失败时非零退出。
4. **P3 自证与文档**
   - 集成测试：
     - `tests/kernel_foundation.rs`：确定性重放、checkpoint 篡改拒绝、非法迁移拒绝且不落盘、wakeup 到点触发、终态后拒绝、坏行/坏 payload 具名错误。
     - `tests/foundation_vertical_slice.rs`：本地受控 mock Mind gRPC + mock Tentacle gRPC + 本地 HTTP 推理替身，走真实适配器与真实 CLI 二进制（不假装 live），验证成功链路、证据/答复/账本落盘、重放一致、失败可观察。
     - `tests/foundation_ownership_guard.rs`：源码扫描锁定依赖方向（kernel 不依赖 adapters/run_cycle/tonic 等；runtime 不直接写事件文件）。
   - 更新 `ci/baseline.toml`（新增文件 `[[seed]]` + 新 pit）与目录 `split_window`，记录实测 NOCL，交付说明预算动作。
   - 写一页地基说明 `docs/design/FOUNDATION-kernel-runtime-2026-12-30.md`，含归属/依赖/单源/真根 vs 过渡/下一步。
   - 原始日志 `.txt` 保存至 `.foundation-kernel-runtime/evidence/`，不写入被忽略的 `*.log`。

## 判据 / 测量 / 阈值 / 处置 / 停止线

| 项 | 判据 | 测量命令 | 阈值 | 未过处置 | 停止线 |
|---|---|---|---|---|---|
| 编译 | 全目标编译通过 | `PATH=/opt/homebrew/Cellar/rustup/1.29.4/bin:$PATH CARGO_NET_OFFLINE=true cargo test --all-targets --no-run` | exit 0 | 修编译错误 | 3 次仍无法在一处修好则停下报告 |
| 既有行为不退化 | 既有测试全绿（仅本地/离线） | `PATH=... CARGO_NET_OFFLINE=true cargo test --all-targets` | exit 0；0 failed | 若为新代码引起，修新代码；若既有失败先核对基线并报告 | 出现非本任务引起的既有失败即停下报告，不削弱断言 |
| 行预算 | 新文件有 seed、目录增长有登记、检查器 PASS | `python3 ci/check_line_budget.py --root .` | exit 0 / PASS ratchet held | 实测后登记 seed/split_window；不手改 ratchet.gen.toml | 若需削弱 checker 或签署他人债务则停下报告 |
| Kernel 重放 | 同输入同事件 → 字节一致状态；篡改 checkpoint 具名拒绝 | `cargo test --test kernel_foundation` | 全部通过，0 failed | 修 kernel；禁止放宽判据 | 不通过不放行 runtime |
| 纵向切片 | 真实 CLI + 真实适配器对本地受控替身：任务完成、证据/答复/账本落盘、重放一致 | `cargo test --test foundation_vertical_slice -- --nocapture` | exit 0；report.status=Completed；journal 重放一致 | 修 runtime/接线；不改成纯内存假运行 | 若必须触碰 live 服务或白名单外仓即停下报告 |
| 归属边界 | kernel 源码无 adapters/run_cycle/tonic/reqwest/axum 引用；runtime 无直接事件文件写 | `cargo test --test foundation_ownership_guard` | 通过 | 调整依赖方向 | 若需改其他仓所有权边界即停下报告 |
| 诚实失败 | 失败/未知态具名（报告/日志可读），无静默 fallback | 失败用例 + 人工检查日志 | 具名错误字段/状态，exit 非 0（CLI） | 补具名失败路径 | 若发现需要伪称 live/已安全即停下报告 |

## 不做（本单边界）

- 不实现 SD-03/SD-05、不接 live 服务/端口/数据库/真实凭据、不读取私有资料。
- 不改 `helix-mind` 总账/验收/决策文档，不 push、不合并回 `rs`。
- 不改旧 `run_cycle`/`pipeline` 行为，不删除旧路径，不新建第二套事件/证据/账本存储。
- 不做自动续跑、多 worker 抢占、新 UI/甘特图、跨仓契约改动。

## 预期交付物

1. 代码：`src/kernel/*`、`src/runtime/*`、`src/bin/foundation_run.rs`、`src/lib.rs` 两行模块声明。
2. 测试：三个集成测试文件（全部用本地受控替身，明确标注非 live）。
3. 证据：四仓基线、各命令原始 `.txt` 日志、`git status --short`、提交哈希与架构对应关系。
4. 文档：一页地基说明 + 本计划（或交付报告引用）。
5. 预算登记说明：每个新文件实测 NOCL、seed/窗口原因。