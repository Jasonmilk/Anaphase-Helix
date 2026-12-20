# Agent 指引（Anaphase-Helix）

> 面向 AI 协作者与自动化代理。正本指针，状态/计数不在这里；每次开工按下面顺序取正本。

## 开工必读（按顺序）

1. `docs/RNA.md`（三层加载协议 + AI 协作铁律）→ `docs/DNA.md`（宪法，不改）→ `docs/PLAN.md` → `docs/GROWTH.md` → `docs/DEPRECATE.md`
2. 方向与边界：`docs/VISION.md`；设计哲学/架构/合约按任务加载 `docs/spec/*`、`docs/contracts/*`
3. 最近决策：`docs/decisions/`（索引 `docs/decisions/README.md`；模型偏好/纯路由见 `ADR-0056`）
4. 坑与行预算：`ci/pits.toml` · `ci/baseline.toml`（先登记后修；改动前先跑 `python3 ci/check_line_budget.py --root .`）

## 本仓硬约束（JW-Zen / VISION）

- **事实单源**：模型声明只在 FlowModus contract；供应商 key 只在本地配置/env；偏好只在
  `<session_events_path>/.model_preferences/<root>.json`；不造第二份状态。
- **FlowModus 不是网关**：Anaphase 调它只做纯路由裁决与读 contract；不调用供应商、不转发、不写 usage。
- **单凭据边界**：只有 `reasoning_endpoint` + `reasoning_api_key` 一套；路由恒带
  `requirements.allowed_supplier_ids`；返回 endpoint/supplier 不匹配即拒；不把当前 key 发往别家端点。
- **显式失败，不静默 fallback**：未知组、不可用模型、FlowModus down、dangling preference 都具名阻断本轮；
  未知窗口保持 `null`（显示「窗口未知」），绝不填 0。
- **偏好按 conversation 持久化、下一个 Turn 首次推理前锁定**；同 Turn 所有 Step 不换模型；
  `assistant/model_route` 审计不得含 key；`assistant/usage.model` 记录上游实际模型。
- **不碰**：不改 DNA/VISION 原子原则（只能提议）；不把 key 写进仓库/日志/事件/快照；改接口先写/改 ADR。
- **行预算**：新增文件先在 `ci/baseline.toml` 签名 seed；改动既有文件超限用 `find fix_window`（挂 K-ID，先登记坑）或拆分，不手工改 `ci/ratchet.gen.toml`。

## 自证命令

```bash
export PATH="$HOME/.cargo/bin:$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
cargo test --all-targets
python3 ci/check_line_budget.py --root .
```

## 生态接线与本地运行

- 全栈启动：`ANAPHASE_CONFIG="$HOME/.helix/anaphase-live.toml" cargo run --bin up`（或已构建的 `target/debug/up`）。
  `up` 读 `ecosystem/chain.json` 的 `flowmodus-serve` 声明（端口/健康路径）拉起 FlowModus 并注入 contract 端点 env。
- 端口/探活/踩坑正本：`ecosystem/chain.json` 与 `../helix-mind/docs/helixECO/ECOSYSTEM.md`。
- 消费侧 Cellrix：`../Cellrix/docs/decisions/ADR-0051-model-selection-consumption.md`；
  FlowModus 契约/路由：`../FlowModus/docs/engineering-manual/route-api-v1.md`。
- 测试/调试不要打印 key，也不要 `cat config.toml` 到对话里（用 redacted 形式）。
