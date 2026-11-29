//! linkguard: refuses messages with links to IP loggers.
//!
//! An IP logger is a link that records the address of whoever opens it, then
//! sends them on to an ordinary page. Posted in a room, it unmasks the people
//! who click it. This refuses such links from this server's own users before
//! the message is sent, and tells the sender why.
//!
//! What's checked: a message's text and its formatted text (so a link hidden
//! behind other words counts), and room names and topics. Addresses are found
//! with or without `https://`, written out (`grabify[.]link`), and on any
//! subdomain. Messages in encrypted rooms reach the server scrambled, so only
//! unencrypted rooms (public ones, usually) can be checked.
//!
//! It keeps nothing and sends nothing. If it fails, the message goes through
//! (`check_fail_closed` is off), so a fault never stops people talking.
//!
//! Commands (`!admin plugins call linkguard ...`):
//! - `check <text>`: what this would refuse in the text.
//! - `list`: how many addresses are blocked.
//!
//! Build: `cargo build --release --target wasm32-wasip2`, then copy
//! `target/wasm32-wasip2/release/linkguard.wasm` and `linkguard.toml` into
//! the server's plugins directory, and approve it in the panel.

use std::cell::RefCell;

use serde::Deserialize;

wit_bindgen::generate!({
	path: "../../../src/service/plugins/wit",
	world: "plugin",
});

use anoncat::plugin::host::{self, Level};

/// Known IP-logger services and their other addresses.
const KNOWN: &[&str] = &[
	"2no.co",
	"blasze.com",
	"blasze.tk",
	"bmwforum.co",
	"canarytokens.com",
	"catsnthing.com",
	"catsnthings.fun",
	"curiouscat.club",
	"ezstat.ru",
	"fortnight.space",
	"fortnitechat.site",
	"freegiftcards.co",
	"grabify.link",
	"ipgrabber.ru",
	"ipgraber.ru",
	"iplis.ru",
	"iplogger.co",
	"iplogger.com",
	"iplogger.info",
	"iplogger.org",
	"iplogger.ru",
	"leancoding.co",
	"ps3cfw.com",
	"quickmessage.us",
	"spottyfly.com",
	"stopify.co",
	"yip.su",
];

/// Any address with one of these in its name: the services keep adding
/// new ones.
const KNOWN_WORDS: &[&str] = &["grabify", "iplogger", "ipgrab"];

const REFUSED: &str = "That message wasn't sent: it links to an IP logger, which would \
                       reveal the address of anyone who opens it.";

#[derive(Deserialize)]
#[serde(default)]
struct Config {
	/// Include the built-in list.
	known: bool,
	/// More addresses to refuse (each covers its subdomains too).
	domains: Vec<String>,
	/// Addresses never refused, even if a list or a word matches.
	allow: Vec<String>,
}

impl Default for Config {
	fn default() -> Self { Self { known: true, domains: Vec::new(), allow: Vec::new() } }
}

#[derive(Default)]
struct Lists {
	domains: Vec<String>,
	words: Vec<String>,
	allow: Vec<String>,
}

thread_local! {
	static LISTS: RefCell<Lists> = RefCell::new(Lists::default());
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Content {
	body: String,
	formatted_body: String,
	/// m.room.name
	name: String,
	/// m.room.topic
	topic: String,
}

struct LinkGuard;

impl Guest for LinkGuard {
	fn init(config: String) -> Result<(), String> {
		let config: Config =
			serde_json::from_str(&config).map_err(|e| format!("bad config: {e}"))?;
		let clean = |list: &[String]| -> Vec<String> {
			list.iter()
				.map(|d| d.trim().trim_matches('.').to_lowercase())
				.filter(|d| !d.is_empty())
				.collect()
		};

		let mut domains = clean(&config.domains);
		let mut words = Vec::new();
		if config.known {
			domains.extend(KNOWN.iter().map(|d| (*d).to_owned()));
			words.extend(KNOWN_WORDS.iter().map(|w| (*w).to_owned()));
		}
		domains.sort();
		domains.dedup();

		host::log(Level::Info, &format!("refusing links to {} addresses", domains.len()));
		LISTS.with(|l| {
			*l.borrow_mut() = Lists { domains, words, allow: clean(&config.allow) };
		});

		Ok(())
	}

	fn check_event(event: Event) -> Verdict {
		if !matches!(event.kind.as_str(), "m.room.message" | "m.room.name" | "m.room.topic") {
			return Verdict::Allow;
		}

		let Ok(content) = serde_json::from_str::<Content>(&event.content) else {
			return Verdict::Allow;
		};

		let texts = [&content.body, &content.formatted_body, &content.name, &content.topic];
		let found = LISTS.with(|l| {
			let lists = l.borrow();
			texts.iter().any(|text| !blocked(&lists, text).is_empty())
		});

		if found { Verdict::Reject(REFUSED.into()) } else { Verdict::Allow }
	}

	fn on_event(_event: Event) {}

	fn on_command(args: Vec<String>) -> String {
		match args.first().map(String::as_str) {
			| Some("check") => {
				let text = args[1..].join(" ");
				let found = LISTS.with(|l| blocked(&l.borrow(), &text));
				if found.is_empty() {
					"nothing refused".into()
				} else {
					format!("would refuse: {}", found.join(", "))
				}
			},
			| Some("list") => LISTS.with(|l| {
				let l = l.borrow();
				format!(
					"{} addresses (and their subdomains), {} name words, {} allowed",
					l.domains.len(),
					l.words.len(),
					l.allow.len()
				)
			}),
			| _ => "commands: check <text>, list".into(),
		}
	}
}

/// The addresses in `text` that are refused.
fn blocked(lists: &Lists, text: &str) -> Vec<String> {
	hosts(text)
		.into_iter()
		.filter(|host| !lists.allow.iter().any(|a| covers(a, host)))
		.filter(|host| {
			lists.domains.iter().any(|d| covers(d, host))
				|| lists.words.iter().any(|w| host.contains(w.as_str()))
		})
		.collect()
}

/// Whether `domain` is `host` or one of its parents.
fn covers(domain: &str, host: &str) -> bool {
	host == domain
		|| host
			.strip_suffix(domain)
			.is_some_and(|rest| rest.ends_with('.'))
}

/// Every address-like name in `text`: `a.b` or more, lowercased, with
/// written-out dots (`[.]`, `(.)`, `{.}`, ` dot `) read as dots.
fn hosts(text: &str) -> Vec<String> {
	let mut text = text.to_lowercase();
	for written in ["[.]", "(.)", "{.}", "[dot]", "(dot)"] {
		for spaced in [format!(" {written} "), format!(" {written}"), format!("{written} ")] {
			text = text.replace(&spaced, ".");
		}
		text = text.replace(written, ".");
	}
	text = text.replace(" dot ", ".");

	let mut out: Vec<String> = text
		.split(|c: char| c.is_whitespace() || "<>\"'`()[]{}|\\^,;!*".contains(c))
		.filter_map(host_of)
		.collect();
	out.sort();
	out.dedup();
	out
}

/// The host in one word: after any `scheme://` and `user@`, before any path,
/// query, fragment or port.
fn host_of(word: &str) -> Option<String> {
	let rest = word.split_once("://").map_or(word, |(_, rest)| rest);
	let rest = rest.split(['/', '?', '#']).next()?;
	let rest = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
	let host = rest.split(':').next()?.trim_matches(['.', '-']);

	let looks_like_host = host.contains('.')
		&& host.split('.').all(|label| !label.is_empty())
		&& host.chars().all(|c| c.is_alphanumeric() || c == '.' || c == '-');

	looks_like_host.then(|| host.to_owned())
}

export!(LinkGuard);

#[cfg(test)]
mod tests {
	use super::*;

	fn lists() -> Lists {
		Lists {
			domains: KNOWN.iter().map(|d| (*d).to_owned()).collect(),
			words: KNOWN_WORDS.iter().map(|w| (*w).to_owned()).collect(),
			allow: vec!["example.org".into()],
		}
	}

	fn refused(text: &str) -> bool { !blocked(&lists(), text).is_empty() }

	#[test]
	fn finds_loggers() {
		assert!(refused("look https://grabify.link/ABC123"));
		assert!(refused("grabify.link/ABC"));
		assert!(refused("GRABIFY.LINK"));
		assert!(refused("www.iplogger.org/2abc"));
		assert!(refused("http://user@iplogger.com:8080/x?y=1#z"));
		assert!(refused("grabify[.]link/abc"));
		assert!(refused("grabify (.) link"));
		assert!(refused("iplogger dot org/abc"));
		assert!(refused("(https://2no.co/abc)"));
		assert!(refused(r#"<a href="https://yip.su/abc">a cat</a>"#));
		assert!(refused("new.grabify-mirror.xyz/abc"));
		assert!(refused("spottyfly.com/track"));
	}

	#[test]
	fn leaves_others() {
		assert!(!refused("hello there"));
		assert!(!refused("https://matrix.org and anoncat.cc"));
		assert!(!refused("notgrabify.linked.example/abc".replace("grabify", "graby").as_str()));
		assert!(!refused("myyip.su.example.com"));
		assert!(!refused("version 1.2.3 is out"));
		assert!(!refused("I like stopify.com"));
		assert!(!refused("e.g. this"));
		// Allowed even though a word matches.
		assert!(!refused("grabify.example.org"));
	}

	#[test]
	fn covers_subdomains_only() {
		assert!(covers("yip.su", "yip.su"));
		assert!(covers("yip.su", "a.yip.su"));
		assert!(!covers("yip.su", "ayip.su"));
	}
}
