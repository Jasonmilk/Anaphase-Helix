# ADR-0059：CAP HTTP 默认 loopback 绑定与未绑定 fail-closed 认证边界

- **状态**: Active（2027-01-01，lead 验收通过；部分取代 ADR-0058 §5 的监听/认证边界）
- **日期**: 2027-01-01
- **仓**: anaphase-helix
- **关联**: anaphase:ADR-0058（Critical 审批与模型偏好 Foundation HTTP 合同，Active；本 ADR 仅部分取代其 §5 监听/认证边界，不改其正文）、anaphase:ADR-0057（Foundation `/v1/chat` 契约）、anaphase:ADR-0011/0012（Tuck 治理与认证）、helix-mind 安全总账 SD-09（Anaphase CAP HTTP 暴露面）
- **适用实现**: `src/http_auth.rs`、`src/config.rs`、`src/bind.rs`、`src/main.rs`、`src/bin/up.rs`、`tests/cap_http_auth.rs`

## 1. 背景与范围

ADR-0058 §5 如实披露并经 lead 代码核实：启用 CAP HTTP（`cap_http_enabled`）时，Anaphase 监听 `0.0.0.0:<cap_http_port>`；除 `/v1/bind/` 与 `/v1/health` 外走 `verify_bearer`，但 bind state **未绑定**时 `verify_bearer` 直接 `Ok(())`；`/v1/health` 始终免鉴权。该边界记入 helix-mind 安全总账 **SD-09（OPEN）**，在非可信网络/远程部署前必须修复或由 Accountable 明确接受。

本 ADR 记录 SD-09 的第一阶段最小修复合同：**关闭默认网络暴露面并让未绑定态 fail-closed**。明确不包含：

- 不实现配对客户端/签名客户端；当前 `up` 与 Cellrix 没有绑定/配对消费者，生产代码中 `/v1/bind/*` 也无消费者。
- 不实现完整配对协议改造（不改配对码算法、二维码、客户端身份文件格式）。
- 不改 428 审批、`/v1/approvals/resume`、`/v1/model-preference` 的业务语义（仅增加未绑定认证拦截）。
- 不改 Tuck 的 `governance`（B17）事实源；`governed` 仍只由 Tuck 能力/审计事实决定，本 ADR 的认证状态不冒充治理状态。
- 不提供非回环监听下的未鉴权模式。

## 2. 决策

### 2.1 默认监听仅 loopback

- CAP HTTP 启用且未显式配置绑定地址时，监听 **`127.0.0.1:<cap_http_port>`**（命名常量，单一来源）。
- 绑定地址只接受 **IP 字面量**（IPv4/IPv6，`IpAddr` 解析；不做 DNS 解析），避免主机名解析漂移/多地址绕过 loopback 判断。非法值在启动前具名失败 `cap_http_bind_invalid`，不静默回退。
- 显式配置面（优先级从高到低）：环境变量 `ANAPHASE_CAP_HTTP_BIND` → `AnaphaseConfig.cap_http_bind` → 默认 `127.0.0.1`。非回环地址（如 `0.0.0.0`、`::`、具体外网/内网 IP）必须由操作者显式选择，启动日志打印实际监听地址。
- 解析集中在 `src/http_auth.rs` (`http_auth::resolve`)，`main` 与 `up` 共用同一解析，不各自维护默认值。

### 2.2 未绑定态 fail-closed（除最小端点外全部 401）

认证中间件按路径分类（所有响应体不包含秘密、handle、token、pairing secret）：

| 路径 | 绑定态 | 未绑定态 |
|---|---|---|
| `/v1/health` | 免鉴权（保持既有；新增独立认证状态对象） | 免鉴权 |
| `/v1/bind/*` | 必须当前有效 `Authorization: Bearer v1.<id>.<ts>.<nonce>.<hmac>`，否则 401 | 实际绑定为 loopback 时放行（配对窗口仅本机可达）；实际绑定为非 loopback 时 **403 `bind_requires_loopback`**（fail-closed，不允许网络抢绑） |
| 其他所有路径 | 除下一行显式本地开发模式外，必须有效 bearer，否则 401 | 除下一行显式本地开发模式外，一律 401（`bound:false`，无秘密） |

- `bind::verify_bearer` 未绑定不再返回 `Ok(())`，而是返回具名错误；已绑定语义保持不变：已知 `device_id`、±60s 时间窗、一次性 nonce、HMAC-SHA256 全部校验通过。401 响应体只含错误原因与 `bound` 布尔值，不含密钥/头值。
- bind 身份文件缺失、不可读、损坏或解析失败时，一律按未绑定态处理并由上述 401 兜底；**不会**回退 open。启动日志可说明未绑定/无效（不打印文件内容或秘密）。
- 不因为 Tuck 可达、疑似 Tuck、下游断线/报错、绑定读取失败或晚启动而自动放行/解绑/绑定；认证中间件不读取 Tuck 状态，不做自动信任。

### 2.3 显式本地开发未鉴权模式（默认关闭、仅 loopback）

- 显式配置面（优先级从高到低）：环境变量 `ANAPHASE_CAP_HTTP_ALLOW_UNAUTHENTICATED`（明确真值 `1`/`true`；明确假值 `0`/`false`；其他值具名失败 `cap_http_allow_unauthenticated_invalid`，不静默忽略）→ `AnaphaseConfig.cap_http_allow_unauthenticated: bool`（缺省 `false`）→ 默认关闭。配置仅作用于选择它的进程，不跨进程广播。
- **仅 loopback 允许**：Loopback 判定使用 `IpAddr::is_loopback()`（含 `127.0.0.0/8`、`::1`）。任何非 loopback 绑定与未鉴权 opt-out 的组合（无论配置/env 来源）启动前具名拒绝 `cap_http_unauthenticated_non_loopback_refused`，不提供暗开/降级路径。
- 显式启用时：受保护路由无需 bearer；启动日志打印 `WARN`，明确包含“未鉴权 + 实际绑定地址 + 本地开发模式（非安全配对）”。
- `/v1/health` 新增顶层独立对象 `cap_http_access`（不缓存绑定态，每次读取实时状态）：
  - `bind`: 实际监听地址字符串
  - `loopback`: bool
  - `mode`: `"unauthenticated_local_dev"` 或 `"bearer_when_bound"`
  - `bound`: bool（当前 bind state 是否有设备身份）
  - `warning`: 本地开发模式时为具名 WARN 文本，否则 `null`
- `cap_http_access` 与既有 `governance` 对象完全独立；不修改、不折叠、不冒充 Tuck B17。未配置 Tuck 时 `governance.state` 仍为 `ungoverned`，即使处于本地未鉴权开发模式。
- 已绑定态下即使显式进入本地未鉴权开发模式，`/v1/bind/start|confirm` 仍要求当前有效 bearer（见 2.5）。
- 显式解绑/清除绑定只由人工显式操作：删除或更换 `bind_state_path`（缺省 `$HOME/.cellrix/anaphase-identity.json`）指向的身份文件并重启进程。不提供自动解绑，不因错误/下游异常触发解绑。

### 2.4 `up` 兼容口径（仅主 Anaphase 进程）

- 当前 `up` 与 Cellrix 没有配对客户端。为了让默认 `up` 的 WebUI（legacy stdio 或 Foundation live-agent HTTP）/TUI 路径不回归，`up` 以**显式本地未鉴权开发模式**启动**主 Anaphase 守护进程**（CAP HTTP 服务提供者）：
  - `up` 先按 §2.1 解析绑定地址；若解析结果非 loopback，`up` 在启动前具名 fail-closed `up_cap_http_local_dev_requires_loopback`，不暗开非回环未鉴权。
  - 仅主 Anaphase 的启动命令获得 `ANAPHASE_CAP_HTTP_ALLOW_UNAUTHENTICATED=1`（以及解析后的 loopback bind 地址）；`up` 启动早期从其自身进程环境移除这两个 CAP HTTP 环境变量，Tentacle/Tuck/Mind/FlowModus/Cellrix/驾驶舱/stdio Anaphase 等无关子进程不继承。
  - `up` 启动输出明确打印“loopback 本地未鉴权开发模式（非安全配对）”，**不得**宣称已配对/已安全绑定。
- 不修改默认 runtime（仍 legacy）与显式 `ANAPHASE_RUNTIME=foundation` 的 WebUI 传输路径；Foundation 业务语义不变。

### 2.5 `/v1/bind/` 抢绑/重绑最小约束

- 已绑定时：`/v1/bind/start` 与 `/v1/bind/confirm`（以及 `/v1/bind/status`）必须携带当前有效 bearer 认证，拒绝未认证者获取新 pairing code 或直接重绑；新绑定确认后替换旧身份，旧设备凭据随后失效。
- 未绑定时：`/v1/bind/*` 只在 loopback 实际监听下放行（配对窗口仅本机可访问）；若操作者显式绑定非 loopback 地址，未绑定态下 `/v1/bind/*` 一律 403 `bind_requires_loopback`，需先通过 loopback 完成初始配对后再以非 loopback 启动（并使用 bearer）。文档明确：不要通过非回环地址暴露未绑定窗口。
- 并发/重复 `start`：`bind::start` 若已有未过期 pending，则返回具名错误/HTTP 409 `pairing_already_pending`，**保持原 pending 不变**，不静默覆盖为不可控状态；仅过期 pending 可被新 `start` 替换。状态由 `Mutex` 串行化。
- 残余风险（如实记录）：未绑定且监听 loopback 时，本机同用户/同机进程仍可调用 `/v1/bind/start` 获取 response 中的 pairing code 并 confirm（本地配对窗口）；配对码一次性、600s 过期；当前无配对客户端，本卡不实现更强本地用户/进程认证，留待后续配对协议卡。

## 3. 后果与未决项

- **正**：默认不再监听 `0.0.0.0`；未绑定态不再放行 `/v1/chat`、`/v1/approvals/resume`、`/v1/model-preference` 等 CAP 路由；已绑定重绑需要当前认证；非回环+未鉴权组合 fail-closed；health 可机读认证状态且不污染 governance。
- **代价/边界**：
  - 本卡没有配对客户端和真实 `up`/Cellrix 认证；`up` 走显式本地未鉴权开发模式，只在 loopback 可用，不能对外宣称“安全配对完成”。远程/非可信网络仍需要真实配对/签名客户端与 TLS 等后续工作。lead 验收（2027-01-01）：SD-09 按“默认网络暴露关闭”签收；显式 loopback 本地开发模式与 `/v1/health` 免鉴权为已披露残余，详见 helix-mind 验收记录。
  - `/v1/health` 仍免鉴权（按 CARD 口径保留最小端点并输出认证状态；健康探针可能触发 Tuck gate 能力探针/审计行，此前已登记为小债）。
  - 非回环绑定 + 未鉴权被直接拒绝，不提供“非常显式危险组合”的开启路径；如未来需要远程开发模式，须另立卡与 ADR。
  - 本 ADR 仅取代 ADR-0058 §5 中“监听 `0.0.0.0` / 未绑定放行”的边界描述；lead 已在 ADR-0058 §5 处加 `⚠️ 部分取代` 更正块与指针，其 §6 的原 SD-09 描述以该更正块与本 ADR 为准。ADR-0058 其余 HTTP 合同不变。
