# Foundation 默认部署说明（R4-A，2027-01-02）

本文说明默认 runtime 切到 Foundation 后的启动与部署口径。决策见
[ADR-0062](../decisions/ADR-0062-default-runtime-and-deployment-binding.md)（Active）；
R3 逐 Turn FlowModus/Tuck 绑定与 Tuck strict 语义见
[ADR-0061](../decisions/ADR-0061-foundation-per-turn-flowmodus-tuck-binding.md) 与 Tuck:ADR-0010。
本文件是部署说明，不替代代码与 preflight；实际判据以程序具名错误为准。

## 1. 默认行为与 legacy 入口

- `anaphase` 不设 `ANAPHASE_RUNTIME` / 不传 `--runtime` 时默认走 **Foundation**；
  `foundation`/`kernel` 同为 Foundation；未知值 exit 2，不静默落 legacy。
- `up` 不设 `ANAPHASE_RUNTIME` 时默认走 **Foundation WebUI**（`live-agent` HTTP →
  Anaphase）；默认要求 `live-agent` 可执行（缺失/不可执行 fail-closed，不启动栈、不写 state）。
- 显式 legacy：`ANAPHASE_RUNTIME=legacy`（或 `old`）/ `--runtime legacy`。
  `--stdio`、`--mode stdio` 保留为显式 legacy 兼容入口，均打印弃用提示。
  **R4-A 不归档/不删除旧内核**；旧路径计划在 R4-B 归档，legacy 不做默认生产路径。

## 2. Foundation 部署必须显式 `reasoning_route_binding`

在 Anaphase 配置（`config.toml` 或部署生成配置）中必须显式写一项
`[anaphase]` 配置；缺省或空白会在启动/`up` 部署 preflight 具名失败
`reasoning_route_binding_required`（`exit 2`、不绑 HTTP、不启动栈）：

```toml
[anaphase]
# 生产路径：显式 tuck（完整 preflight，见下）
reasoning_route_binding = "tuck"
# 开发/兼容路径：显式 direct（会打印告警，不作为生产验收路径）
# reasoning_route_binding = "direct"
```

- 代码层 `binding_plan` 的默认 `direct` 保持不变（ADR-0061）；但 Foundation 启动/部署检查
  不再接受“缺省即 direct”，必须由配置显式声明。
- `direct`：只用于本地开发/兼容，启动打印
  `reasoning_route_binding=direct is for development/compatibility only; production requires explicit reasoning_route_binding = "tuck"`。
- `tuck`：默认生产验收路径，需配齐：

```toml
[anaphase]
reasoning_route_binding = "tuck"
reasoning_endpoint = "http://127.0.0.1:60052/v1"   # 指向 Tuck gateway，不是供应商
reasoning_api_key = "<Tuck caller credential>"     # 由操作者提供；绝不写上游 key
reasoning_route_tier = "<FlowModus supplier_id>"   # 默认 tier，必填
reasoning_allowed_supplier_ids = ["<FlowModus supplier_id>"]  # 可选；缺省=[tier]
flowmodus_contract_endpoint = "http://127.0.0.1:60053"
tuck_config_path = "/etc/tuck/tuck.toml"           # 或用环境变量 ANAPHASE_TUCK_CONFIG
```

`up` 若发现 `ANAPHASE_TUCK_CONFIG` 未设置且 chain 声明的 Tuck 配置存在，会在部署预检中把该
路径注入同源 preflight；生产建议显式配置，避免依赖本机目录布局。

## 3. Tuck 生产部署模板（仅结构，不含真实密钥）

- 配置模板：[tuck-production.toml.example](tuck-production.toml.example)
- access 规则形状示例：[tuck-access-rules.example.json](tuck-access-rules.example.json)

模板中的 `REPLACE_WITH_*`、上游 key、`gate_auth_keys` 的 SHA-256 哈希、access 规则策略都必须由
**操作者或 Helix** 提供；`up`/Anaphase 只做非密钥校验与具名报错，**不生成** key、哈希或策略，
也不修改本机 live 配置（`Tuck/config.toml`、`~/.helix/*`、Anaphase 本机 `config.toml`）。

Tuck 部署需要满足（与 preflight 机械对应）：

1. `[gateway] enabled = true`；`route_tier_strict = true`；
   `[[gateway.upstreams]]` 非空，每条 `tier` 非空且唯一、`base_url` 非空、`upstream_key` 非空
   （`tier` 必须等于 FlowModus `supplier_id`，`base_url` 与 FlowModus contract 规范化后相等）。
   严格模式下默认 `upstream` 可为空（Tuck:ADR-0010 补记）。
2. `[gateway] access_rules_path` 非空可读，文件为非空 JSON `AccessRule` 数组（例：
   `id`/`scope`/`capability` 非空且 `id` 唯一，`effect` 为 `allow`/`deny`；deny 优先）；
   `access_observe_only = false`（默认 true 是仅观察，生产必须显式关闭）。
3. `[[gateway.gate_auth_keys]]` 非空且逐项合法：`key_id`（1..=64，`[A-Za-z0-9_-]`，唯一）、
   `principal`（1..=128 合法字符）、`key_sha256`（64 位小写 hex，不重复）、
   `allowed_scopes`（非空、合法字符、去重）、可选 `not_after`（RFC3339 UTC）、`revoked` bool。
   只存哈希，明文凭据交给调用方（如 `ANAPHASE_SECURITY_GATE_TOKEN=<key_id>.<secret>`）。

preflight 读取 Tuck 配置时**逐行跳过任何含 `upstream_key` 的行**；不保存、不返回、不打印上游 key
或 gate secret。`key_sha256` 仅在校验时读入并立即化为内部指纹用于重复检测，不保存、不打印原文；
错误信息不得回显这些值。读取器按受限的 secretless TOML 子集解析：`allowed_scopes` 必须写成单行
TOML 数组；多行数组会以 `tuck_config_malformed` fail-closed，不静默猜测。

## 4. `up` 部署 preflight 的时序与红灯

`up` 在写 state/凭据、启动 Tentacle/Tuck/Mind/Anaphase 之前调用与 Anaphase 同源的
`route_binding` 预检：

1. 默认 Foundation 先校验 `live-agent` 存在且可执行（显式 legacy 跳过）。
2. 本地绑定校验：缺/空 binding、未知 binding、`tuck_config_path` 缺失、Tuck 非密钥配置/access/
   gate auth 缺项或非法 → 具名 fail-closed，`exit 2`，不写 state、不启动子进程。
3. 若 `tuck` 需要 FlowModus contract 对账：优先探活 chain 声明的本地 FlowModus；不可达时仅启动
   只读本地 FlowModus 做预检并在失败/结束时清理；FlowModus 不可达/contract 缺 supplier/
   base_url 不符 → 具名失败，不启动栈。
4. 显式 `direct` 只打印告警并继续后续检查；显式 `ANAPHASE_RUNTIME=legacy` 跳过 Foundation 部署
   预检并打印弃用提示。

常见具名错误（实际以程序输出为准，均不泄露密钥）：
`reasoning_route_binding_required`、`route_binding_config_invalid`、
`tuck_binding_preflight_failed: route_tier_strict_required / tuck_upstream_missing /
tuck_upstream_duplicate / base_url_mismatch / contract_supplier_missing / flowmodus_unreachable /
tuck_access_rules_path_required / tuck_access_rules_unreadable / tuck_access_table_empty /
tuck_access_table_invalid / tuck_access_observe_only_must_be_false /
tuck_access_default_action_not_deny / tuck_gate_auth_keys_missing /
tuck_gate_auth_key_invalid / tuck_gate_auth_key_duplicate`。

## 5. 验证与运行顺序（R4-A 范围）

- R4-A 只跑受影响专项、真实默认路径 E2E 与 `r3_flowmodus_tuck_e2e`；完整全量门留 R4-B。
- `tests/r3_flowmodus_tuck_e2e.rs` **非 ignored**；运行前需先构建带
  `gateway,access,audit_chain` 特性的真实 Tuck 二进制（或设 `R3_TUCK_BIN`），按
  `cargo build -p tuck --features gateway,access,audit_chain`（在 Tuck 仓）后的顺序跑；
  `up_tool_catalog_e2e` 的默认 WebUI/Chrome 测试为 `#[ignore]`，按名显式运行。
- 证据与读数写入 R4-A 报告；本说明不宣称 R4 最终验收或旧内核归档已完成。
