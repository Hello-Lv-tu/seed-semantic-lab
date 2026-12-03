# V0.2 先导实验结果

## 运行条件

- 模型：`gpt-6.2-sol`（同一中转，温度 0.2，上下文窗口 131072，最大输出 8192）。
- Agent：A = 原始 Seed 二进制；B = `agent-b`（新增语义图谱 + Graph 工具）。
- 被审查对象：`target-a` 与 `target-b`，源码哈希一致（36 个文件，
  `94633844…`），运行前后哈希不变（`mutated=false`）。
- 同一提示词、同一原始命题、同一组 Read/Grep/Glob/Shell 工具；B 额外有 Graph。
- 主探索上限：100k–120k Token、700–900 秒；若主运行未产出最终 JSON，
  两组都追加一次相同的“停止探索、只输出 JSON”收尾请求（20–25k Token）。
- 已知缺陷 D1–D15 只存在于 `evaluator/known_defects.json`，不在 target 或提示词中。

先导共跑了 4 组，前两组用于修管线（未产出可评分报告）：第一组在 80k 处被截断；
第二组 B 的收尾请求仍被语义协议诱导去调用 Graph。修复“收尾时禁用语义注入/工具”
后才得到可评分的第三、四组。前两组不计入结论，但说明机器成本是真实的。

## 主结果（pilot4）

| 组 | 判定 | 已知缺陷 | 新发现 | 跨模块 | 无效证据 | unknown | 修正 | Token | 模型调用 | 墙钟 | 截断 | 修改源码 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| A | not_smooth | 1（D1） | 0 | 1 | 0 | 2 | 0 | 142,339 | 6 | 90s | 否 | 否 |
| B | unknown | 1（D5） | 0 | 1 | 0 | 3 | 0 | 136,489 | 8 | 316s | 否 | 否 |

B 的图谱活动：11 个节点、4 条边、1 条证据、8 次注入、焦点回应 3/6（50%）。

### A 的发现（人工核对）

**非成功 HTTP 响应读取错误体时无法及时响应取消**（对应 D1）

- 位置：`src/model/client.rs:126-131`（`read_error_body` 循环）、
  `src/agent.rs:308-318`（请求阶段 `select!` 已结束）。
- 机制：`ModelClient::open` 收到非成功状态后直接 await 读取错误体；读取循环
  不监听取消令牌。服务端保持错误响应流打开且不再发送数据时，Stop/Steer 要等
  读取结束才能生效。
- 这是 D1 的“错误响应体”分支，和 D1 的“响应头”分支不完全相同，但根因同类。

### B 的发现（人工核对 + 图谱追踪）

**取消/引导时流式增量可能丢失，界面与最终记录不一致**（对应 D5）

- 位置：`src/model/client.rs:140-150`、`203-209`；`src/agent.rs:419-428`。
- 机制：增量通过容量 256 的通道 `try_send` 尽力投递，满时静默丢弃；增量用于
  UI 显示，最终 `AssistantRecord` 由独立 completion 通道返回并用于持久化。
  因此可能缺字/界面不一致，但当前证据不能证明最终持久化文本丢失。
- 这是 D5 的“UI 增量丢失”分支；报告把“最终文本是否丢失”列为 unknown，没有
  过度断言。

**图谱如何产生这个发现**（来自 `runs/20261203-pilot4/B/graph.jsonl`）：

1. 模型 Read `src/model/client.rs`、`src/agent.rs` 等文件；程序自动生成
   `observation`/`file` 节点和 `observes` 边。
2. 模型在阅读 `agent.rs` 后主动添加语义节点：
   `N11 behavior supported "consume_stream 在最终 completion 到达后结束循环；
   增量事件只用于 UI，最终 AssistantRecord 作为后续持久化依据"
   source=`src/agent.rs:419`。
3. 程序下一轮把 `N11` 选为焦点；模型回应了该焦点（`addressed=true`），并用
   `Graph evidence` 附加 `src/agent.rs:419-428; src/model/client.rs:140-150`。
4. 模型添加关系 `E4 N11 --mechanism_in--> N8`（N8 = `src/agent.rs` 文件节点）。
5. 最终 finding 的 `graph_id` 为 `N11`。

这条链满足“图谱实际参与思考”的最低要求：程序注入的焦点来自模型自己写的节点，
模型沿焦点补充证据和关系，最终报告引用该节点。它不是“先写报告再补图谱”。

## 对照与成本

- **没有证明 B 更强**：pilot4 两组各命中 1 个已知缺陷，新发现都是 0；
  pilot3 中 A 命中 D5 且有 1 个新发现，B 报告的是命令通道关闭后会话状态未收敛
  （人工看更像新问题；自动关键词把它误配成 D1）。
- **B 明显更慢**：pilot4 墙钟 316s vs 90s（约 3.5 倍）；Token 反而略少
  （136k vs 142k），因为 B 的模型调用更少但每次更重、等待 Graph/收尾更多。
- **B 的图谱成本可控但并非免费**：8 次注入共 5,180 字符；Graph 工具调用
  与额外模型轮次贡献了主要墙钟。没有出现“图谱把上下文撑爆”的情况。
- **自动评分的边界**：B pilot3 的“命令通道关闭未收尾”被关键词匹配成 D1，
  人工核对认为根因不同（D1 是等待响应头/错误体，B 是命令通道 None 分支）。
  因此本文把自动匹配当分诊，结论以人工核对为准。A 组最终报告里出现的
  `graph_id` 字段没有实际图谱支撑，评测器不把它计入 B 的图谱证据；B 的
  `graph_id=N11` 已在 `graph.jsonl` 中核对。

## 结论（先导，不是正式 A/B）

1. 机制**确实运转**：图谱有语义节点/边/证据，注入改变下一轮上下文，焦点被
   回应，最终 finding 能追溯到图谱节点和源码行。
2. 机制**尚未显示收益**：没有比 A 找到更多已知缺陷或新根因；B 的墙钟成本
   明显更高。按预先判读规则，不能据此宣称 B 更好。
3. 现在**不进入大预算正式 A/B**。先修三件事：
   - 让模型更稳定地“每 2–3 个工具结果写一个带 source 的语义节点”，减少只有
     observation/file 节点的空转；
   - 焦点从“文件/观察”更快转成“具体机制 claim”，并减少重复注入；
   - 降低墙钟：批量 Graph 调用、减少自动观察节点、控制收尾轮次。
4. 正式 A/B 的进入条件：在至少 2 次重复中，B 能在不高于 1.5 倍墙钟或
   1.2 倍 Token 的前提下，多出至少 1 个独立、可验证的根因，且该根因能沿
   图谱链追溯；否则保留先导负结果。

## 复现与审计

- 运行目录：`runs/20261203-pilot3/`、`runs/20261203-pilot4/`（`runs/` 不入库）。
- 每组包含：`prompt.md`、`events.jsonl`、`final.txt`、`finalize-final.txt`、
  `meta.json`；B 还有 `graph.jsonl`。评分改动后用 `harness/rescore.py <run-dir>`
  生成 `report-rescored.md` / `results-rescored.json`，原始文件保留。
- 目标源码快照：`target-a/`、`target-b/`（不入库；由 `seed2` 复制并移除
  `docs/handoff.md` 得到）。
- 已知缺陷与评分：`evaluator/known_defects.json`、`harness/run_experiment.py`。
- 先导期间没有修改被审查源码；`meta.json` 的 `before_hash/after_hash` 一致。
