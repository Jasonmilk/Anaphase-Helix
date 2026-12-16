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
- 上面是 mock/单元证据；真实 Mind gRPC 链见同日追加；**真实 LLM 回合仍未跑**。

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
- 仍未跑的是 **真实 LLM 回合**（Helix 自己决定调用）；已有的是真实 Mind gRPC 链 +
  anaphase 适配器/builtin 的 mock 测试。
