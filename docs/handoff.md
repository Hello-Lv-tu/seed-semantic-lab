# 交接状态

更新时间：2026-12-03

## 当前目标

V0.3：在 V0.2 语义图谱上增加“命题驱动 + 验证 + 外部反馈调节”，验证同一模型在
同一预算下能否产生更多可靠新认知。当前已完成实现、机制测试和一次小规模真实
先导；先导为负结果，未进入正式 A/B。

## 已完成

- 保留 V0.2（`docs/results.md`）及 `agent-b`，新增 `agent-c`。
- C 新增：
  - 命题字段：`conditions`、`verification_plan`、`explored_count`、
    `duplicate_count`、`risk`、`last_feedback`；
  - Graph 动作：`propose`、`verify`、`perturb`、`pause`、`resume`；
  - 证据规则：supported/refuted 必须有可验证的 source/log/test；reasoning 只能
    unknown；unknown 必须有 risk；
  - 反馈：重复命题 -8，supported -10，refuted -20 并沿 depends_on 传播失效，
    unknown +4；暂停/恢复；图节点 80、操作 160 的硬预算；
  - 焦点调度只选 hypothesis/unknown，条件与验证计划加权，重复/已探索降权；
  - 无开放命题时注入“输出 JSON 或提出新条件命题”。
- 三组隔离：A 原始 Seed；B V0.2；C V0.3；三份 target 字节一致，运行前后
  `mutated=false`。
- Harness 支持 A/B/C、统一主探索 + 收尾预算、Token/调用/墙钟/图谱日志。
- 机制测试：`agent-c` 完整测试通过（21 lib + 2 + 11 + 7）；新增重复/verify/
  refute/pause/budget/重复观察等用例。
- 文档：`docs/v03-design.md`、`docs/v03-results.md`。

## 先导结果（详见 docs/v03-results.md）

| 组 | V-probe | 人工新发现 | Token | 调用 | 墙钟 |
|---|---|---|---|---|---|
| A | 1（V1） | 2 新 + 2 公开 D（D1、D2） | 112,996 | 11 | 68s |
| B | 0 | 0 | 75,202 | 11 | 312s |
| C | 0 | 0 | 131,313 | 7 | 63s |

C 图谱 21 节点/10 边，7 次注入，焦点回应 2/5；**propose 1 次、verify 0 次**，
最终 `findings=[]`、`unknowns=2`。模型理解“未验证不能作为 finding”的规则，
但没有执行任何 `Graph verify`，继续读源码。结论：机制代码可运行，但真实模型
没有闭合“命题→验证→反馈”循环；不能声称 C 优于 A/B。

## 待办（按优先级）

1. 命题闭合规则：带 `verification_plan` 的命题在结束前必须有一条 `verify`
   记录（supported/refuted/unknown+risk）；否则程序将其归入 unknown，而不是
   让模型只读不验。
2. 允许收尾阶段执行**一次受限** `Graph verify`（不探索、不新增节点），把已读
   源码证据落到命题状态。
3. 第一个 proposition 必须是具体条件扰动，不能是原始命题的复述；当前 C 的第一
   个命题过于泛化，焦点重复 4–5 轮。
4. 重复先导后再决定正式盲测；正式盲测需要新的未公开源码快照和独立命题。
5. 不要继续通过调提示词制造 C 的优势；负结果保留。

## 环境与入口

- 项目：`C:\Apps\Cursor-Isolated\Projects\seed-lab`（公开仓库
  `https://github.com/Hello-Lv-tu/seed-semantic-lab`）
- 被审查 Seed：`C:\Apps\Cursor-Isolated\Projects\seed2`（未修改）
- Rust：`C:\Apps\Cursor-Isolated\Home\.cargo\bin`，MSVC target
- 模型：`gpt-6.2-sol`，经 `https://api.yunsuisui.top/v1`；Key 只在环境变量
  `PLAB_API_KEY`，不写入仓库。
- 运行：
  `python harness\run_experiment.py --run-id <id> --groups A,B,C --token-budget 80000 --wall-seconds 500 --finalize-budget 15000 --finalize-wall 150 --rubric evaluator\v03_probes.json`
- 结果：`runs/<id>/`（不入库）；目标快照由 `scripts/prepare_targets.ps1` 生成，
  需要额外复制 `target-c`。

## Git

- 仓库公开；`research/`、`runs/`、`target-*`、`agent-a/`、`evaluator/v03_probes.json`
  不纳入。
- 最新提交见 `git log`；V0.3 代码/文档提交后推送 `origin/master`。
