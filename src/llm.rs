//! Pluggable AI Engine & Cluster-Lang Prompt Compiler (`Part 5`).
//!
//! Supports OpenAI-compatible APIs (OpenAI, Ollama, vLLM, local `clm`), Anthropic Messages API,
//! Google Gemini API, scripted mock mode (for deterministic unit/CI tests), and offline handoff.

use std::collections::VecDeque;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub const CLUSTER_SYNTAX_GUIDE: &str = r#"Cluster Language (.cl) Strict Specification:
1. Indentation-based Pythonic syntax (4 spaces). Colon ends headers: `fn`, `model`, `enum`, `contract`, `impl`, `if`, `elif`, `else`, `while`, `for`, `match`, `case`, `unsafe:`.
2. Imports use quoted string paths at top of file: `import "std/json"`, `import "std/http"`, `import "my_mod"`. NEVER use dotted Python syntax like `import std.json`.
3. Types: `int`, `i32`, `i64`, `u64`, `float`, `bool`, `string`, `ptr`, `vector[T]`, `dict[K, V]`, `set[T]`, `Option[T]`, `Result[T, E]`.
4. Variable declarations: prefer `name := expr` or `name: Type := expr` (variables declared with `:=` can be reassigned; avoid unused `let mut` to prevent W003).
5. Ownership & borrowing: `&x` / `&mut x` in parameters (`fn f(&items: vector[string]) -> int:`); methods take `&self` (`fn get(&self) -> int:`).
6. Loops: ALWAYS use multi-line indented `while cond:` or `for x in vec:` blocks. NEVER put `stmt1; stmt2` on one line after `while cond:`.
7. Strings: Double quotes `"..."` interpolate `{expr}`! When emitting literal `{` or `}`, build with `chr(123)` / `chr(125)`.
8. Data types:
   - `model Name:\n    field: int` constructed with keyword args: `Name(field=42)`.
   - `enum Res:\n    Ok(val: int)\n    Err(msg: string)` matched via `match r:\n    case Ok(v):\n        ...\n    case Err(e):\n        ...`.
9. No Python `try`/`except`/`raise`, no `def`/`class`/`importlib`. Return `Result[T, string]` or sentinel values (`-1`, `""`).
10. Output pure Cluster code only, fenced inside ```cl ... ```."#;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LlmProvider {
    OpenAi,
    Anthropic,
    Gemini,
    LocalOpenAi,
    Mock,
    Offline,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LlmConfig {
    pub provider: LlmProvider,
    pub model: String,
    pub endpoint: String,
    pub api_key: String,
    pub timeout_secs: u64,
    pub temperature: f32,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl LlmConfig {
    /// Resolve AI backend from environment variables cleanly.
    pub fn from_env() -> Self {
        let mode = std::env::var("CLUSTER_ANYTHING_LLM_MODE")
            .or_else(|_| std::env::var("CLUSTER_ANYTHING_LLM_PROVIDER"))
            .unwrap_or_default()
            .to_ascii_lowercase();

        if mode == "mock" {
            return Self {
                provider: LlmProvider::Mock,
                model: "mock-cluster-v1".into(),
                endpoint: String::new(),
                api_key: String::new(),
                timeout_secs: 15,
                temperature: 0.0,
            };
        }
        if mode == "offline" || mode == "agent" {
            return Self {
                provider: LlmProvider::Offline,
                model: "offline".into(),
                endpoint: String::new(),
                api_key: String::new(),
                timeout_secs: 15,
                temperature: 0.0,
            };
        }

        if let Ok(url) = std::env::var("CLUSTER_ANYTHING_LLM_URL") {
            let model = std::env::var("CLUSTER_ANYTHING_MODEL")
                .unwrap_or_else(|_| "qwen2.5-coder:14b".into());
            let api_key = std::env::var("CLUSTER_ANYTHING_LLM_KEY")
                .or_else(|_| std::env::var("OPENAI_API_KEY"))
                .unwrap_or_default();
            return Self {
                provider: LlmProvider::LocalOpenAi,
                model,
                endpoint: url,
                api_key,
                timeout_secs: 120,
                temperature: 0.1,
            };
        }

        if (mode == "anthropic" || mode.is_empty())
            && let Ok(key) = std::env::var("ANTHROPIC_API_KEY")
            && !key.trim().is_empty()
        {
            return Self {
                provider: LlmProvider::Anthropic,
                model: std::env::var("CLUSTER_ANYTHING_MODEL")
                    .unwrap_or_else(|_| "claude-3-7-sonnet-latest".into()),
                endpoint: "https://api.anthropic.com/v1/messages".into(),
                api_key: key,
                timeout_secs: 120,
                temperature: 0.1,
            };
        }

        if (mode == "gemini" || mode.is_empty())
            && let Ok(key) = std::env::var("GEMINI_API_KEY")
            && !key.trim().is_empty()
        {
            let model = std::env::var("CLUSTER_ANYTHING_MODEL")
                .unwrap_or_else(|_| "gemini-2.5-pro".into());
            return Self {
                provider: LlmProvider::Gemini,
                endpoint: format!(
                    "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
                ),
                model,
                api_key: key,
                timeout_secs: 120,
                temperature: 0.1,
            };
        }

        if (mode == "openai" || mode.is_empty())
            && let Ok(key) = std::env::var("OPENAI_API_KEY")
            && !key.trim().is_empty()
        {
            return Self {
                provider: LlmProvider::OpenAi,
                model: std::env::var("CLUSTER_ANYTHING_MODEL")
                    .unwrap_or_else(|_| "gpt-4.1".into()),
                endpoint: "https://api.openai.com/v1/chat/completions".into(),
                api_key: key,
                timeout_secs: 120,
                temperature: 0.1,
            };
        }

        Self {
            provider: LlmProvider::Offline,
            model: "offline".into(),
            endpoint: String::new(),
            api_key: String::new(),
            timeout_secs: 30,
            temperature: 0.0,
        }
    }

    pub fn is_live(&self) -> bool {
        !matches!(self.provider, LlmProvider::Offline)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LlmResponse {
    pub raw_text: String,
    pub cl_code: Option<String>,
    pub provider: LlmProvider,
}

static MOCK_QUEUE: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();
static MOCK_TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn mock_queue() -> &'static Mutex<VecDeque<String>> {
    MOCK_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Serialize unit tests that push into the global `MOCK_QUEUE` so parallel test threads never collide.
pub fn lock_mock_for_test() -> std::sync::MutexGuard<'static, ()> {
    MOCK_TEST_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Queue deterministic mock responses for unit/integration tests.
pub fn push_mock_response(resp: impl Into<String>) {
    mock_queue().lock().unwrap().push_back(resp.into());
}

pub fn clear_mock_responses() {
    mock_queue().lock().unwrap().clear();
}

/// Send a structured Cluster-focused completion request to the configured LLM backend.
pub fn complete(cfg: &LlmConfig, system: &str, user_prompt: &str) -> Result<LlmResponse> {
    match cfg.provider {
        LlmProvider::Mock => {
            let reply = mock_queue()
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| "```cl\nfn mock_ready() -> int:\n    return 1\n```".into());
            Ok(LlmResponse {
                cl_code: extract_code_block(&reply, &["cl", "cluster", "zk"]),
                raw_text: reply,
                provider: LlmProvider::Mock,
            })
        }
        LlmProvider::Offline => bail!(
            "No live AI provider configured (set OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY, \
             or CLUSTER_ANYTHING_LLM_URL, or use --llm-mode offline/mock)."
        ),
        LlmProvider::OpenAi | LlmProvider::LocalOpenAi => {
            let body = build_openai_payload(cfg, system, user_prompt);
            let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
            if !cfg.api_key.is_empty() {
                headers.push(("Authorization".into(), format!("Bearer {}", cfg.api_key)));
            }
            let raw_json = post_json(&cfg.endpoint, &headers, &body, cfg.timeout_secs)?;
            let parsed: serde_json::Value = serde_json::from_str(&raw_json)
                .context("parsing OpenAI-compatible JSON response")?;
            let text = parsed["choices"][0]["message"]["content"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("missing choices[0].message.content in {raw_json}"))?
                .to_string();
            Ok(LlmResponse {
                cl_code: extract_code_block(&text, &["cl", "cluster", "zk"]),
                raw_text: text,
                provider: cfg.provider,
            })
        }
        LlmProvider::Anthropic => {
            let body = build_anthropic_payload(cfg, system, user_prompt);
            let headers = vec![
                ("Content-Type".into(), "application/json".into()),
                ("x-api-key".into(), cfg.api_key.clone()),
                ("anthropic-version".into(), "2023-06-01".into()),
            ];
            let raw_json = post_json(&cfg.endpoint, &headers, &body, cfg.timeout_secs)?;
            let parsed: serde_json::Value =
                serde_json::from_str(&raw_json).context("parsing Anthropic JSON response")?;
            let text = parsed["content"][0]["text"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("missing content[0].text in {raw_json}"))?
                .to_string();
            Ok(LlmResponse {
                cl_code: extract_code_block(&text, &["cl", "cluster", "zk"]),
                raw_text: text,
                provider: cfg.provider,
            })
        }
        LlmProvider::Gemini => {
            let body = build_gemini_payload(system, user_prompt);
            let url = format!("{}?key={}", cfg.endpoint, cfg.api_key);
            let headers = vec![("Content-Type".into(), "application/json".into())];
            let raw_json = post_json(&url, &headers, &body, cfg.timeout_secs)?;
            let parsed: serde_json::Value =
                serde_json::from_str(&raw_json).context("parsing Gemini JSON response")?;
            let text = parsed["candidates"][0]["content"]["parts"][0]["text"]
                .as_str()
                .ok_or_else(|| {
                    anyhow::anyhow!("missing candidates[0].content.parts[0].text in {raw_json}")
                })?
                .to_string();
            Ok(LlmResponse {
                cl_code: extract_code_block(&text, &["cl", "cluster", "zk"]),
                raw_text: text,
                provider: cfg.provider,
            })
        }
    }
}

pub fn build_openai_payload(cfg: &LlmConfig, system: &str, user_prompt: &str) -> String {
    serde_json::json!({
        "model": cfg.model,
        "temperature": cfg.temperature,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user_prompt }
        ]
    })
    .to_string()
}

pub fn build_anthropic_payload(cfg: &LlmConfig, system: &str, user_prompt: &str) -> String {
    serde_json::json!({
        "model": cfg.model,
        "max_tokens": 8192,
        "temperature": cfg.temperature,
        "system": system,
        "messages": [
            { "role": "user", "content": user_prompt }
        ]
    })
    .to_string()
}

pub fn build_gemini_payload(system: &str, user_prompt: &str) -> String {
    serde_json::json!({
        "systemInstruction": { "parts": [{ "text": system }] },
        "contents": [
            { "role": "user", "parts": [{ "text": user_prompt }] }
        ]
    })
    .to_string()
}

fn post_json(
    url: &str,
    headers: &[(String, String)],
    payload: &str,
    timeout_secs: u64,
) -> Result<String> {
    let mut cmd = Command::new("curl");
    cmd.args([
        "-sS",
        "-f",
        "--max-time",
        &timeout_secs.to_string(),
        "-X",
        "POST",
    ]);
    for (k, v) in headers {
        cmd.arg("-H").arg(format!("{k}: {v}"));
    }
    cmd.args(["--data-binary", "@-", url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().context("launching curl for LLM request")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "LLM HTTP request to {url} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Extract a fenced code block (preferring matching language tags like `cl`, `cluster`, `zk`).
pub fn extract_code_block(text: &str, preferred_langs: &[&str]) -> Option<String> {
    let mut blocks: Vec<(String, String)> = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if let Some(tag) = trimmed.strip_prefix("```") {
            let lang = tag.trim().to_ascii_lowercase();
            let mut buf = String::new();
            for inner in lines.by_ref() {
                if inner.trim().starts_with("```") {
                    break;
                }
                buf.push_str(inner);
                buf.push('\n');
            }
            blocks.push((lang, buf));
        }
    }
    for pref in preferred_langs {
        if let Some((_, body)) = blocks.iter().find(|(l, _)| l == pref) {
            return Some(body.clone());
        }
    }
    blocks.into_iter().next().map(|(_, b)| b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_provider_payloads_and_extracts_fenced_cl() {
        let cfg = LlmConfig {
            provider: LlmProvider::OpenAi,
            model: "gpt-4.1".into(),
            endpoint: "https://api.openai.com/v1/chat/completions".into(),
            api_key: "sk-test".into(),
            timeout_secs: 60,
            temperature: 0.1,
        };
        let oa = build_openai_payload(&cfg, "sys", "usr");
        let v1: serde_json::Value = serde_json::from_str(&oa).unwrap();
        assert_eq!(v1["model"], "gpt-4.1");
        assert_eq!(v1["messages"][1]["content"], "usr");

        let ant = build_anthropic_payload(&cfg, "sys", "usr");
        let v2: serde_json::Value = serde_json::from_str(&ant).unwrap();
        assert_eq!(v2["system"], "sys");

        let gem = build_gemini_payload("sys", "usr");
        let v3: serde_json::Value = serde_json::from_str(&gem).unwrap();
        assert_eq!(v3["contents"][0]["parts"][0]["text"], "usr");

        let reply = "Here is the code:\n```cl\nfn add(a: int, b: int) -> int:\n    return a + b\n```\n";
        let code = extract_code_block(reply, &["cl", "cluster"]).unwrap();
        assert!(code.contains("fn add(a: int, b: int) -> int:"));
    }

    #[test]
    fn mock_queue_delivers_deterministic_responses() {
        let _guard = lock_mock_for_test();
        clear_mock_responses();
        push_mock_response("```cl\nfn ping() -> int:\n    return 77\n```");
        let cfg = LlmConfig {
            provider: LlmProvider::Mock,
            model: "mock".into(),
            endpoint: String::new(),
            api_key: String::new(),
            timeout_secs: 10,
            temperature: 0.0,
        };
        let resp = complete(&cfg, CLUSTER_SYNTAX_GUIDE, "write ping").unwrap();
        assert!(resp.cl_code.unwrap().contains("return 77"));
    }
}
