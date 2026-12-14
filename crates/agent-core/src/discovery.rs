use serde::{Deserialize, Serialize};
use std::{
    env,
    path::{Path, PathBuf},
};

struct Detector {
    id: &'static str,
    name: &'static str,
    cli: &'static str,
    bundle: &'static str,
    history: &'static str,
}
const AGENTS: &[Detector] = &[
    Detector {
        id: "codex",
        name: "OpenAI Codex",
        cli: "codex",
        bundle: "Codex",
        history: ".codex/sessions",
    },
    Detector {
        id: "claude",
        name: "Claude Code",
        cli: "claude",
        bundle: "",
        history: ".claude/projects",
    },
    Detector {
        id: "antigravity",
        name: "Antigravity",
        cli: "agy",
        bundle: "Antigravity",
        history: ".gemini/antigravity",
    },
    Detector {
        id: "deepseek",
        name: "DeepSeek",
        cli: "",
        bundle: "DeepSeek",
        history: "",
    },
    Detector {
        id: "qwen",
        name: "Qwen Code",
        cli: "qwen",
        bundle: "",
        history: "",
    },
    Detector {
        id: "kimi",
        name: "Kimi CLI",
        cli: "kimi",
        bundle: "",
        history: "",
    },
    Detector {
        id: "trae",
        name: "Trae",
        cli: "",
        bundle: "Trae",
        history: "",
    },
    Detector {
        id: "cursor",
        name: "Cursor",
        cli: "cursor",
        bundle: "Cursor",
        history: "",
    },
    Detector {
        id: "gemini",
        name: "Gemini CLI",
        cli: "gemini",
        bundle: "",
        history: "",
    },
    Detector {
        id: "opencode",
        name: "OpenCode",
        cli: "opencode",
        bundle: "OpenCode",
        history: "",
    },
    Detector {
        id: "aider",
        name: "Aider",
        cli: "aider",
        bundle: "",
        history: "",
    },
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub status: String,
    pub binary: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlatformCapability {
    pub id: &'static str,
    pub name: &'static str,
    pub local_usage_supported: bool,
    pub online_quota_supported: bool,
    pub billing_kind: &'static str,
    pub log_source_note: &'static str,
    pub quota_source_note: &'static str,
}

/// Honest capability matrix for all 11 recognized AI Agent platforms (Item 47).
/// Detection ("installed") is NEVER conflated with verified log or quota support.
pub fn platform_capabilities() -> Vec<PlatformCapability> {
    vec![
        PlatformCapability {
            id: "codex",
            name: "OpenAI Codex",
            local_usage_supported: true,
            online_quota_supported: true,
            billing_kind: "subscription_equiv",
            log_source_note: "读取 ~/.codex/sessions JSONL（支持 CODEX_HOME 及 WSL 目录补扫）",
            quota_source_note: "通过官方 Codex CLI app-server 实时查询",
        },
        PlatformCapability {
            id: "antigravity",
            name: "Antigravity",
            local_usage_supported: true,
            online_quota_supported: true,
            billing_kind: "subscription_equiv",
            log_source_note: "读取桌面端与 CLI brain/*/logs/transcript.jsonl",
            quota_source_note: "CLI 在线查询或 statusLine 快照；仅桌面端时在「设置 → Models」查看",
        },
        PlatformCapability {
            id: "claude",
            name: "Claude Code",
            local_usage_supported: true,
            online_quota_supported: false,
            billing_kind: "subscription_equiv",
            log_source_note: "读取 ~/.claude/projects JSONL（支持 CLAUDE_CONFIG_DIR）",
            quota_source_note: "暂无公开稳定的本地只读额度接口，不抓取私有网页 Cookie",
        },
        PlatformCapability {
            id: "deepseek",
            name: "DeepSeek",
            local_usage_supported: true,
            online_quota_supported: true,
            billing_kind: "api_real",
            log_source_note: "自动同步 DSH 原始会话 (.zst) 及手动导入官方 JSON/JSONL/SSE",
            quota_source_note: "使用已保存 API Key 调用官方 api.deepseek.com/user/balance",
        },
        PlatformCapability {
            id: "gemini",
            name: "Gemini CLI",
            local_usage_supported: true,
            online_quota_supported: false,
            billing_kind: "subscription_equiv",
            log_source_note: "读取 ~/.gemini/tmp JSONL（含官方 usageMetadata 字段时计入，支持 GEMINI_HOME）",
            quota_source_note: "暂未提供独立公开只读额度接口",
        },
        PlatformCapability {
            id: "opencode",
            name: "OpenCode",
            local_usage_supported: true,
            online_quota_supported: false,
            billing_kind: "subscription_equiv",
            log_source_note: "读取 ~/.local/share/opencode 或 ~/.opencode 结构化 JSONL（支持 OPENCODE_HOME）",
            quota_source_note: "多模型聚合客户端，无单一官方额度接口",
        },
        PlatformCapability {
            id: "qwen",
            name: "Qwen Code",
            local_usage_supported: true,
            online_quota_supported: false,
            billing_kind: "subscription_equiv",
            log_source_note: "读取 ~/.qwen/projects 结构化 JSONL（支持 QWEN_HOME）",
            quota_source_note: "暂未提供公开只读额度接口",
        },
        PlatformCapability {
            id: "kimi",
            name: "Kimi CLI",
            local_usage_supported: true,
            online_quota_supported: false,
            billing_kind: "subscription_equiv",
            log_source_note: "读取 ~/.kimi/sessions 结构化 JSONL（支持 KIMI_HOME）",
            quota_source_note: "暂未提供公开只读额度接口",
        },
        PlatformCapability {
            id: "cursor",
            name: "Cursor",
            local_usage_supported: false,
            online_quota_supported: false,
            billing_kind: "subscription_equiv",
            log_source_note: "仅识别安装状态；不猜测私有加密数据库中的未公开计费字段",
            quota_source_note: "需在 Cursor 官方账户设置页查看",
        },
        PlatformCapability {
            id: "trae",
            name: "Trae",
            local_usage_supported: false,
            online_quota_supported: false,
            billing_kind: "subscription_equiv",
            log_source_note: "仅识别安装状态；尚无公开可核验的本地 Token 日志格式",
            quota_source_note: "需在 Trae 官方界面查看",
        },
        PlatformCapability {
            id: "aider",
            name: "Aider",
            local_usage_supported: false,
            online_quota_supported: false,
            billing_kind: "api_real",
            log_source_note: "仅识别安装状态；Markdown 对话记录不含精确官方 Token 计数，不做字数估算",
            quota_source_note: "请在所连接的底层模型提供方查看",
        },
    ]
}

/// Discovers optional WSL home directories when running on Windows (Item 49).
pub fn wsl_homes_under(wsl_root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(distros) = std::fs::read_dir(wsl_root) else {
        return out;
    };
    for distro in distros.flatten() {
        let home_dir = distro.path().join("home");
        if let Ok(users) = std::fs::read_dir(&home_dir) {
            for user in users.flatten() {
                if user.path().is_dir() {
                    out.push(user.path());
                }
            }
        }
    }
    out
}

pub fn log_roots(id: &str, home: &Path) -> Vec<PathBuf> {
    #[allow(unused_mut)]
    let mut roots = match id {
        "antigravity" => {
            if let Some(custom) = env::var_os("ANTIGRAVITY_HOME").filter(|v| !v.is_empty()) {
                vec![PathBuf::from(custom).join("brain")]
            } else {
                vec![
                    home.join(".gemini/antigravity/brain"),
                    home.join(".gemini/antigravity-cli/brain"),
                ]
            }
        }
        "opencode" => {
            if let Some(custom) = env::var_os("OPENCODE_HOME").filter(|v| !v.is_empty()) {
                vec![PathBuf::from(custom)]
            } else {
                let mut v = vec![home.join(".local/share/opencode"), home.join(".opencode")];
                if let Some(xdg) = env::var_os("XDG_DATA_HOME").filter(|x| !x.is_empty()) {
                    v.insert(0, PathBuf::from(xdg).join("opencode"));
                }
                v
            }
        }
        _ => log_root(id, home).into_iter().collect(),
    };
    #[cfg(target_os = "windows")]
    {
        for wsl_home in wsl_homes_under(Path::new(r"\\wsl.localhost")) {
            if let Some(r) = log_root(id, &wsl_home) {
                if r.is_dir() && !roots.contains(&r) {
                    roots.push(r);
                }
            }
        }
    }
    roots
}

pub fn log_root(id: &str, home: &Path) -> Option<PathBuf> {
    match id {
        "codex" => Some(
            env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex"))
                .join("sessions"),
        ),
        "claude" => Some(
            env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".claude"))
                .join("projects"),
        ),
        "antigravity" => Some(
            env::var_os("ANTIGRAVITY_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".gemini/antigravity"))
                .join("brain"),
        ),
        "gemini" => Some(
            env::var_os("GEMINI_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".gemini"))
                .join("tmp"),
        ),
        "opencode" => Some(
            env::var_os("OPENCODE_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/share/opencode")),
        ),
        "qwen" => Some(
            env::var_os("QWEN_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".qwen"))
                .join("projects"),
        ),
        "kimi" => Some(
            env::var_os("KIMI_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".kimi"))
                .join("sessions"),
        ),
        _ => None,
    }
}

pub fn is_deepseek_desktop_installed(home: &Path) -> bool {
    [PathBuf::from("/Applications"), home.join("Applications")]
        .iter()
        .any(|p| p.join("DeepSeek.app").is_dir())
}

pub fn scan(home: &Path) -> Vec<Agent> {
    scan_with_options(home, false)
}

pub fn scan_with_options(home: &Path, deepseek_api_configured: bool) -> Vec<Agent> {
    let mut bins: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    bins.extend([
        home.join(".local/bin"),
        home.join(".bun/bin"),
        home.join(".volta/bin"),
        home.join(".npm-global/bin"),
        home.join(".cargo/bin"),
        home.join(".asdf/shims"),
        home.join(".local/share/mise/shims"),
        home.join(".mise/shims"),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
    ]);
    if let Some(bin) = env::var_os("NVM_BIN") {
        bins.push(bin.into())
    }
    // Finder-launched apps do not inherit the interactive shell's nvm PATH.
    let nvm = env::var_os("NVM_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".nvm"));
    if let Ok(versions) = nvm.join("versions/node").read_dir() {
        let mut installed: Vec<_> = versions
            .flatten()
            .map(|entry| entry.path().join("bin"))
            .collect();
        installed.sort();
        bins.extend(installed.into_iter().rev());
    }
    bins.extend([
        "/Applications/Codex.app/Contents/Resources".into(),
        home.join("Applications/Codex.app/Contents/Resources"),
        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS".into(),
        home.join("Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS"),
    ]);
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = env::var_os("APPDATA") {
            bins.push(PathBuf::from(appdata).join("npm"));
        }
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            let local_p = PathBuf::from(local);
            bins.push(local_p.join("Programs/cursor/resources/app/bin"));
            bins.push(local_p.join("Programs/Trae/bin"));
            bins.push(local_p.join("Programs/OpenCode"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        bins.extend(["/usr/bin".into(), "/snap/bin".into(), home.join(".nix-profile/bin")]);
    }
    AGENTS
        .iter()
        .map(|rule| {
            let binary = if rule.cli.is_empty() {
                None
            } else {
                find_cli_in_bins(&bins, rule.cli)
            };
            let installed = binary.is_some()
                || (rule.id == "deepseek" && deepseek_api_configured)
                || bundle_installed(rule.bundle, home);
            let history = log_roots(rule.id, home).iter().any(|p| p.is_dir())
                || (!rule.history.is_empty() && home.join(rule.history).is_dir());
            let status = if installed {
                "installed"
            } else if history {
                "data"
            } else {
                "missing"
            };
            Agent {
                id: rule.id.into(),
                name: rule.name.into(),
                status: status.into(),
                binary,
            }
        })
        .collect()
}

fn find_cli_in_bins(bins: &[PathBuf], cli: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = [
        format!("{cli}.exe"),
        format!("{cli}.cmd"),
        format!("{cli}.bat"),
        cli.to_string(),
    ];
    #[cfg(not(windows))]
    let candidates = [cli.to_string()];

    for dir in bins {
        for cand in &candidates {
            let p = dir.join(cand);
            if executable(&p) {
                return Some(p);
            }
        }
    }
    None
}

fn bundle_installed(bundle: &str, home: &Path) -> bool {
    if bundle.is_empty() {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        let app = format!("{bundle}.app");
        return [PathBuf::from("/Applications"), home.join("Applications")]
            .iter()
            .any(|p| p.join(&app).is_dir());
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            let p = PathBuf::from(local).join("Programs").join(bundle);
            if p.is_dir() {
                return true;
            }
        }
        let _ = home;
        return false;
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let desktop = format!("{}.desktop", bundle.to_ascii_lowercase());
        return [
            PathBuf::from("/usr/share/applications"),
            home.join(".local/share/applications"),
        ]
        .iter()
        .any(|p| p.join(&desktop).is_file());
    }
}

fn executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn phase7_capability_matrix_is_honest_and_wsl_home_discovery_works() -> anyhow::Result<()> {
        let caps = platform_capabilities();
        assert_eq!(caps.len(), AGENTS.len());
        // Claude online quota & Cursor/Trae/Aider local usage must NEVER claim unsupported capabilities!
        let claude = caps.iter().find(|c| c.id == "claude").unwrap();
        assert!(claude.local_usage_supported && !claude.online_quota_supported);
        for disc_only in ["cursor", "trae", "aider"] {
            let c = caps.iter().find(|x| x.id == disc_only).unwrap();
            assert!(!c.local_usage_supported && !c.online_quota_supported);
        }
        // Synthetic WSL layout scan
        let dir = tempdir()?;
        let wsl_user = dir.path().join("Ubuntu/home/dev");
        std::fs::create_dir_all(wsl_user.join(".codex/sessions"))?;
        let found = wsl_homes_under(dir.path());
        assert_eq!(found, vec![wsl_user]);
        Ok(())
    }
}
