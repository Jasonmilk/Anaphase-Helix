# Foundation 返修计划：Kernel 重放与 SessionEventStream 脱敏不一致（2026-12-30）

- **执行**：db-agent
- **对象**：`db-agent/foundation-kernel-runtime` @ `ffe546b`（worktree `.foundation-kernel-runtime/anaphase-helix`）
- **范围**：只修 canonical 运行状态/checkpoint 与日志脱敏不一致；不改旧 `run_cycle`/`pipeline`、不接 Tuck/FlowModus/live、不实现 SD-03/SD-05、不扩自动续跑/UI、不改其他仓、不 push/不合并。
- **基线**：worktree 干净在 `ffe546b`；先核对后推进。

## 根因

`SessionEventStream::emit` 在写盘前对 `data` 递归执行 `Redaction`（基础模式 `sk-`、`Bearer `、`api_key=`、`token=`、`password=` 始终生效；`Redaction::new(vec![])` 不等于关闭脱敏）。但 Kernel 目前在内存折叠、digest/checkpoint、`TaskReport` 和写入日志时都使用**未脱敏的原始 `KernelEvent`**：live state 是原文，日志里的 `data.kernel.event` 已被脱敏，`Kernel::replay` 读到脱敏版本，导致 checkpoint 摘要与脱敏后的状态不一致（`CheckpointMismatch`，例如 `job_started`）。

## 修复原则与设计

**唯一表示：canonical（已按日志同一套 `Redaction` 脱敏）运行状态。**

1. 把递归 JSON 脱敏能力收口到单一函数：`Redaction::apply_value(&self, Value) -> Value`（在 `src/trace.rs`），`SessionEventStream::emit` 的 `redact_value` 改为调用它，保持既有基础脱敏行为与既有 redaction 测试不变。
2. 在 Kernel/Journal 边界定义 canonical 化：`SessionJournal` 用自身持有的 `Redaction` 对 `KernelEvent` 的序列化 `Value` 执行同一 `apply_value`，再反序列化回 `KernelEvent`（canonical event）。若序列化/反序列化失败返回具名 `KernelError`。
3. `Kernel::commit` 的顺序改为：先 canonicalize event，再在状态克隆上校验 canonical event，再 `journal.append(canonical_event)`，最后采纳新状态。因此 live state、digest、checkpoint、重放状态都基于同一份脱敏后的 canonical 表示；被拒绝的非法迁移仍不追加任何行。
4. 日志仍通过现有 `SessionEventStream::emit` 写入并应用同一套基础脱敏；不绕过、不移除 redaction，不把原始 payload 写盘。canonical event 再次经 `emit` 时，对基础模式及正常 extra literal 保持幂等（如实现中发现不幂等，则以同一 `apply_value` 结果为准并补固定点/具名拒绝，不允许 live 与 replay 分叉）。
5. `TaskReport` 继续从 `kernel.state()` 生成；因此 `TaskReport.reply`、`failure_reason`、`memory_degraded` 等也是 canonical（脱敏后）内容，与日志一致。文档明确“用户看到的 `[REDACTED]` 优先于回显明文秘密”的取舍。
6. `docs/design/FOUNDATION-kernel-runtime-2026-12-30.md` 增补 canonical/脱敏语义；把 checkpoint 篡改口径改为准确表述：当前没有外部锚/签名，同一日志内状态与 checkpoint 可被一起重写，现有机制是**一致性校验**而非防恶意重写的 tamper-evidence；不为口径新造安全层。

## 增量顺序

1. **P0 基线核对**：确认 worktree 干净、`ffe546b`，记录当前测试/预算基线读数。
2. **P1 红测试**：在 `tests/kernel_foundation.rs` 新增回归用例，先验证当前代码可红的失败形态：
   - 输入含 `"please explain Bearer supersecret123"`，使用真实 `Redaction::new(vec![])`，`create → start → checkpoint("job_started") → open_replay → Kernel::replay`；断言 replay 成功、live/replay state 与 digest/checkpoints 一致、日志无明文 token 且含 `[REDACTED]`。
   - 计划/证据/答复中出现脱敏形态（至少 reply 与工具证据各覆盖；可包含 extra redaction literal），完整完成并 replay，断言 checkpoint/replay 通过、日志无明文、canonical state 为脱敏内容。
   - 既有 replay/tamper/invalid/malformed/schema 断言保持原样。
3. **P2 实现**：`trace.rs` 收口 `apply_value`；`journal.rs` 增加 canonicalize 与 append 路径；`engine.rs` `commit` 使用 canonical event；检查所有 `Kernel` 命令（start/memory/plan/step/blocked/ledger/reply/wakeup/checkpoint/complete/fail）均经同一入口。
4. **P3 文档与预算**：更新设计文档 canonical 与 checkpoint 口径；跑 `python3 ci/check_line_budget.py --root .`；若 `src/` 有增长按实测登记（不手改 `ci/ratchet.gen.toml`，不 broad re-base）。
5. **P4 自证与交付**：运行 `cargo test --all-targets`、专项测试、线预算检查，保存原始 `.txt` 至 `.foundation-kernel-runtime/evidence/`；同分支提交；写返修交付报告（含 exit code、通过数、新回归用例单独读数、四仓/分支/最终 `git status --short`）；项目目录交付；停，等 lead 复核。

## 判据 / 测量 / 阈值 / 处置 / 停止线

| 项 | 判据 | 测量命令 | 阈值 | 未过处置 | 停止线 |
|---|---|---|---|---|---|
| 编译 | 全目标编译通过 | `PATH=/opt/homebrew/Cellar/rustup/1.29.4/bin:$PATH CARGO_NET_OFFLINE=true cargo test --all-targets --no-run` | exit 0 | 修语法/类型错误 | 3 次仍在同处失败则停下报告 |
| 红→绿回归（输入） | `Bearer supersecret123` 场景 create/checkpoint/replay 成功且状态/digest/checkpoints 一致、日志无明文 | `cargo test --test kernel_foundation` | exit 0；0 failed；用例名可复读 | 修 canonical 边界；不放宽断言 | 若需绕过 `SessionEventStream` 脱敏才能过即停下报告 |
| 红→绿回归（reply/证据/extra literal） | reply 与工具证据脱敏后 replay 仍通过；日志无明文、含 `[REDACTED]` | `cargo test --test kernel_foundation` | exit 0；0 failed | 修 canonical 化；保留既有断言 | 若现有 redaction 测试需变弱即停下报告 |
| 既有行为不退化 | 既有测试全部保持绿 | `PATH=... CARGO_NET_OFFLINE=true cargo test --all-targets` | exit 0；0 failed | 修回归；既有失败先核对基线 | 出现非本任务造成的既有失败即停下报告 |
| 线预算 | 新/改 `src` 有实测登记，检查器 PASS | `python3 ci/check_line_budget.py --root .` | exit 0 / `PASS ratchet held` | 按实测登记 seed/fix_window；不手改 ratchet.gen.toml | 若需削弱 checker 或改他人基线才过即停下报告 |
| 文档口径 | 设计文档写清 canonical/脱敏取舍与 checkpoint 非 tamper-evidence | `git diff -- docs/design/FOUNDATION-kernel-runtime-2026-12-30.md` | 两项均在文档中可读 | 补文档 | 若需要新造安全层才能自洽即停下报告 |
| 边界 | 不改旧路径、其他仓、live/凭据/SD-03/05；不 push/合并 | `git status --short` + 四仓 status | 仅本白名单仓/分支有提交；工作树干净 | 收窄改动 | 需要越过边界即停下报告 |

## 不做

- 不实现 SD-03/SD-05、不接 Tuck/FlowModus/live/真实凭据；不改 `run_cycle`/`pipeline`；不改其他仓；不新增安全层或 tamper-evidence；不 push、不合并回 `rs`；不提交探针/临时日志。

## 预期交付

- 代码与回归测试提交（同一分支）；
- 更新后的设计文档；
- 原始 `.txt` 日志（全量、专项、线预算）与四仓/工作树状态；
- 返修交付报告（含 exit code、通过数、新回归用例单独读数、风险/口径）。