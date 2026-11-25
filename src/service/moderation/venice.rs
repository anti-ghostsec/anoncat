//! The AI service's chat API, as the moderation uses it: Venice by default,
//! or another OpenAI-compatible one (NanoGPT, or any base URL the admin
//! gives), chosen in the panel's settings.
//!
//! Requests leave through the server's own network, which is the VPN tunnel;
//! no address or name of this machine goes with them, only the API key and
//! what is being checked (see the README for what that can be). The user agent
//! is plain so it doesn't name the server software.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tuwunel_core::{Err, Result, err};

const VENICE: &str = "https://api.venice.ai/api/v1";
const NANOGPT: &str = "https://nano-gpt.com/api/v1";

/// The services the settings offer by name; "custom" takes a base URL.
pub(super) const SERVICES: [&str; 3] = ["venice", "nanogpt", "custom"];

/// Where requests go, and what that service understands.
pub(super) struct Api<'a> {
	pub client: &'a reqwest::Client,
	pub base: String,
	/// Venice: its own model details and request options.
	pub venice: bool,
}

impl<'a> Api<'a> {
	/// `service` is one of [`SERVICES`]; `custom_base` is used for "custom"
	/// and must be https.
	pub(super) fn new(client: &'a reqwest::Client, service: &str, custom_base: &str) -> Result<Self> {
		let base = match service {
			| "venice" => VENICE.to_owned(),
			| "nanogpt" => NANOGPT.to_owned(),
			| "custom" => {
				let base = custom_base.trim().trim_end_matches('/');
				if !base.starts_with("https://") {
					return Err!("The custom AI service's address must start with https://");
				}
				base.to_owned()
			},
			| other => return Err!("Unknown AI service {other:?}"),
		};

		Ok(Self { client, base, venice: service == "venice" })
	}
}
const TIMEOUT: Duration = Duration::from_secs(90);
const USER_AGENT: &str = "Mozilla/5.0";

/// One model Venice offers, as the settings page lists it.
#[derive(Clone, Debug, Serialize)]
pub struct Model {
	pub id: String,
	pub vision: bool,
	/// Venice's own picks: "default", "default_vision", ...
	pub traits: Vec<String>,
	/// USD per million input tokens.
	pub price_in: Option<f64>,
	/// Run by the service itself, which keeps nothing. The others are
	/// passed on to the company that makes them, which scans what it gets
	/// and keeps it by its own rules.
	pub private: bool,
}

/// Makers whose models the service only passes requests on to.
const PASSED_ON: [&str; 6] = ["claude", "gpt", "openai", "gemini", "grok", "anthropic"];

/// Whether a model id names one of the makers Venice only passes requests on
/// to.
pub(super) fn passed_on(id: &str) -> bool {
	let id = id.to_ascii_lowercase();
	PASSED_ON.iter().any(|maker| id.contains(maker))
}

/// Whether a model runs on the service itself: by the privacy it states, or,
/// where it states none, by not being one of the passed-on makers' models.
fn is_private(id: &str, spec: &Value) -> bool {
	match spec["privacy"].as_str() {
		| Some(privacy) => privacy.eq_ignore_ascii_case("private"),
		| None => !passed_on(id),
	}
}

/// The service's model list. Venice's needs no key; others may.
pub(super) async fn models(api: &Api<'_>, key: Option<&str>) -> Result<Vec<Model>> {
	let url = if api.venice {
		format!("{}/models?type=text", api.base)
	} else {
		format!("{}/models?detailed=true", api.base)
	};
	let mut req = api.client.get(url).header("User-Agent", USER_AGENT);
	if let Some(key) = key {
		req = req.bearer_auth(key);
	}
	let res = req
		.timeout(TIMEOUT)
		.send()
		.await
		.map_err(|e| err!("AI service unreachable: {e}"))?;

	let body: Value = res
		.json()
		.await
		.map_err(|e| err!("AI service model list unreadable: {e}"))?;

	let models = body["data"]
		.as_array()
		.into_iter()
		.flatten()
		.filter_map(|m| {
			if !api.venice {
				return other_model(m);
			}
			let spec = &m["model_spec"];
			Some(Model {
				id: m["id"].as_str()?.to_owned(),
				vision: spec["capabilities"]["supportsVision"]
					.as_bool()
					.unwrap_or(false),
				traits: spec["traits"]
					.as_array()
					.into_iter()
					.flatten()
					.filter_map(|t| t.as_str().map(ToOwned::to_owned))
					.collect(),
				price_in: spec["pricing"]["input"]["usd"].as_f64(),
				private: is_private(m["id"].as_str()?, spec),
			})
		})
		.collect();

	Ok(models)
}

/// A model from an OpenAI-compatible list. Such services pass requests on to
/// whoever hosts the model, so none counts as private: "auto" won't pick one,
/// and the admin chooses a model knowingly.
fn other_model(m: &Value) -> Option<Model> {
	let id = m["id"].as_str()?.to_owned();
	let modalities = |v: &Value| {
		v.as_array()
			.into_iter()
			.flatten()
			.any(|x| x.as_str() == Some("image"))
	};
	let vision = m["capabilities"]["vision"].as_bool().unwrap_or(false)
		|| modalities(&m["architecture"]["input_modalities"])
		|| modalities(&m["input_modalities"]);

	Some(Model { id, vision, traits: Vec::new(), price_in: None, private: false })
}

/// A chat message part: text, or an image as a data: URL.
pub(super) enum Part {
	Text(String),
	Image { mime: String, data: Vec<u8> },
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Turn {
	pub role: String,
	pub content: String,
}

/// Asks `model` with a system prompt and the user's parts; returns the reply
/// text.
pub(super) async fn chat(
	api: &Api<'_>,
	key: &str,
	model: &str,
	system: &str,
	history: &[Turn],
	parts: Vec<Part>,
) -> Result<String> {
	use base64::{Engine as _, engine::general_purpose::STANDARD};

	let content: Vec<Value> = parts
		.into_iter()
		.map(|part| match part {
			| Part::Text(text) => json!({ "type": "text", "text": text }),
			| Part::Image { mime, data } => json!({
				"type": "image_url",
				"image_url": { "url": format!("data:{mime};base64,{}", STANDARD.encode(data)) },
			}),
		})
		.collect();

	let mut messages = vec![json!({ "role": "system", "content": system })];
	messages.extend(
		history
			.iter()
			.filter(|t| matches!(t.role.as_str(), "user" | "assistant"))
			.map(|t| json!({ "role": t.role, "content": t.content })),
	);
	if !content.is_empty() {
		messages.push(json!({ "role": "user", "content": content }));
	}

	let mut body = json!({
		"model": model,
		"messages": messages,
		"temperature": 0,
	});
	if api.venice {
		body["venice_parameters"] = json!({
			"include_venice_system_prompt": false,
			"enable_web_search": "off",
			"strip_thinking_response": true,
		});
	}

	let res = api
		.client
		.post(format!("{}/chat/completions", api.base))
		.header("User-Agent", USER_AGENT)
		.bearer_auth(key)
		.json(&body)
		.timeout(TIMEOUT)
		.send()
		.await
		.map_err(|e| err!("AI service unreachable: {e}"))?;

	let status = res.status();
	let reply: Value = res
		.json()
		.await
		.map_err(|e| err!("AI service reply unreadable ({status}): {e}"))?;

	if !status.is_success() {
		let message = reply["error"]["message"]
			.as_str()
			.or_else(|| reply["error"].as_str())
			.unwrap_or("no detail");
		return Err!("AI service refused ({status}): {message}");
	}

	reply["choices"][0]["message"]["content"]
		.as_str()
		.map(strip_thinking)
		.ok_or_else(|| err!("AI service reply had no text"))
}

/// Drops a reasoning model's `<think>` block.
fn strip_thinking(text: &str) -> String {
	match text.rfind("</think>") {
		| Some(end) => text[end.saturating_add("</think>".len())..].trim().to_owned(),
		| None => text.trim().to_owned(),
	}
}

/// The JSON object in a reply that may wrap it in prose or a code fence.
pub(super) fn json_in(text: &str) -> Option<Value> {
	let start = text.find('{')?;
	let end = text.rfind('}')?;
	serde_json::from_str(text.get(start..=end)?).ok()
}

#[cfg(test)]
mod tests {
	use super::{json_in, strip_thinking};

	#[test]
	fn replies_are_read_through_fences_and_thinking() {
		let reply = strip_thinking("<think>hmm {no}</think>\n```json\n{\"flags\": []}\n```");
		assert_eq!(json_in(&reply), Some(serde_json::json!({ "flags": [] })));
		assert_eq!(json_in("nothing here"), None);
	}
}

#[cfg(test)]
mod privacy_tests {
	use serde_json::json;

	use super::is_private;

	#[test]
	fn passed_on_models_are_never_private() {
		assert!(is_private("qwen-2.5-vl", &json!({})));
		assert!(is_private("mistral-31-24b", &json!({ "privacy": "private" })));
		assert!(!is_private("openai-gpt-52", &json!({})));
		assert!(!is_private("gemini-3-pro-preview", &json!({})));
		assert!(!is_private("grok-41-fast", &json!({})));
		assert!(!is_private("some-new-model", &json!({ "privacy": "anonymized" })));
	}
}
