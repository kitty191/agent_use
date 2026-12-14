# Agent Use 提交前检查与版本管理清单（Item 45）

> 提交前核对下列文件，确保只包含本次开发和验证所需的内容。

## 1. DSH 核心与测试文件

- `crates/agent-core/src/dsh.rs` — DSH 原始会话 `.zst` 解析、跨会话候选合并、冲突判定、事件驱动 `DshMonitor`、帧边界增量解码、扫描进度与暂停/恢复
- `crates/agent-core/tests/dsh.rs` — 案例 A–E 回归测试、帧边界增量与回退测试、性能基线实测用例
- `crates/agent-core/tests/agent_review.rs` — Codex 第二轮复审 5 项原始回归测试（保持零删改）及 6 项扩展边界回归测试
- `crates/agent-core/tests/review3.rs` — Codex 第三轮复审 5 项原始回归测试（保持零删改）及 5 项扩展边界回归测试
- `crates/agent-core/tests/review4.rs` — Codex 第四轮复审附录 A 原始回归测试（保持零删改）及 5 项账号作用域排除标记与预算持久化去重回归测试
- `crates/agent-core/tests/review5.rs` — Codex 第五轮复审 4 项旧库升级原始回归测试（保持零删改）及 5 项 v10→v11、中断/暂停/权限恢复与保守诊断扩展测试
- `crates/agent-core/tests/review6.rs` — Codex 第六轮复审 1 项旧库诊断原始回归测试（保持零删改）及 3 项 v9/v10/已升 v11、不可读恢复、正常已知账号防误报与跨平台隔离扩展测试
- `crates/agent-core/tests/reimport.rs` — 验证重新导入前的平台、排除标记和数据库实例校验。
- `crates/agent-core/src/deepseek.rs` — DeepSeek 归属、手动导入元数据持久化与 DSH 冲突对账
- `crates/agent-core/src/store.rs` — schema v11 迁移、自动迁移前备份、`dsh_candidates`、`dsh_repair_sessions`、`usage_conflicts`、`usage_data_version` 与幂等歧义核验调度

## 2. 显示格式与统计口径

- `src/format.ts` — 统一 M/B 缩写与精确整数格式化、悬停提示与点击复制函数
- `scripts/test_format.mjs` — 案例 E 与临界值 (`999,995,000 -> 1B`) 格式化自动化测试
- `src/main.tsx` / `src/HistoryView.tsx` / `src/ReconcileModal.tsx` — 统一接入共用格式化函数、「核对用量」弹窗与日期边界明示

## 3. 版本号与构建号分离约定

- **应用语义化版本 (`version`)**：在 `package.json`、`src-tauri/Cargo.toml` 与 `src-tauri/tauri.conf.json` 中保持一致（当前开发阶段保留基线 `0.2.1`，待 Codex 复审定版后再按阶段发布目标统一递增，绝不提前虚标 `1.0.0`）。
- **构建号 (`build_number` / `CFBundleVersion`)**：由 CI (`GITHUB_RUN_NUMBER`) 或本地时间戳注入，独立于语义化版本号用于区分同一版本下的多次构建产物。

## 4. 严禁纳入提交的无关文件检查

- 排除无关的个人文档和本地临时工作文件。
- `target/`、`dist/`、`node_modules/`、临时测试数据库与截图 — 不纳入仓库提交。
