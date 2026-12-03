# 外部实现审查（V0.2）

审查对象是实际源码，不是 README 摘要。四个仓库已浅克隆到 `research/`，记录 commit 与许可证。本文只记录可复用的机制与取舍；V0.2 没有复制任何外部代码。

## Microsoft GraphRAG

- 仓库：`microsoft/graphrag`，commit `ad2c4f33cbb2c4b981bab7c0be23613c339b7d13`，许可证 MIT。
- 实际查看：
  - `packages/graphrag/graphrag/data_model/entity.py`、`relationship.py`：`Entity` 有 `title/type/description/rank/text_unit_ids`；`Relationship` 有 `source/target/weight/description/text_unit_ids/rank`。
  - `packages/graphrag/graphrag/index/operations/extract_graph/extract_graph.py`：按 `(title,type)` 合并实体，按 `(source,target)` 合并关系，保留 `text_unit_ids`；`filter_orphan_relationships` 去掉悬空边。
  - `packages/graphrag/graphrag/query/context_builder/entity_extraction.py`：`map_query_to_entities` 用向量相似度取实体，支持 include/exclude；`find_nearest_neighbors_by_entity_rank` 取一跳邻居并按 rank 排序。
  - `packages/graphrag/graphrag/query/context_builder/local_context.py`：实体表、关系表、来源文本表都按 token 预算截断；关系优先“网络内”，再“网络外”，并偏向共享邻居。
  - `packages/graphrag/graphrag/query/structured_search/local_search/search.py`：先构建 context，再把 context 填进 system prompt，最后发用户 query。
- 可复用：节点/边/证据（text unit）映射；一跳邻居扩展；按 token 预算渲染；把“关系”和“来源文本”分表。
- 不直接复用：LLM 抽取流水线、embedding/向量库、社区报告（对 V0.2 过重，且会引入 Python 服务）。
- 适配：本实验没有 embedding；用模型显式写入的节点/边 + 词法重叠/度数选焦点，证据指向 `path:line` 或工具调用 id。

## Aider Repo Map

- 仓库：`Aider-AI/aider`，commit `5dc9490bb35f9729ef2c95d00a19ccd30c26339c`，许可证 Apache-2.0。
- 实际查看：`aider/repomap.py`。
  - `get_tags_raw` 用 tree-sitter 抓 `def`/`ref` 标签。
  - `get_ranked_tags` 建 `networkx.MultiDiGraph`：定义文件→引用文件；边的权重按标识符特异性、引用次数平方根、聊天文件 50 倍、mention 10 倍调整；用 personalized PageRank 排序。
  - `get_ranked_tags_map_uncached` 对排名标签做二分，逼近 `max_map_tokens`；`render_tree` 生成带符号的树。
- 可复用：以当前关注文件/标识符为 personalization 的图排序；在 token 预算下二分选择上下文。
- 不直接复用：tree-sitter 依赖和 Python 实现。V0.2 不引入 Rust 语法解析器；先让模型显式记录符号/文件关系，程序只做检索和渲染。若后续需要客观符号图，可单独加轻量 Rust 解析。

## Truth Maintenance System（Doyle 1979, AIM-521）

- 来源：MIT DSpace 条目 `5377b306-4ecc-4687-b1f5-78cbb4a0543a`，PDF `AIM-521.pdf`（45 页）。
- 实际检查：PDF 是扫描件，文本层只有 44 个字符；`pypdf` 提取不到正文。已核对摘要与论文的 TMS 语义：节点带 justification，IN/OUT 状态，依赖定向回溯（dependency-directed backtracking），非单调信念修正。
- 可复用：结论必须记录依据；前提被推翻时沿依赖追踪并撤回依赖结论；不把已撤回结论继续当事实。
- 不直接复用：完整 TMS 求解器/回溯算法。V0.2 只实现显式 `depends_on` + `refute` 后的 BFS 失效传播；没有自动生成 justification，也没有多假设环境。

## OpenCode DCP

- 仓库：`Tarquinen/opencode-dynamic-context-pruning`，commit `4ceee97d8ad7dc1b776f13128a9e9a5fdd8d0d0a`，许可证 **AGPL-3.0**。
- 实际查看：
  - `lib/strategies/deduplication.ts`：按 `tool + 规范化参数` 分组，保留最后一次，旧的标为可剪枝。
  - `lib/strategies/purge-errors.ts`：错误工具调用超过若干轮后，只删输入，保留错误信息。
  - `lib/messages/prune.ts`：把被剪枝的工具输出替换为明确标记，保留 question/edit/write 等受保护内容；压缩摘要以 synthetic user message 注入。
  - `lib/compress/pipeline.ts`：先 `deduplicate`/`purgeErrors`，再构建搜索上下文，最后保存状态。
- 可复用（仅思想，不复制代码，因为 AGPL 与 Seed 的 MIT 不兼容）：重复工具调用识别；用明确标记表示“已被替代”；受保护内容不剪。
- V0.2 取舍：B 组只记录重复调用和图谱证据，不自动改写 Seed 的历史上下文；避免改变 Seed 原有的 prompt cache/事件回放语义。

## Stateright

- 仓库：`stateright/stateright`，commit `ab8c8be9341505e0f71edbe5dd88ed275bd976a4`，许可证 MIT。
- 实际查看：`src/lib.rs` 的 `Model`/`State`/`Action`/`next_state`/`Property`/`Checker`；`examples/single-copy-register.rs` 的 actor model + linearizability checker。
- 结论：V0.2 不集成。Seed 的待审问题多是异步时序/取消/状态机问题，理论上适合显式状态模型，但当前没有可形式化的状态抽取；先做源码级语义探索。若后续要为 Stop/Steer 建立最小状态机，再单独评估引入 Stateright，不把它作为首版依赖。

## 许可证与复用结论

| 来源 | 许可证 | V0.2 处理 |
|---|---|---|
| GraphRAG | MIT | 只借鉴数据结构/检索思路，无代码复制 |
| Aider | Apache-2.0 | 只借鉴排序/预算思路，无代码复制 |
| TMS 论文 | 学术论文 | 独立实现简化依赖失效 |
| OpenCode DCP | AGPL-3.0 | 只借鉴思想，无代码复制 |
| Stateright | MIT | 暂不集成 |
| Seed | MIT | 实验副本；V0.2 新增代码独立实现 |

没有为了引用而引入大型框架；B 组只新增一个内存图和一个工具。
