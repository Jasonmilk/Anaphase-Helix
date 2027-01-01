# ADR-0060：Foundation 唯一 Tuck 安全门——移除本地安全审计前置、严格 permit、保留 HITL

- **状态**: Active（2027-01-01，lead 独立验收通过；R2-C2）
- **日期**: 2027-01-01
- **仓**: anaphase-helix
- **关联**: anaphase:ADR-0008（Tuck security gate 接线）、anaphase:ADR-0057（Foundation `/v1/chat` 契约）、Tuck:ADR-0004（content-governance gateway）、Tuck:ADR-0006（audit path 必须可配置且可验证）、Tuck:ADR-0007（audit 事件词表在 payload）、Tuck:ADR-0009（一个 Tuck 进程共享一条 AuditChain，Draft）、R2-C2 父设计（2027-01-01）
- **适用实现**: `src/runtime/control.rs`、`src/runtime/main_path.rs`、`src/run_cycle/safety_gate.rs`、`src/security.rs`、`src/foundation_entry.rs`、`tests/foundation_main_path.rs`

## 1. 背景与范围

Foundation 2 主路径（`--runtime foundation`，`/v1/chat`）原先在工具执行前先做本地 HITL，再做本地 `HttpSafetyAudit`，然后才调用 Tuck `/v1/security/gate`。这样同一个工具调用有两个策略/审计前置：本地安全审计与 Tuck 门各有一套拒绝路径，且本地审计的 allow 不能替代 Tuck 门的 permit。R2-C2 要求 **Tuck 成为 Foundation 工具调用唯一的策略+审计门**，同时保留本地 HITL 作为人审前置。

本 ADR 只覆盖显式 Foundation 模式。**默认/legacy runtime 不改**；非 Foundation 调用方的 `GateVerdict::permits()` 语义不改；Tentacle Critical 审批不改。明确不在本 ADR 范围：

- 不做默认 runtime 切换，不签完整 3b；真实免费 API 冒烟由合入后的另卡执行（≤10 次）。
- 不改 `AuditRecord` 顶层/冻结字段，不新建审计 kind、服务、第二账本、自动重试或冷却。
- 不改 Tuck `/v1/security/gate` 的公共 HTTP 响应语义、鉴权、路由或凭证注入。
- 不改 FlowModus / helix-tentacle / Cellrix / helix-mind，也不复用仓外归档的未验收 R2-C2 自委派 WIP。

## 2. 决策

### 2.1 Foundation 唯一门与调用顺序

Foundation 主路径的工具调用顺序固定为：

1. FlowModus 路由 / Helix-Mind 记忆（既有）；
2. **本地 HITL**（保留的四值闭集：`AllowedOnce` / `Rejected` / `Cancelled` / `Unavailable`；拒绝、取消、不可用一律失败关闭）；
3. **Tuck `/v1/security/gate`**（唯一的策略与审计门）；
4. 仅当 HITL 允许且 Tuck 严格 permit 时才 `kernel.start_step` 并调用 Tentacle。

`ControlChain` 不再持有 `safety: Arc<dyn SafetyAdapter>`；`foundation_entry.rs` 不再构造 `HttpSafetyAudit`。新增 `safety_gate::admit_hitl_only` 只做 HITL 判断，`audit` 恒为 `None`；旧 `admit_detailed`（HITL + 本地安全审计）保持原样，仅供未迁移路径/测试使用。Foundation 工具路径无论 `ANAPHASE_SAFETY_AUDIT_URL` 是否设置都不得调用本地安全审计，也不得用本地审计 allow 放行。

HITL 必须在 Tuck 门之前：HITL 拒绝/取消/不可用时不发起 Tuck 门请求，不执行 Tentacle。Tuck 门在 HITL 之后：即使 Tuck 返回 `pass`，HITL 不放行仍阻断。

### 2.2 严格 permit：只有显式 `Pass` 放行

新增两个仅由 Foundation 唯一门路径使用的方法，旧 `permits()` 保持不变：

- `GateVerdict::permits_as_sole_gate()`：仅 `Pass` 返回 true。`Observed`、`HardOverride`、`HitlRequired`、`Reject`、`AuthFailure`、`GateUnavailable` 全部 false。
- `GateVerdict::blocked_reason_as_sole_gate()`：
  - `Observed` → `gate_observed_not_enforcement: <reason>`；
  - `HardOverride` → `gate_hard_override_not_permitted`；
  - 其余非 `Pass` 复用既有 `blocked_reason()`：`Reject` → `gate_reject: <reason>`（完整保留 Tuck 的 `rule=`/策略文本），`HitlRequired` → `gate_hitl_required: <reason>`，`AuthFailure` 401/403 → `gate_auth_failed:` / `gate_insufficient_scope:`，`GateUnavailable` → `gate_unavailable:`。
  - `Pass` → `None`。

**无 gate 不是放行**：`control.gate == None` 时，Foundation 对**所有工具（包括低风险）**阻断，原因具名 `no_security_gate: no Tuck security gate installed for Foundation C2`，并在 journal 写 `security_gate_checked`（`presence=gate=none`、`verdict=gate_none`、`permits=false`）。不安装 `PermissiveGate`/常量 allow/Noop，不做观察态回退。

**Tuck 观察态不算执行许可**：`decision=pass` 但 `observe_only=true` 由适配器映射为 `Observed`，Foundation 严格 permit 阻断为 `gate_observed_not_enforcement:`。`HardOverride` 在本卡/Foundation 唯一门路径不放行。

### 2.3 门策略配置：非观察态、默认拒绝

Foundation 使用既有的 Tuck access 表与既有规则语义。部署必须提供 `access_observe_only = false` 且默认拒绝的 access 表；真实本地工具链测试使用 `access_observe_only = false`、对 `numbers`（scope `anaphase`）显式 allow 的规则，其余默认拒绝。`up` 不生成 Tuck access 配置；Anaphase 不伪造一份策略，也不在代码内写常量 allow。

Tuck `Reject` 必须保留完整原因（含 `rule=` 等规则标识），不得压成布尔或丢成泛化错误。本 ADR 不引入新的原因分类体系，沿用既有 `blocked_reason()` 词汇与具名前缀。

### 2.4 journal 诚实与阻断点

- HITL 结果继续写入 `safety_checked`：`high_risk`、`hitl_outcome`、`cleared`、拒绝原因保留；`audit_outcome` 固定为具名 `moved_to_tuck_gate`，**不伪造 `allow`**，也不新增审计 kind。
- Tuck 门 verdict 继续写 `security_gate_checked`（`presence`、`verdict`、`permits`、`reason`）；`Reject` 的 `reason` 保留完整规则文本。
- 任何非 permit 路径在 `kernel.start_step` 与 Tentacle 执行前阻断（工具执行前无副作用）；不把 Tuck 未通过写成执行成功。

### 2.5 Tuck 单链单写者（D1，Tuck:ADR-0009）

同一个 Tuck gateway 进程、同一个 `audit_path` 只允许一个 `AuditChain`：

- `serve_gateway` 只调用一次 `open_chain(&gw)`，保留 `audit_path` 为空 = 无链语义与 anchor 行为；
- 包装为一个 `Option<Arc<Mutex<AuditChain>>>`；chat 侧用 `GatewayState::with_chain_shared`，gate 侧把同一 Arc 的 clone 传给 `mount_security_gate_with`；
- 去掉 gate 侧第二次 `AuditChain::open`；anchor 开启时 chat 行与 gate 行共用同一个由 `open_chain` 创建的 anchor 实例，不另开未锚定链；
- 保留 `with_chain(AuditChain)` 兼容入口，不改 `AuditRecord` 冻结字段、gate HTTP 响应、鉴权或路由。

B17 治理事实源不变：以 Tuck 能力/审计事实判 `governed`。真实 Tuck 开启共享链 + anchor 时，认证探针仍向同一 `audit_path` 追加 gate 行，`/v1/health.governance.state` 仍须为 `governed`，`--verify-chain` 与 `--verify-anchors` 均通过。

## 3. 理由

- **单一权威**：策略与审计都归 Tuck；本地安全审计前置移除后，不存在“本地 allow 替代门 permit”或两套拒绝原因分叉。
- **严格 permit 防止观察态/紧急覆盖冒充执行许可**：`Observed` 是“已记录未执行”，`HardOverride` 是 Tuck 的紧急覆盖语义；在 Foundation 唯一门路径它们都不得被当作普通 `Pass`。
- **无 gate 失败关闭**：未安装 Tuck 门时所有工具（含低风险）阻断，避免“看起来有门、实际无门”。
- **HITL 仍不可绕过**：人审在 Tuck 前、在 Tentacle 前；Tuck pass 也不能替代 HITL。
- **诚实 journal**：`moved_to_tuck_gate` 明示本地审计已迁移到 Tuck 门，不伪造 `allow`；保留 `rule=` 便于定位策略。
- **单链单写者**：两个 `AuditChain` 并发写同一文件会分叉 `seq`/`tail_hash` 并破坏验链；同 Arc 串行化是 Tuck 审计可验证性的前提（Tuck:ADR-0009）。

## 4. 影响与验收

### 4.1 行为变化（仅 Foundation）

- 移除 Foundation 本地 `HttpSafetyAudit` 调用；配置了 `ANAPHASE_SAFETY_AUDIT_URL` 也不再调用或放行/阻断 Foundation 工具。
- Foundation 中 `Observed`/`observe_only=true`/`HardOverride` 不再放行；无 gate 时所有工具阻断；Tuck `Reject` 的规则文本保留到 journal 与失败原因。
- 默认/legacy runtime 的 `permits()`、`admit_detailed` 与安全审计语义不变；`tests/` 中既有的 legacy `security_gate` 用例不变。

### 4.2 负向与正向后端测试（`tests/foundation_main_path.rs`）

负向/边界矩阵（本地 mock，带调用前后副作用计数）：

- `hitl_rejected_blocks_before_tuck_gate`
- `hitl_unavailable_blocks_before_tuck_gate`
- `tuck_reject_reason_preserves_rule_id`
- `tuck_gate_hitl_required_blocks`
- `gate_observed_not_permission_blocks`（纯方法单测，同时断言旧 `permits()` 不变）
- `gate_observe_only_true_blocks`
- `hard_override_not_accepted_in_c2`
- `no_gate_blocks_even_low_risk`
- `tuck_gate_401_403_blocks`
- `tuck_gate_unavailable_blocks`
- `tuck_gate_malformed_response_blocks`
- `safety_audit_url_unset_or_set_cannot_permit_foundation_tool`

真实本地栈（仅本地回环，真实 Tuck/Tentacle 二进制）：

- `foundation_local_tuck_tentacle_toolchain_requires_hitl_and_gate_pass`：HITL 允许 + Tuck 非观察态 allow 规则；记录调用前后的本地审计请求数、Tentacle `execute tool=numbers` 次数与 Tuck 链行数/`seq`/gate 行，断言只新增一条门行、Tentacle 只执行一次、`audit_outcome=moved_to_tuck_gate`、`security_gate_checked` permit=true，且日志无秘密。
- `b17_probe_remains_governed_with_shared_chain`：真实 Tuck 共享链 + anchor，health governance=governed，探针 gate 行写入同一链，`--verify-chain` 与 `--verify-anchors` 通过。
- `foundation_http_chat_real_tentacle_caller_key_and_real_tuck_gate`：既有真实 E2E 回归保持通过。

Tuck 侧（`crates/tuck/tests/audit_single_writer.rs`，真实 Tuck 进程）：

- `concurrent_chat_and_gate_share_one_chain_seq_contiguous_and_verify`：并发 24 chat + 24 gate；断言总行数、payload/chat req/resp/gate 行数、`seq` 连续唯一、`tuck_audit::verify_chain` 与 CLI `--verify-chain` 通过。
- `shared_chain_with_anchor_verifies`：并发 8 chat + 8 gate，启用 anchor；断言 anchor 行数、链与 `--verify-anchors` 通过。

### 4.3 回归与静态门

- 本地运行结果（2027-01-01）：`cargo test --test foundation_main_path` → 17 passed / 3 ignored；`-- --ignored --nocapture --test-threads=1` → 3 passed；`cargo test --lib safety_gate` → 4 passed；`cargo test --lib security::tests` → 4 passed。
- Tuck R1 回归：`upstream_error_audit` 11 passed、`governance_test` 8 passed、`audit_query` 7 passed、`tuck-gateway --lib` 57 passed；`cargo build -p tuck --bin tuck --features gateway,access,audit_chain,anchor` 通过。
- 行预算：`python3 ci/check_line_budget.py --root .` PASS。按仓规在 `ci/pits.toml` 先登记 `R2-C2`，在 `ci/baseline.toml` 仅做必要 fix/split 窗口登记（`src/security.rs` split 22→33；`src/run_cycle/safety_gate.rs` fix 26→47 + split 26；`src/` split 3045→3054）；未手改 `ci/ratchet.gen.toml`。
- 密钥/敏感扫描：证据与真实栈日志只含合成凭据；原始 Tuck 链不含 Authorization、URL、真实 key；详见交付报告。

## 5. 状态

**Active**（2027-01-01，lead 独立验收通过；R2-C2）。真实免费 API 冒烟、默认切换与完整 3b 不由本 ADR 签署。
