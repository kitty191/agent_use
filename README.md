# agent_use

本机 AI Agent Token 用量与配额监控桌面软件（Tauri 2 + Rust + React + TypeScript + SQLite），覆盖 **OpenAI Codex**、**Claude Code**、**Google Antigravity** 与 **DeepSeek**。

- 完整产品与验收规格书：[docs/architecture_plan.md](docs/architecture_plan.md)

## macOS 桌面版 v0.2.1

点击菜单栏的柱状图标，可查看各额度窗口的剩余值、重置倒计时、DeepSeek 余额，以及已启用平台去重后的今日和本月 Token。本月从本地当月 1 日算起。点关闭按钮后应用在后台继续采集，点击菜单栏的「打开主窗口」可恢复，按 `⌘Q` 或点击「退出」结束进程。

在「平台与设置」中展开以下选项，修改即时生效。

- **菜单栏与后台运行** 菜单栏只显示一个柱状图标。点击图标展开小窗，可在设置中选择小窗显示的平台并调整顺序。隐藏 Dock 图标和登录时启动默认关闭，登录项需要 macOS 13 或更高版本。
- **桌面通知与免打扰** 默认关闭。启用后可配置剩余 20% 和 10% 两档预警、耗尽、确认重置恢复、DeepSeek 人民币余额低于 10 元、连续 3 次查询失败提醒。主窗口和菜单栏按同一组预警阈值着色。免打扰可跨午夜，期间照常记录状态变化，结束后不补发已静音的通知。缓存快照和重置倒计时归零不会触发额度恢复提醒。

### 开发与打包

在安装了 Rust 稳定版、Node.js 22.12 或更高版本以及 Xcode Command Line Tools 的 Mac 上，从仓库根目录运行：

```sh
npm ci
npm run tauri dev
```

使用 `npm run tauri build` 生成本机架构的独立应用包，位置为 `target/release/bundle/macos/Agent Use.app`。查询 Codex 额度需要本机已登录的 Codex CLI。

### 从访达直接启动（无需开发终端）

1. 先退出此前通过 `npm run tauri dev` 启动的开发版实例，避免双进程同时采集。
2. 在仓库根目录运行 `npm run tauri build`，生成 `target/release/bundle/macos/Agent Use.app`（可原地双击，也可拖入 `/Applications`）。
3. 关闭开发终端后，在访达中直接双击 `Agent Use.app` 打开。应用内置常见 CLI 安装目录回退（Homebrew、nvm、Volta、Bun、`~/.local/bin` 等），日常使用无需在终端执行 `source`、`export` 或启动开发服务器。
4. 已有用户数据保存在 `~/Library/Application Support/dev.agentuse.desktop/monitor.sqlite`，直接打开会保留平台选择、历史用量与游标。如需在不影响已有数据的前提下测试首次启动，请每次用 `mktemp -d` 新建空目录并直接运行包内可执行文件（避免 `open` 激活已运行实例或复用旧临时目录）：

```sh
TMP_DIR="$(mktemp -d)"
AGENT_USE_DATA_DIR="$TMP_DIR" "target/release/bundle/macos/Agent Use.app/Contents/MacOS/agent-use"
```

启动后可确认 `$TMP_DIR/monitor.sqlite` 为新建数据库；测试结束后清理 `$TMP_DIR`。

首次启动会检查注册清单内的应用、CLI 和数据目录。确认选择后才启用平台。SQLite 保存扫描结果（含空结果）、已选项、本机用量游标和最近一次成功的额度或余额快照。再次启动直接恢复面板；安装或移除工具后点击「重新扫描」更新列表。右下角刷新按钮会更新本地用量、统计及当前平台的额度或余额，在总览中会查询所有已启用且支持查询的平台。

- **Codex**：启动、手动刷新及每五分钟通过本机 app-server 查询当前账号和额度（不发起模型请求），按返回窗口时长显示剩余百分比与重置倒计时。查询失败时区分 CLI 定位、登录状态与网络/限流环节，并保留上次成功快照及其原账号标签和查询时间。
- **Codex / Claude Code**：首次读取已启用来源的 JSONL，之后通过文件系统事件增量更新。面板也会检查最近使用的日志是否增长，每 30 秒校验已启用平台的日志目录，以补读遗漏的文件。面板显示本机今日 Token 与最近一次响应。缺少记录的字段显示为「—」。
- **Antigravity**：从本机对话日志 `~/.gemini/antigravity/brain/<conversation-id>/.system_generated/logs/transcript.jsonl` 增量统计今日已记录 Token 与最近一次模型步骤（不读取 `transcript_full.jsonl` 与 `chunks/`，桌面端无需安装 `agy` CLI）。仅安装桌面版时，官方模型限额请在 Antigravity **设置 → Models** 查看；安装并登录官方 Antigravity CLI（`agy`）后，应用会自动查询实时额度。若需使用 statusLine 快照，正式应用包已内置桥接脚本 `Agent Use.app/Contents/Resources/antigravity-statusline-bridge.sh`（源码位于 [scripts/antigravity-statusline-bridge.sh](scripts/antigravity-statusline-bridge.sh)），可在「平台与设置」中展开 Antigravity CLI statusLine 桥接配置并复制，或在 `~/.gemini/antigravity-cli/settings.json` 中手动配置（路径含空格需保留单引号）：

```json
{
  "statusLine": {
    "type": "command",
    "command": "'/Applications/Agent Use.app/Contents/Resources/antigravity-statusline-bridge.sh'",
    "stack_with_default": true
  }
}
```

若已有自定义状态栏脚本，只需将其路径作为参数传给桥接脚本（如 `"'/Applications/Agent Use.app/Contents/Resources/antigravity-statusline-bridge.sh' --target '/Users/<你的用户名>/Library/Application Support/dev.agentuse.desktop/antigravity_statusline.json' ~/.gemini/antigravity-cli/statusline.sh"`，应用内一键复制会自动带上当前生效的 `--target` 快照路径），即可完整保留原有状态栏输出、退出码与零临时文件残留，并将官方 JSON 原子写入应用实际读取的快照位置。

### 用量统计与 DeepSeek

- **DeepSeek 余额**：在「平台与设置」中点击「连接 DeepSeek API」，输入 API Key 并「保存密钥」，勾选 DeepSeek 后「保存选择」。macOS 优先读取系统钥匙串，其次读取应用进程的 `DEEPSEEK_API_KEY`。仅安装桌面端无法查询 API 余额。总览按币种显示剩余金额，详情列出充值余额与赠金余额，总额已包含两者。查询失败时请留意缓存标记与上次成功时间。
- **DeepSeek 本机用量** 启用 DeepSeek 后自动同步 DeepSeek Harness（DSH）会话。Agent Use 内置 Rust 解析器，参照 [dsh_usage](https://github.com/kitty191/dsh_usage) 的计算方法直接读取多帧 Zstandard 日志，无需安装插件、运行 DSH 或安装 Node.js。同一会话选版本号最高的日志，只统计可归属 DeepSeek 的助手消息。优先使用 `totalTokens`，缺失时合计输入、输出、缓存读取和写入，推理已包含在输出内。默认读取 `$DSH_HOME/sessions`、macOS 的 `~/Library/Application Support/dsh-desktop/harness/sessions` 和 `~/.dsh/sessions`。日志只读，数据库保存用量、时间与去重标识，不保存对话正文。统计覆盖本机各账号，按系统本地日历分组，切换余额密钥不改变历史。未写入日志的请求不会补算，源文件移除后已同步历史保留，不能用于账单核对。
- **DeepSeek 手动导入** 在设置中选择「DeepSeek 用量记录」，支持 JSON、JSONL 和 SSE。每条记录需有 DeepSeek 归属信息（模型、提供方或官方接口地址）、响应 ID（`id` 或 `response_id`）、时间（`created` 或 RFC3339 `timestamp`）及官方 `usage`。流式响应仅计最终用量。余额与 Token 独立统计。
- **旧版数据校正**  升级到 v0.2.1 后，含负数的 Codex 和 Claude Code 旧记录不再计入已核验总数。若旧版曾导入 DeepSeek 的流式中间结果或重复事件，请重新导入含最终用量和原始响应 ID 的源文件。应用会按响应 ID 核对最终用量，并移除与原始事件匹配的旧版重复记录。
- **总览**：只汇总已启用的平台。同一响应经 Codex 或 Claude Code 记录后又从 DeepSeek 导入，合计只计一次。统计读取失败时显示「—」，可点击「重试统计」。今日按本地日期计算，近 30 天包含今天和此前 29 天，跨日自动更新。
- **历史用量统计**：点击「历史明细」直接查询 SQLite，每页聚焦单个自然周期并随粒度翻页：按日查看单天、按周看该自然周（周一起算）与逐日明细、按月看该自然月与逐日明细、按年看该自然年与逐月明细；支持按平台筛选、单独标注该平台最早记录，本周/本月/今年均统计至本地今天，过去周期按完整自然周期汇总；同时支持已停用平台历史回看与实时只读刷新，区分「无已记录用量」「明确为 0」「用量不完整」「旧版记录值」。

核心验证可运行 `cargo test --workspace`、`python3 scripts/test_phase0_snapshot.py` 和 `node --experimental-strip-types --test scripts/test_alerts.mjs`。macOS 官方重置时间已核对至分钟，一次跨终端真机验收中，19,618 Token 只计一次，前台界面更新延迟上界为 538 ms；独立应用包与 Antigravity 核验结果见 [docs/phase0_verification_report.md](docs/phase0_verification_report.md)。

### 真机验证跨终端更新

在 macOS 的仓库根目录运行 `AGENT_USE_TRACE_CODEX=1 npm run verify:codex`（启动终端也会打印实际监听目录、事件类别及路径），打开用量总览并使 Codex 的本机用量卡片保持可见。等启动终端打印「用量验收」基线后，从另一个终端发起一次 Codex 请求。启动终端会显示今日用量增量、最近一次响应和界面采样时间。单次响应时，增量应等于该响应的 Token 数。若服务一次生成多个响应，需与日志中各响应的总和核对。

延迟从日志事件时间到 WebView 完成 DOM 更新后的可见帧采样。SQLite 的事件时间向下取整到秒，所以脚本输出保守上界；上界不超过 2000 ms 即满足目标。若上界超过 2000 ms，可用同一响应日志中毫秒精度的时间戳与输出的界面时间相减，核实实际延迟。普通启动不加载此验收探针。

## Phase 0 数据源探测

在目标机器上可运行只读脱敏探测脚本：

```bash
python3 scripts/phase0_probe.py > phase0_report.json
```

脚本仅使用 Python 3 标准库、100% 只读、零联网，不读取凭证/Cookie 文件或进程命令行参数，也不输出任何 prompt、回复正文、路径或邮箱。运行后请先人工检查 `phase0_report.json` 内容再用于 Phase 0 能力矩阵核对。
