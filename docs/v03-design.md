# V0.3 设计：命题驱动与外部反馈调节

V0.3 在 V0.2 的语义图谱上增加一层**可验证命题**，不重写 Seed，也不扩大图谱规模。目标不是让报告更像“系统思考”，而是让程序实际控制下一轮探索对象、证据状态和资源。

## 1. 复用与最小改动

复用 V0.2 已有：

- `agent-b/src/semantic.rs` 的节点/边/证据/失效/焦点/注入；
- `Graph` 工具、`Agent::build_context` 注入、`persist_tool_result` 自动观察；
- `harness/run_experiment.py` 的 A/B 运行、Token/墙钟/哈希/收尾；
- 冻结的 `target-a` 被审查源码。

新增 `agent-c/` 是 `agent-b/` 的副本，只改：

- `src/semantic.rs`：命题字段、propose/verify/perturb/pause/resume、反馈与预算；
- `src/tools/graph.rs`：新 action 与 schema；
- `src/context.rs`：C 组命题协议；
- 配置 `semantic_graph=true`。

A 用原始 Seed 二进制；B 用 V0.2 二进制；C 用 V0.3 二进制。三者审查同一份源码快照
`target-a/b/c`（字节一致）。

## 2. 数据结构

`GraphNode` 在 V0.2 字段上增加：

- `conditions: Vec<String>`：改变的条件/扰动（对象、环境、模块边界等，名称由模型决定）；
- `verification_plan: String`：打算怎样验证（源码行、测试命令、日志探针）；
- `explored_count`、`duplicate_count`：被调度/重复次数；
- `risk`：unknown 时缺什么证据、影响、下一步；
- `last_feedback`：最近一次程序反馈。

状态扩展为 `hypothesis | supported | refuted | unknown | paused | invalidated`。
`paused` 是预算/风险暂缓，不是删除；可 `resume`。

## 3. 命题动作

- `propose(text, conditions, verification_plan, source, depends_on)`：
  - 生成 kind=`proposition`、status=`hypothesis` 的节点；
  - 相同 text+conditions 视为重复：不新建节点，`duplicate_count += 1`，优先级 `-8`，返回“没有新信息”；
  - 没有 verification_plan 的节点仍登记，但不会被优先调度。
- `perturb(id, condition)`：从已有命题派生一个改变条件的子命题，父节点进入 `depends_on`。
- `verify(id, verdict, evidence_kind, source, summary, risk)`：
  - `supported/refuted` 必须 `evidence_kind ∈ {source, log, test}` 且 `source` 通过程序检查（文件/行存在，或 `tool:<call id>` 在本会话的已观测工具集合中）；`reasoning` 只能产生 `unknown`；
  - `unknown` 必须写 `risk`；不因为诚实未知扣分，优先级 +4；
  - `supported` 优先级 -10；`refuted` -20，并沿 `depends_on` BFS 使其依赖者 `invalidated`。
- `pause/resume`：预算/风险暂缓；paused 不进入焦点。
- 预算：最多 80 个节点、160 次图操作；超限返回明确错误，不再扩张结构。

## 4. 调度与反馈

`select_focus` 只选 `hypothesis|unknown` 的节点或关系，优先级：

- proposition +20；有 conditions +12；有 verification_plan +8；
- `duplicate_count * -15`，`explored_count * -4`，被选次数 * -12；
- 前提失效的节点不进入；已成立/已推翻不再占用探索焦点；
- 没有开放命题时，注入“输出最终 JSON 或用 propose 提出改变条件的新命题”，不强行继续。

每轮注入仍由 `build_injection` 生成，包含焦点、条件、验证计划、证据、风险、失效项
和本轮要求；焦点 id、调度原因、模型是否回应写入 `proposition-graph.jsonl`。
`note_response` 增加 `explored_count`，用于抑制重复空转。

## 5. 证据与最终答案

- 证据分 `source|log|test|reasoning`；`source_valid` 由程序检查，模型自报置信度不算证据。
- 文件存在/路径有效/工具调用成功不等于命题成立；只表示来源可用。
- 最终 JSON 的 finding 必须引用状态为 `supported/refuted` 的 `graph_id`；
  未验证的命题只能进 `unknowns`。收尾请求会明确这一点。
- 程序不强制模型把未知变成已知；允许最终 `findings=[]` + `unknowns`。

## 6. 三组对照与评测

| | A | B | C |
|---|---|---|---|
| Agent | 原始 Seed | V0.2 图谱 | V0.3 命题 |
| 被审查源码 | target-a | target-b | target-c |
| 模型/基础提示/工具 | 同 | 同 | 同 |
| 额外变量 | 无 | 图谱焦点 | 命题+验证+反馈 |

- D1–D15 已公开，只作为回归/机制检查，不再作为盲测依据。
- V0.3 用本地未提交的 `evaluator/v03_probes.json`（V1–V5）做分诊，但仓库已公开，
  V1–V3 在先导文档中出现过，因此本次只是**非盲机制先导**，不是正式盲测。
- 正式盲测需要一个未公开的新源码快照和一套未公开的独立命题；当前未运行。

## 7. 机制测试（不调用模型）

`agent-c` 的 Rust 单元测试覆盖：

- 重复命题不新建节点、降低优先级；
- reasoning 不能把命题升级为 supported；unknown 必须有 risk；
- 有效源码来源可以 support；refuted 使依赖者 invalidated；
- pause 后不进入焦点，resume 恢复；
- 图操作预算超限返回错误；
- 重复 observation/file 不会错误惩罚文件节点。

运行：`cargo +stable-x86_64-pc-windows-msvc test --lib`，21 项通过。
