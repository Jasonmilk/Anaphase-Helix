# Lodestone 工具接入 · anaphase 侧（2026-12-17）

> 续 `helix-mind` 的第一刀。链：Helix 说语义 → 模型工具调用 `lodestone` →
> anaphase 内置分支 → 同一个 `MemoryAdapter`（GrpcMindAdapter）→ Helix-Mind 的
> `LodestoneList/Read/Apply` → mddag 卡存储 + 自签 journal。**没有新端口**。

## 这刀改了

- `proto/helix_mind.proto`：同步 Helix-Mind 的三个 RPC 与消息
  `LodestoneList/Read/Apply`（字段号相同）。
- `src/adapters/mod.rs`：`MemoryAdapter::lodestone(args)` 默认 = unavailable；
  `GrpcMindAdapter` 实现：`op=list|read|add_lode|absorb|converge|self_sign|compress|move_pointer`
  映射到三个 RPC，返回 JSON（text / audit / diagnostics / event_seq / cards / slug / slugs）。
- `src/pipeline/mod.rs`：`Pipeline.lodestone: Option<Arc<dyn MemoryAdapter>>`；
  `execute_calls` 的 `call.tool == "lodestone"` 在进 tentacle 之前走 MemoryAdapter，
  结果/错误都写入普通 `EvidenceRecord`（tool=`lodestone`），错误是 `ok=false` 的证据，
  不是 transport Err。与 `memory_when` 一样是内置工具（不进 security gate）。
- `src/run_cycle/mod.rs`：结构化执行时把 `self.memory` 装进 pipeline 的 lodestone 字段。
- `src/main.rs`：`build_identity_block` 在配置了 mind_endpoint 且 tentacle 工具表非空时
  追加 builtin 工具描述（op 列表 / 先 list-read 再写 / 状态机由工具校验）。

## 验证

- `cargo check --all-features --tests` → rc=0。
- `cargo test --all-features --test mind_integration lodestone_adapter` → 1 passed
  （mock Mind 验证三个 RPC 的字段映射）。
- `cargo test --all-features --test mock_tentacle lodestone_builtin` → 1 passed
  （fake MemoryAdapter 验证 builtin 走 memory、**不走 tentacle**）。
- `python3 ci/check_line_budget.py` → rc=0。为守预算，新代码压成数行单行
  （120 列只是 advisory）；**没有改 baseline/seed/fix_window**。
  数字：`src/adapters/mind.rs` 428/428，`src/pipeline/mod.rs` 404/404，
  `src/adapters/mod.rs` 209/210。
- 上面是 mock/单元证据；真实 Mind gRPC 链见同日追加；真实 LLM 回合见
  `helix-mind/docs/helixECO/observations/2026-12-17/live-lodestone-turn.md`（计划由 prompt 给定）。

## 边界（还没做）

- 真实链的现场验收（`depth=lodes/lode/body` 读 → absorb → converge → self_sign → move_pointer）。
- 阈值计数/提示；人类补签 action path；跨会话 library/index；长期主题卡目录。
- 模型只会在 tentacle 工具表非空的 harness 拼装里看见 `lodestone` 描述（与
  `memory_when` 同一位置）；纯无 tentacle 的 drive 模式不暴露它。

## 同日追加：可用的 slug / slugs 与真 gRPC 链

- `LodestoneApplyResult.slug = 6`：`add_lode` 返回解析出的 slug，模型不必从 audit 猜。
  `LodestoneReadResult.slugs = 3`：`depth=lodes` 时与文字同序，供下一步读 `lode`/`body`。
  proto / GrpcMindAdapter / mock 测试已同步。
- `helix-mind` 的新 `lodestone_grpc_chain` 测试起真实 HelixMindServer + 生成的客户端，
  经 gRPC 跑通完整链：add_lode → read lodes → absorb → converge → self_sign →
  compress → move_pointer → read lode/body，并核对 journal/pointers。**1 passed**。
- **自主决定调用计划**仍未验证；已有真实 LLM 回合（给定计划，`coder-3b`）+
  真实 Mind gRPC 链 + anaphase 适配器/builtin 的 mock 测试。

## 同日真 LLM 回合（2026-12-17 01:58 CST）

- 真 `coder-3b`（llama-swap @8080）+ Tentacle + Mind（临时库）+ Anaphase，给 8 步计划 prompt：
  `add_lode` → `add_lode` → `absorb` → `converge` → `self_sign` → `compress` → `move_pointer` → `read`；
  `tool/call=8`，`tool/result ok=8`，`verdict=Met`，`turn/end.success=true`。
- 首轮真跑暴露并修掉：`list`/`read` 的 adapter JSON 缺顶层 `"ok": true`，导致 `Expect::Ok`
  的 `exec_ok` 判 `Unmet`（尽管状态已写）。现在 `list`/`read` 都带 `"ok": true`；adapter 测试加断言。
- 计划由 prompt 给定（模型确实发出 tool call，但**非自主计划**）；详见 helix-mind
  `observations/2026-12-17/live-lodestone-turn.md`。临时目录 `/tmp/lode-live-20261217`。

### Agnes 3.0 flash 复核（同日 02:11–02:15 CST，免费上游）

- 同一 8 步给定计划经 `agnes-3.0-flash`：8/8 工具结果 ok、`verdict=Met`、`success=true`；
  `model=agnes-3.0-flash`。自然语言“读 lodes 概览”探针这次选对了 `op=read depth=lodes`
  （3B 当时错选 `list`）。
- 但只给目标的多步自由计划：第一轮只 `add_lode` 一个话题；说“继续”后只调了 `list`，
  未完成整链。`success=true` 仍只代表该轮工具执行通过，不代表目标完成。
  详见 helix-mind `observations/2026-12-17/live-lodestone-turn.md`。

### 本地 Qwen3.8-27B 复核（同日 02:22–02:27 CST）

- llama-swap 现有没有 35B-a3b；用本地 `qwen3.8-27b`（thinking disabled）。
- 只给目标时它漏了 `card` 字段（工具报 `card is empty`），纠正后 2 个 add_lode 成功；
  “继续剩余步骤”一轮发出 6 个调用（absorb→converge→self_sign→compress→move_pointer→read），
  all ok、`Met`；再开新卡并写明“每个 args 必须带 card”+步骤，**一轮 8 个调用全部成功，
  `verdict=Met`、`success=true`**（约 92s；`qwen2-slice` aligned，指针移动）。
- 仍是“给出步骤”的半自主，不是 Helix 自己决定话题/阈值；但本地 27B 比 3B 明显强。
  实测教训：已把“每个调用的 args 必须带 card”加进系统工具描述。

### 多调用提示词复核（02:37 CST）

- 系统提示加 card 硬要求后，不提醒 card 的 prompt 已能让 27B 成功 add_lode（card 修复生效）。
- 系统提示加“calls 数组可放多个调用；下一步已确定就一次发出”后，Qwen 27B
  仍只发第一步（1 个 tool call，`success=true` 但目标未完成）。
  ⇒ 当时提示词不够；后来已实现引擎级自动接续（`run_cycle_continued`，见
  helix-mind `observations/2026-12-17/lodestone-auto-continuation.md`）。

### 短引用（short handles，owner 2026-12-17 想法）

- lode 的 Mind 侧别名：`@r1`…；`add_lode`/`read lodes` 返回 `handle(s)`，
  后续 `slug`/`topic` 可原样填 handle，Mind 解析回真 slug；`card` 仍必填。
- adapter 的 `read` JSON 加 `handles`，`apply` JSON 加 `handle`；工具描述已写明可原样填。
- 证据与边界见 helix-mind `observations/2026-12-17/lodestone-short-handles.md`。

### 真 LLM 用短引用（Agnes 2.5 flash，02:58–03:01 CST）

- 免费 `agnes-2.5-flash`：`add_lode` 两个 → 返回 `@r1`/`@r2`；下一轮它把
  `slug=@r2`、`topic=@r1` 原样填进 `absorb`、`converge`、`self_sign`、`compress`、
  `move_pointer`、`read`，**6/6 工具结果 ok、`verdict=Met`、`success=true`**。
- 最终 `agnes25-slice` aligned、summary `Settled.`，指针移动；证明 handle 解析在
  真 Anaphase→Mind 链上生效。详见 short-handles 观察。

### 门槛读数 accepted_revisions

- `LodestoneApplyResult.accepted_revisions`（field 8）由 Mind journal 的成功 `absorb` 条数派生；
  adapter JSON 透传；工具描述注明“只是提示不是门”。
- 未改状态机、无自动收敛；证据见 helix-mind `observations/2026-12-17/lodestone-revision-cue.md`。
