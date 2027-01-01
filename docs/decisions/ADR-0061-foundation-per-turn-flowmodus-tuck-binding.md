# ADR-0061：Foundation 逐 Turn FlowModus 路由 + Tuck 严格端点绑定（R3）

- **状态**: Active（2027-01-02，lead 独立验收通过；R3）
- **日期**: 2027-01-02
- **仓**: anaphase-helix
- **关联**: anaphase:ADR-0056（会话级模型偏好与纯路由）、anaphase:ADR-0057（Foundation `/v1/chat` 契约）、anaphase:ADR-0060（Foundation 唯一 Tuck 安全门）、Tuck:ADR-0004（content-governance gateway）、Tuck:ADR-0006（audit path 可验证）、Tuck:ADR-0007（audit 事件词表在 payload）、Tuck:ADR-0009（单链单写者）、Tuck:ADR-0010（strict route tier binding，Draft）；R3 短设计（2027-01-02）
- **适用实现**: `src/config.rs`、`src/model_routing.rs`、`src/route_binding.rs`、`src/adapters/http_reasoning.rs`、`src/foundation_entry.rs`、`src/kernel/state.rs`、`src/main.rs`、`tests/r3_*`；仅显式 Foundation runtime（`--runtime foundation` / `ANAPHASE_RUNTIME=foundation`）。

## 1. 背景与边界

R3 把 Foundation 的模型路由接到真实的 Tuck 多上游严格绑定：FlowModus 仍是纯路由目录（`GET /api/contract`、`POST /api/route`，无副作用、不持 key），Tuck 是物理端点与上游 key 的唯一权威。Anaphase 只在部署侧维护一份允许名单，FlowModus 只在名单内挑；每一 Turn 的选中结果必须原样绑定到 Tuck 的 `X-Route-Tier`，静态配置不能覆盖逐轮结果。

**三层分清（必须保持）**：① 允许名单——事先声明、带版本摘要；② FlowModus 目录——声明 supplier/model/base_url；③ 每轮挑一个——FlowModus 只在名单里挑，不划名单。

**终局预留形态，不是 R3 现状，不在 R3 实现**：生存模式下由 Helix 接管 FlowModus 调度权并自配名单/偏好/免费或付费选择，是未来形态；R3 不做。

配置（组、偏好、额度）允许 Helix 自己改；R3 **不加所有权分栏、不加名字空间、不加越界拒判据、不加失效分类**；实践上只建议“新建一个组”而非原地改在用组（旧组自然保留为版本/回退）；**不在 R3 内建人侧扣款 API**；**允许名单只有一份，不做合成只读投影与合并规则**。

**明确不改**：legacy/旧内核/默认 runtime、FlowModus、Tuck `/v1/security/gate` 鉴权/响应/access 语义、R2-C2 工具门、production prompt/Tool 链、无偏好默认语义、`route_tier_strict` 默认值、`up` 自动生成全局配置；不新增第二账本/审计 kind；R3 只做 Foundation runtime 路由 + Tuck governed chat 严格绑定。

## 2. 决策（D1–D8）

### D1. 三层清单与允许名单唯一、带版本摘要

- 允许名单来自 Anaphase 配置：`reasoning_route_binding = "direct" | "tuck"`（默认 `direct`）、`reasoning_route_tier`（tuck 默认 tier，必填）、`reasoning_allowed_supplier_ids`（唯一允许名单，省略=`[reasoning_route_tier]`）。
- 校验：`reasoning_route_binding` 缺省/空/`direct` 为 direct；未知值具名失败；tuck 模式要求 `reasoning_route_tier` 非空、`reasoning_endpoint` 非空、`reasoning_api_key` 非空、`flowmodus_contract_endpoint` 非空、`tuck_config_path` 非空可读；允许名单每项非空，规范化（trim+去重+排序）后非空且必须包含默认 tier；`reasoning_supplier_id` 若设置非空必须等于默认 tier；任何缺项/冲突具名失败，不静默切 direct。
- 规范化排序后的名单内容计算稳定版本摘要（`allowlist_version`）：对规范化（trim + 去重 + 排序）后的名单序列化为**紧凑 JSON 字符串数组**（如 `["supplier-a","supplier-b"]`），取该字符串的 UTF-8 字节做 SHA-256，格式 `sha256:<hex>`；名单内容变化即新版本。每 Turn 路由审计记录该版本。不建所有权/名字空间/合并规则、不做合成只读投影。

### D2. 受控双写 + 机械对账（判据 1）

**判据 1（能红）**：FlowModus contract 的 `supplier_base_url` 与 Tuck `[[gateway.upstreams]].base_url` 是两份可改配置；**Tuck 为物理端点/key 权威，FlowModus 为路由目录**；采用**受控双写 + 机械对账**，**不做运行时投影/合并**。

机械对账由 Anaphase tuck 模式启动（或首路由前，R3 实际在 Foundation 启动前）preflight 执行：

1. 通过现有 `tuck_config_path` 读取 Tuck 配置**非密钥字段**：`[gateway] route_tier_strict`、`[[gateway.upstreams]]` 的 `tier` 与 `base_url`；**不读取、不保存、不打印 `upstream_key`**（解析器只抽取上述白名单字段，`upstream_key` 行在解析前被跳过）。
2. `route_tier_strict` 必须为 `true`（缺失/false ⇒ 红，单一具名 preflight 错误拒绝进入 tuck 绑定模式/启动失败，上游 0 请求）。
3. GET FlowModus contract；对允许名单内每个 supplier 校验：contract 声明该 supplier 的 `supplier_base_url`；Tuck 恰好一条同 tier 上游；规范化（trim + 去除尾部 `/`）后 `base_url == supplier_base_url`。
4. 任何缺项、重复（Tuck 重复 tier）、不一致、FlowModus 不可达、`tuck_config_path` 缺失/不可读/解析失败 → **红**，拒绝进入 tuck 绑定模式/启动失败，不转发、不静默择一权威、不合并。
5. R3 不做热重载；配置改动后需重启重新对账。

### D3. 逐 Turn 路由与校验

- **有偏好（Auto / Manual / Group）**：每 Turn 调一次 FlowModus `POST /api/route`，`requirements.allowed_supplier_ids` = 唯一允许名单（规范化排序）；同一 Turn 所有 Step/round 复用锁定的 `ActiveModel`，不逐调用重选；mid-turn 偏好变更只影响下一 Turn。
- 路由响应校验（失败在首模型调用前具名阻断，不回落、不换供应商）：
  - contract digest：route.contract_digest 与当前 contract 不一致时重取 contract 一次，仍不一致 → `contract_digest_mismatch`；重取失败 → `contract_digest_refresh_failed`；
  - supplier：必须 ∈ 允许名单且在 contract 中声明；Manual 偏好必须落在名单内且 route 返回的 supplier/model 等于 target（`manual_model_ineligible` / `route_violated_supplier_constraint` / `route_violated_model_constraint`）；
  - model：`(supplier_id, model_id)` 必须在 contract 中声明；
  - endpoint：`route.endpoint_url` 规范化后必须等于 contract 中该 supplier 声明的 `supplier_base_url`（tuck 模式不再与 `reasoning_endpoint` 比较；后者是 Tuck gateway 地址）。
- **无偏好（Q1，保持 ADR-0056）**：不调 `/api/route`；使用 config 固定模型 + 默认 tier；`policy="config_default"`、`route_call=false`；strict 模式下默认 tier 存在性由 preflight 保证。FlowModus contract 仅用于能力窗口读取，不发起 `/api/route`。

### D4. 绑定与 header

- tuck 模式：`ActiveModel.endpoint` = 配置的 Tuck gateway（`reasoning_endpoint`，即实际调用 endpoint）；`model` = route.model（默认路径为 config 固定模型）；`supplier_id` = route.supplier_id（默认路径为 `reasoning_route_tier`）。
- `HttpReasoningAdapter` 发送 `X-Route-Tier`：若 `RouteSlot` 中当前 Turn 的 `ActiveModel.supplier_id` 存在则用它；否则回退静态 `reasoning_route_tier`（direct/legacy 兼容）；**静态 tier 不得覆盖逐轮结果**。
- Anaphase 不向 Tuck 发送上游 URL/key，不持有上游 key；上游 key 只在 Tuck。direct/legacy 行为不变并保留回归。

### D5. Tuck 严格绑定语义（另见 Tuck:ADR-0010）

Tuck `[gateway] route_tier_strict` 默认 `false`；strict=true 启动校验（上游表非空、tier 唯一非空、每条 base_url/upstream_key 非空）；strict=true 的 chat 请求缺/未知 `X-Route-Tier` 或命中条目缺自身 key 时，在任何上游网络调用前拒绝，不回退默认上游/默认 key；每次拒绝写一条可验链具名 terminal audit row；成功转发使用命中 tier 的 base_url 与该条目自己的 upstream_key，并审计实际 route_tier。非 strict 旧行为不变；`/v1/security/gate` 不改。

### D6. 审计与响应字段

- 保留既有 `endpoint_url` 语义为实际调用 endpoint（tuck 模式 = Tuck gateway）。
- `RouteAudit` / Foundation `RouteObservation` 新增可选字段（旧字段与旧消费者兼容）：
  - `route_binding`: `"tuck"`（direct 时省略）；
  - `upstream_endpoint_url`: FlowModus selected 的 `supplier_base_url`（有偏好路径取 route.endpoint_url；默认路径若 contract 可取则取其声明的默认 supplier base_url，否则 null/省略；不伪造）；
  - `allowlist_version`: 规范化排序名单的 `sha256:<hex>`；
  - `route_call`: 本 Turn 是否实际发起 `/api/route`（无偏好路径恒为 `false`）。
- `RouteAudit` 既有字段与 `model_routed` journal 兼容；不新增审计 kind/顶层字段；不得只记其一或造假。

### D7. 启动 preflight 位置与失败语义

Foundation 启动读取配置后、构建 agent/绑定 HTTP listener 前执行 tuck 模式 preflight；失败以单一具名 preflight 错误退出，不进入 HTTP 绑定、不请求任何模型/上游（上游 0 请求）。preflight 直接返回具名错误（含 `tuck_binding_preflight_failed:` 前缀与具体原因如 `route_tier_strict_required`、`tuck_config_unreadable`、`tuck_upstream_missing`、`tuck_upstream_duplicate`、`contract_supplier_missing`、`base_url_mismatch`、`flowmodus_unreachable`），不泄密钥。

### D8. 范围与验收

- 只做 Foundation + Tuck governed chat 严格绑定；不改 legacy/默认切换/旧内核/R5/FlowModus；生存模式仅预留。
- 能红判据（对应目标卡 0 节）：
  1. 判据 1 本 ADR §2 D2（双写+对账、strict/preflight 红、上游 0 请求）；
  2. 判据 2 本 ADR §2 D2/D7 + Tuck:ADR-0010（`route_tier_strict` 默认 false、R3 部署必须 true，false/缺失 preflight 红；Tuck strict 配置校验红）；
  3. 判据 3 指定单测：无偏好 `route_call == false` 且 `policy == "config_default"`；有偏好 `header_tier == 选中 supplier_id`（静态 `reasoning_route_tier` 设成不同值仍不覆盖）。
- 本地真实双进程 E2E 仅使用本地真实 Tuck + 真实 Anaphase + 本地契约兼容 FlowModus 替身 + 两个本地上游替身/两套合成 key；不调用真实外部模型/免费 API/真实 key。

## 3. 理由

FlowModus 保持纯裁决与无 key；Tuck 继续做唯一物理出口与 key 持有者。允许名单只有一份，避免“多份投影合并”产生权威分裂。受控双写把两份可改配置的漂移变成启动时机械红灯，而不是运行时静默择一。逐 Turn 锁定与 `X-Route-Tier` 取 pinned supplier 保证静态 tier 不会覆盖 FlowModus 选择。旧 direct/legacy 路径保持不变，使变更可回退、可回归。

## 4. 影响

- `anaphase-helix`：新增 `src/route_binding.rs`（配置校验、Tuck 非密钥配置抽取、preflight、对账、allowlist 版本）；`src/model_routing.rs` 增加 tuck 路径校验、默认路径 `route_call=false`/`config_default`、审计字段；`src/adapters/http_reasoning.rs` 逐 Turn header；`src/foundation_entry.rs`/`src/kernel/state.rs` 审计字段透传；`src/main.rs` Foundation 启动 preflight；测试。
- `Tuck`：`tuck-core` 配置校验、`tuck-gateway` strict 解析/拒绝/审计、`tuck` 装配；见 Tuck:ADR-0010。
- 两仓分开留工作树，不 commit/push/merge；行预算登记按仓库规则仅登记既有窗口/新文件 seed。

## 5. 状态

**Active**（2027-01-02，lead 独立验收通过；R3）。
