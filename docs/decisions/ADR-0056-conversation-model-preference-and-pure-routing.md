# ADR-0056: 会话级模型偏好与 FlowModus 纯路由裁决消费

- **状态**: Accepted
- **日期**: 2026-12-21
- **仓**: anaphase-helix
- **相关**: `flowmodus:ADR-0109`（`POST /api/route` 纯裁决）、`Cellrix:ADR-0051`（契约桥与选择器）

## 背景

用户在 Cellrix 里选择「自动 / 指定模型 / 偏好组」，需要 Anaphase 真正按选择调用模型。
FlowModus 只发布事实（`GET /api/contract`）与纯裁决（`POST /api/route`），不是网关、不保存当前选择、
不计算会话剩余、也不接触供应商 key。Anaphase 是唯一持有当前供应商凭据（单套
`reasoning_endpoint` + `reasoning_api_key`）并执行上游调用的主体。

## 决策

### 1. 偏好是会话事实，不是全局配置

- `ModelPreference`：`Auto`、`Manual { supplier_id, model_id }`、`Group { group_id }`；
  「未设置 / 默认」= 没有偏好记录，沿用 config 的固定 `reasoning_model`，**不默认切 auto**。
- 持久化按 **conversation root**（`run-...-p<16hex>`）落在
  `<session_events_path>/.model_preferences/<root>.json`，原子写（tmp+rename）。
- 新会话在首个 Turn 前使用草稿 `_new.json`，周期落定后 `adopt_draft` 到该 conversation root。
- 偏好只影响**下一个 Turn**：Turn 开始时（`ensure_turn_route`）解析一次并锁进 `RouteSlot`；
  同一 Turn 的所有 Step 使用同一 `(endpoint, model, supplier_id)`，中途保存偏好不会打断当前 Turn。
- `set_model_preference` CAP action（manifest 注册）：`mode = default|auto|manual|group`。
  `default` 清除偏好；`manual` 必填 `supplier_id + model_id`；`group` 必填 `group_id`；
  其它 mode 具名 `invalid_mode`；缺字段具名失败；`conversation_id` 可显式指定（供 Turn 中途
  修改指定会话），否则取当前 active conversation root；agent busy 且未指定时显式失败。

### 2. 单凭据 + 硬约束：不猜、不 fallback

- 调用 `/api/route` 前确定当前可用供应商：显式 `reasoning_supplier_id`，否则要求
  `reasoning_endpoint` 在 contract 中唯一匹配一个 supplier（零匹配 `supplier_unavailable`，
  多匹配 `supplier_ambiguous`，显式 id 与 endpoint 不匹配 `supplier_endpoint_mismatch`）。
- 没有 `reasoning_api_key` 或没有可用供应商 → `reasoning_credential_missing` / 具名错误；
  manual 选择非当前可用供应商 → `manual_model_ineligible`。
- 请求恒带 `requirements.allowed_supplier_ids = [<当前可用供应商>]`；`auto` 必须用真实非空用户输入
  作为 `query`，不得拿 `/api/status.current` 或空串冒充。
- 校验 route 响应：`contract_digest` 必须与读取到的 contract 一致（不一致重取一次，仍不一致
  `contract_digest_mismatch`）；返回 supplier 必须等于 allowed（否则 `route_violated_supplier_constraint`）；
  `endpoint_url` 必须等于当前 `reasoning_endpoint`（否则 `endpoint_mismatch`），绝不拿当前 key
  请求别的地址。
- 路由是纯裁决：不调用供应商、不写 usage、不保存选择、不接触 key 明文。
- 任何路由错误（未知组、模型不存在、FlowModus 掉线、HTTP 非 2xx）都显式阻断本轮：
  设置具名 `reasoning_output` 错误，不静默退回原模型继续答题。

### 3. 审计与窗口读数

- 每 Turn 发 `assistant/model_route` 事件：requested mode/目标模型或组、`contract_digest`、
  `policy`、实际 `supplier_id/model_id`、`allowed_supplier_ids`、`endpoint_url`、成功或具名错误；
  `group` 字段在响应中可能是 `{id, display_name}` 对象（manual/auto 为 `null`），审计只规范化记录稳定的 `id`；
  不记 key、不记密钥明文。
- `assistant/usage.model` 继续记录上游响应实际返回的模型。
- contract 中模型的 `capabilities.context_window`（输入+输出总窗口）与可选
  `max_output_tokens` 被带入快照/预算读模型；`model_remaining_tokens = context_window - 估算输入 - 输出预留`。
  窗口或输出预留未知保持 `null` 并显示「窗口未知」，不用 0 伪装未知；既有 32K
  `context_envelope_tokens` 仍是 Helix 自己的工作预算，两者不混。
- 默认（未设置偏好）路径保持旧行为：直接使用 config 固定模型，不请求 `/api/route`；
  若配置了 `flowmodus_contract_endpoint` 只读取 contract 补全窗口读数，读取失败仅记录原因不影响调用。

### 4. 与 Cellrix / 启动链的接口

- Cellrix 后端代理读取 FlowModus contract：`GET /api/llm-options`（只列纯文本模型与 routing_groups，
  `null` 能力保持 `null`，不返回 key/registry 路径/内部 URL）；浏览器只与 Cellrix 通信。
- Anaphase 新增可选配置 `reasoning_supplier_id` 与环境覆盖
  `ANAPHASE_REASONING_SUPPLIER_ID`、`ANAPHASE_REASONING_API_KEY`（既有）、
  `ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT`。
- `up` 按 `ecosystem/chain.json` 的 `flowmodus-serve` 声明（端口/健康路径）启动/探活 FlowModus，
  并注入 `ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT` 与 `FLOWMODUS_CONTRACT_ENDPOINT`（Cellrix 后端读取）；
  chain 缺失或启动失败时明确输出不可用并保持「窗口未知/无路由」降级。

## 后果

- 跨经历段、页面刷新、Anaphase 重启后，重新选中同一 conversation 即可从磁盘读回偏好；
- 路由失败是可见的具名失败，不会悄悄换模型；
- 回退开关：UI 选「默认（当前配置的模型）」或 CAP `set_model_preference {mode:"default"}` 可清除偏好；
  删除 `.model_preferences/` 下对应文件等同；不配置 `flowmodus_contract_endpoint` 时默认路径退回旧行为。
