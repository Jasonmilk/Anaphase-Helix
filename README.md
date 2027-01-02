# Anaphase-Helix

> **Helix 数字生命的躯体与工作态执行层**：感知、推理、行动、记忆、免疫。
> 原则：**Orchestrate, Don't Build** · **事实单源** · **不猜、不静默 fallback** · **零硬编码**。

**本文件只留指针与指引，不存状态、计数、徽章或历史快照**（会腐）；要读数一律跑命令。

## 从这里开始（按问题取正本）

| 我要回答的问题 | 读这一份 |
|---|---|
| **AI 会话 / Agent 怎么加载本仓？** | `AGENTS.md` · `docs/RNA.md` · `docs/DNA.md`（宪法） |
| **判据还绿吗？怎么自证？** | `cargo test --all-targets`（含 CI 门）；行预算/坑见 `ci/check_line_budget.py` · `ci/pits.toml` · `ci/baseline.toml` |
| **为什么这么设计 / 最近决策？** | `docs/VISION.md` · `docs/decisions/`（索引 `docs/decisions/README.md`） |
| **模型选择 / 路由 / 窗口读数？** | `docs/decisions/ADR-0056-conversation-model-preference-and-pure-routing.md` · `../FlowModus/docs/engineering-manual/route-api-v1.md` · `../Cellrix/docs/decisions/ADR-0051-model-selection-consumption.md` |
| **阶段导航 / 生长记录 / 退役？** | `docs/PLAN.md` · `docs/GROWTH.md` · `docs/DEPRECATE.md` · `docs/archive/` |
| **服务编排 / 端口 / 探活？** | `ecosystem/chain.json`（启动链声明正本）· `src/bin/up.rs` · `../helix-mind/docs/helixECO/ECOSYSTEM.md` |
| **跨仓已知问题？** | `../helix-mind/docs/helixECO/register/KNOWN_ISSUES.md`（唯一登记册） |

## 快速开始

```bash
# 一次性构建前置（按需）：Tentacle / Helix-Mind / Cellrix / FlowModus
# 全栈：Tentacle → Tuck → Mind → FlowModus(读面) → Anaphase → Cellrix
cargo run --bin up
cargo run --bin up -- --cockpit
# 单进程离线循环（Noop adapter，不连外部服务）
cargo run
```

**默认 runtime（2027-01-02，ADR-0062 Active）**：`anaphase` 不设 `ANAPHASE_RUNTIME` 即为 Foundation；
`up` 默认走 Foundation WebUI（`live-agent` HTTP → Anaphase），默认要求 `live-agent` 可执行。
Foundation 启动/部署必须显式写 `reasoning_route_binding`：缺省/空白具名失败；`direct` 仅开发/兼容并打印
告警；`tuck` 为生产路径，走完整 Tuck 严格路由/access/gate-auth preflight。本地开发模板已写
`reasoning_route_binding = "direct"`；生产部署见 `docs/deploy/FOUNDATION-deployment.md` 与
`docs/deploy/tuck-production.toml.example`。显式 legacy 用 `ANAPHASE_RUNTIME=legacy` 或
`--runtime legacy`（`old` 兼容），`--stdio`/`--mode stdio` 仍为显式 legacy 兼容入口并打印弃用提示；
旧内核在 R4-B 归档前保留，不做默认路径。

`up` 从 `ecosystem/chain.json` 读取 `flowmodus-serve` 声明（端口/健康路径，不新增硬编码端口），
拉起/探活 FlowModus 并将 contract 端点注入 Anaphase（`ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT`）与
Cellrix（`FLOWMODUS_CONTRACT_ENDPOINT`）；FlowModus 不可达时明确打印不可用，模型窗口保持「窗口未知/无路由」，
不假装有窗口。本地私密配置在 gitignored `config.toml`（模板 `config.toml.example`）；所有端点可用
`ANAPHASE_*` 环境变量覆盖（12-factor）。

## 模型选择（会话级偏好 + 纯路由裁决）

- **Cellrix 选择 → Anaphase 持久化**：`set_model_preference` CAP action，`mode = default|auto|manual|group`；
  偏好按 **conversation root** 存在 `<session_events_path>/.model_preferences/<root>.json`，新会话草稿 `_new.json` 落定后采纳。
- **下一个 Turn 生效**：Turn 首次推理前调用 `ensure_turn_route` 解析一次并锁进 `RouteSlot`；同 Turn 所有 Step 用同一
  `(endpoint, model, supplier_id)`，中途改偏好不打断当前 Turn。
- **单凭据 + 硬约束**：Anaphase 只用自己的一套 `reasoning_endpoint` + `reasoning_api_key`（可选 `reasoning_supplier_id`），
  路由请求恒带 `requirements.allowed_supplier_ids`；`auto` 用真实用户输入作 query；manual 必须匹配当前可用供应商；
  未知组/不存在模型/FlowModus 掉线/约束不满足 → 具名失败，**不静默 fallback**、不拿当前 key 请求别家端点。
- **审计**：每 Turn 记 `assistant/model_route`（mode/目标、contract_digest、policy、实际 supplier/model、allowed_supplier_ids、
  endpoint_url、成功或具名错误，无 key）；`assistant/usage.model` 继续记录上游实际返回模型。
- **窗口**：`context_window` 是输入+输出总窗口；`model_remaining_tokens = context_window - 估算输入 - max_output_tokens 预留`；
  未知保持 `null` 并显示「窗口未知」；既有 32K `context_envelope_tokens` 是 Helix 工作预算，两者不混。
- 默认（未设置偏好）沿用 config 固定模型，不请求 `/api/route`（旧行为不变）。

相关配置：`reasoning_endpoint`、`reasoning_api_key`、`reasoning_model`、`reasoning_supplier_id`（可选）、
`flowmodus_contract_endpoint`（可选，供默认路径补全窗口与路由校验）。

## 资产地图（指针，不复制细节）

| 路径 | 是什么 |
|---|---|
| `src/run_cycle/` | 7 态 DAG 认知循环（`reasoning.rs` 调 `ensure_turn_route`；`model_route.rs` Turn 路由锁定） |
| `src/model_preference.rs` / `src/model_routing.rs` | 会话偏好持久化 · FlowModus contract/route 客户端与单凭据约束 |
| `src/adapters/` | 适配器（HTTP Reasoning 按 RouteSlot 取 endpoint/model；Mind/Tentacle/Tuck/Noop） |
| `src/ci144/` | CI-144 传输（Manifest/Snapshot/Action；`server.rs` 注册 `set_model_preference`） |
| `src/bin/up.rs` + `ecosystem/chain.json` | 最小编排启动器与启动链声明 |
| `knowledge_base/` `docs/contracts/` | 判据/工具合约（zero hardcoding 正本） |
| `ci/` | 行预算棘轮（`check_line_budget.py`）、坑登记（`pits.toml`）、豁免（`baseline.toml`） |

## 环境与配置

- 配置路径：`ANAPHASE_CONFIG`（绝对路径）或默认 `config.toml`；模板 `config.toml.example`。
- 常用覆盖：`ANAPHASE_REASONING_ENDPOINT` / `_MODEL` / `_API_KEY` / `_SUPPLIER_ID`、
  `ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT`、`ANAPHASE_TUCK_ENDPOINT`、`ANAPHASE_TENTACLE_ENDPOINT`、
  `ANAPHASE_MIND_ENDPOINT`、`ANAPHASE_CELLRIX_ENDPOINT`、`ANAPHASE_SESSION_EVENTS_PATH`。
- `ANAPHASE_SECURITY_GATE_TOKEN`：可选的安全门 Bearer 凭据（只从环境读取，不新增配置字段）。设置后调用
  Tuck `/v1/security/gate` 时携带 `Authorization: Bearer <token>`；未设置或空白时不发头（旧 Tuck 忽略
  该头，向后兼容）。凭据绝不进日志、事件、账本、错误文案或提交。
- key 只进本地配置或环境变量，不进事件、快照、日志或提交。

## 测试与门

```bash
cargo test --all-targets          # 单元 + 集成 + CI 门（行预算、坑、ADR 等）
python3 ci/check_line_budget.py --root .   # 行预算棘轮（只读；--emit-ratchet 仅用于有意的基线重测）
```

最新只读基线与原始日志的跨仓指针：`helix-mind:docs/reviews/anaphase-final-0failure-baseline-2026-12-29.md`（不在此重复通过数）。

## License

Apache License 2.0 — see [LICENSE](LICENSE).
