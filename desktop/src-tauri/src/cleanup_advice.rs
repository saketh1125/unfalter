use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use reqwest::header::HeaderValue;
use reqwest::{Client, RequestBuilder, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use unfalter_cli::dashboard::cleanup::CleanupPreview;

const MAX_RESPONSE: usize = 64 * 1024;
const FORMAT: &str = "Rank sensible cleanup categories using only the supplied aggregates. Each is independently optional. Mention the impact of rebuilding a cache or the need to close its app when relevant. Never invent filenames, apps, sizes, commands, or instructions to delete anything outside these categories. Return only JSON as {\"recommendations\":[{\"id\":\"a supplied category id\",\"reason\":\"a short reason\"}]}. Return up to six entries.";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Protocol {
    OpenAi,
    Anthropic,
    Gemini,
}

#[derive(Deserialize)]
pub(super) struct Provider {
    protocol: Protocol,
    base_url: String,
    model: String,
    api_key: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Recommendation {
    id: String,
    reason: String,
}

#[derive(Deserialize)]
struct Advice {
    recommendations: Vec<Recommendation>,
}

#[tauri::command]
pub(super) async fn analyze_cleanup(
    window: WebviewWindow,
    scan_id: u32,
    provider: Provider,
) -> Result<Vec<Recommendation>, &'static str> {
    let preview = window
        .state::<super::actions::CleanupState>()
        .advice_preview(scan_id)?;
    recommend(provider, &preview).await
}

async fn recommend(
    provider: Provider,
    preview: &CleanupPreview,
) -> Result<Vec<Recommendation>, &'static str> {
    let eligible: Vec<_> = preview
        .groups
        .iter()
        .filter(|group| group.files > 0)
        .collect();
    if eligible.is_empty() {
        return Err("The current scan has no eligible cleanup categories.");
    }
    let model = provider.model.trim();
    if model.is_empty() || model.len() > 200 || model.chars().any(char::is_control) {
        return Err("Enter the model ID from your provider.");
    }
    let url = endpoint(&provider.base_url, provider.protocol, model)?;
    let key = provider.api_key.trim();
    if key.len() > 4096 || (key.is_empty() && !is_loopback(&url)) {
        return Err("Enter an API key for the selected provider.");
    }

    let mut client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(40));
    if url.host_str() == Some("localhost") {
        client = client.resolve("localhost", SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
    }
    let client = client
        .build()
        .map_err(|_| "Unfalter could not initialize HTTPS.")?;
    let aggregates = json!({
        "partial_scan": preview.truncated,
        "categories": eligible.iter().map(|group| json!({
            "id": group.id, "label": group.label, "eligible_bytes": group.bytes, "eligible_files": group.files
        })).collect::<Vec<_>>(),
    });
    let prompt = format!("{FORMAT}\n\n{aggregates}");
    let openai_host = url.host_str() == Some("api.openai.com");
    let request = client.post(url);
    let request = match provider.protocol {
        Protocol::OpenAi => {
            let mut body = json!({"model":model,"messages":[{"role":"user","content":prompt}],"stream":false});
            body[if openai_host { "max_completion_tokens" } else { "max_tokens" }] = json!(800);
            let request = if key.is_empty() { request } else { request.bearer_auth(key) };
            request.json(&body)
        }
        Protocol::Anthropic => with_key(request, "x-api-key", key)?
            .header("anthropic-version", "2023-06-01")
            .json(&json!({"model":model,"max_tokens":800,"messages":[{"role":"user","content":prompt}]})),
        Protocol::Gemini => with_key(request, "x-goog-api-key", key)?
            .json(&json!({"contents":[{"parts":[{"text":prompt}]}],"generationConfig":{"responseMimeType":"application/json","maxOutputTokens":1024}})),
    };

    let mut response = request
        .send()
        .await
        .map_err(|_| "The AI endpoint could not be reached or timed out.")?;
    if !response.status().is_success() {
        return Err(match response.status().as_u16() {
            401 | 403 => "The provider rejected the API key or model access.",
            429 => "The provider reached a rate or quota limit.",
            _ => {
                "The provider rejected this request. Check the base URL, model ID, and API format."
            }
        });
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "The AI response did not finish.")?
    {
        if chunk.len() > MAX_RESPONSE - body.len() {
            return Err("The AI response was too large.");
        }
        body.extend_from_slice(&chunk);
    }
    let response: Value = serde_json::from_slice(&body)
        .map_err(|_| "The provider returned an unreadable response.")?;
    let advice = match provider.protocol {
        Protocol::OpenAi => "/choices/0/message/content",
        Protocol::Anthropic => "/content/0/text",
        Protocol::Gemini => "/candidates/0/content/parts/0/text",
    };
    let text = response
        .pointer(advice)
        .and_then(Value::as_str)
        .ok_or("The provider returned no written advice.")?;
    parse_advice(text, eligible.into_iter().map(|group| group.id.as_str()))
}

fn with_key(
    request: RequestBuilder,
    name: &'static str,
    key: &str,
) -> Result<RequestBuilder, &'static str> {
    if key.is_empty() {
        return Ok(request);
    }
    let mut key =
        HeaderValue::from_str(key).map_err(|_| "The API key contains invalid characters.")?;
    key.set_sensitive(true);
    Ok(request.header(name, key))
}

fn is_loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    })
}

fn endpoint(base: &str, protocol: Protocol, model: &str) -> Result<Url, &'static str> {
    let mut url = Url::parse(base.trim()).map_err(|_| "Enter a valid API base URL.")?;
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || url.scheme() == "http" && is_loopback(&url))
    {
        return Err(
            "Use an HTTPS base URL or local HTTP on localhost. Remove credentials and query parameters from the URL.",
        );
    }
    let mut path = url
        .path_segments_mut()
        .map_err(|_| "Enter a valid API base URL.")?;
    path.pop_if_empty();
    match protocol {
        Protocol::OpenAi => {
            path.extend(["chat", "completions"]);
        }
        Protocol::Anthropic => {
            path.push("messages");
        }
        Protocol::Gemini => {
            let model = model.strip_prefix("models/").unwrap_or(model);
            if model.is_empty()
                || !model
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            {
                return Err("Enter a Gemini model ID such as gemini-2.5-flash.");
            }
            path.extend(["models", &format!("{model}:generateContent")]);
        }
    }
    drop(path);
    Ok(url)
}

fn parse_advice<'a>(
    text: &str,
    eligible: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<Recommendation>, &'static str> {
    let text = text.trim();
    let text = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .and_then(|text| text.strip_suffix("```"))
        .unwrap_or(text);
    let mut advice: Advice = serde_json::from_str(text)
        .map_err(|_| "The model did not return the requested recommendation format.")?;
    let mut eligible: HashSet<_> = eligible.into_iter().collect();
    advice.recommendations.retain_mut(|item| {
        item.reason = item
            .reason
            .chars()
            .filter(|character| !character.is_control())
            .take(240)
            .collect();
        !item.reason.trim().is_empty() && eligible.remove(item.id.as_str())
    });
    advice.recommendations.truncate(6);
    Ok(advice.recommendations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use unfalter_cli::dashboard::cleanup::CleanupGroup;

    #[test]
    fn routes_formats_and_requires_tls_for_nonlocal_credentials() {
        assert_eq!(
            endpoint("https://example.com/edge/v1/", Protocol::OpenAi, "model")
                .unwrap()
                .as_str(),
            "https://example.com/edge/v1/chat/completions"
        );
        assert_eq!(
            endpoint("https://example.com/v1", Protocol::Anthropic, "model")
                .unwrap()
                .path(),
            "/v1/messages"
        );
        assert_eq!(
            endpoint(
                "https://example.com/v1beta",
                Protocol::Gemini,
                "models/gemini-test"
            )
            .unwrap()
            .path(),
            "/v1beta/models/gemini-test:generateContent"
        );
        assert!(endpoint("http://localhost:8080/v1", Protocol::OpenAi, "model").is_ok());
        assert!(endpoint("http://example.com/v1", Protocol::OpenAi, "model").is_err());
        assert!(endpoint("https://secret@example.com/v1", Protocol::OpenAi, "model").is_err());
        assert!(
            endpoint(
                "https://example.com/v1?key=secret",
                Protocol::OpenAi,
                "model"
            )
            .is_err()
        );
    }

    #[test]
    fn model_cannot_add_categories_outside_the_scan() {
        let advice = parse_advice(r#"{"recommendations":[{"id":"documents","reason":"Delete"},{"id":"cache","reason":"Rebuildable"},{"id":"cache","reason":"Duplicate"}]}"#, ["cache"]).unwrap();
        assert_eq!(advice.len(), 1);
        assert_eq!(advice[0].id, "cache");
    }

    #[test]
    fn loopback_provider_receives_only_the_eligible_category_summary() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("POST /v1/chat/completions "));
            let mut length = 0;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            let prompt = request["messages"][0]["content"].as_str().unwrap();
            let (_, summary) = prompt.rsplit_once("\n\n").unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(summary).unwrap(),
                json!({"partial_scan":true,"categories":[{"id":"cache","label":"App cache","eligible_bytes":100,"eligible_files":2}]})
            );
            let response = json!({"choices":[{"message":{"content":r#"{"recommendations":[{"id":"cache","reason":"Rebuildable cache"}]}"#}}]}).to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
        });
        let preview = CleanupPreview {
            groups: vec![CleanupGroup {
                id: "cache".into(),
                label: "App cache".into(),
                description: "never sent".into(),
                observed_bytes: 900,
                observed_files: 10,
                bytes: 100,
                files: 2,
            }],
            truncated: true,
            recovery_paths: vec!["private-recovery-path".into()],
        };
        let provider = Provider {
            protocol: Protocol::OpenAi,
            base_url: format!("http://{address}/v1"),
            model: "mock".into(),
            api_key: String::new(),
        };
        let result = tauri::async_runtime::block_on(recommend(provider, &preview)).unwrap();
        worker.join().unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].reason, "Rebuildable cache");
    }
}
