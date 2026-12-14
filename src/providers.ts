/**
 * Centralized AI Agent platform capability registry (Item 46 & Item 47).
 * Adding a new platform requires updating this single registry alongside its Rust parser/discovery rule.
 */

export type ProviderSpec = {
  id: string;
  name: string;
  shortName: string;
  unit: string;
  color: string;
  supportsLocalUsage: boolean;
  supportsOnlineQuota: boolean;
  discoveryOnly: boolean;
  billingKind: "api_real" | "subscription_equiv";
  logSourceNote: string;
  quotaSourceNote: string;
};

export const PROVIDER_SPECS: Record<string, ProviderSpec> = {
  codex: {
    id: "codex",
    name: "OpenAI Codex",
    shortName: "Codex",
    unit: "次响应",
    color: "var(--chart-codex)",
    supportsLocalUsage: true,
    supportsOnlineQuota: true,
    discoveryOnly: false,
    billingKind: "subscription_equiv",
    logSourceNote: "读取 ~/.codex/sessions JSONL",
    quotaSourceNote: "通过官方 Codex CLI app-server 实时查询",
  },
  antigravity: {
    id: "antigravity",
    name: "Antigravity",
    shortName: "Antigravity",
    unit: "个模型步骤",
    color: "var(--chart-antigravity)",
    supportsLocalUsage: true,
    supportsOnlineQuota: true,
    discoveryOnly: false,
    billingKind: "subscription_equiv",
    logSourceNote: "读取桌面端与 CLI brain/*/logs/transcript.jsonl",
    quotaSourceNote: "CLI 在线查询或 statusLine 快照；仅桌面端时在「设置 → Models」查看",
  },
  claude: {
    id: "claude",
    name: "Claude Code",
    shortName: "Claude",
    unit: "次响应",
    color: "var(--chart-claude)",
    supportsLocalUsage: true,
    supportsOnlineQuota: false,
    discoveryOnly: false,
    billingKind: "subscription_equiv",
    logSourceNote: "读取 ~/.claude/projects JSONL",
    quotaSourceNote: "暂无公开稳定的本地只读额度接口，不抓取私有网页 Cookie",
  },
  deepseek: {
    id: "deepseek",
    name: "DeepSeek",
    shortName: "DeepSeek",
    unit: "次响应",
    color: "var(--chart-deepseek)",
    supportsLocalUsage: true,
    supportsOnlineQuota: true,
    discoveryOnly: false,
    billingKind: "api_real",
    logSourceNote: "自动同步 DSH (.zst) 及手动导入官方 JSON/JSONL/SSE",
    quotaSourceNote: "通过官方 api.deepseek.com/user/balance 查询余额",
  },
  gemini: {
    id: "gemini",
    name: "Gemini CLI",
    shortName: "Gemini",
    unit: "次响应",
    color: "#38bdf8",
    supportsLocalUsage: true,
    supportsOnlineQuota: false,
    discoveryOnly: false,
    billingKind: "subscription_equiv",
    logSourceNote: "读取 ~/.gemini/tmp JSONL (usageMetadata)",
    quotaSourceNote: "暂未提供独立公开只读额度接口",
  },
  opencode: {
    id: "opencode",
    name: "OpenCode",
    shortName: "OpenCode",
    unit: "次响应",
    color: "#a78bfa",
    supportsLocalUsage: true,
    supportsOnlineQuota: false,
    discoveryOnly: false,
    billingKind: "subscription_equiv",
    logSourceNote: "读取 ~/.local/share/opencode 或 ~/.opencode JSONL",
    quotaSourceNote: "多模型聚合客户端，无单一官方额度接口",
  },
  qwen: {
    id: "qwen",
    name: "Qwen Code",
    shortName: "Qwen",
    unit: "次响应",
    color: "#34d399",
    supportsLocalUsage: true,
    supportsOnlineQuota: false,
    discoveryOnly: false,
    billingKind: "subscription_equiv",
    logSourceNote: "读取 ~/.qwen/projects 结构化 JSONL",
    quotaSourceNote: "暂未提供公开只读额度接口",
  },
  kimi: {
    id: "kimi",
    name: "Kimi CLI",
    shortName: "Kimi",
    unit: "次响应",
    color: "#f472b6",
    supportsLocalUsage: true,
    supportsOnlineQuota: false,
    discoveryOnly: false,
    billingKind: "subscription_equiv",
    logSourceNote: "读取 ~/.kimi/sessions 结构化 JSONL",
    quotaSourceNote: "暂未提供公开只读额度接口",
  },
  cursor: {
    id: "cursor",
    name: "Cursor",
    shortName: "Cursor",
    unit: "条记录",
    color: "var(--chart-other)",
    supportsLocalUsage: false,
    supportsOnlineQuota: false,
    discoveryOnly: true,
    billingKind: "subscription_equiv",
    logSourceNote: "仅识别安装状态；不猜测私有状态库中的未公开计费字段",
    quotaSourceNote: "需在 Cursor 官方账户设置页查看",
  },
  trae: {
    id: "trae",
    name: "Trae",
    shortName: "Trae",
    unit: "条记录",
    color: "var(--chart-other)",
    supportsLocalUsage: false,
    supportsOnlineQuota: false,
    discoveryOnly: true,
    billingKind: "subscription_equiv",
    logSourceNote: "仅识别安装状态；尚无公开可核验的本地 Token 日志格式",
    quotaSourceNote: "需在 Trae 官方界面查看",
  },
  aider: {
    id: "aider",
    name: "Aider",
    shortName: "Aider",
    unit: "条记录",
    color: "var(--chart-other)",
    supportsLocalUsage: false,
    supportsOnlineQuota: false,
    discoveryOnly: true,
    billingKind: "api_real",
    logSourceNote: "仅识别安装状态；Markdown 对话记录不含精确官方 Token 计数",
    quotaSourceNote: "请在底层模型提供方查看",
  },
};

export function getProviderSpec(id: string): ProviderSpec {
  return (
    PROVIDER_SPECS[id] ?? {
      id,
      name: id,
      shortName: id,
      unit: "条记录",
      color: "var(--chart-other)",
      supportsLocalUsage: false,
      supportsOnlineQuota: false,
      discoveryOnly: true,
      billingKind: "subscription_equiv",
      logSourceNote: "仅识别安装状态",
      quotaSourceNote: "暂不支持在线额度查询",
    }
  );
}

export function isDiscoveryOnlyProvider(id: string): boolean {
  return getProviderSpec(id).discoveryOnly;
}

export function getProviderColor(id: string): string {
  return getProviderSpec(id).color;
}
