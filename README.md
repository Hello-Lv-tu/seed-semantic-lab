# Seed 命题探索实验 V0.3

本目录是 V0.2/V0.3 的独立实验环境：以冻结的 Seed 源码为被审查对象，比较
**A 原始 Seed**、**B V0.2 语义图谱** 与 **C V0.3 命题驱动 + 外部反馈**
在同一模型、同一提示词、同一资源上限下的探索过程与发现。

V0.2 没有进入大预算正式 A/B；结论是图谱参与了下一次请求和最终发现，但没有
证明比 A 找到更多，且 B 墙钟明显更高。详见 `docs/results.md`。

> **公开仓库提示**：本仓库公开了先导评测材料
> `evaluator/known_defects.json`（D1–D15）。如果要用同一批 Seed 缺陷做新的
> 盲测，必须换一套未公开的评测材料，否则被测模型可能从本仓库获得答案。

## V0.3（当前）

在 V0.2 上增加命题层：`conditions`、`verification_plan`、`verify`、
`pause/resume`、重复/失效/预算反馈。三组：

- A：原始 Seed（自由思考）
- B：V0.2 语义图谱
- C：V0.3 命题驱动 + 外部反馈

先导结果在 `docs/v03-results.md`：机制代码和单元测试通过，但 C 在真实运行中
只提出 1 个泛化命题、完成 0 次验证，最终只有 2 个 unknown；A 在同一预算内
给出 5 条有源码行的发现（其中 2 条是公开 D 项、1 条 V1）。因此这是负结果，
没有进入正式 A/B，也没有继续调提示词制造 C 的优势。

V0.3 的本地未提交分诊材料是 `evaluator/v03_probes.json`；它是非盲的，
仅用于机制先导。正式盲测需要新的未公开源码快照与独立命题。

## 目录

```
agent-a/            原始 Seed 副本（未修改；A 二进制也可直接用 seed2 的构建）
agent-b/            V0.2：语义图谱 + Graph 工具
agent-c/            V0.3：命题、验证、反馈、暂停/恢复
target-a/           冻结的被审查源码快照（A 组使用；不入库，脚本生成）
target-b/           与 target-a 字节一致的快照（B 组使用）
target-c/           与 target-a 字节一致的快照（C 组使用）
homes/a|b|c/        Seed 配置模板（同一模型；B/C 开启 semantic_graph）
harness/            A/B/C 运行器与重评分（Python，仅标准库）
evaluator/          公开 D1–D15 回归清单；本地 V0.3 分诊材料不入库
docs/               设计、源码审查、V0.2/V0.3 先导结果
research/           外部实现浅克隆（不入库）
```

## 关键隔离

- 三个 target 的源码哈希一致；运行前后再次哈希，`mutated=false`。
- D1–D15 只在 `evaluator/known_defects.json`；V0.3 的 `evaluator/v03_probes.json`
  不提交，且本次只是非盲机制先导。
- B/C 的源码不在被审查目录内；它们审查的是各自的 target，不是自己。
- A 使用原始 Seed 二进制；B 只新增语义图谱，C 只新增命题/验证/反馈层，
  没有改模型协议、事件日志、SQLite 或原有工具语义。
- 收尾请求对两组相同；B 在收尾时禁用图谱注入/工具，避免语义协议干扰“只输出 JSON”。

## 复现

1. 生成冻结快照（不修改 `seed2`）：

```powershell
.\scripts\prepare_targets.ps1
```

2. 构建 B：

```powershell
$env:PATH="$env:USERPROFILE\.cargo\bin;$env:PATH"
cd agent-b
cargo +stable-x86_64-pc-windows-msvc build --release
```

A 直接使用 `..\seed2\target\msvc\release\seed.exe`（或 `agent-a` 的 release 构建）。

3. 设置中转 Key（只放在环境变量，不写入仓库）：

```powershell
$env:PLAB_API_KEY = "<key>"
```

4. 小规模运行：

```powershell
python harness\run_experiment.py --run-id pilot --groups A,B,C `
  --token-budget 80000 --wall-seconds 500 `
  --finalize-budget 15000 --finalize-wall 150 `
  --rubric evaluator\v03_probes.json
```

结果写入 `runs/<run-id>/`，包括事件流、最终报告、B 的 `graph.jsonl` 和对比表。

## Seed 配置

`homes/a/config.toml` 与 `homes/b/config.toml` 使用同一模型
`gpt-6.2-sol`、同一 base_url、同一温度/窗口/输出上限；只有

```toml
[core]
semantic_graph = true
```

在 B 中开启。A 的配置没有这个字段（原始 Seed 会忽略未知字段，但这里保持干净）。

## 当前结论的边界

- 单次先导、单模型、单仓库；不构成统计结论。
- 自动关键词评分只是分诊，人工核对为准。
- B 的图谱是内存态，恢复会话不会重建；JSONL 日志保留审计。
- B 的主要成本是额外模型轮次/墙钟，不是图谱文本本身。
- 大预算正式 A/B 的进入条件见 `docs/results.md` 与 `docs/design.md`。
