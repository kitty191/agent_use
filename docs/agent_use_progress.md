# Agent Use 50 项优化开发进度文档（第七轮复审修复）

## 基线信息

- **仓库**　`kitty191/agent_use`
- **分支 / 基线提交**：`main` @ `1d82e3e`（`fix: keep only the Agent Use icon in the macOS menu bar`）
- **应用标注版本**：`v0.2.1`
- **保留与保护项**：保留未提交的 DSH 采集与界面改动；保持菜单栏单图标与独立 DSH 采集；个人未跟踪文件 无关的本地文件 原样未触碰；未执行 `git commit`、`git push` 或覆盖 `/Applications/Agent Use.app`。
- **分级验证口径声明**：
  - **Tier ① 单元/集成测试（合成数据与隔离临时 SQLite 库）**：`cargo test --workspace --locked --offline --no-fail-fast`（**127 passed / 0 failed / 2 ignored**，含第二轮 11 项、第三轮 10 项、第四轮 6 项、第五轮 9 项、第六轮 4 项、重新导入 2 项、Tauri 命令层 2 项，零编译警告）、`python3 scripts/test_phase0_snapshot.py`（1/1）、`node --experimental-strip-types --test scripts/test_alerts.mjs scripts/test_format.mjs`（11/11）、`git diff --check`（0）、`npm run build`（0）。
  - **Tier ② 模拟前端渲染（编译产物 + Headless Chrome CDP + 模拟 IPC）**：`scripts/test_ui_mock_cdp.mjs` 全部断言通过（历史证据不足诊断提示与「显式重新导入」统一按钮、二次确认弹窗深色 660×800 与浅色 540×640 零溢出、取消 0 调用、失败报错并恢复按钮、3 连点防重仅执行 1 次、成功后刷新诊断与统计且隔离其他平台；以及 199 / 200 / 1,050 条无关日志重启 0 次重复预算通知、恢复/删除防竞态、`显已用` 与 `隐私模式` 全部断言）。
  - **Tier ③ 隔离安装包验证（本机 macOS arm64）**：`npm run tauri build`（`Agent Use.app` 15.38 MiB，`codesign` adhoc 通过）、`scripts/build_macos_dmg.sh`（`Agent Use_0.2.1_arm64.dmg` SHA-256 `132466471488376a356a985fe25c0f39944375a71a8c1993331733f34a05e446`，`hdiutil verify` CRC32 `$E3B8F061` 通过）、第六轮曾在完全隔离临时目录启动正式包验证：全新库初始化 `schema=v11`（19 张表）与单实例锁；模拟旧版 v9 升级自动备份 `pre_migration_v9_to_v11_*.sqlite` 并恢复 `usage_b=10 / usage_a=0`；模拟第六轮 v10 扫描后旧库升级自动备份 `pre_migration_v10_to_v11_*.sqlite`、持久化 `bare=v9_ambiguous_empty_scope / user=user_deleted / usage_rows=0 / pending_repairs=0`、原始日志字节与 `mtime` 未变且重启后稳定一致。
  - **Tier ④ 真实设备 / 真实账号 / 异构 OS 对照**：本轮遵循安全约束不接触真实用户数据库、外部真实日志、真实账号与登录态，故真实账号端到端、macOS 系统通知中心真机投递、500 MB+ 真盘长时采样、Apple 公证、Windows/Linux 实机安装均标为**未测**，且据此将对应任务如实校准为「部分完成」。

## 第七轮复审 · 重新导入确认数量

- 清理区和诊断区均通过 `preview_reimport_deleted` 独立查询当前平台的排除标记。核对期间禁止确认，读取失败可重试，确认为零时保留扫描进度。取消或切换平台后忽略迟到的结果。
- `allow_reimport_deleted` 在同一写事务中核对数据库实例、平台和标记内容。恢复备份或替换同数量的标记后，旧凭据失效。无需升级数据库架构。
- 2026-12-14 用临时 SQLite 库和模拟接口复测。全局诊断延迟、失败、正常三种情况下，独立查询均正确返回 DeepSeek 的 2 条标记。另测独立查询加载中、失败、空响应、返回错误平台、过期结果和确实为零时均无解除调用。确认后只执行一次。测试覆盖两个入口、失败重试和取消。
- 本轮验证了 macOS 构建、临时签名与 DMG 校验。界面使用编译产物和模拟接口，未以真实账号或用户数据库执行重新导入。

## 第六轮复审 1 项旧库诊断 P2 问题返修状态

| 序号 | 第六轮复审问题 | 状态 | 回归验证证据 |
|---|---|---|---|
| 1 (P2) | v10 扫描清除无账号候选后升级 v11，诊断仍误称 2 条均由用户手动删除，且按钮名与文案不统一、缺少二次确认 | 已修复 | `review6::v10_rescan_erased_unknown_candidate_must_explain_ambiguity` 修复前仅显示 `有 2 条您手动删除的记录处于排除状态；如需恢复可点击「允许重新导入」。`（FAIL）→ 修复后准确拆分并显示 `当前有 2 条历史用量排除标记，其中 1 条可确认由您手动删除；1 条因旧版本历史证据不足，暂时保留排除状态，以避免错误恢复数据。` 与「显式重新导入」指引（PASS）；在 `store.rs` 增加 `ensure_dsh_ambiguity_recheck` 覆盖已完成 v11 升级的旧库（无需升库版本），在 `dsh.rs` 扫描命中真实未知账号候选时持久化 `v9_ambiguous_empty_scope`（无未知账号的正常已知账号会话转 `migrated_v9_empty_unmatched` 防误报和重复扫描），统一全局按钮名为「显式重新导入」并在 `DataManageView.tsx` 补充含平台/标记数/影响范围/只读原日志说明与同步防重点击的二次确认弹窗；补齐后端 3 项扩展测试与前端 CDP 深/浅/窄窗与防重/失败/取消全链路测试 |

## 第五轮复审 2 项旧库升级 P1 问题返修状态

| 序号 | 第五轮复审问题 | 状态 | 回归验证证据 |
|---|---|---|---|
| 1 (P1) | 旧库中有效的无账号记录在升级后首次扫描消失 | 已修复 | `review5::unknown_already_in_usage_survives_upgrade` 修复前 `(None, None, None)` → 修复后 `(Some(10), Some(10), Some(10))` PASS，且 `actually_deleted_unknown_stays_deleted` 仍严格保持 `(None, None, None)`；v11 迁移综合校验同 `(session, deleted_at)` 的 `#acct:` 伴生标记与 `usage` 中仍存活的 DSH 未知账号正式记录（绝不单凭 `dsh_candidates` 恢复），仅清除有正向存证的 v9 冗余裸标记；证据不足的已重扫未知账号场景标为 `v9_ambiguous_empty_scope` 保守排除并在诊断明确提示恢复入口 |
| 2 (P1) | 旧版已漏计的已知账号 B 在升级后因复用旧游标无法自动恢复 | 已修复 | `review5::known_survives_upgrade_with_old_cursor` 修复前 `(None, Some(10), Some(10))` → 修复后 `(Some(10), Some(10), Some(10))` PASS；架构升至 `v11` 新增持久化 `dsh_repair_sessions` 队列，同时兼容 v9→v11、已升级 v10→v11 及旧备份恢复，仅对受影响 DSH 会话绕过旧游标一次并在零错误提交后原子清队，不触碰其他平台游标及无关会话，支持暂停/中断/日志暂不可读后自动续跑 |

## 第四轮复审 2 项问题返修状态

| 序号 | 第四轮复审问题 | 状态 | 回归验证证据 |
|---|---|---|---|
| 1 (P1) | DeepSeek 按日期删除后跨账号漏计 | 已修复 | `review4::delete_one_day_keeps_other_account_after_dsh_rescan` 修复前重扫后 `left: None, right: Some(10)` → 修复后 `Some(10)` PASS；架构升为 `v10`（升级前自动 `VACUUM INTO` 备份），为 `deleted_tombstones` 增加 `account_scope` 列并统一 `usage` / `dsh_candidates` / `dsh.rs` 的规范化账号键（`X#acct:<scope>` 与未知账号 `account_scope=''`）；未知账号标记不再通配已知账号，旧库无法安全消歧的纯裸标记保留 `account_scope=NULL` 保守防静默复活并在诊断提示显式恢复路径；补齐 5 项扩展回归（互换删除、已知/未知双向共存、不勾游标强制重扫与显式重导、v9 两种旧库迁移与原始日志零修改验证） |
| 2 (P2) | 应用重启后预算提醒重复发送（>200 条无关日志） | 已修复 | 编译前端 CDP 复现前 `199 -> 0`、`200 -> 1`（FAIL）→ 修复后 `199 -> 0`、`200 -> 0`、`1050 -> 0`（均验证实际执行 `evaluate_budgets`）PASS；后端 `evaluate_budgets_on` 直接按完整 `notification_log` 索引批量返回 `alert_already_delivered` 与 `alert_account_key`，并新增批量命令 `check_delivered_notifications`；前端彻底移除基于 `list_notification_log(200)` 分页列表的去重逻辑，数据库查询失败采用 fail-closed 避免重复轰炸；补齐真实临时 SQLite 1,050 条无关日志重启、拒绝重试、预警升级超限、跨周期及恢复数据库重判测试 |

## 第三轮复审 6 项问题返修状态

| 序号 | 第三轮复审问题 | 状态 | 回归验证证据 |
|---|---|---|---|
| 1 (阻止发布) | 恢复接受 `settings.data` 损坏的数据库 | 已修复 | `review3::invalid_settings_must_not_replace_healthy_store` 修复前 `accepted=true rows_after=0 settings_ok=false` → 修复后 PASS；预览与恢复共用 `stage_and_validate_backup` + `verify_store_health`（实迁、`Settings`/`quota_snapshots`/`last_quota` 严格 JSON 反序列化、外键与全关键页查询），允许合法空库、拒绝损坏配置、切换前 `wal_checkpoint(TRUNCATE)` 并用 `db_swap_lock` 协调全读写 |
| 2 (阻止发布) | 恢复后仍可使用等合计旧库的删除确认 | 已修复 | `review3::preview_must_not_survive_restore_with_equal_totals` 修复前 `accepted_old_preview=true rows_after=0` → 修复后 PASS；引入不可复用 `db_instance_epoch`（每次成功恢复强制轮换）+ 匹配行内容摘要绑定 `preview_token`，恢复确认绑定 `backup_fingerprint` 防同路径掉包，前端修复恢复/预览 A→B 竞态并在恢复前后立即作废删除预览 |
| 3 (高优先) | 删除接口允许缺少预览凭据 | 已修复 | `review3::no_preview_must_not_delete` 修复前 `accepted=true rows_after=0` → 修复后 PASS；核心层与 Tauri 命令层双层拒绝缺失/空白/不匹配/过期凭据，失败零写入（不写墓碑、不改游标、不删行）；补命令层 2 项单测与 `review3_delete_rejects_blank_mismatched_leaves_state_clean_and_allows_repreview_after_restore` |
| 4 (高优先) | 异常未来记录让今日正常用量消失 | 已修复 | `review3::future_duplicate_should_not_erase_today` 修复前 `left: None, right: Some(100) (future_steps=1)` → 修复后 `Some(100)` PASS；统一全站先隔离 `at <= 0` 与 `at >= max_valid_at` 再建跨端去重集合，覆盖首页、日周月年历史、核对、分析、费用、导出与跨账号统计；补 `review3_future_duplicate_across_all_views_provider_toggle_and_clock_recovery` |
| 5 (高优先) | DSH 同路径同大小同修改时间原子替换漏更新 | 已修复 | `review3::same_size_same_mtime_replacement` 修复前 `left: Some(21), right: Some(22)` → 修复后 PASS；`dsh.rs` 将 `file_identity` (`dev:ino`) 前移至跳过判定之前，无身份或强制校验时走 SHA-256，空闲轮询仍免解压（`0.91 ms`）；同步排查并加固 `usage.rs` 签名加入 `file_id`；补 `review3_dsh_idle_skips_unchanged_and_forced_verify_catches_in_place_same_mtime` |
| 6 (前端复现) | 预算提醒绕过关闭选项并误报送达 | 已修复 | 移除 `EconomicsView.tsx` 误报循环，在 `DesktopSettings.tsx` + `main.tsx` 接入后台用量/版本驱动的单飞预算检测器，严格遵守 `alerts.enabled` 与免打扰时段，先真实投递再记录 `delivered`，失败记 `delivered=false` 且不占去重键；`record_notification_log` 升级为 `IMMEDIATE` 原子事务；Node + 编译前端 CDP 覆盖关闭、免打扰、权限拒绝、恢复去重与切页不重发 |

## 复审 8 项优先问题返修状态

| 序号 | 复审问题 | 状态 | 回归验证证据 |
|---|---|---|---|
| 1 (P0) | 恢复失败时已覆盖原库（42） | 已修复 | `agent_review::restore_failed` 修复前 `0` → 修复后 `1`；新增同目录暂存校验、实迁+业务查询检查、拒绝同文件、WAL 合并、自动回滚、后台采集协同与 `Store::open` 旧库自动迁移前备份，补 `review_restore_wal_backup_same_file_reject_and_auto_rollback_on_hook_failure`、`review_store_open_creates_pre_migration_backup_for_old_schema` |
| 2 (P0) | 删除预览与执行对象可能不同（41） | 已修复 | `DataManageView.tsx` 任意条件改动/失败/旧请求立即失效并锁定全部参数，后端同事务校验 `preview_token` 并覆盖 DeepSeek `dsh` 游标；补 `review_delete_preview_token_reverification_and_dsh_cursor_cleanup` + Tier ② CDP 断言 |
| 3 | DSH 文件中段改写再追加漏算（01、10） | 已修复 | `agent_review::middle_rewrite` 修复前 `74` → 修复后 `84`；游标升为 `v4` 存 `file_id` + 全前缀流式 SHA-256，保留帧边界增量与性能基线，补同名原子替换回归 |
| 4 | 首页/分析/费用/导出取值不一致（06、08、24、42） | 已修复 | `agent_review::compare_data` 修复前四组 `(100,100,99,99) / (100,100,0,0) / ...` → 修复后全部 `(100,100,100,100)`；统一先按范围过滤再跨端去重，导出界面支持按筛选导出 |
| 5 | Codex 等效成本重复计费与项目预算未过滤（18、24、25） | 已修复 | `agent_review::costs` 修复前 `10,600,000` ($10.60) → 修复后 `4,600,000` ($4.60)；共用含来源标识的 `effective_non_cached_input`，补项目级成本预算过滤与零价/缺分项回归 |
| 6 | 手动导入 DeepSeek 丢失模型（17、23、24） | 已修复 | `agent_review::import_model` 修复前 `None` → 修复后 `Some("deepseek-chat")`；持久化 `model`/`project`/`cache_write_tokens`/`reasoning_tokens` |
| 7 | 「显已用」文字与进度条相反（30） | 已修复 | `main.tsx` 统一主数值、填充宽、`aria-valuenow` 与相反口径副标题（`28%` + `width: 28%` + `aria-valuenow="28"` + `剩余 72%`），警戒色继续依据剩余比例；Tier ② CDP 实测 `0%`/`100%`/未知/停用 |
| 8 | 截图隐私模式仍展示账号标签（38） | 已修复 | 隐私模式直接替换账号标签、套餐、`title`、`aria-label`、桥接路径、目录/恢复输入与报错路径；Tier ② CDP 实测 DOM 及属性不含邮箱/路径 |

## 50 项总览状态表（逐项诚实校准）

状态图例：`已完成`（核心逻辑与自动化/模拟验证齐备，注清验证层级） / `部分完成`（存在未实测真机项、未拆完重构或受外部环境阻塞项） / `阻塞` / `未开始`

| 编号 | 阶段 | 任务 | 状态 | 修改文件 | 验证层级与诚实说明 |
|---|---|---|---|---|---|
| 01 | v0.2.2 | 修复 DSH 跨会话重复响应漏算 | 已完成 | `crates/agent-core/src/dsh.rs`, `store.rs`, `tests/dsh.rs`, `tests/agent_review.rs` | Tier ① 合成：案例 A `5/1 -> 17/2`、v8 回填 `116/3`、中段改写 `74 -> 84`；真盘 DSH 样本标为 ignored 未计入通过 |
| 02 | v0.2.2 | 明确同一响应多次更新的取值规则 | 已完成 | `crates/agent-core/src/dsh.rs`, `deepseek.rs`, `store.rs`, `tests/dsh.rs` | Tier ① 合成：案例 B `12 -> 34`（乱序）、终态小于中间态 `28`、无序/手动冲突入 `usage_conflicts` |
| 03 | v0.2.2 | 区分完整总量与已知分项 | 已完成 | `crates/agent-core/src/dsh.rs`, `tests/dsh.rs` | Tier ① 合成：案例 C 仅 output 归入不完整 (`None`)，`7+4+9+3=23`，显式 `0` 仍为 `0` |
| 04 | v0.2.2 | 核对 DeepSeek 归属 | 已完成 | `crates/agent-core/src/dsh.rs`, `tests/dsh.rs` | Tier ① 合成：案例 D `provider=deepseek+custom` 计入、`other` 排除、矛盾入冲突、账号隔离 |
| 05 | v0.2.2 | 统一首页、菜单栏和历史页的数字 (M/B) | 已完成 | `src/format.ts`, `src/main.tsx`, `src/HistoryView.tsx`, `scripts/test_format.mjs` | Tier ①+②：Node 单测覆盖案例 E 与 `999,995,000 -> 1B` 边界；CDP 验证渲染 |
| 06 | v0.2.2 | 统一统计范围入口 | 已完成 | `crates/agent-core/src/history.rs`, `economics.rs`, `analytics.rs`, `data_mgmt.rs`, `src/HistoryView.tsx` | Tier ① 合成：`compare_data` 跨总览/分析/费用/导出四处全部一致为 `100`；默认「已启用平台」 |
| 07 | v0.2.2 | 明确日期边界 | 已完成 | `crates/agent-core/src/history.rs`, `src/main.tsx` | Tier ①+②：`DashboardStats` 返回起止日期并隔离未来异常时间，监听跨日/时区变化 |
| 08 | v0.2.2 | 增加「核对用量」 | 已完成 | `crates/agent-core/src/history.rs`, `src-tauri/src/main.rs`, `src/ReconcileModal.tsx`, `src/main.tsx`, `src/HistoryView.tsx` | Tier ①+②：只读 `reconcile_usage` + 核对弹窗（精确合计、来源、跨端去重、冲突与脱敏明细） |
| 09 | v0.2.3 | 降低 DSH 空闲开销 | 已完成 | `crates/agent-core/src/dsh.rs`, `src-tauri/src/main.rs`, `tests/agent_review.rs` | Tier ① 合成：事件驱动 `DshMonitor` 核对 `usage_data_version` 与根目录变化；空闲缓存中位 `0.92 ms` |
| 10 | v0.2.3 | 优化长会话追加（帧边界增量） | 已完成 | `crates/agent-core/src/dsh.rs`, `updater.rs`, `tests/dsh.rs`, `tests/agent_review.rs` | Tier ① 合成：`v4` 游标使用 `file_id` + 全前缀流式 SHA-256，检出头/中/尾改写及同名替换；追加中位 `4.59 ms` |
| 11 | v0.2.3 | 按数据变化刷新历史页与总览 | 已完成 | `crates/agent-core/src/store.rs`, `analytics.rs`, `src/main.tsx`, `src/HistoryView.tsx` | Tier ①+代码核查：新增/导入/删除/补齐均递增 `usage_data_version`，总览与历史页随版本号刷新 |
| 12 | v0.2.3 | 缩短大库查询（索引与后台线程） | 部分完成 | `crates/agent-core/src/store.rs`, `src-tauri/src/main.rs` | 已增 `usage_at_prov` 索引并将重查询移至 `spawn_blocking`；**缺口**：总览仍直接查 `usage` 表且未完成 500 MB+ 大库实测对比 |
| 13 | v0.2.3 | 合并并发刷新 | 已完成 | `src/main.tsx` | 代码核查 + Tier ②：`pollUsageAll` 单飞合并与每平台单调序号防旧结果覆盖 |
| 14 | v0.2.3 | 同一数据目录单实例锁 | 部分完成 | `crates/agent-core/src/instance.rs`, `src-tauri/src/desktop.m`, `src-tauri/src/main.rs` | Tier ①+③：隔离正式包已验证同目录第二实例退出码 0，已接入按 PID 激活已有窗口；**缺口**：真实桌面焦点唤起与 dev/安装版双开未实测 |
| 15 | v0.2.3 | 首次扫描进度与恢复 | 部分完成 | `crates/agent-core/src/dsh.rs`, `src-tauri/src/main.rs`, `src/main.tsx`, `tests/dsh.rs` | Tier ①+代码核查：已实现无锁 `scan_progress`/`pause_scan`/`resume_scan` 与前端进度/暂停恢复控件，合成测试验证中断续扫；**缺口**：真盘大日志扫描中途桌面交互暂停未实测 |
| 16 | v0.2.3 | 建立性能基线 | 部分完成 | `crates/agent-core/tests/dsh.rs` | Tier ① 合成实测（20 会话×15 响应，全前缀 SHA-256 + 文件身份前移）：首扫 `46.33 ms`、空闲中位 `0.91 ms`、增量中位 `5.92 ms` / P95 `6.46 ms`；**缺口**：500 MB+ 真盘首扫与长时 WebView 内存/CPU 未测 |
| 17 | v0.3.0 | 按模型统计 | 已完成 | `crates/agent-core/src/analytics.rs`, `deepseek.rs`, `usage.rs`, `src/AnalyticsView.tsx` | Tier ①+② 合成：覆盖手动 DeepSeek 模型写入 (`deepseek-chat`) 与无模型归「未知模型」 |
| 18 | v0.3.0 | 拆分 Token 分项 | 已完成 | `crates/agent-core/src/analytics.rs`, `economics.rs`, `deepseek.rs`, `src/AnalyticsView.tsx` | Tier ①+② 合成：按来源区分含缓存/单列缓存及推理包含关系，不重复叠加 |
| 19 | v0.3.0 | 按项目统计与昵称 | 已完成 | `crates/agent-core/src/analytics.rs`, `store.rs`, `src/AnalyticsView.tsx`, `tests/agent_review.rs` | Tier ①+② 合成：同名不同路径自动加 `#<6位哈希>` 防合并，支持昵称，默认隐藏完整本机路径 |
| 20 | v0.3.0 | 活跃会话明细 | 已完成 | `crates/agent-core/src/analytics.rs`, `src/AnalyticsView.tsx` | Tier ①+② 合成：展示起止时间、模型、响应数、总量与单次峰值，不存对话正文 |
| 21 | v0.3.0 | 定位单次高消耗 | 已完成 | `crates/agent-core/src/analytics.rs`, `src/AnalyticsView.tsx` | Tier ①+② 合成：支持平台 + 模型 + 项目组合筛选与峰值列表 |
| 22 | v0.3.0 | 显示缓存效果 | 已完成 | `crates/agent-core/src/analytics.rs`, `src/AnalyticsView.tsx` | Tier ①+② 合成：按来源口径计算命中率与非缓存输入，缺字段留空并说明 |
| 23 | v0.3.0 | 补齐历史数据（备份与元数据回填） | 已完成 | `crates/agent-core/src/analytics.rs`, `src-tauri/src/main.rs`, `src/AnalyticsView.tsx` | Tier ① 合成：先 `VACUUM INTO` 备份再补录，核验总数差值严格 `0` 并递增 `usage_data_version` |
| 24 | v0.4.0 | 等效 API 成本（版本化价目表） | 已完成 | `crates/agent-core/src/economics.rs`, `store.rs`, `src/EconomicsView.tsx`, `tests/agent_review.rs` | Tier ① 合成：`costs` 精确得 `4,600,000` ($4.60)；支持跨日期选版、多币种分离、零价/缺分项留空 |
| 25 | v0.4.0 | 费用趋势与预算提醒 | 已完成 | `crates/agent-core/src/economics.rs`, `src/EconomicsView.tsx`, `tests/agent_review.rs` | Tier ①+② 合成：支持全平台/平台/项目三级预算与项目费用过滤，前端补齐项目预算入口与去重提醒 |
| 26 | v0.4.0 | DeepSeek 余额历史 | 已完成 | `crates/agent-core/src/economics.rs`, `store.rs`, `src/EconomicsView.tsx` | Tier ① 合成：按密钥与币种分离记录充值/赠金/总额/净变化；真实 API 在线余额未测 |
| 27 | v0.4.0 | 额度消耗曲线 | 已完成 | `crates/agent-core/src/economics.rs`, `store.rs`, `src/EconomicsView.tsx` | Tier ① 合成：仅在线观测点写入 `quota_observations`，重置/切号自动分段 |
| 28 | v0.4.0 | 预估额度能否撑到重置 | 已完成 | `crates/agent-core/src/economics.rs`, `src/EconomicsView.tsx` | Tier ① 合成：同段 ≥3 个下降在线样本才预测，不足/重置停测，不从 Token 反推百分比 |
| 29 | v0.4.0 | 统一额度来源与时间 | 已完成 | `src/alerts.ts`, `src/main.tsx`, `src/EconomicsView.tsx` | Tier ①+②：明示来源与时间，倒计时归零显「待确认」，失败保留原时间不误报恢复 |
| 30 | v0.4.0 | 自选重点额度与已用/剩余切换 | 已完成 | `src/alerts.ts`, `src/main.tsx`, `scripts/test_alerts.mjs`, `scripts/test_ui_mock_cdp.mjs` | Tier ①+②：修复 `显已用` 主文/填充/`aria-valuenow`/相反副标题并接入 `selectFocusWindow`（「最紧张」），CDP 覆盖 `0%`/`100%`/未知/停用 |
| 31 | v0.4.0 | 提醒精细化与通知记录 | 部分完成 | `crates/agent-core/src/economics.rs`, `src/alerts.ts`, `src/DesktopSettings.tsx`, `src/EconomicsView.tsx` | 已接入 USD 余额、重置前提醒、`delivered=false` 真实失败记录与预算提醒去重；**缺口**：分窗口阈值可视化编辑器未建，正式签名包真实 macOS 通知中心投递未测 |
| 32 | v0.5.0 | 历史页日期选择器与自定义区间 | 已完成 | `src/HistoryView.tsx` | Tier ①+②：保留日/周/月/年与翻页，新增日期选择、自定义区间与一键回到当前周期 |
| 33 | v0.5.0 | 点击图表逐级查看与返回恢复 | 已完成 | `src/HistoryView.tsx` | Tier ①+②：年→月→日逐级钻取，导航栈恢复原视图/筛选与滚动位置 |
| 34 | v0.5.0 | 同期对比 | 已完成 | `crates/agent-core/src/history.rs`, `src/HistoryView.tsx`, `tests/agent_review.rs` | Tier ① 合成：同事务计算差值与变化率，覆盖闰年/月末/跨年/0 基线，日内明确标「较昨日全天」等 |
| 35 | v0.5.0 | 优化总览和热力图 | 已完成 | `src/main.tsx`, `src/style.css` | Tier ②：热力图颜色图例（区分无记录与 0）与可展开统计摘要 |
| 36 | v0.5.0 | 菜单栏小窗快捷操作 | 已完成 | `src-tauri/src/desktop.m`, `desktop.rs`, `src/main.tsx` | 代码核查 + Tier ③ 打包：严格单图标，小窗快捷直达平台详情与今日/本月历史（桌面弹窗人工点检未测） |
| 37 | v0.5.0 | 减少设置歧义与离开确认 | 已完成 | `src/main.tsx`, `src/style.css` | Tier ②：区分需保存勾选与即时生效偏好，未保存离开弹出确认条 |
| 38 | v0.5.0 | 适配、键盘/快捷键与隐私模式 | 已完成 | `src/main.tsx`, `src/DataManageView.tsx`, `src/AnalyticsView.tsx`, `src/EconomicsView.tsx`, `src/HistoryView.tsx`, `src/style.css` | Tier ② CDP 实测：隐私模式真替换文本/提示/路径/账户标签，快捷键与 540px 窄窗适配通过 |
| 39 | v0.6.0 | 用量与账号隔离 | 已完成 | `crates/agent-core/src/data_mgmt.rs`, `src/DataManageView.tsx`, `tests/workflow.rs` | Tier ① 合成：按 `(provider, account_id)` 隔离统计，未知归属单列不自动迁移；真实多账号切换未测 |
| 40 | v0.6.0 | 自定义日志目录 | 已完成 | `crates/agent-core/src/data_mgmt.rs`, `dsh.rs`, `src-tauri/src/main.rs`, `src/DataManageView.tsx`, `tests/agent_review.rs` | Tier ① 合成：已合并 DeepSeek 自定义目录进 `dsh::roots`、修复 `.zstd` 预览与诊断一致、变动自动清缓存 |
| 41 | v0.6.0 | 分开管理暂停、凭据与历史删除 | 已完成 | `crates/agent-core/src/data_mgmt.rs`, `src-tauri/src/main.rs`, `src/DataManageView.tsx`, `tests/agent_review.rs` | Tier ①+②：预览参数锁定、变动即失效、后端事务重验 `preview_token`、覆盖 `dsh` 游标与墓碑防重导 |
| 42 | v0.6.0 | 导出精确整数 CSV/JSON 与备份恢复 | 已完成 | `crates/agent-core/src/data_mgmt.rs`, `store.rs`, `src-tauri/src/main.rs`, `src/DataManageView.tsx`, `src/HistoryView.tsx`, `tests/agent_review.rs` | Tier ①+②：暂存安全恢复（WAL/同文件拒/实迁校验/自动回滚/采集协同）+ 旧库迁移前自动备份 + 按筛选导出 |
| 43 | v0.6.0 | 数据源诊断与局部重扫 | 已完成 | `crates/agent-core/src/data_mgmt.rs`, `dsh.rs`, `store.rs`, `src-tauri/src/main.rs`, `src/DataManageView.tsx`, `tests/agent_review.rs`, `tests/review6.rs` | Tier ①+② 合成：`.zstd`/`.jsonl` 诊断与采集根目录一致，精准区分已确认删除/历史证据不足/旧版遗留排除标记，统一「显式重新导入」按钮并加二次确认弹窗，支持局部重扫与脱敏诊断 JSON |
| 44 | 持续 | 补长期回归测试 | 已完成 | `crates/agent-core/tests/agent_review.rs`, `review3.rs`, `review4.rs`, `review5.rs`, `review6.rs`, `dsh.rs`, `workflow.rs`, `scripts/test_format.mjs`, `test_alerts.mjs`, `test_ui_mock_cdp.mjs` | 纳入第二至六轮全部 Codex 原始回归测试（零删改）+ 24 项扩展测试 + 2 项命令层单测 + 全量 CDP 断言，Rust 125/0/2、Node 11/11、Python 1/1 全通过 |
| 45 | 持续 | 提交前检查与版本管理 | 已完成 | `docs/architecture_plan.md`, `docs/pre_commit_checklist.md`, `docs/agent_use_progress.md` | 核对版本/构建号规范与禁止提交列表，排除 无关的本地文件 |
| 46 | 持续 | 拆分主界面与抽象平台能力 | 部分完成 | `src/providers.ts`, `format.ts`, `AnalyticsView.tsx`, `EconomicsView.tsx`, `DataManageView.tsx`, `ReconcileModal.tsx` | 已抽离新模块与能力注册表；**缺口**：历史遗留 `src/main.tsx` 仍约 4,800 行，待后续分步细拆 |
| 47 | v0.7.0 | 扩展更多 AI 平台 | 部分完成 | `crates/agent-core/src/discovery.rs`, `usage.rs`, `history.rs`, `src/providers.ts` | 已补齐诚实能力矩阵及 Gemini CLI / OpenCode / Qwen Code / Kimi CLI 解析器并通过合成样例单测；**缺口**：上述 4 个平台均未用真实客户端日志验证 |
| 48 | v1.0.0 | macOS 正式分发 (.dmg) | 部分完成 | `scripts/build_macos_dmg.sh` | 本机 macOS arm64 已生成并校验 adhoc `Agent Use.app` 与 CRC32 通过的 `.dmg`；**缺口**：`tauri.conf.json` 仅配置 `app`，Apple Developer ID 签名/公证与 Intel x64 未测 |
| 49 | v1.0.0 | Windows 与 Linux 平台适配 | 部分完成 | `crates/agent-core/src/discovery.rs`, `deepseek.rs`, `src-tauri/src/desktop_cross.rs`, `src-tauri/src/main.rs` | 已补齐 Windows（含 WSL 路径单测）/ Linux 目录发现与适配骨架；**缺口**：非 macOS 凭据仍为本机受限文件而非系统凭据库，非 macOS 托盘/Windows 通知为空实现，未在 Windows/Linux 实机构建安装，**不可宣称三端可发行** |
| 50 | v1.0.0 | 自动构建 (GitHub Actions) 与更新机制 | 部分完成 | `.github/workflows/release.yml`, `crates/agent-core/src/updater.rs` | CI 构建工作流与 `updater.rs`（SHA-256 校验与升级前备份）单测通过；**缺口**：工作流仅上传构建产物不含自动发布步骤，更新模块未接入应用内 UI，且无云端实跑与签名密钥 |

## 汇总统计（合计 50 项）

- **已完成**：40 项（01–11, 13, 17–30, 32–45，均已注明实际验证层级，不以合成/模拟替代真机验收）
- **部分完成**：10 项（12, 14, 15, 16, 31, 46, 47, 48, 49, 50，逐项列出具体未完缺口）
- **阻塞**：0 项（外部证书、异构 OS 与云端密钥限制已全部明示于「部分完成」缺口说明）
- **未开始**：0 项

## 最终验证与交付状态

- **Tier ① 单元/集成测试**：
  - `git diff --check`：exit 0
  - `cargo test --workspace --locked --offline --no-fail-fast`：**127 passed, 0 failed, 2 ignored**（`agent-core` lib 12、`tests/agent_review.rs` 11、`tests/review3.rs` 10、`tests/review4.rs` 6、`tests/review5.rs` 9、`tests/review6.rs` 4、`tests/reimport.rs` 2、`tests/dsh.rs` 10 + 1 ignored、`tests/workflow.rs` 61 + 1 ignored、`src-tauri` 2；零编译警告）
  - `python3 scripts/test_phase0_snapshot.py`：1/1 通过
  - `node --experimental-strip-types --test scripts/test_alerts.mjs scripts/test_format.mjs`：11/11 通过
  - `npm run build`：exit 0
- **Tier ② 模拟前端渲染**：`node scripts/test_ui_mock_cdp.mjs`：exit 0（含深色 660×800 与浅色 540×640 显式重新导入二次确认弹窗截图与全交互断言）
- **Tier ③ 隔离安装包验证**：
  - `target/release/bundle/macos/Agent Use.app`（15.38 MiB，`codesign -dv` adhoc 通过，内含 `antigravity-statusline-bridge.sh`）
  - `target/release/bundle/dmg/Agent Use_0.2.1_arm64.dmg`（SHA-256 `132466471488376a356a985fe25c0f39944375a71a8c1993331733f34a05e446`，`hdiutil verify` CRC32 `$E3B8F061` 通过）
  - 第六轮隔离临时目录实测正式包：全新库 v11（19 表）初始化 + 单实例锁 + 重启一致；模拟旧版 v9 升级自动备份并恢复 `usage_b=10 / usage_a=0 / pending_repairs=0`；模拟第六轮 v10 扫描后升级自动备份 `pre_migration_v10_to_v11_*.sqlite`、持久化 `bare=v9_ambiguous_empty_scope / user=user_deleted / usage_rows=0 / pending_repairs=0`、原始日志字节与 `mtime` 未变、重启后稳定一致
- **保护约束确认**：未执行 `git commit` / `git push`；`/Applications/Agent Use.app` 仍为 `Dec 13 00:05:06 2026` 原版；无关未跟踪文件 无关的本地文件 与 `work/` 未触碰；未接触真实用户数据库或真实日志。
