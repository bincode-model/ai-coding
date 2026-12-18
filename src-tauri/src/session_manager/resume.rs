//! Resume the selected source, never an implicit latest session or a summary prompt.
use std::path::Path;

use serde::Serialize;

use super::claude_roots::{self, ClaudeRoot, ClaudeSource};
use super::{canonicalize_existing_path, provider_roots, providers};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedResume {
    pub command: String,
    pub cwd: Option<String>,
}

pub fn prepare(provider: &str, session_id: &str, source: &str) -> Result<PreparedResume, String> {
    if !matches!(provider, "codex" | "claude") {
        return Err(format!("Unsupported resume provider: {provider}"));
    }
    if provider == "codex" {
        let home = crate::config::get_home_dir();
        return prepare_codex_for_home(
            &home,
            session_id,
            Path::new(source),
            &provider_roots(provider)?,
        );
    }
    let home = crate::config::get_home_dir();
    let prepared = prepare_claude_for_home(
        &home,
        &crate::config::get_claude_config_dir(),
        session_id,
        Path::new(source),
    )?;
    #[cfg(not(target_os = "windows"))]
    if !claude_roots::gg_installed(&home) {
        if let Some(executable) = crate::commands::resolve_session_cli_path("claude")? {
            // Respect launchers that deliberately prohibit direct Claude execution.
            // Do not replace a selected UUID with `--continue` (a different session).
            if is_guarded_claude_launcher(&executable) {
                return Err("Claude 的直接启动入口已被禁用，且无法确认当前 Claude GG 包装入口；已停止恢复。完整记录仍可查看。".into());
            }
        }
    }
    Ok(prepared)
}

pub(crate) fn prepare_claude_for_home(
    home: &Path,
    configured_dir: &Path,
    session_id: &str,
    source: &Path,
) -> Result<PreparedResume, String> {
    let roots = claude_roots::resolve_for_home(home, configured_dir);
    prepare_claude_with_roots(home, session_id, source, &roots)
}

pub(crate) fn prepare_claude_with_roots(
    home: &Path,
    session_id: &str,
    source: &Path,
    roots: &[ClaudeRoot],
) -> Result<PreparedResume, String> {
    let command = claude_command_for_source(home, session_id, source, roots, cfg!(windows))?;
    let source = claude_roots::validate_source(source, &claude_roots::paths(roots))?;
    let meta = providers::claude::parse_session(&source)
        .ok_or_else(|| "无法读取原会话，请刷新列表后重试".to_string())?;
    if meta.session_id != session_id {
        return Err("会话 ID 与原始文件不一致，请刷新列表后重新选择".into());
    }
    validate_cwd(meta.project_dir.as_deref())?;
    Ok(PreparedResume {
        command,
        cwd: meta.project_dir,
    })
}

/// Used by both the frontend's metadata preview and its prepare/copy/launch
/// actions. Only the existing GG wrapper may choose its profile and network.
pub(crate) fn claude_command_for_source(
    home: &Path,
    session_id: &str,
    source: &Path,
    roots: &[ClaudeRoot],
    windows: bool,
) -> Result<String, String> {
    uuid::Uuid::parse_str(session_id)
        .map_err(|_| "会话 ID 不是有效 UUID，已停止恢复；请刷新后重新选择".to_string())?;
    let source = claude_roots::validate_source(source, &claude_roots::paths(roots))?;
    if claude_roots::is_view_only_file(&source, roots) {
        return Err("此目录仅用于查看会话。如需继续，请在原来的终端入口恢复。".into());
    }
    let root = roots
        .iter()
        .filter(|root| {
            root.path
                .canonicalize()
                .ok()
                .and_then(|root| {
                    source
                        .strip_prefix(root)
                        .ok()
                        .map(claude_roots::is_session_path)
                })
                .unwrap_or(false)
        })
        // A nested/aliased GG root must never be routed through ordinary Claude.
        .max_by_key(|root| {
            (
                root.source == ClaudeSource::CurrentGg,
                root.path.components().count(),
            )
        })
        .ok_or_else(|| "会话文件不属于当前 Claude 记录目录".to_string())?;
    match root.source {
        ClaudeSource::CurrentGg => {
            // Re-read installation bindings even when callers retain an older
            // discovery snapshot. Never select a wrapper by availability/order.
            let mut matches = Vec::new();
            for installation in claude_roots::gg_installations_for_home(home) {
                let Ok(current_root) = installation.profile(home).join("projects").canonicalize()
                else {
                    continue;
                };
                if source
                    .strip_prefix(&current_root)
                    .map(claude_roots::is_session_path)
                    .unwrap_or(false)
                {
                    matches.push((installation, current_root));
                }
            }
            if matches.len() > 1 {
                return Err("此会话同时属于站长版和客户版 Claude GG 的记录目录，入口归属有歧义，已停止恢复；请核对原安装，完整记录仍可查看。".into());
            }
            let stale_source = || "当前 Claude GG 记录目录已变化或来源不匹配，已停止恢复；请刷新列表并核对原安装，完整记录仍可查看。".to_string();
            let (installation, current_root) = matches.pop().ok_or_else(stale_source)?;
            if root.path.canonicalize().map_err(|_| stale_source())? != current_root {
                return Err(stale_source());
            }
            let wrapper = installation.wrapper(home, windows);
            if !wrapper_available(home, &wrapper, windows) {
                return Err(format!(
                    "当前{} Claude GG 包装入口不可用（缺失、非可执行或符号链接），已停止恢复；完整记录仍可查看。",
                    installation.label()
                ));
            }
            let verified_root = installation
                .resume_profile(home)?
                .join("projects")
                .canonicalize()
                .map_err(|_| stale_source())?;
            if verified_root != current_root {
                return Err(stale_source());
            }
            Ok(build_gg_command(&wrapper, session_id, windows))
        }
        ClaudeSource::ViewOnly => Err("此目录仅用于查看会话。".into()),
        ClaudeSource::Archive => Err(
            "这是旧 Claude 历史归档，无法一键恢复到当前 Claude GG；完整记录仍可查看。不会复制历史或切换专线配置。".into(),
        ),
        ClaudeSource::Configured if claude_roots::gg_installed(home) => Err(
            "此记录不在当前 Claude GG 的记录目录，无法通过专线一键恢复；完整记录仍可查看。".into(),
        ),
        ClaudeSource::Configured => {
            let cli_home = root.path.parent().ok_or_else(|| "无法确定 Claude 目录".to_string())?;
            Ok(build_command("claude", cli_home, session_id, windows))
        }
    }
}

fn wrapper_available(home: &Path, path: &Path, windows: bool) -> bool {
    if !path.is_absolute() {
        return false;
    }
    // Do not follow an installation/bin symlink into a different installation.
    // Ancestors of HOME may legitimately be aliases (e.g. /var on macOS).
    let Some(relative_parent) = path
        .parent()
        .and_then(|parent| parent.strip_prefix(home).ok())
    else {
        return false;
    };
    let mut parent = home.to_path_buf();
    for component in relative_parent.components() {
        let std::path::Component::Normal(name) = component else {
            return false;
        };
        parent.push(name);
        if !std::fs::symlink_metadata(&parent)
            .map(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
            .unwrap_or(false)
        {
            return false;
        }
    }
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        windows || metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = windows;
        true
    }
}

pub(crate) fn build_gg_command(wrapper: &Path, session_id: &str, windows: bool) -> String {
    if windows {
        format!(
            "& '{}' --resume '{}'",
            wrapper.to_string_lossy().replace('\'', "''"),
            session_id.replace('\'', "''")
        )
    } else {
        format!(
            "{} --resume {}",
            super::terminal::shell_escape(&wrapper.to_string_lossy()),
            super::terminal::shell_escape(session_id)
        )
    }
}

#[cfg(not(target_os = "windows"))]
fn is_guarded_claude_launcher(path: &Path) -> bool {
    std::fs::metadata(path)
        .ok()
        .filter(|m| m.len() < 4096)
        .and_then(|_| std::fs::read_to_string(path).ok())
        .map(|text| text.contains("Direct Claude launch blocked.") && text.contains("claude-gg"))
        .unwrap_or(false)
}

fn gg_cli_wrapper_available(home: &Path, path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Some(relative_parent) = path
        .parent()
        .and_then(|parent| parent.strip_prefix(home).ok())
    else {
        return false;
    };
    let mut parent = home.to_path_buf();
    for component in relative_parent.components() {
        let std::path::Component::Normal(name) = component else {
            return false;
        };
        parent.push(name);
        if !std::fs::symlink_metadata(&parent)
            .map(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
            .unwrap_or(false)
        {
            return false;
        }
    }
    wrapper_available(home, path, false)
}

pub(crate) fn agy_gg_wrapper(home: &Path, windows: bool) -> Option<std::path::PathBuf> {
    if windows {
        return None;
    }
    let wrapper = home.join(".agy-gg-client").join("bin").join("agy-gg");
    gg_cli_wrapper_available(home, &wrapper).then_some(wrapper)
}

pub(crate) fn codex_gg_wrapper(home: &Path, windows: bool) -> Option<std::path::PathBuf> {
    if windows {
        return None;
    }
    let bin_dir = home.join(".codex-gg-client").join("bin");
    for name in ["codex-gg", "codex"] {
        let wrapper = bin_dir.join(name);
        if gg_cli_wrapper_available(home, &wrapper) {
            return Some(wrapper);
        }
    }
    None
}

pub(crate) fn agy_resume_command_for_home(home: &Path, session_id: &str, windows: bool) -> String {
    if let Some(wrapper) = agy_gg_wrapper(home, windows) {
        return format!(
            "{} --resume {}",
            super::terminal::shell_escape(&wrapper.to_string_lossy()),
            super::terminal::shell_escape(session_id)
        );
    }
    format!("agy --resume {session_id}")
}

pub(crate) fn codex_resume_preview_for_home(
    home: &Path,
    session_id: &str,
    windows: bool,
) -> String {
    if let Some(wrapper) = codex_gg_wrapper(home, windows) {
        return format!(
            "{} resume {}",
            super::terminal::shell_escape(&wrapper.to_string_lossy()),
            super::terminal::shell_escape(session_id)
        );
    }
    format!("codex resume {session_id}")
}

fn unquote_single_shell_token(token: &str) -> &str {
    token
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        .unwrap_or(token)
}

/// Extract the UUID if `command` is an AGY resume command (`agy`, `agy-gg`, or
/// `~/.agy-gg-client/bin/agy-gg` with `--resume <uuid>`).
/// Never matches Claude, Codex, Gemini CLI, or any other command.
fn extract_agy_resume_session_id<'a>(home: &Path, command: &'a str, windows: bool) -> Option<&'a str> {
    if windows {
        return None;
    }
    let trimmed = command.trim();
    let (prefix, raw_id) = trimmed.split_once(" --resume ")?;
    let session_id = unquote_single_shell_token(raw_id.trim());
    if uuid::Uuid::parse_str(session_id).is_err() {
        return None;
    }
    let expected_wrapper = home.join(".agy-gg-client").join("bin").join("agy-gg");
    let expected_wrapper_escaped = super::terminal::shell_escape(&expected_wrapper.to_string_lossy());
    let expected_wrapper_raw = expected_wrapper.to_string_lossy();
    let is_agy_entry = prefix == "agy"
        || prefix == "agy-gg"
        || prefix == expected_wrapper_escaped
        || prefix == expected_wrapper_raw.as_ref();
    is_agy_entry.then_some(session_id)
}

pub(crate) fn is_agy_launch_command(home: &Path, command: &str, windows: bool) -> bool {
    extract_agy_resume_session_id(home, command, windows).is_some()
}

/// Re-resolve an AGY resume command at launch time so installing or removing
/// `~/.agy-gg-client/bin/agy-gg` takes effect even without refreshing the list.
/// Never modifies Claude, Codex, Gemini CLI, or any other command.
pub(crate) fn resolve_agy_launch_command(home: &Path, command: &str, windows: bool) -> String {
    let Some(session_id) = extract_agy_resume_session_id(home, command, windows) else {
        return command.to_string();
    };
    agy_resume_command_for_home(home, session_id, windows)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct OrphanAgyProcesses {
    /// Detached `launch.mjs` wrappers (`TTY == ??`). Sending SIGTERM shuts down
    /// their child `antigravity` and private ephemeral `mihomo`.
    pub(crate) launchers: Vec<u32>,
    /// Detached `antigravity` / `.agy-gg-client` `mihomo` workers (`TTY == ??`)
    /// whose parent is already PID 1 (or whose launcher is in `launchers` and may
    /// need escalation if an older binary ignores SIGTERM).
    pub(crate) standalone_orphans: Vec<u32>,
    /// All detached AGY PIDs (launchers + their detached children + standalone orphans)
    /// used strictly to verify any stubborn process still alive after SIGTERM.
    pub(crate) all_detached: Vec<u32>,
}

/// Parse `ps -eo pid=,ppid=,tty=,command=` output and collect ONLY detached
/// headless orphan AGY processes (`tty == "??"` or `"?"`).
///
/// Safety invariants:
/// - NEVER selects any process attached to an active terminal (`ttys*` / `pts/*`).
/// - NEVER selects Claude, Codex, Gemini CLI, system Clash/mihomo, or browsers.
/// - Only targets binaries inside `<home>/.agy-gg-client/` or `<home>/.gemini/antigravity-cli/bin/antigravity`.
pub(crate) fn collect_orphan_agy_pids_from_ps(
    ps_output: &str,
    home: &Path,
    current_pid: u32,
) -> OrphanAgyProcesses {
    let agy_client_prefix = format!("{}/.agy-gg-client/", home.to_string_lossy().trim_end_matches('/'));
    let agy_cli_bin = format!(
        "{}/.gemini/antigravity-cli/bin/antigravity",
        home.to_string_lossy().trim_end_matches('/')
    );

    let mut result = OrphanAgyProcesses::default();
    for raw_line in ps_output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(pid_str) = parts.next() else {
            continue;
        };
        let Some(ppid_str) = parts.next() else {
            continue;
        };
        let Some(tty) = parts.next() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let Ok(ppid) = ppid_str.parse::<u32>() else {
            continue;
        };
        if pid == current_pid || pid <= 1 {
            continue;
        }
        // Strictly require a detached/headless process with no controlling terminal.
        if tty != "??" && tty != "?" {
            continue;
        }
        // Recover the remainder of the command line cleanly.
        let Some(cmd_start) = line.find(tty).map(|idx| idx + tty.len()) else {
            continue;
        };
        let cmd = line[cmd_start..].trim();
        let is_agy_client_proc = cmd.contains(&agy_client_prefix);
        let is_agy_cli_proc = cmd.contains(&agy_cli_bin);
        if !is_agy_client_proc && !is_agy_cli_proc {
            continue;
        }

        let is_launcher = is_agy_client_proc && cmd.contains("launch.mjs");
        let is_worker = (is_agy_client_proc
            && (cmd.contains("/antigravity") || cmd.contains("/mihomo")))
            || is_agy_cli_proc;

        if is_launcher {
            result.launchers.push(pid);
            result.all_detached.push(pid);
        } else if is_worker {
            result.all_detached.push(pid);
            if ppid == 1 {
                result.standalone_orphans.push(pid);
            }
        }
    }
    result
}

/// Before launching an AGY resume terminal on macOS, reap detached orphan AGY
/// processes (`TTY == ??`) whose stale in-memory OAuth refresh loop would
/// otherwise overwrite `~/.gemini/antigravity-cli/antigravity-oauth-token` back
/// to a previously exhausted account.
///
/// Best-effort only: never touches live terminals, other providers, or system
/// network services, and never fails the launch if cleanup encounters an error.
#[cfg(target_os = "macos")]
pub(crate) fn cleanup_orphan_agy_processes(home: &Path) {
    let Ok(output) = std::process::Command::new("/bin/ps")
        .args(["-eo", "pid=,ppid=,tty=,command="])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let ps_text = String::from_utf8_lossy(&output.stdout);
    let orphans = collect_orphan_agy_pids_from_ps(&ps_text, home, std::process::id());
    if orphans.launchers.is_empty() && orphans.standalone_orphans.is_empty() {
        return;
    }

    let term_targets: Vec<String> = orphans
        .launchers
        .iter()
        .chain(orphans.standalone_orphans.iter())
        .map(|pid| pid.to_string())
        .collect();
    if !term_targets.is_empty() {
        let _ = std::process::Command::new("/bin/kill")
            .arg("-TERM")
            .args(&term_targets)
            .status();
    }

    // Give launchers a brief window to cleanly shut down their child antigravity
    // and private ephemeral mihomo processes.
    std::thread::sleep(std::time::Duration::from_millis(400));

    // Re-scan and escalate with SIGKILL ONLY for PIDs that were in our detached
    // orphan set and are STILL detached AGY processes (handles older binaries
    // that ignore SIGTERM).
    let Ok(recheck_out) = std::process::Command::new("/bin/ps")
        .args(["-eo", "pid=,ppid=,tty=,command="])
        .output()
    else {
        return;
    };
    if !recheck_out.status.success() {
        return;
    }
    let recheck_text = String::from_utf8_lossy(&recheck_out.stdout);
    let still_detached = collect_orphan_agy_pids_from_ps(&recheck_text, home, std::process::id());
    let stubborn: Vec<String> = still_detached
        .all_detached
        .into_iter()
        .filter(|pid| orphans.all_detached.contains(pid))
        .map(|pid| pid.to_string())
        .collect();
    if !stubborn.is_empty() {
        let _ = std::process::Command::new("/bin/kill")
            .arg("-KILL")
            .args(&stubborn)
            .status();
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn cleanup_orphan_agy_processes(_home: &Path) {}

pub(crate) fn prepare_codex_for_home(
    user_home: &Path,
    session_id: &str,
    source: &Path,
    roots: &[std::path::PathBuf],
) -> Result<PreparedResume, String> {
    prepare_codex_with_roots(Some(user_home), session_id, source, roots)
}

#[cfg(test)]
pub(crate) fn prepare_with_roots(
    provider: &str,
    session_id: &str,
    source: &Path,
    roots: &[std::path::PathBuf],
) -> Result<PreparedResume, String> {
    if provider != "codex" {
        return Err("Claude 恢复必须先确认旧历史或当前 GG 来源".into());
    }
    prepare_codex_with_roots(None, session_id, source, roots)
}

fn prepare_codex_with_roots(
    user_home: Option<&Path>,
    session_id: &str,
    source: &Path,
    roots: &[std::path::PathBuf],
) -> Result<PreparedResume, String> {
    uuid::Uuid::parse_str(session_id)
        .map_err(|_| "会话 ID 不是有效 UUID，已停止恢复；请刷新后重新选择".to_string())?;
    let source = canonicalize_existing_path(source, "会话原始文件")?;
    if !source.is_file() || source.extension().and_then(|e| e.to_str()) != Some("jsonl") {
        return Err("恢复会话需要原始 JSONL 文件".into());
    }
    let root = roots
        .iter()
        .find(|root| {
            root.canonicalize()
                .map(|root| source.starts_with(root))
                .unwrap_or(false)
        })
        .ok_or_else(|| "会话文件不属于此 Agent 的记录目录".to_string())?;
    let meta = providers::codex::parse_session(&source)
        .ok_or_else(|| "无法读取原会话，请刷新列表后重试".to_string())?;
    if meta.session_id != session_id {
        return Err("会话 ID 与原始文件不一致，请刷新列表后重新选择".into());
    }
    let cli_home = root
        .parent()
        .ok_or_else(|| "无法确定原会话的 CLI 目录".to_string())?;
    validate_cwd(meta.project_dir.as_deref())?;
    let codex_wrapper = user_home.and_then(|home| codex_gg_wrapper(home, cfg!(windows)));
    Ok(PreparedResume {
        command: build_command_with_codex_wrapper(
            "codex",
            cli_home,
            session_id,
            cfg!(windows),
            codex_wrapper.as_deref(),
        ),
        cwd: meta.project_dir,
    })
}

fn validate_cwd(cwd: Option<&str>) -> Result<(), String> {
    if let Some(cwd) = cwd {
        if !Path::new(cwd).is_dir() {
            return Err(format!(
                "原会话的工作目录已不存在：{cwd}。完整记录仍可在此查看。"
            ));
        }
    }
    Ok(())
}

fn build_command(provider: &str, home: &Path, session_id: &str, windows: bool) -> String {
    build_command_with_codex_wrapper(provider, home, session_id, windows, None)
}

fn build_command_with_codex_wrapper(
    provider: &str,
    home: &Path,
    session_id: &str,
    windows: bool,
    codex_wrapper: Option<&Path>,
) -> String {
    let env_name = if provider == "codex" {
        "CODEX_HOME"
    } else {
        "CLAUDE_CONFIG_DIR"
    };
    let quote = |value: &str| {
        if windows {
            format!("'{}'", value.replace('\'', "''"))
        } else {
            super::terminal::shell_escape(value)
        }
    };
    let cli = if provider == "codex" {
        if let Some(wrapper) = codex_wrapper {
            format!(
                "{} resume -c tui.terminal_resize_reflow_max_rows=0 --no-alt-screen --",
                quote(&wrapper.to_string_lossy())
            )
        } else {
            "codex resume -c tui.terminal_resize_reflow_max_rows=0 --no-alt-screen --".to_string()
        }
    } else {
        "claude --resume".to_string()
    };
    let home = quote(&home.to_string_lossy());
    let id = quote(session_id);
    if windows {
        format!("$env:{env_name}={home}; {cli} {id}")
    } else {
        format!("env {env_name}={home} {cli} {id}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn fixture(root: &Path, id: &str) -> std::path::PathBuf {
        std::fs::create_dir_all(root).unwrap();
        let path = root.join(format!("{id}.jsonl"));
        std::fs::write(
            &path,
            json!({"type":"session_meta","payload":{
                "id":id,"source":"cli","cwd":root.to_string_lossy()
            }})
            .to_string(),
        )
        .unwrap();
        path
    }

    #[test]
    fn resumes_exact_source_with_original_home_and_scrollback() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("custom home/sessions");
        let source = fixture(&root, "01a08128-e54f-7352-98f2-3ac0816362ae");
        let prepared = prepare_with_roots(
            "codex",
            "01a08128-e54f-7352-98f2-3ac0816362ae",
            &source,
            std::slice::from_ref(&root),
        )
        .unwrap();
        assert!(prepared.command.contains("CODEX_HOME="));
        assert!(prepared.command.contains(
            "codex resume -c tui.terminal_resize_reflow_max_rows=0 --no-alt-screen -- '01a08128-e54f-7352-98f2-3ac0816362ae'"
        ));
        if cfg!(windows) {
            assert!(prepared.command.starts_with("$env:CODEX_HOME='"));
            assert!(prepared.command.contains("custom home'; codex resume"));
        } else {
            assert!(prepared.command.starts_with("env CODEX_HOME='"));
            assert!(prepared.command.contains("custom home' codex resume"));
        }
        assert_eq!(prepared.cwd.as_deref(), root.to_str());
        assert!(!prepared.command.contains("--last"));
        assert!(source.exists());
    }

    #[test]
    fn rejects_another_session_or_agent_root() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("sessions");
        let source = fixture(&root, "01a08128-e54f-7352-98f2-3ac0816362ae");
        assert!(prepare_with_roots("codex", "different", &source, &[root]).is_err());
        assert!(prepare_with_roots(
            "codex",
            "01a08128-e54f-7352-98f2-3ac0816362ae",
            &source,
            &[dir.path().join("projects")]
        )
        .is_err());
    }

    #[test]
    fn rejects_cli_flags_disguised_as_session_ids() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("sessions");
        let source = fixture(&root, "--dangerously-bypass-approvals-and-sandbox");
        let error = prepare_with_roots(
            "codex",
            "--dangerously-bypass-approvals-and-sandbox",
            &source,
            &[root],
        )
        .unwrap_err();
        assert!(error.contains("UUID"));
    }

    #[test]
    fn quotes_home_and_id_for_posix_and_powershell() {
        let home = Path::new("/tmp/it's $(id)");
        let command = build_command("codex", home, "id'; echo bad", false);
        assert!(command.contains("'/tmp/it'\\''s $(id)'"));
        assert!(command.ends_with("'id'\\''; echo bad'"));
        let command = build_command("claude", home, "chosen", true);
        assert_eq!(
            command,
            "$env:CLAUDE_CONFIG_DIR='/tmp/it''s $(id)'; claude --resume 'chosen'"
        );
    }

    #[cfg(unix)]
    fn create_executable_wrapper(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn codex_auto_detects_codex_gg_wrapper_and_falls_back_cleanly() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let root = home.join(".codex/sessions");
        let id = "01a08128-e54f-7352-98f2-3ac0816362ae";
        let source = fixture(&root, id);

        // 1. Not installed -> ordinary codex
        let plain = prepare_codex_for_home(home, id, &source, std::slice::from_ref(&root)).unwrap();
        assert!(plain.command.contains("' codex resume -c tui.terminal_resize_reflow_max_rows=0"));

        // 2. Fallback bin/codex installed -> uses ~/.codex-gg-client/bin/codex
        let codex_bin = home.join(".codex-gg-client/bin/codex");
        create_executable_wrapper(&codex_bin);
        let fallback_gg =
            prepare_codex_for_home(home, id, &source, std::slice::from_ref(&root)).unwrap();
        assert!(fallback_gg.command.contains(&codex_bin.to_string_lossy().to_string()));
        assert!(fallback_gg.command.contains("CODEX_HOME="));

        // 3. Explicit bin/codex-gg installed -> prefers ~/.codex-gg-client/bin/codex-gg
        let codex_gg_bin = home.join(".codex-gg-client/bin/codex-gg");
        create_executable_wrapper(&codex_gg_bin);
        let preferred_gg =
            prepare_codex_for_home(home, id, &source, std::slice::from_ref(&root)).unwrap();
        assert!(preferred_gg
            .command
            .contains(&codex_gg_bin.to_string_lossy().to_string()));
        assert!(preferred_gg.command.contains("CODEX_HOME="));
    }

    #[cfg(unix)]
    #[test]
    fn agy_auto_detects_agy_gg_and_live_resolves_without_touching_claude() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let id = "a8ece597-c323-420a-b24b-9a1aa30efda2";

        // 1. Not installed -> ordinary agy
        assert_eq!(
            agy_resume_command_for_home(home, id, false),
            format!("agy --resume {id}")
        );

        // 2. Installed -> ~/.agy-gg-client/bin/agy-gg
        let agy_gg = home.join(".agy-gg-client/bin/agy-gg");
        create_executable_wrapper(&agy_gg);
        let resolved = agy_resume_command_for_home(home, id, false);
        assert!(resolved.contains(&agy_gg.to_string_lossy().to_string()));
        assert!(resolved.ends_with(&format!("--resume '{id}'")));

        // 3. Live launch resolver upgrades plain agy command to agy-gg
        assert_eq!(
            resolve_agy_launch_command(home, &format!("agy --resume {id}"), false),
            resolved
        );

        // 4. Never touches Claude or Gemini CLI commands
        let claude_cmd = format!("'/Users/agnet/.claude-gg-dmit/bin/claude-gg' --resume '{id}'");
        assert_eq!(
            resolve_agy_launch_command(home, &claude_cmd, false),
            claude_cmd
        );
        let gemini_cmd = format!("gemini --resume {id}");
        assert_eq!(
            resolve_agy_launch_command(home, &gemini_cmd, false),
            gemini_cmd
        );
        assert!(is_agy_launch_command(home, &resolved, false));
        assert!(is_agy_launch_command(home, &format!("agy --resume {id}"), false));
        assert!(!is_agy_launch_command(home, &claude_cmd, false));
        assert!(!is_agy_launch_command(home, &gemini_cmd, false));
    }

    #[test]
    fn orphan_agy_scanner_reaps_only_detached_agy_processes() {
        let home = Path::new("/Users/agnet");
        let ps_sample = "\
11479     1 ??       /Users/agnet/.agy-gg-client/current/node /Users/agnet/.agy-gg-client/current/launch.mjs
11480 11479 ??       /Users/agnet/.agy-gg-client/versions/install-OF3ViL/mihomo -d /tmp/codex-line-a
11483 11479 ??       /Users/agnet/.agy-gg-client/versions/install-OF3ViL/antigravity --settings {}
16840     1 ??       /Users/agnet/.agy-gg-client/versions/install-OF3ViL/mihomo -d /tmp/codex-line-b
25674 25667 ttys000  /Users/agnet/.agy-gg-client/current/node /Users/agnet/.agy-gg-client/current/launch.mjs --resume 5f435625-0444-4359-a582-c6a5d1c96e5e
25676 25674 ttys000  /Users/agnet/.agy-gg-client/versions/install-OF3ViL/mihomo -d /tmp/codex-line-live
25680 25674 ttys000  /Users/agnet/.agy-gg-client/versions/install-OF3ViL/antigravity --settings {}
40001     1 ??       /opt/homebrew/bin/mihomo -d /Users/agnet/.config/clash
40002     1 ??       /Users/agnet/.claude-gg-dmit/current/node /Users/agnet/.claude-gg-dmit/current/launch.mjs
40003     1 ??       /Users/agnet/.codex-gg-client/current/node /Users/agnet/.codex-gg-client/current/launch.mjs
40004     1 ??       /Users/agnet/.gemini/antigravity-cli/bin/antigravity --resume 5f435625-0444-4359-a582-c6a5d1c96e5e
";
        let orphans = collect_orphan_agy_pids_from_ps(ps_sample, home, 99999);
        assert_eq!(orphans.launchers, vec![11479]);
        assert_eq!(orphans.standalone_orphans, vec![16840, 40004]);
        assert_eq!(orphans.all_detached, vec![11479, 11480, 11483, 16840, 40004]);
    }
}
