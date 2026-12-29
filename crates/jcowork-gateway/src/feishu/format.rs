//! Both Feishu transports send msg_type=text. Convert presentation syntax once,
//! before persisting the assistant reply in the conversation.
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

fn card_lines(node: &Value, out: &mut Vec<String>) {
    for key in [
        "title",
        "speech",
        "label",
        "text",
        "description",
        "value",
        "unit",
    ] {
        match &node[key] {
            Value::String(s) if !s.is_empty() => out.push(s.clone()),
            Value::Number(n) => out.push(n.to_string()),
            _ => {}
        }
    }
    for key in [
        "root", "props", "children", "items", "options", "stats", "fields",
    ] {
        match &node[key] {
            Value::Object(_) => card_lines(&node[key], out),
            Value::Array(items) => {
                for item in items {
                    card_lines(item, out);
                }
            }
            _ => {}
        }
    }
}

fn block_text(lang: &str, body: &str) -> String {
    if let Ok(card) = serde_json::from_str::<Value>(body) {
        if lang.eq_ignore_ascii_case("a2ui") || card["root"]["component"].is_string() {
            let mut lines = Vec::new();
            card_lines(&card, &mut lines);
            return lines
                .iter()
                .map(|s| prose(s))
                .collect::<Vec<_>>()
                .join("\n");
        }
    }
    if lang.eq_ignore_ascii_case("a2ui") {
        return String::new();
    }
    body.to_owned()
}

fn prose(line: &str) -> String {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:#{1,6}\s+|>\s*)+").unwrap());
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!?\[([^\]]*)\]\(([^)]+)\)").unwrap());
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)</?[a-z][a-z0-9-]*(?:\s[^>]*)?/?>").unwrap());
    static STYLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\*\*([^*\s](?:[^*]*[^*\s])?)\*\*|~~([^~]+)~~|`([^`]+)`|\*([^*\s](?:[^*]*[^*\s])?)\*",
        )
        .unwrap()
    });
    let line = PREFIX.replace(line.trim(), "");
    let line = LINK.replace_all(&line, "$1（$2）");
    let line = TAG.replace_all(&line, "");
    let line = STYLE.replace_all(&line, "$1$2$3$4");
    if let Some(item) = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))
    {
        return format!("• {item}");
    }
    if line.starts_with('|') && line.ends_with('|') {
        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.iter().all(|s| s.trim_matches([':', '-']).is_empty()) {
            return String::new();
        }
        return cells.join("　");
    }
    line.into_owned()
}

pub(super) fn plain_text(raw: &str) -> String {
    let mut lines = Vec::new();
    let mut fence = None;
    let mut body = Vec::new();
    let raw = block_text("", raw.trim());
    for line in raw.lines() {
        if let Some(lang) = line.trim().strip_prefix("```") {
            if let Some(open) = fence.take() {
                lines.push(block_text(open, &body.join("\n")));
                body.clear();
            } else {
                fence = Some(lang.trim());
            }
        } else if fence.is_some() {
            body.push(line);
        } else {
            lines.push(prose(line));
        }
    }
    if let Some(open) = fence {
        lines.push(block_text(open, &body.join("\n")));
    }
    let text = lines.join("\n");
    if text.trim().is_empty() {
        return "这条回复无法在飞书中显示，请重试。".into();
    }
    text.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_for_text_message() {
        let text = plain_text(
            "## **计划**\n- [资料](https://example.org)\n|项目|进度|\n|:---|---:|\n|学习|50%|\n<b>完成</b>",
        );
        assert_eq!(
            text,
            "计划\n• 资料（https://example.org）\n项目　进度\n\n学习　50%\n完成"
        );
        assert_eq!(plain_text("```rust\nlet a = 2 * 3;\n```"), "let a = 2 * 3;");
    }

    #[test]
    fn extracts_visible_content_only() {
        let card = r#"{"title":"安排","root":{"component":"option-list","props":{"items":[{"title":"周六","action":"private"}]}}}"#;
        for input in [card.to_string(), format!("```a2ui\n{card}\n```")] {
            assert_eq!(plain_text(&input), "安排\n周六");
        }
        assert_eq!(plain_text("结果\n```a2ui\n{"), "结果");
        assert!(!plain_text("```a2ui\n{").is_empty());
    }

    #[tokio::test]
    async fn sends_only_text_to_feishu() -> anyhow::Result<()> {
        use axum::{Json, Router, routing::post};
        use serde_json::json;
        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"tenant_access_token":"mock","expire":7200})) }),
            )
            .route(
                "/open-apis/im/v1/messages/test/reply",
                post(|Json(payload): Json<Value>| async move {
                    assert_eq!(payload["msg_type"], "text");
                    let content: Value =
                        serde_json::from_str(payload["content"].as_str().unwrap()).unwrap();
                    assert_eq!(content, json!({"text":"计划\n• 周六"}));
                    Json(json!({"code":0}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = super::super::FeishuClient::with_base_url("mock".into(), "mock".into(), url);
        let result = client
            .reply_message("test", &plain_text("## 计划\n- **周六**"))
            .await;
        server.abort();
        result
    }
}
