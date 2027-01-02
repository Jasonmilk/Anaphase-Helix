# ADR-0062：默认 runtime 切换与 Foundation 部署绑定（R4-A）

- **状态**: **Active**（2027-01-02，R4-A lead 独立验收通过）
- **日期**: 2027-01-02
- **仓**: anaphase-helix
- **关联**: anaphase:ADR-0057（Foundation `/v1/chat` 契约）、anaphase:ADR-0058（审批/模型偏好 HTTP 合同）、anaphase:ADR-0059（CAP HTTP 绑定与未绑定认证边界）、anaphase:ADR-0060（Foundation 唯一 Tuck 安全门）、anaphase:ADR-0061（Foundation 逐 Turn FlowModus 路由与 Tuck 严格绑定）、Tuck:ADR-0010（strict route tier binding）；R4-A 目标卡与 R4 预研（2027-01-02）
- **适用实现**: `src/foundation_entry.rs`、`src/main.rs`、`src/route_binding.rs`、`src/bin/up.rs`、相关测试与部署模板/文档；仅涉及默认选择、启动/部署前置校验与运维说明，不改 Tuck 行为/API/安全 gate。

## 1. 背景

ADR-0057/0058/0060/0061 让 Foundation Kernel/Runtime、审批续接、唯一 Tuck 安全门与逐 Turn FlowModus 路由逐步可用，但默认路径仍是 legacy：`ANAPHASE_RUNTIME` 缺省走旧路径，`up` 默认 WebUI 仍走 legacy stdio，Foundation 只是显式 opt-in。R4-A 的 Q1–Q6 裁定要求把**默认**切到 Foundation，并让 Foundation 部署必须显式声明路由绑定与 Tuck 生产前置条件，缺项在启动/部署检查具名失败；旧内核在 R4-A 保留、不归档，归档与全量门留给 R4-B。

## 2. 决策

### D1. 默认 runtime = Foundation，legacy 仅显式 opt-in

- `ANAPHASE_RUNTIME` / `--runtime` 缺省、空、`foundation`、`kernel` 解析为 Foundation；`legacy`/`old` 解析为 Legacy；未知值启动失败并 `exit 2`，不静默落 legacy。
- 显式 legacy（环境变量或 `--runtime legacy`/`old`）打印弃用警告；`--stdio`/`--mode stdio` 继续作为显式 legacy 兼容入口并标明弃用/计划在 R4-B 归档，不作为默认入口。R4-A 不删除、不归档旧 `run_cycle`/`pipeline`，也不对 legacy 做安全加固。
- `runtime_info()` 声明 `foundation` 为默认、`legacy` 为弃用/显式；保留既有 `runtime`/`modes` 兼容字段。

### D2. `up` 默认 Foundation WebUI/live-agent

- `up` 默认 WebUI 传输为 Foundation（`live-agent` HTTP → Anaphase `/v1/chat`），不设 `ANAPHASE_RUNTIME` 即走该路径；默认在写 state 与启动任何子进程前校验 `live-agent` 存在且可执行，缺失/不可执行具名 `fail-closed`。
- 仅显式 `ANAPHASE_RUNTIME=legacy`（或 `old`）走 legacy stdio，并打印弃用提示且跳过 Foundation 部署绑定 preflight；启动输出不再使用“opt-in/legacy 默认”表述。

### D3. Foundation 部署要求显式 `reasoning_route_binding`

- **代码层默认不变**：ADR-0061 §2 D1 的 `binding_plan` 代码层默认仍为 `direct`，不改变直接库调用/旧测试的兼容语义。
- **启动/部署层必须显式**：Foundation 启动（`startup_preflight`）和 `up` 部署 preflight 要求 `reasoning_route_binding` 非空：缺省/空白 → 具名 `reasoning_route_binding_required`；未知值 → 具名 `route_binding_config_invalid`。
- 显式 `direct` 仅开发/兼容：打印 `reasoning_route_binding=direct is for development/compatibility only; production requires explicit reasoning_route_binding = "tuck"` 警告后允许，不作为默认生产验收路径。
- 显式 `tuck` 为生产路径：走完整 Tuck 绑定 preflight（Tuck 非密钥配置、strict、上游表/FlowModus 对账、access 与 gate auth，见 D4）。
- `up` 与 `anaphase` 共用 `route_binding` helper；`up` 在凭据/state 写入、启动 Tentacle/Tuck/Mind/Anaphase 之前执行 `local_preflight`，需要 FlowModus 对账时只在本地校验通过后按 `chain.json` 临时启动只读 FlowModus（或复用/等待已有实例）并在失败/结束时清理；任一步失败具名 `fail-closed`、exit 2、不启动栈、不写 state。

### D4. Tuck 生产 preflight 的非密钥校验边界

在 ADR-0061 §2 D2/D7 的基础上，tuck 模式 preflight 只读地校验并具名拒绝以下缺项（错误信息不包含 `upstream_key`、上游 key、gate secret 或 `key_sha256` 值）：

1. Tuck 配置文件由 `tuck_config_path`（或 `up` 在 `ANAPHASE_TUCK_CONFIG` 未设置时从 chain/tuck 配置推导路径）提供；读取时逐行跳过任何包含 `upstream_key` 的行，不保存/不打印密钥字段。
2. strict 路由：`[gateway] route_tier_strict = true`；`[[gateway.upstreams]]` 非空、tier 非空且唯一、base_url 非空；与 FlowModus `/api/contract` 的 supplier/base_url 机械对账（ADR-0061 D2）。
3. access 表：`[gateway] access_rules_path` 非空且文件可读；规则文件为非空 JSON `AccessRule` 数组，条目的 `id`/`scope`/`capability` 非空、`id` 唯一、`effect` 仅 `allow`/`deny`；不接受对象形态/显式 `default_action` 非 `deny`；`gateway.access_observe_only` 必须显式为 `false`。Tuck 现行数组规则编译期默认拒绝，故数组形态按默认 deny 校验；不改变 Tuck access 语义。
4. gate auth：`[[gateway.gate_auth_keys]]` 非空；逐项校验 `key_id`（1..=64，`[A-Za-z0-9_-]`）、`principal`（1..=128，Tuck 允许字符）、`key_sha256` 为 64 位小写 hex、`allowed_scopes` 非空/合法/去重、可选 `not_after` 为 RFC3339 UTC、`revoked` 为 bool；重复 `key_id` 或重复 hash 拒绝。hash 仅在内存中转为指纹做重复检测，不落盘/不打印。
5. **不生成不托管**：Tuck 上游 key、access 策略与 gate key 由操作者或 Helix 提供；`up`/Anaphase 只做上述非密钥校验与可操作报错，不自动生成 key/策略，不修改本机 live 配置。

### D5. 失败语义

- Foundation 启动：preflight 失败在 CAP HTTP listener 绑定前以单一具名错误退出，`exit 2`，上游 0 请求、不绑 HTTP、不写 state。
- `up`：部署 preflight 失败在任何 state/凭据写入与子进程启动前 exit 2；`direct` 告警放行但不代表生产验收；显式 legacy 不触发 Foundation binding preflight。
- Tuck 侧行为、`/v1/security/gate`、R2-C2 工具门、FlowModus/helix-tentacle/helix-mind 与 `direct` 代码默认均不在本 ADR 改动范围。

### D6. 迁移与 R4-B 指针

- 现有测试夹具与本地开发配置需显式写 `reasoning_route_binding = "direct"`（开发/兼容）或 `"tuck"`（生产测试）。
- R4-B 负责：全量门（Anaphase all-targets/guards/ignored E2E、Tuck 全量、Cellrix 全 workspace）、旧内核归档（phyt-DNA 指针 + handoff.md，暂留约 2 个月）与最终默认切换验收；本 ADR 不宣称 R4 最终完成。

## 3. 理由

默认入口必须体现已经验收的 Foundation 主路径，否则新用户和部署脚本继续落回待归档 legacy；显式 legacy 入口保留可回退与兼容。部署层显式 binding 把“忘记选生产/开发路径”从静默 direct 变成启动红灯，同时保留 R3 代码层 direct 默认以避免改变库语义。Tuck access/gate-auth 的非密钥前置校验把缺表、观察态、空 key 表等部署错配提前到启动前，不把 key 生成或策略所有权收进 Anaphase/up。

## 4. 影响

- `anaphase-helix`：`foundation_entry`/`main`/`route_binding`/`up` 与测试、`config.toml.example`、`docs/deploy/` 模板与说明、`docs/design/FOUNDATION-main-path-2026-12-30.md`、ADR 索引。
- `Tuck`：仅 R4-A 卫生（`StrictRoute` Debug 脱敏、README strict/access 说明、ADR-0010 补记），见 Tuck 工作树；无行为改动。
- `Cellrix`：仅 PTY flake 测试/最小 transport 修复（信号掩码清空、就绪同步、屏幕等待与 reap）；无其他 Cellrix 改动。
- 部署模板不含真实密钥；敏感扫描要求改动与证据不含 secret/hash/真实 key。

## 5. 状态

**Active**（2027-01-02，R4-A lead 独立验收通过）。
