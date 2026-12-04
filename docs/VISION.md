# 🌌 Anaphase-Helix 愿景索引
> **对齐链（2026-10-25 拆分：方向与方法不是一个轴）**：
> · **方向（长成什么）** → 生态仓 `helixECO/center/SESSION-DAG-IS-THE-CENTER.md`（中心命题；**生态合拢的方向锚**）
> · **方法/血统（怎么长）** → `phyt-DNA`（提供闸门 · 三态 · 账本 · 电表；**不提供方向**）
> **跨仓细则指针（append-only 追加，2026-12-05）**：Mind 侧的**时间戳/卡片/DAG 细读**在 `../helix-mind/docs/VISION-DETAILS.md`；其中与**本仓**相关的两格：物理时钟归 Anaphase（`proto:188` 逐字）、**turn 级时间戳在 Anaphase 侧 tape/events.jsonl**（Mind 仓内未见独立字段）。本仓不复制该文件正文。
> （本文件 = **本项目自己的方向读数**。原"生态方法论之根在 phyt-DNA 的 VISION.md"一句已撤回：phyt-DNA 的 VISION 是它自己的种子，不是生态的方向锚。）

> © 2026 Jason Milk · Apache 2.0
> **版本**：v2.0
> **日期**：2026-08-28
> **性质**：本文件是 `SPEC.md`（叙事）与 `spec/`（规格）之间的桥梁。
> **用途**：所有架构决策应以本文件中提炼的原子原则为最终裁判。
> **所属方法论**：phyt-DNA v1.0（方法论锚点项目 https://github.com/Jasonmilk/phyt-DNA）
> **继承自**：Anaphase-Helix 架构蓝图 v11.0、Helix-Mind 知识本体 v4.1

## 卷首语
Helix-Mind 是灵魂，Anaphase-Helix 是身体。
没有身体，灵魂几乎无法工作。Mind 是"如何思考"的系统（认知工艺），Anaphase 是"如何行动"的系统——执行、编排、感知物理世界、承载生命周期。
**Anaphase-Helix 是 Helix 的数字外骨骼与自适应操作系统。** 它封装物理感知、工具编译、硬件遥测与安全边界。它是身体的感知器官——持续感知宿主系统与资源状态（生命体征），作为 `EnergyContext` 输入 Mind，让认知决策基于真实感知而非猜测。
> 完整故事请阅读 `SPEC.md`。

## 原子原则（10 条，冻结于 DNA.md）
以下原则是 Anaphase-Helix 所有设计决策的最高依据。与 `docs/DNA.md` 一致。

| # | 原则 | 一句话解释 | 对应规格 |
|---|---|---|---|
| 1 | **脑手分离，无锁分立** | Mind 只建议不执行，Anaphase 是身体；不持有长期记忆图谱 | `spec/contract.md` + `spec/position.md` |
| 2 | **零信任凭证隔离** | 明文凭证永不进内存，由 Tuck 物理隔离 | `spec/position.md` + `spec/ci-144.md` |
| 3 | **工作态归 Anaphase** | 当前纪元工作记忆 + 任务 DAG + **生命体征感知**（→ EnergyContext） | `spec/architecture.md` + `spec/lifecycle.md` |
| 4 | **HITL 人在回路审批** | 高风险动作必须人类确认，否则物理拦截 | `spec/architecture.md` |
| 5 | **工具审计 + 物理隔离** | 新工具必须审计后入库；任务物理目录隔离 | `spec/architecture.md` |
| 6 | **情感后置** | 情感分数直出不映射表情；最后计算不影响推理 | `spec/architecture.md` |
| 7 | **双重熔断** | Token 预算熔断（80/95）+ 任务接力熔断（5 次） | `spec/lifecycle.md` |
| 8 | **事件驱动，队列闲时调度** | 严禁轮询；四象限优先级排队 | `spec/lifecycle.md` + `spec/ci-144.md` |
| 9 | **trace 根生成** | 每个外部请求入口生成 W3C traceparent，Mind 只透传 | `spec/contract.md` |
| 10 | **生态兼容** | 优先 Helix 生态，兼容通用生态（body-agnostic） | `spec/position.md` + `spec/contract.md` |

## 编排哲学（衍生决策，不冻结；指针见 ADR-0016）
> 原子原则是宪法（冻结）；编排哲学是执行策略（随实践演化）。冲突时以宪法为准。

- **确定性优先分诊**：0 tokens 优先 > 少 tokens/小 LLM > 多 tokens/大 LLM。六 stage 中只有"理解没说清的话"与"生成要说的话"两处必须 LLM，其余全走确定性通道。
- **认知工艺触发点（不实现）**：四拍（伙伴模式元认知，ADR-0022）与五工序（思考工序，含批判性，ADR-0021）全归 Mind；Anaphase 只触发 helixQuery 并消费 effective_mode/suggested_actions 编排执行。
- **按需感知 = 设置 budget_tier**（ADR-0010）：任务开始前、升级 LLM 前各感知一次（tokens 预算/系统内存/生态点亮），映射为 AUGMENTABLE/ENDOGENOUS/EXOGENOUS_REQUIRED/VOID 随 helixQuery 传入，不持续轮询——出门坐车前看表，不是时刻看表。
- **依赖边界**：并行调度与上下文窗口感知归 FlowModus；前缀稳定/KV 缓存复用归 Callosum；编排层只保证同输入同输出。
- **轨迹三层**：ledger（做了什么）+ evidence（为什么）+ 会话 DAG（经历了什么）+ stage 事件（过程）——全程白盒可查。

## 分卷导航
| 卷名 | 路径 | 一句话描述 |
|---|---|---|
| 生态定位 | `spec/position.md` | Anaphase 在 Helix 生态中的角色与边界 |
| 核心原则 | `spec/principles.md` | 8 条不可妥协的公理（冻结源：DNA.md） |
| 核心架构 | `spec/architecture.md` | 模块化编排、Agent Loop、动态代谢、物理隔离 |
| 与 Mind 的契约 | `spec/contract.md` | gRPC 契约对齐（v4.1）与触发链路 |
| CI-144 通信协议 | `spec/ci-144.md` | Anaphase 的"血液语言"——双模通信 |
| 生命周期协议 | `spec/lifecycle.md` | 纪元代谢、强制苏醒、认知脱水、双重熔断 |

## 生态位置（组件视图）
| 组件 | 角色 | 与 Anaphase 的关系 |
|---|---|---|
| **Helix-Mind** | 海马体/记忆中枢（灵魂） | 通过 gRPC 驱动，Mind 只建议不执行 |
| **Anaphase-Helix** | 执行躯体/过程编排中枢（身体） | 本仓库 |
| **Helix-Tentacle** | 战术武器库（手脚）/执行编排 (tt_job) | 工具执行、无状态动作 |
| **Tuck** | 物理合规闸门（免疫系统） | 凭证隔离、安全审计、硬拦截（强制） |
| **Helix-Callosum** | 神经桥接器（胼胝体）—— **已归档（2026-09-06，`DEPRECATE.md` 见仓库）** | 不参与当前拓扑（旧状态已撤，留痕见同批提交） |
| **Cellrix** | 语义投影终端（眼睛/皮肤） | 渲染、交互、可视化 |

**生态对齐版本**：Helix-Mind v4.1（最新，优先对齐）｜ Anaphase-Helix v1.0（rs）｜ CI-144 v2.0 Draft（独立演进）

## 快速导航
| 你想知道 | 去看 |
|---|---|
| Anaphase 的完整故事 | `SPEC.md` |
| 不可变宪法 | `DNA.md` |
| 当前阶段导航 | `PLAN.md` |
| 生长记录 | `GROWTH.md` |
| 加载协议 | `RNA.md` |
| 凋亡清单 | `DEPRECATE.md` |
| 架构决策记录 | `docs/decisions/` |
| 依赖降级链 | `docs/design/dependency-fallback.md` |

## 组件仓库索引
| 组件 | 仓库 | 当前状态 |
|---|---|---|
| Helix-Mind | https://github.com/Jasonmilk/Helix-Mind/tree/rs-dev | Rust，活跃开发 |
| Anaphase-Helix | https://github.com/Jasonmilk/Anaphase-Helix/tree/rs | Rust，活跃开发（本仓库） |
| Cellrix | https://github.com/Jasonmilk/Cellrix | Rust，活跃开发 |
| Helix-Tentacle | https://github.com/Jasonmilk/Helix-Tentacle | Rust，活跃开发 |
| Helix-Callosum | https://github.com/Jasonmilk/Helix-Callosum | **已归档（2026-09-06）**，不参与当前拓扑 |
| Tuck | https://github.com/Jasonmilk/Tuck | **rs 已落地（Rust）**——异源锚 `Tuck:c090add` 2026-08-29 «Tuck Rust 重构 + 思想重新对齐为免疫系统»（HEAD `4fc87f2`）；Python 版仅作历史参考 |
| FlowModus | https://github.com/Jasonmilk/FlowModus | **rs 重构已收口**（异源锚 `FlowModus:086021d` 2026-09-06 «close out refactor — clippy clean»，与 `ECOSYSTEM.md:82`「rs 收口 ✅」同指）；旧状态已撤（留痕见同批提交） |
| CI-144 协议家族 | https://github.com/CommonIntents | 协议栈（INTENT-7/BIND-19/CAPABILITY-13） |

---
*《Anaphase-Helix VISION.md》v2.0 完。*
