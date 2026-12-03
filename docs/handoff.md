# 交接状态

更新时间：2026-12-03

## 当前目标

V0.2：验证外部语义关联图谱能否改善已训练模型对真实工程系统 Seed 的整体认知、
关联发现、异常推演与自我修正。当前只完成机制实现与小规模真实先导，不进入
大预算正式 A/B。

## 已完成

- 复制 Seed 为 A/B 实验副本：`agent-a`（原始）、`agent-b`（新增语义模块）。
- 冻结两份字节一致的被审查快照 `target-a`/`target-b`；移除 `docs/handoff.md`
  的已知缺陷清单；各自一个干净 Git 提交。
- B 新增：
  - `src/semantic.rs`：节点/边/证据/状态、显式依赖失效、焦点选择、注入、JSONL；
  - `src/tools/graph.rs`：add_node/add_edge/evidence/refute/invalidate/query/list；
  - `Agent::build_context` 注入焦点块；`persist_tool_result` 自动记录客观观察；
    `persist_assistant` 记录焦点是否被回应；
  - `core.semantic_graph` 开关，默认 false；B 配置开启。
- A 使用原始 Seed 二进制，未改原有协议/工具/事件/存储。
- Harness：`harness/run_experiment.py`，记录事件流、Token、调用、墙钟、源码哈希；
  主运行未产出 JSON 时对两组做相同的收尾请求；B 收尾禁用图谱注入/工具。
- 隐藏评测：`evaluator/known_defects.json`（D1–D15）与关键词+路径分诊；
  人工核对为准。
- 文档：`docs/design.md`、`docs/source-review.md`、`docs/results.md`。
- 测试：Seed B `cargo test` 全部通过（12+2+11+7 等）；新增 3 个语义图谱单测。

## 先导结果（详见 docs/results.md）

- pilot4（主结果）：A 命中 D1，B 命中 D5；两组新发现均 0；Token 142k/136k，
  墙钟 90s/316s。B 图谱 11 节点/4 边/1 证据，焦点回应 3/6。
- B 的 finding 追溯到图谱 `N11` 与边 `E4`，说明图谱实际参与；
  但没有证明 B 比 A 发现更多，且 B 明显更慢。
- 结论：机制运转，但收益未证明；暂不进行大预算正式 A/B。先导总 Token 约 1.2M
  （含前两组管线修复），不再继续扩大，除非先改进机制。

## 待办（按优先级）

1. 提高语义节点产出率：每 2–3 个工具结果至少一个带 source 的 claim/behavior，
   减少只有 observation/file 节点的空转。
2. 焦点从文件/观察更快转成具体机制，减少重复注入；评估“每个 finding 必须有
   graph_id”对报告完整性的影响。
3. 降低墙钟：批量 Graph 调用、减少自动观察节点、控制收尾轮次。
4. 至少 2 次重复先导；若 B 在不高于 1.5× 墙钟或 1.2× Token 下多出至少 1 个
   独立可验证根因，再进入正式 A/B。
5. 正式 A/B 前复核隐藏评分的关键词匹配，避免把相邻但不同根因误配。

## 环境与入口

- 项目：`C:\Apps\Cursor-Isolated\Projects\seed-lab`
- 被审查 Seed：`C:\Apps\Cursor-Isolated\Projects\seed2`（未修改）
- Rust：`C:\Apps\Cursor-Isolated\Home\.cargo\bin`，MSVC target
- 模型：`gpt-6.2-sol`，经 `https://api.yunsuisui.top/v1`；Key 只在环境变量
  `PLAB_API_KEY`，不写入仓库。
- 运行：`python harness\run_experiment.py --run-id <id> --groups both ...`
- 结果：`runs/<id>/`（不入库）；目标快照由 `scripts/prepare_targets.ps1` 生成。

## Git

- 首次提交见根仓库；`research/`、`runs/`、`target-a/b`、`agent-a` 不纳入。
- `agent-b` 已移除独立 `.git`，由根仓库统一管理。
