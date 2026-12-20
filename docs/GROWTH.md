## [2026-12-21] 模型选择端到端接线：会话偏好 + FlowModus 纯路由 + 窗口扣输出预留（ADR-0056）

- **Anaphase**：新增 `model_preference.rs`（按 conversation root 原子持久化，新会话草稿 `_new.json` → 采纳）、
  `model_routing.rs`（contract/route 客户端；单凭据 supplier 推导与 `allowed_supplier_ids` 硬约束；
  digest/supplier/endpoint 校验；能力窗口解析）、`run_cycle/model_route.rs`（Turn 首次推理前锁定 RouteSlot，
  发 `assistant/model_route` 审计；失败具名阻断不 fallback）；CAP 增 `set_model_preference`；
  快照暴露 `conversation_root/model_preference/active_model` 与窗口/输出预留；窗口剩余扣 `max_output_tokens`。
- **启动链**：`up` 按 `ecosystem/chain.json` 的 `flowmodus-serve` 声明（端口/健康路径）拉起/探活 FlowModus，
  并注入 `ANAPHASE_FLOWMODUS_CONTRACT_ENDPOINT` / `FLOWMODUS_CONTRACT_ENDPOINT`；修 Mind 从配置目录启动（相对 sqlite 路径）。
- **验证**：Anaphase `cargo test --all-targets` 全绿（含行预算棘轮）；live 手工轮 manual agnes-ai/agnes-3.0-flash
  实测 `assistant/model_route` ok、`assistant/usage.model=agnes-3-0-flash`、窗口 524288 / 预留 65536 / 剩余 456753；
  未知组与不存在模型均显式失败且无上游调用；`up` 冷启动自动拉起 FlowModus。
- **文档**：新增 Anaphase ADR-0056、Cellrix ADR-0051、两仓 AGENTS.md；Cellrix README 重写为指针；
  Cellrix `/api/llm-options` 契约桥与模型选择栏，窗口未知显示「窗口未知」。

## [2026-10-09] 身份通道打通（proto `system=5`）+ 陷阱第 22–26 条

### 症状与根因
问"你是谁" ⇒ 答 **Qwen**（不是 gene_lock 里的 `Dash`）。
根因：**活的 gRPC 通道没有 system 位** —— `ReasonRequest` 只有 `prompt/cognitive_mode/model/max_tokens`；
`build_identity_block` 在 `main.rs:902` 算出身**份块，到 `:936` 被丢弃**（`GrpcFlowModusAdapter::new` 只有两个参数）。
对照：HTTP 路径（`main.rs:922`）把它作为 system message 传了 —— `http_reasoning.rs` 注释写着
*"a system-role identity claim is who the model IS for this session"*。

### 变更（跨两仓）
- `proto/flowmodus.proto` + FlowModus 同文：`ReasonRequest` **追加** `string system = 5;`（不改既有 tag）
- FlowModus `grpc_cmd.rs`：`system` 作为**独立 system 消息**转发（空 ⇒ 不发；不作者、不判断）
- `adapters/flowmodus.rs`：`new(endpoint, model, system)` + `reason()` 填 `system`
- `config.toml`：补 `gene_lock_path`（默认 `None` ⇒ 身份块整块跳过）—— **必要但不充分**

### 验收（两态对照）
```
同一问题「你是谁？只回你的名字」· 同一模型 coder-3b：改前 "Qwen" → 改后 "Dash"
```
**副作用（正向）**：工具意识同源恢复 —— `tool/call` 由 **2/524 轮** 变为修复后 **2/2 轮**，
`calc` 算出 `1234×5678=7006652`（101ms，`outcome_sha` 落账）。
模型此前 523 轮字面回答 `no calls planned — answered directly` —— **因为从没人告诉它有哪些工具**。

### 陷阱入册（承第 1–21 条）
- **第 22 条**：共同前缀的测量**必须用相邻轮次**；不同轮次之间的 diff 是无效对照。
- **第 23 条**：**有界上下文与前缀缓存天然相冲**（滚动窗口 = 删头+追加；前缀缓存要求只追加）。
  ⇒ 每轮"注入块"是不是追加式，**必须在设计时就回答**。
- **第 24 条**：**存活 ≠ 在环**。「已就绪」是**端口**的属性、不是**能力**的属性（与"mtime 是签出的属性"同族）。
  判据：把组件停掉，看有没有东西变化；**且变异必须有对照**（活/停两态各跑一次，差异才是证据）。
- **第 25 条**：组件 A 的功能被观测到，**证明不了是 A 做的**（必须排除绕过路径）。
- **第 26 条**：**前台监督进程不得放在有超时风险的调用里**（`up` 会打印"按 Ctrl+C 停止面板"；
  调用被杀 ⇒ 其子进程一并死亡。实测：一次超时把整个栈带走，`nohup` 分离后恢复）。



---

## [2026-09-17] 工具链闭环：计划不是答案 + 周期身份不唯一（ADR-0041）

**变异类型**：交付断裂修复 + 存储身份缺陷定位

- **现象（人类报告）**：面板里让 Helix 搜网络，回复却是原始 `{"calls":[...]}` JSON。
  实测全库：**50 段经历中 9 条如此，且 9 条全部是工具轮**（8×`web_search`、1×`calc`）。
- **根因（三处，按因果排序）**：
  ① `Reflection` 的 finalize 守卫只有"非空"，不判**它是不是又一次工具调用**——模型（虽被
  提示 "no JSON"）回计划，该 JSON 即成用户可见答复；② 判据 `answer.delivered` 检查的是
  **工具返回值**（自注 `"delivery confirmed at tool edge"`），不是"用户是否拿到答案"
  ⇒ 工具跑通即判 **Met**，把空交付判成了成功；③ `Reasoning` 侧早已有 **P0-D-1**
  （"never leak the raw JSON as a reply"），**finalize 路径没享受同一条规则**。
- **修复**：把 P0-D-1 延伸到 finalize；新增 `tool_followup_rounds`（协议默认 1，与
  `empty_reply_retries` 同形）做**有界重问**——明示"工具已执行完、不得再调、只用已有结果
  作答"；仍不成则落回**证据回显**（诚实显示工具结果，**永不吐 JSON**）。
- **拒绝了一版更强方案，理由要留档**：原打算"执行模型要的细化查询再综合"。实测否决——
  `trace_id = {job_id}#{index}`（index 局部于计划）且 `record_evidence` **纯追加不去重**
  ⇒ 同一 job_id 下第二次执行会**同时撞 `evidence_id` 与 `trace_id`**，而"一周期一 trace"
  是硬契约（ADR-0019/0026）；要让下标跨轮偏移就得改 pipeline 签名，属架构变更须另立 ADR。
- **测试 + 变异证明**：新增 2 条（计划绝不成答复 / 有界重问收下散文）。
  **变异测试**：把守卫退回"只看非空" ⇒ 两条**双双变红**；还原 ⇒ 双双转绿（非空转）。
- **端到端实证（真实上游，经 Tuck）**：事件流为
  `assistant/attempt(计划) → tool/call → tool/result(ok=true, 846ms) → assistant/usage(prompt=853)
  → assistant/reply(自然语言答案)`；回复是「抱歉，我尝试搜索了…没有找到相关结果」而非 JSON。

### 顺带定位：人类报告"经历内容顺序错乱"——真因是周期身份不唯一

三层叠加，逐层实测：① `job_id` 由输入派生（FNV-1a）⇒ **同问题重问同 id**；
② `session_events::open` 用 `truncate(true)` 覆写 ⇒ 那条记录被替换；③ **别的周期仍以被覆写的
id 为父**（`context/inject.resume_from`）⇒ 父的内容变成**另一次更晚的执行**。

铁证：`run-9e901b965a772d51` 的 `first_ts = 17:01:07`，其子 `run-32c4be74a996a40d` 为 `06:19:10`
——**父比子晚 11 小时**；51 条血缘路径中 **5 条时间戳非单调**，全部源于此。

补充：129 个事件文件中 **8 个含多组 `turn/start`**（最多 7 组；最远相隔 6 天），
**全在 2026-09-07~09-13，09-15 后为 0** ⇒ `truncate` 防住了"一个文件装多期"，
**防不住"覆写被别的周期引用的父"**。

⇒ **ADR-0041（Proposed）**：周期身份与输入解耦——事件流存储键必须唯一，冲突时**后缀分配**
（旧键不动，无时钟、无迁移），且**唯一键即 trace id**（一个身份，不是两个）。

### 验收

- `cargo test --no-fail-fast` = **264 passed / 0 failed / 10 ignored**
- 工具轮端到端：真实上游，回复为自然语言（事件流见上）
- 变异测试：守卫退化 ⇒ 2 红；还原 ⇒ 2 绿
- ADR-0041 经 `tools/adr_head.py`（该事实的唯一解析器）解析通过；索引已补 0041

### 未做（诚实边界）

`answer.delivered` 判据**语义仍名不副实**（检查工具边缘而非用户交付）。补一条"回复不得是
调用计划"的判据是独立一件事，本 ADR/本次修复**没有**顺手做，以免被误认为已完成。

---

## [2026-09-14] 完成：上游计量捕获——按次落盘，按需派生（ADR-0038）

### 变更性质
- 根因：证轨状态栏八个统计格中三个恒为 `—`（TOKENS / 缓存命中 / TOK/S）。不是没实现，是**没有数据源**——上游 `usage` 从未被捕获。
- 捕获（写入端只记事实）：适配器契约新增 `last_meta()`，在**实现层**收敛 ADR-0036 的 `last_model()`（降为派生默认方法，契约不变，故 ADR-0036 不被取代）；`http_reasoning` 的 `capture_model` → `capture_meta`，一次加锁内同取 model + usage；逐字段「存在才写」，`null` 与缺失同义（部分 OpenAI 兼容网关会填 `null`，不得当成"清零"）。
- 落盘（Append-Only 扩展）：新增 `assistant/usage` 事件，**每次上游往返一条**。一个周期有 3 处调用点（重试循环流式/缓冲 N 次 + 工具证据 finalize）。若挂在 `assistant/reply` 上，重试与 finalize 的成本会静默丢失（违反物理事实优先）。
- 派生（读取端纯函数）：Cellrix `derivePeriodUsage(events)` 按需聚合，纯函数零状态，可重放，零模型调用。**不做写入端累加器**（会丢明细，且把聚合混进写入端）。
- 三条口径：①**不相交计数** `输入 = prompt − cached`（上游 `prompt_tokens` 已含缓存命中，直接展示会把同一批 token 计两遍）②可选桶**全有或全无**（不是每次调用都报就整桶省略，不给残缺的和）③**缺失即省略**，永不折算估算。
- 不存储 `total_tokens`：它等于 `prompt + completion`，留着就是一个事实两个来源（改为派生 + 溢出校验）。
- 解耦：解析实现抽出独立模块 `src/adapters/usage.rs`（契约层 `mod.rs` 不装实现），可脱离 HTTP 单测。
- 边界：usage 为 display-only，**不进判据**；原则 7 的 token 预算熔断走 `EnergyContext.token_budget`，是另一条数据路径（ADR-0038 D9 显式划界，防未来接线误用）。

### 验收
- 新增 12 条测试：`usage.rs` 6 条（不相交口径 / 缺失与 `null` 同义 / 两拼写回退 / 矛盾桶拒收 / 残缺记录拒收 / 派生溢出拒收）+ `http_reasoning.rs` 5 条（流式 usage 只出现在终 chunk 的顺序陷阱 / 无 usage 报 None / `null` 不清除已捕获值 / 缓冲路径 / 非 SSE 回退 / **跨调用不重放上一次（D12）**）。
- 零回归（HEAD 现算）：测试属性 254 → 266，净增 12，**一条基线测试都没丢**；`cargo test --no-fail-fast` = 257 passed / 0 failed / 9 ignored。
- **实测补丁（D12）**：读侧发现真漏洞——适配器跨调用复用，上游本次未报 usage 时会把**上一次**的数字留在字段里 → 周期总和静默翻倍（造假事实）。先写测试证伪（修复前失败：`left: Some(..10, 2..) / right: None`），再以 `begin_round_trip()` 在每次往返开始时丢弃上一次计量。`model` 刻意不清（描述路由而非本次调用）。
- live 端到端：Tuck 网关 → anaphase `--stdio` → 真实上游（`X-Route-Tier: free`）。真实产出 `assistant/usage` = `{prompt_tokens:664, cached_tokens:256, completion_tokens:171, reasoning_tokens:148, model:"agnes-2.5-flash"}`；不相交输入 408，total 835。
- Cellrix 数据层真实回放：用上述 live 事件文件在 node 下回放 `prove_track.data.js`，27 项断言全绿（含「计量事件不扰动既有 dur」逐项相同）。

---


## [2026-10-09] 会话收敛落地 + 步骤 D 的否证 + 三条指标陷阱

**变异类型**：功能落地 + 假设否证 + 度量口径加固

- **落地（ADR-0049，照抄 `lodestone-spec:ADR-0002` D5/D6）**：period 加收敛状态
  （`draft`/`converged`，`.state` 侧车 + 龄期派生，历史不回写）；注入从
  `read_summary(…,400)`（只给上一轮）换成**链骨架**；下钻 `!lodes`/`!lode`/`!body`/`!sediment`
  走既有 `!` 分诊 ⇒ **不新增任何「面」**；**无删除路径**（隐性化≠删除）。
- **实测（21 轮链，第1轮埋 `ZEPHYR-7421`）**：基线 288→288（**真空**成立）+ 事实不可取回；
  落地后骨架自第 13 轮**锁定 12 行**、prompt 989→1054 后转平，`!body` 取回全文含该事实，血缘 21。
- **自我更正（被实测抓出）**：`skeleton_max_lines` 默认 24 → **12**。24 > 链长 21 ⇒ 骨架
  **从不触发省略** ⇒ prompt 287→1504（+62/轮，**比基线更重**），判据①在它被检验的尺度上失败。
  **一个从不生效的上界不是上界。**
- **步骤 D 被否证（未实现，不是"做完了"）**：5 轮链 + 第 6 轮语义不相似追问，两组对照 ——
  **C 开**：选中=旺财 ✅ / 不选=小明 ❌；**C 关（隔离 D）**：选中=毛毛 ❌ / 不选=Tom ❌。
  ⇒ 可观测判据已由 **C** 满足；**D 的独立增量为 0**（关闭 C 后"选中"什么也没改变）。
  **拒绝记成"两条都答对=更好"** —— 那是人类事先点名的陷阱形状。
- **十五条指标陷阱（钉住，不许再用污染的口径下结论）**：
  1. `cargo test` 默认 **fail-fast** ⇒ 不报总数；必须 `--no-fail-fast`。
  2. 跨仓测试数须带 feature 咒语：**Tuck 不带 `--features gateway` 差 40**。
  3. **flaky 套件下，单次运行的失败集合不构成对比** —— 本轮实测同一 commit 5 次为
     2/2/2/2/4 条红；结论必须给**分布**，并给"身份是否新增"的并集比较。
  4. **无效对照比没有对照更危险** —— 一条对照若**根本没连上被测对象**，它会产出一个
     看起来干净的读数，并据此关掉一条真需求。本轮实例：步骤 D 的第一份对照
     （`stepD-control-2026-10-09.json`）两臂**都没有 Mind 运行** ⇒ D 的通路不存在，
     量到的不是"D 的增量为 0"，而是"根本没有 D 可量"。**已撤回**。
     ⇒ 规矩：**对照必须自证被测物在环**（那一轮靠 `/v1/health → mind ok=true` 自证），
     否则不得据它下任何"不需要做"的结论。
  5. **判定规则本身也可能是一个退化对照** —— 人类给的触发条件
     「gist 绿 ⇒ 若 `C 关 + S` 仍假，再做 D」中，`converge_enabled=false`
     **同时关掉骨架和 gist** ⇒ 该条件**必然为真**，与 D 是否必要无关。
     ⇒ 规矩：**先检查判定条件能否既真又假**，再拿它做决定。
  6. **变异方向错了不构成反证** —— 本轮 A 的第一版变异是「删掉 witness 检查」，
     而删掉检查只会让守卫**更严**，红线当然不红。**正确方向是削弱守卫**
     （退回"连词齐备即通过"）。⇒ 规矩：**变异必须朝"让缺陷复活"的方向做**；
     朝收紧方向做的变异，红了也说明不了任何事。
  7. **测错对象：测的是函数/骨架，不是投影/下钻** —— 本轮实例：面板投影那条断言起初
     直接读 `read_rejection_log(...)`（**函数**），而面板真正拿到的是 `list_periods` 的
     **字段**。⇒ 改了实现、投影丢了字段，那条测试照样绿。
     ⇒ 规矩：**断言必须落在被测者真正被消费的那一层** —— 面板要读投影，就断言投影；
     面板要下钻，就断言下钻端点；断言函数只是断言"我自己的写法自洽"。
  8. **Ω 判别力**：一个判据必须能区分两种世界；**两种世界都让它绿 ⇒ 判别力 0**。
     实例：**hash 相等证不了"只有一本账"** —— 双源但确定性的系统实测全绿。
     ⇒ 写判据时先问：**它能红吗？它在哪种世界里红？**
  9. **边界型 / 债务型**：排除项分两类 —— 会归零的（**要退休计划**）／
     **永远进不来的（永久排除）**。给"外部进程输出"编退休计划是自欺；
     **债表才是干净的** ⇒ **逼出假计划是债表最常见的死法**。
 10. **检查会静默吞行**：检查机制本身可能丢东西而**仍报绿**。
     实例：一条正则的括号注释让 G3 门禁**从图里消失**，验证器仍报"✓ 闭环成立"（**第五次同类**）。
     ⇒ 检查器的**覆盖面**本身就是被测对象。
 11. **合成变异只能证明仪器会响，证明不了现场干净** —— 注入 `Math.random()` ⇒ 红，
     证明的是**断言会响**；它**不能**回答"现场有没有非纯源"。
     ⇒ 规矩：判据必须在**不注入任何东西**的状态下**独立成立**（本轮目标 1 就是这条）。
 12. **管道会吞掉退出码** —— `cmd | tail` 的 `$?` 是 **`tail` 的**，不是 `cmd` 的。
     实例：`code_language_test.js` 我经 `| tail` 看到 `exit=0`，**真实 exit 是 1** ——
     差一步就把一条真红判成"不是红"。
     ⇒ 规矩：**需要退出码就不要过管道**（用 `PIPESTATUS` 或先落文件）。
 13. **前置不满足 ≠ 功能失败** —— 实测四次，跑器分不清"东西坏了"和"我没摆对"。
     实例：`refs_round_trip_test` 的 `mt(legacy) <= mt(stream)` 硬编码**工作区默认 store**；
     anaphase 指向别处时 `stream` 不存在 ⇒ `mtime = -1` ⇒ `2026-10-01 <= -1` 报成**功能红**，
     而事实是**前置未满足**。
     ⇒ 规矩：**修分类器，不要逐个修红。前置缺失一律 HELD 具名，不得 FAIL。**
     （为什么它是闸门的前置：CI 在新环境跑 ⇒ 一批假红 ⇒ 永久红灯 ⇒ 人无视 ⇒ 闸门白接。）
 14. **同一成员被登记两次 ⇒ 一条 PASS + 一条 NEEDS-INPUT，账上自相矛盾。**
     实测：`SELF_CONTAINED` 里 `fork_entry` / `session_addressable` / `newest_first` / `chain_e2e`
     **各出现两次**（我一次重复插入） ⇒ 同一文件跑两遍 ⇒ `newest_first_contract_test`
     同时报 **PASS 与 UNREGISTERED/BLOCKING**，看起来像"判定器说谎"，实为**身份重复**。
     ⇒ 后果不止难读：**`proven` 被虚高**（74 → 去重后 **72**）。
     ⇒ 规矩：**成员身份必须唯一；计数前先去重。**（跑器自己的注释已写过，此处升格为通用纪律。）
 15. **「会红」必须由结构保证，不能只写在名字里。** 已见三种形态：
     ① **阈值够不着**（上界从不触发 —— `skeleton_max_lines=24` 对 21 轮链）
     ② **变异方向错了**（删除 ≠ 削弱 —— 我第一次的变异只会更严）
     ③ **`|| true`（恒真）** —— 实测：`capability_declaration_test.js:37` 自称 `MUTATION`，
     却**结构上不可能变红**，是装饰；它所指的性质已由 `:16` 的 `every(declared)` 承担。
     ⇒ 判据：**把被测的东西弄坏一次，看它红不红。**
     附加（本轮两处同类）：**匹配文本 ≠ 匹配行为** —— 该文件的 `sayProse` 匹配文件里任意
     出现的 prose，于是**把它自己**（头部引用了那句话）算成违规者 ⇒ `[12/13]` 而**无真实违规**。
- **变异反证**：骨架两条（省略行静默 / 保留最旧）；判据②一条（读数指令分支失效 ⇒
  `!body` 退回"当工具名"⇒ reply 空 ⇒ 二红）。恢复皆绿，`!body` 5/5 命中。
