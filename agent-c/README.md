# Seed

轻量、本地优先的 Coding Agent。用 Rust 实现，核心逻辑与界面解耦，优先保证请求前缀稳定、异步执行和真实可用的工具循环。

当前版本聚焦前两个阶段：可运行核心（模型通信、Agent Loop、六个工具、CLI、SQLite 持久化），以及成本与执行效率（Prompt Cache 前缀稳定性、并行工具、Token 统计、中断与 Steering）。多 Agent 与全双工在核心层可用，GUI 尚未开始。

## 构建

要求 Rust stable。Windows 推荐 MSVC 目标；当前开发环境使用 `x86_64-pc-windows-gnu` 加 MinGW GCC 14，SQLite 通过 `bundled` 编译。

```powershell
cargo build --release
cargo test
```

## 快速开始

```powershell
# 第一次运行会生成 ~/.seed/config.toml
cargo run -- models
cargo run -- chat
cargo run -- run "用 Read 看一下 Cargo.toml，然后告诉我项目名称"
```

配置默认位置：`$env:SEED_HOME`，未设置时为 `~/.seed`。数据库为 `~/.seed/seed.db`，附件为 `~/.seed/attachments/`。

## CLI 交互命令

- `/help` 查看命令
- `/new [标题]` 新建会话
- `/sessions`、`/resume <id>` 会话列表与恢复
- `/agents`、`/switch <id>` 多 Agent 切换
- `/duplex` 创建并切换到全双工助手（观察当前主 Agent）；`/main` 切回
- `/steer <文本>` 立即引导；运行中直接输入默认排队；`/stop` 停止
- `/image <路径>`、`/file <路径>` 添加附件；`/paste` 多行粘贴
- `/inspect` 查看当前有效上下文与 Token 统计
- `/model [名称]` 查看或切换默认模型（仅影响新会话）

## 设计文档

- `docs/plan.md`：技术取舍与验证方式
- `docs/handoff.md`：当前实际状态、测试结果与已知限制
- `docs/gui-validation.md`：GUI 技术路线验证计划

## 说明

本项目是探索性项目，不实现应用级沙箱、命令白名单或逐次审批。工具继承当前用户的系统权限。
