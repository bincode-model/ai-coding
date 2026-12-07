use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, FixedOffset};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::session_manager::{SessionMessage, SessionMeta};

use super::utils::{parse_timestamp_to_ms, truncate_summary};

const PROVIDER_ID: &str = "gemini";

pub fn session_roots() -> Vec<PathBuf> {
    let gemini_dir = crate::gemini_config::get_gemini_dir();
    vec![
        gemini_dir.join("tmp"),
        gemini_dir.join("antigravity-cli").join("brain"),
        gemini_dir.join("antigravity").join("brain"),
    ]
}

#[derive(Debug, Clone)]
struct AntigravitySummary {
    title: Option<String>,
    preview: Option<String>,
    project_dir: Option<String>,
    last_modified_at: Option<i64>,
}

pub fn scan_sessions() -> Vec<SessionMeta> {
    let gemini_dir = crate::gemini_config::get_gemini_dir();
    let home = crate::config::get_home_dir();
    scan_sessions_from_gemini_dir_for_home(&gemini_dir, &home)
}

#[cfg(test)]
pub(crate) fn scan_sessions_from_gemini_dir(gemini_dir: &Path) -> Vec<SessionMeta> {
    let inferred_home = gemini_dir.parent().unwrap_or(gemini_dir);
    scan_sessions_from_gemini_dir_for_home(gemini_dir, inferred_home)
}

fn scan_sessions_from_gemini_dir_for_home(gemini_dir: &Path, home: &Path) -> Vec<SessionMeta> {
    let mut sessions = scan_antigravity_sessions(gemini_dir, home);
    sessions.extend(scan_gemini_cli_sessions(gemini_dir));
    sessions
}

fn scan_antigravity_sessions(gemini_dir: &Path, home: &Path) -> Vec<SessionMeta> {
    let mut sessions = Vec::new();
    let mut seen_ids = HashSet::new();

    for (subdir, is_cli) in [("antigravity-cli", true), ("antigravity", false)] {
        let app_root = gemini_dir.join(subdir);
        let brain_dir = app_root.join("brain");
        if !brain_dir.is_dir() {
            continue;
        }

        let summaries = load_antigravity_summaries(&app_root.join("conversation_summaries.db"));
        let Ok(entries) = std::fs::read_dir(&brain_dir) else {
            continue;
        };

        for entry in entries.flatten() {
            let conv_dir = entry.path();
            if !conv_dir.is_dir() {
                continue;
            }
            let Some(session_id) = conv_dir
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            if seen_ids.contains(&session_id) {
                continue;
            }

            let transcript_path = conv_dir
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            if !transcript_path.is_file() {
                continue;
            }

            if let Some(meta) = parse_antigravity_transcript(
                &transcript_path,
                &session_id,
                summaries.get(&session_id),
                is_cli,
                home,
            ) {
                seen_ids.insert(session_id);
                sessions.push(meta);
            }
        }
    }

    sessions
}

fn load_antigravity_summaries(db_path: &Path) -> HashMap<String, AntigravitySummary> {
    let mut map = HashMap::new();
    if !db_path.is_file() {
        return map;
    }

    let Ok(conn) = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return map;
    };

    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, title, preview, workspace_uris, last_modified_time, last_user_input_time FROM conversation_summaries",
    ) else {
        return map;
    };

    let Ok(rows) = stmt.query_map([], |row| {
        let conversation_id: String = row.get(0)?;
        let title: String = row.get(1).unwrap_or_default();
        let preview: String = row.get(2).unwrap_or_default();
        let workspace_uris: String = row.get(3).unwrap_or_default();
        let last_modified_time: String = row.get(4).unwrap_or_default();
        let last_user_input_time: String = row.get(5).unwrap_or_default();
        Ok((
            conversation_id,
            title,
            preview,
            workspace_uris,
            last_modified_time,
            last_user_input_time,
        ))
    }) else {
        return map;
    };

    for row in rows.flatten() {
        let (
            conversation_id,
            title,
            preview,
            workspace_uris,
            last_modified_time,
            last_user_input_time,
        ) = row;
        if conversation_id.trim().is_empty() {
            continue;
        }
        let clean_title = (!title.trim().is_empty()).then(|| title.trim().to_string());
        let clean_preview = (!preview.trim().is_empty()).then(|| preview.trim().to_string());
        let project_dir = parse_workspace_uris(&workspace_uris);
        let last_modified_at = parse_antigravity_timestamp_str(&last_modified_time)
            .or_else(|| parse_antigravity_timestamp_str(&last_user_input_time));
        map.insert(
            conversation_id,
            AntigravitySummary {
                title: clean_title,
                preview: clean_preview,
                project_dir,
                last_modified_at,
            },
        );
    }

    map
}

fn parse_workspace_uris(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let uris: Vec<String> = serde_json::from_str(trimmed).ok()?;
    for uri in uris {
        if let Ok(parsed) = url::Url::parse(&uri) {
            if parsed.scheme() == "file" {
                if let Ok(path) = parsed.to_file_path() {
                    return Some(path.to_string_lossy().to_string());
                }
            }
        }
        if let Some(stripped) = uri.strip_prefix("file://") {
            if !stripped.is_empty() {
                return Some(stripped.to_string());
            }
        }
    }
    None
}

fn parse_antigravity_timestamp_str(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.len() > 10 && trimmed.as_bytes()[10] == b' ' {
        format!("{}T{}", &trimmed[..10], &trimmed[11..])
    } else {
        trimmed.to_string()
    };
    let dt: DateTime<FixedOffset> = DateTime::parse_from_rfc3339(&normalized).ok()?;
    let ms = dt.timestamp_millis();
    (ms > 0).then_some(ms)
}

fn extract_user_request(raw: &str) -> String {
    const START_TAG: &str = "<USER_REQUEST>";
    const END_TAG: &str = "</USER_REQUEST>";
    if let Some(start) = raw.find(START_TAG) {
        let after_start = &raw[start + START_TAG.len()..];
        if let Some(end) = after_start.find(END_TAG) {
            return after_start[..end].trim().to_string();
        }
    }
    raw.trim().to_string()
}

fn parse_antigravity_transcript(
    path: &Path,
    session_id: &str,
    summary: Option<&AntigravitySummary>,
    is_cli: bool,
    home: &Path,
) -> Option<SessionMeta> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);

    let mut first_ts: Option<i64> = None;
    let mut last_ts: Option<i64> = None;
    let mut first_user_prompt: Option<String> = None;
    let mut has_messages = false;

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let entry_type = value.get("type").and_then(Value::as_str);
        if !matches!(entry_type, Some("USER_INPUT") | Some("PLANNER_RESPONSE")) {
            continue;
        }

        if let Some(ts) = value.get("created_at").and_then(parse_timestamp_to_ms) {
            if first_ts.is_none() {
                first_ts = Some(ts);
            }
            last_ts = Some(ts);
        }

        match entry_type {
            Some("USER_INPUT") => {
                let raw = value.get("content").and_then(Value::as_str).unwrap_or("");
                let cleaned = extract_user_request(raw);
                if !cleaned.is_empty() {
                    has_messages = true;
                    if first_user_prompt.is_none() {
                        first_user_prompt = Some(cleaned);
                    }
                }
            }
            Some("PLANNER_RESPONSE") => {
                let text = value.get("content").and_then(Value::as_str).unwrap_or("");
                let has_tool_calls = value
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|calls| !calls.is_empty());
                if !text.trim().is_empty() || has_tool_calls {
                    has_messages = true;
                }
            }
            _ => {}
        }
    }

    if !has_messages {
        return None;
    }

    let title = first_user_prompt
        .as_deref()
        .or_else(|| summary.and_then(|s| s.preview.as_deref()))
        .or_else(|| summary.and_then(|s| s.title.as_deref()))
        .map(|s| truncate_summary(s, 160))
        .filter(|s| !s.is_empty());

    let summary_text = summary
        .and_then(|s| s.title.as_deref())
        .map(|s| truncate_summary(s, 160))
        .filter(|s| !s.is_empty())
        .or_else(|| title.clone());

    let created_at = first_ts.or_else(|| summary.and_then(|s| s.last_modified_at));
    let last_active_at = last_ts
        .or_else(|| summary.and_then(|s| s.last_modified_at))
        .or(created_at);

    Some(SessionMeta {
        provider_id: PROVIDER_ID.to_string(),
        session_id: session_id.to_string(),
        title,
        summary: summary_text,
        project_dir: summary.and_then(|s| s.project_dir.clone()),
        created_at,
        last_active_at,
        source_path: Some(path.to_string_lossy().to_string()),
        resume_command: is_cli.then(|| {
            crate::session_manager::resume::agy_resume_command_for_home(
                home,
                session_id,
                cfg!(windows),
            )
        }),
    })
}

fn scan_gemini_cli_sessions(gemini_dir: &Path) -> Vec<SessionMeta> {
    let tmp_dir = gemini_dir.join("tmp");
    if !tmp_dir.exists() {
        return Vec::new();
    }

    let mut sessions = Vec::new();

    // Iterate over project directories: tmp/<project_name>/chats/session-*.json
    let project_dirs = match std::fs::read_dir(&tmp_dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };

    for entry in project_dirs.flatten() {
        let chats_dir = entry.path().join("chats");
        if !chats_dir.is_dir() {
            continue;
        }

        let chat_files = match std::fs::read_dir(&chats_dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };

        let project_root_file = entry.path().join(".project_root");
        let project_dir = std::fs::read_to_string(project_root_file).ok();

        for file_entry in chat_files.flatten() {
            let path = file_entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Some(meta) = parse_session(&path) {
                sessions.push(SessionMeta {
                    project_dir: project_dir.clone(),
                    ..meta
                });
            }
        }
    }

    sessions
}

pub fn load_messages(path: &Path) -> Result<Vec<SessionMessage>, String> {
    if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
        return load_antigravity_messages(path);
    }

    let data = std::fs::read_to_string(path).map_err(|e| format!("Failed to read session: {e}"))?;
    let value: Value =
        serde_json::from_str(&data).map_err(|e| format!("Failed to parse session JSON: {e}"))?;

    let messages = value
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| "No messages array found".to_string())?;

    let mut result = Vec::new();
    for msg in messages {
        let role = match msg.get("type").and_then(Value::as_str) {
            Some("gemini") => "assistant",
            Some("user") => "user",
            Some("info") | Some("error") => continue,
            Some(_) | None => continue,
        };

        // Gemini content may be a plain string or an array of {text: ...} objects
        let mut content = match msg.get("content") {
            Some(Value::String(s)) => s.to_string(),
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };

        // Append tool call names from the optional toolCalls array
        if let Some(Value::Array(calls)) = msg.get("toolCalls") {
            for call in calls {
                if let Some(name) = call.get("name").and_then(Value::as_str) {
                    if !content.is_empty() {
                        content.push('\n');
                    }
                    content.push_str(&format!("[Tool: {name}]"));
                }
            }
        }

        if content.trim().is_empty() {
            continue;
        }

        let ts = msg.get("timestamp").and_then(parse_timestamp_to_ms);

        result.push(SessionMessage {
            role: role.to_string(),
            content,
            ts,
        });
    }

    Ok(result)
}

fn load_antigravity_messages(path: &Path) -> Result<Vec<SessionMessage>, String> {
    let file = File::open(path).map_err(|e| format!("Failed to read Antigravity transcript: {e}"))?;
    let reader = BufReader::new(file);
    let mut result = Vec::new();

    for line in reader.lines() {
        let line = line.map_err(|e| format!("Failed to read Antigravity transcript line: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let ts = value.get("created_at").and_then(parse_timestamp_to_ms);
        match value.get("type").and_then(Value::as_str) {
            Some("USER_INPUT") => {
                let raw = value.get("content").and_then(Value::as_str).unwrap_or("");
                let content = extract_user_request(raw);
                if !content.trim().is_empty() {
                    result.push(SessionMessage {
                        role: "user".to_string(),
                        content,
                        ts,
                    });
                }
            }
            Some("PLANNER_RESPONSE") => {
                let mut content = value
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();

                if let Some(Value::Array(calls)) = value.get("tool_calls") {
                    for call in calls {
                        if let Some(name) = call.get("name").and_then(Value::as_str) {
                            if !content.is_empty() {
                                content.push('\n');
                            }
                            content.push_str(&format!("[Tool: {name}]"));
                        }
                    }
                }

                if !content.trim().is_empty() {
                    result.push(SessionMessage {
                        role: "assistant".to_string(),
                        content,
                        ts,
                    });
                }
            }
            _ => continue,
        }
    }

    Ok(result)
}

pub(crate) fn is_antigravity_transcript_path(path: &Path) -> bool {
    let mut rev = path.components().rev();
    matches!(
        (rev.next(), rev.next(), rev.next()),
        (
            Some(Component::Normal(file)),
            Some(Component::Normal(logs)),
            Some(Component::Normal(sysgen)),
        ) if file == "transcript.jsonl" && logs == "logs" && sysgen == ".system_generated"
    )
}

fn antigravity_session_id_from_path(path: &Path) -> Option<String> {
    if !is_antigravity_transcript_path(path) {
        return None;
    }
    path.parent()?
        .parent()?
        .parent()?
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
}

pub fn delete_session(_root: &Path, path: &Path, session_id: &str) -> Result<bool, String> {
    if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
        let actual_id = antigravity_session_id_from_path(path).ok_or_else(|| {
            format!(
                "Invalid Antigravity transcript path: {}",
                path.display()
            )
        })?;
        if actual_id != session_id {
            return Err(format!(
                "Antigravity session ID mismatch: expected {session_id}, found {actual_id}"
            ));
        }
        std::fs::remove_file(path).map_err(|e| {
            format!(
                "Failed to delete Antigravity transcript {}: {e}",
                path.display()
            )
        })?;
        return Ok(true);
    }

    let meta = parse_session(path).ok_or_else(|| {
        format!(
            "Failed to parse Gemini session metadata: {}",
            path.display()
        )
    })?;

    if meta.session_id != session_id {
        return Err(format!(
            "Gemini session ID mismatch: expected {session_id}, found {}",
            meta.session_id
        ));
    }

    std::fs::remove_file(path).map_err(|e| {
        format!(
            "Failed to delete Gemini session file {}: {e}",
            path.display()
        )
    })?;

    Ok(true)
}

fn parse_session(path: &Path) -> Option<SessionMeta> {
    let data = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&data).ok()?;

    let session_id = value.get("sessionId").and_then(Value::as_str)?.to_string();

    let created_at = value.get("startTime").and_then(parse_timestamp_to_ms);
    let last_active_at = value.get("lastUpdated").and_then(parse_timestamp_to_ms);

    // Derive title from first user message
    let title = value
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|msgs| {
            msgs.iter()
                .find(|m| m.get("type").and_then(Value::as_str) == Some("user"))
                .and_then(|m| m.get("content").and_then(Value::as_str))
                .filter(|s| !s.trim().is_empty())
                .map(|s| truncate_summary(s, 160))
        });

    let source_path = path.to_string_lossy().to_string();

    Some(SessionMeta {
        provider_id: PROVIDER_ID.to_string(),
        session_id: session_id.clone(),
        title: title.clone(),
        summary: title,
        project_dir: None, // (optionally) populated later
        created_at,
        last_active_at: last_active_at.or(created_at),
        source_path: Some(source_path),
        resume_command: Some(format!("gemini --resume {session_id}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn delete_session_removes_json_file() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("session-2026-03-06T10-17-test.json");
        std::fs::write(
            &path,
            r#"{
              "sessionId": "gemini-session-123",
              "startTime": "2026-03-06T10:17:58.000Z",
              "lastUpdated": "2026-03-06T10:20:00.000Z",
              "messages": [
                {
                  "id": "msg-1",
                  "timestamp": "2026-03-06T10:17:58.000Z",
                  "type": "user",
                  "content": "hello"
                }
              ]
            }"#,
        )
        .expect("write session");

        delete_session(temp.path(), &path, "gemini-session-123").expect("delete session");

        assert!(!path.exists());
    }

    #[test]
    fn load_messages_handles_array_content() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("session.json");
        std::fs::write(
            &path,
            r#"{
              "sessionId": "test",
              "messages": [
                {"id":"1","timestamp":"2026-03-06T10:00:00Z","type":"user","content":[{"text":"hello"}]},
                {"id":"2","timestamp":"2026-03-06T10:00:01Z","type":"gemini","content":"world"},
                {"id":"3","timestamp":"2026-03-06T10:00:02Z","type":"info","content":"system info"},
                {"id":"4","timestamp":"2026-03-06T10:00:03Z","type":"error","content":"MCP ERROR"}
              ]
            }"#,
        )
        .expect("write");

        let msgs = load_messages(&path).expect("load");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].content, "hello");
        assert_eq!(msgs[1].role, "assistant");
        assert_eq!(msgs[1].content, "world");
    }

    #[test]
    fn load_messages_includes_tool_calls() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("session.json");
        std::fs::write(
            &path,
            r#"{
              "sessionId": "test",
              "messages": [
                {"id":"1","timestamp":"2026-03-10T08:24:50Z","type":"gemini","content":"","toolCalls":[{"id":"call_1","name":"web_search","args":{"query":"test"}}]},
                {"id":"2","timestamp":"2026-03-10T08:25:00Z","type":"gemini","content":"Here are the results.","toolCalls":[{"id":"call_2","name":"web_fetch","args":{"url":"http://example.com"}}]}
              ]
            }"#,
        )
        .expect("write");

        let msgs = load_messages(&path).expect("load");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "assistant");
        assert!(msgs[0].content.contains("[Tool: web_search]"));
        assert_eq!(msgs[1].role, "assistant");
        assert!(msgs[1].content.contains("Here are the results."));
        assert!(msgs[1].content.contains("[Tool: web_fetch]"));
    }

    #[test]
    fn scan_sessions_reads_antigravity_cli_and_desktop_with_sqlite_metadata() {
        let temp = tempdir().expect("tempdir");
        let gemini_dir = temp.path();

        // Create antigravity-cli session + conversation_summaries.db
        let cli_root = gemini_dir.join("antigravity-cli");
        let cli_id = "11111111-1111-4111-8111-111111111111";
        let cli_logs = cli_root
            .join("brain")
            .join(cli_id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&cli_logs).expect("create cli logs dir");
        std::fs::write(
            cli_logs.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-01T10:00:00Z","content":"<USER_REQUEST>\nCheck agy history\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\ntime\n</ADDITIONAL_METADATA>"}"#,
                "\n",
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T10:00:05Z","content":"Done checking.","tool_calls":[{"name":"run_command"}]}"#,
                "\n"
            ),
        )
        .expect("write cli transcript");

        let db_path = cli_root.join("conversation_summaries.db");
        let conn = Connection::open(&db_path).expect("open db");
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT '',
                workspace_uris TEXT NOT NULL DEFAULT '',
                last_modified_time TEXT NOT NULL DEFAULT '',
                last_user_input_time TEXT NOT NULL DEFAULT ''
            );",
        )
        .expect("create table");
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            [
                cli_id,
                "AGY Session Title",
                "Check agy history",
                r#"["file:///Users/agnet/my-proj"]"#,
                "2026-12-01 10:00:06+00:00",
                "2026-12-01 10:00:00+00:00",
            ],
        )
        .expect("insert summary");
        drop(conn);

        // Create antigravity desktop session (and verify duplicate CLI ID is deduplicated)
        let desktop_root = gemini_dir.join("antigravity");
        let desktop_id = "22222222-2222-4222-8222-222222222222";
        for id in [cli_id, desktop_id] {
            let logs = desktop_root
                .join("brain")
                .join(id)
                .join(".system_generated")
                .join("logs");
            std::fs::create_dir_all(&logs).expect("create desktop logs dir");
            std::fs::write(
                logs.join("transcript.jsonl"),
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-01T11:00:00Z","content":"<USER_REQUEST>\nDesktop prompt\n</USER_REQUEST>"}"#,
            )
            .expect("write desktop transcript");
        }

        let sessions = scan_sessions_from_gemini_dir(gemini_dir);
        assert_eq!(sessions.len(), 2);

        let cli_meta = sessions
            .iter()
            .find(|s| s.session_id == cli_id)
            .expect("cli session");
        assert_eq!(cli_meta.provider_id, "gemini");
        assert_eq!(cli_meta.title.as_deref(), Some("Check agy history"));
        assert_eq!(cli_meta.summary.as_deref(), Some("AGY Session Title"));
        assert_eq!(cli_meta.project_dir.as_deref(), Some("/Users/agnet/my-proj"));
        assert_eq!(
            cli_meta.resume_command.as_deref(),
            Some("agy --resume 11111111-1111-4111-8111-111111111111")
        );

        let desktop_meta = sessions
            .iter()
            .find(|s| s.session_id == desktop_id)
            .expect("desktop session");
        assert_eq!(desktop_meta.title.as_deref(), Some("Desktop prompt"));
        assert_eq!(desktop_meta.resume_command, None);
    }

    #[test]
    fn load_messages_parses_antigravity_transcript_and_skips_internal_entries() {
        let temp = tempdir().expect("tempdir");
        let path = temp.path().join("transcript.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-01T10:00:00Z","content":"<USER_REQUEST>\nHello AGY\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nmeta\n</ADDITIONAL_METADATA>"}"#,
                "\n",
                r#"{"step_index":1,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-12-01T10:00:01Z","content":"raw tool output"}"#,
                "\n",
                r#"{"step_index":2,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-01T10:00:02Z","content":"system wakeup"}"#,
                "\n",
                r#"{"step_index":3,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"2026-12-01T10:00:03Z","error":"transient error"}"#,
                "\n",
                r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T10:00:04Z","content":"Hi there!","tool_calls":[{"name":"read_file"}]}"#,
                "\n"
            ),
        )
        .expect("write transcript");

        let msgs = load_messages(&path).expect("load antigravity messages");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].content, "Hello AGY");
        assert_eq!(msgs[1].role, "assistant");
        assert_eq!(msgs[1].content, "Hi there!\n[Tool: read_file]");
    }

    #[test]
    fn delete_session_removes_antigravity_transcript_and_validates_id() {
        let temp = tempdir().expect("tempdir");
        let session_id = "11111111-1111-4111-8111-111111111111";
        let logs = temp
            .path()
            .join(session_id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).expect("create logs dir");
        let transcript = logs.join("transcript.jsonl");
        std::fs::write(&transcript, "{}\n").expect("write transcript");

        let err = delete_session(temp.path(), &transcript, "wrong-id")
            .expect_err("expected session ID mismatch");
        assert!(err.contains("mismatch"));
        assert!(transcript.exists());

        assert!(delete_session(temp.path(), &transcript, session_id).expect("delete transcript"));
        assert!(!transcript.exists());
    }
}
