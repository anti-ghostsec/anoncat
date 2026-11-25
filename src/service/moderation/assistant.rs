//! The panel's assistant: a Venice chat that knows the server's current
//! state and its real admin commands. Commands that only look things up
//! (`READ_ONLY`) it runs itself, a few rounds at most, reading their output
//! before it answers; anything else it proposes for the admin to run.
//!
//! Every user ID, room ID, alias and event ID in what it's sent becomes a
//! placeholder such as `@user-3` or `!room-1`. The table stays in memory
//! here, and the reply's placeholders are turned back into the real IDs, so
//! a command it proposes about `@user-3` runs on the right account.

use std::{
	collections::HashMap,
	fmt::Write as _,
	sync::LazyLock,
	time::{Duration, Instant},
};

use futures::StreamExt;
use regex::Regex;
use ruma::{EventId, OwnedUserId, RoomAliasId, RoomId, UserId, events::room::join_rules::JoinRule};
use serde::Serialize;
use tuwunel_core::{
	Err, Result, implement,
	utils::sys::storage::{available_space, total_space},
};

use super::{IDS, Service, Turn, venice};
use crate::admin::CommandInput;

/// Placeholders the table holds before it starts over.
const MASKS_MAX: usize = 20_000;
/// Public rooms listed in the snapshot.
const ROOMS_LISTED: usize = 30;
/// Characters of history the assistant is sent.
const HISTORY_CHARS: usize = 60_000;
/// Rounds of commands the assistant runs itself before it must answer.
const AUTO_ROUNDS: usize = 6;
/// Commands it runs itself in one round.
const AUTO_PER_ROUND: usize = 3;
/// No new round starts after this; the panel's request gives up at 240 s.
const AUTO_TIME: Duration = Duration::from_secs(110);
/// Characters of a command's output it reads.
const OUTPUT_CHARS: usize = 6000;
/// People whose display names are looked up for the masking, per request.
const NAMES_LOOKED_UP: usize = 200;

/// Commands that only read, which the assistant runs without asking. None
/// of them changes anything or prints a secret. Several take a room as an
/// alias, and another server's alias is looked up by asking that server, so
/// a command naming one waits for the admin (see `is_read_only`): text the
/// assistant reads, like a room's name or a message, could otherwise steer
/// this server into contacting a server of someone else's choosing.
const READ_ONLY: &[&str] = &[
	"rooms list",
	"rooms info",
	"rooms list-joined-members",
	"rooms exists",
	"rooms list-extremities",
	"rooms directory list",
	"rooms moderation list-banned-rooms",
	"rooms alias which",
	"rooms alias list",
	"users list-users",
	"users list-joined-rooms",
	"users last-active",
	"server uptime",
	"server memory-usage",
	"server list-backups",
	"media get-file-info",
	"media where-posted",
	"federation incoming-federation",
	"federation remote-user-in-rooms",
	"query room-alias resolve-local-alias",
	"query room-alias local-aliases-for-room",
	"query room-alias all-local-aliases",
];

/// Commands that only read, but print what people wrote: messages, and the
/// state of rooms that may be private. They never run by themselves: what
/// they print goes to the AI service, so the admin decides each time, with
/// a click, which room's content leaves this server.
const READS_CONTENT: &[&str] = &[
	"query room-timeline",
	"query room-state-cache",
	"debug get-pdu",
	"debug get-room-state",
	"debug first-pdu-in-room",
	"debug latest-pdu-in-room",
];

/// One step of an answer, as the panel shows it: something the assistant
/// said, or a command it ran and that command's output.
#[derive(Clone, Debug, Serialize)]
pub struct Said {
	pub role: String,
	/// What goes back into the chat history.
	pub content: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub command: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub output: Option<String>,
	/// A reply whose commands all ran by themselves.
	#[serde(skip_serializing_if = "std::ops::Not::not")]
	pub ran: bool,
}

#[derive(Default)]
pub(super) struct Masks {
	to: HashMap<String, String>,
	from: HashMap<String, String>,
}

/// Host names written bare: `example.org`, `media.example.org:8448`.
static HOSTS: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(r"\b(?:[A-Za-z0-9](?:[A-Za-z0-9\-]{0,61}[A-Za-z0-9])?\.)+([A-Za-z]{2,24})\b(?::[0-9]{1,5})?")
		.expect("valid regex")
});

/// Endings that make a name a file, not a host: `photo.png` stays as it is.
/// A few are real top-level domains too (`.zip`, `.mov`, `.sh`, `.md`, `.rs`,
/// `.py`); a host under one of them isn't masked.
const FILE_ENDINGS: &[&str] = &[
	"png", "jpg", "jpeg", "gif", "webp", "avif", "heic", "heif", "bmp", "svg", "ico", "tif",
	"tiff", "mp4", "mov", "webm", "mkv", "avi", "m4v", "mp3", "ogg", "oga", "opus", "wav",
	"flac", "m4a", "txt", "md", "pdf", "zip", "gz", "tgz", "xz", "zst", "bz2", "rar", "tar",
	"enc", "bin", "dat", "part", "chunk", "json", "toml", "yaml", "yml", "xml", "html", "htm",
	"css", "js", "mjs", "ts", "rs", "py", "sh", "log", "conf", "cfg", "ini", "db", "sql",
	"wasm", "exe", "apk", "dmg", "iso", "csv", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
	"odt", "invalid",
];

impl Masks {
	/// Placeholders for IDs, Matrix links to them and host names; each
	/// display name in `names` (the name, then whose it is) becomes that
	/// person's placeholder. IP addresses are blanked: command output can
	/// hold a device's last address.
	fn mask(&mut self, text: &str, names: &[(String, String)]) -> String {
		let text = crate::logs::scrub_ips(text);
		let text = super::decode_links(&text);
		// A name becomes its owner's ID first, and then that ID's placeholder.
		let text = super::hide_names(&text, names);
		let text = IDS
			.replace_all(&text, |c: &regex::Captures<'_>| {
				let id = &c[0];
				let kind = match id.as_bytes()[0] {
					| b'@' => "@user",
					| b'!' => "!room",
					| b'#' => "#alias",
					| b'$' => "$event",
					| b'm' => "mxc://media",
					| _ => "+group",
				};
				self.placeholder(id, kind, "")
			})
			.into_owned();

		HOSTS
			.replace_all(&text, |c: &regex::Captures<'_>| {
				if FILE_ENDINGS.contains(&c[1].to_ascii_lowercase().as_str()) {
					return c[0].to_owned();
				}
				self.placeholder(&c[0].to_ascii_lowercase(), "host", ".invalid")
			})
			.into_owned()
	}

	fn placeholder(&mut self, id: &str, kind: &str, suffix: &str) -> String {
		if let Some(mask) = self.to.get(id) {
			return mask.clone();
		}

		let mask = format!("{kind}-{}{suffix}", self.to.len().saturating_add(1));
		self.to.insert(id.to_owned(), mask.clone());
		self.from.insert(mask.clone(), id.to_owned());
		mask
	}

	fn unmask(&self, text: &str) -> String {
		static MASKS: LazyLock<Regex> = LazyLock::new(|| {
			Regex::new(r"[@!#$+](?:user|room|alias|event|group)-[0-9]+\b|\bhost-[0-9]+\.invalid\b")
				.expect("valid regex")
		});
		// Media is written as mxc://media-7, but models drop the scheme, add
		// a second one, or use the old +media-7: any of them is that file.
		static MEDIA: LazyLock<Regex> = LazyLock::new(|| {
			Regex::new(r"(?:mxc://)*\+?\bmedia-([0-9]+)\b").expect("valid regex")
		});

		let text = MASKS.replace_all(text, |c: &regex::Captures<'_>| {
			self.from
				.get(&c[0])
				.cloned()
				.unwrap_or_else(|| c[0].to_owned())
		});

		MEDIA
			.replace_all(&text, |c: &regex::Captures<'_>| {
				self.from
					.get(&format!("mxc://media-{}", &c[1]))
					.cloned()
					.unwrap_or_else(|| c[0].to_owned())
			})
			.into_owned()
	}
}

/// Answers the admin. `history` holds the chat so far, including command
/// output the panel added after the admin ran something. Read-only commands
/// the assistant asks for run as `admin`.
#[implement(Service)]
pub async fn assistant(&self, history: &[Turn], admin: &UserId) -> Result<Vec<Said>> {
	let Some(key) = self.key() else {
		return Err!(Request(NotFound("No AI service key is saved yet.")));
	};

	let settings = self.settings();
	let model = self.model(&settings.text_model, false).await?;
	let snapshot = self.snapshot().await?;
	let commands = self.command_list();
	let read_only = READ_ONLY.join("\n");
	let reads_content = READS_CONTENT.join("\n");

	let system = format!(
		"You help the admin of a small, privacy-focused Matrix homeserver (anoncat, built on \
		 tuwunel) run it from its admin panel. Be brief and plain.\n\nWhat you know is the \
		 snapshot below, taken just now, plus command output in the chat. To look something \
		 up, or when a command would do what the admin asks, put each command alone in a \
		 fenced block marked command, without the !admin prefix:\n```command\nusers \
		 list-users\n```\nCommands that start like one in the read-only list below run by \
		 themselves at once, and their output comes back to you as the next message: use them \
		 freely to find out what you need, up to {AUTO_ROUNDS} rounds, instead of asking the \
		 admin to run them, and only answer once you know. One that names another server's \
		 #alias waits for the admin, since looking that alias up means asking that server; \
		 use the room ID instead. Commands that show what people wrote (the content list \
		 below) also wait for the admin: their output would be sent to you, so the admin \
		 chooses each time. Propose one only when it's needed, and say which room it reads. \
		 Nothing from a direct chat, a private room or an encrypted room is sent to you: a \
		 command naming one doesn't run by itself, and its output isn't shared. \
		 A reply that mixes read-only commands with others runs none of them. Every other command waits for the admin to \
		 click Run. Don't use tool or function calls of any kind, DSML included: a command block is the \
		 only way a command runs. Never claim something changed unless a command's output says so. Use \
		 only commands from the list below. Say plainly when a command deletes data or can't \
		 be undone.\n\nPeople, rooms and events appear as placeholders like @user-3, \
		 !room-1, #alias-2, files as mxc://media-4, and servers and other host names as \
		 host-5.invalid. Use them exactly as written, as complete IDs; they're turned back into the real ones before anything runs.\n\nWho \
		 sent something is known only from a report's sender or an event's sender in command \
		 output that shows that very event. Never work it out from timing, from which server \
		 a file is on, or from who spoke last: name nobody, and say it can't be told. In an \
		 encrypted room the server can't read which file a message carries. A file on another \
		 server was uploaded by someone there, not necessarily by anyone in the room.\n\nWhen \
		 something bad was posted, don't stop at who sent it: say what can be done, and put the \
		 commands for it in command blocks. Run media where-posted on the file first: it names \
		 the uploader of a file from here, and the messages carrying it with their senders. \
		 Then, depending on what it finds: media swap <mxc> [reason] takes the file away from \
		 everyone for good, whoever sent it; media hide <mxc> holds it for review; \
		 users redact-event <event> removes a message sent from here; federation block \
		 <@user:server or server> [reason] stops a person or a whole server; users deactivate \
		 ends an account here. If the sender can't be found because the room is encrypted, \
		 swapping the file still works, and asking someone in the room to report the message \
		 from their app names the sender.\n\n# Server now\n{snapshot}\n# Read-only \
		 commands\n{read_only}\n\n# Commands that show content (wait for the admin)\n{reads_content}\n\n# Admin commands\n{commands}"
	);

	let started = Instant::now();
	let mut history = self.withhold_private(history).await;
	let mut said = Vec::new();
	for round in 0..=AUTO_ROUNDS {
		let reply = self.ask(&key, &model, &system, &history).await?;
		history.push(Turn { role: "assistant".into(), content: reply.clone() });

		let proposed = proposed_commands(&reply);
		let runs = !proposed.is_empty()
			&& proposed
				.iter()
				.all(|c| is_read_only(c, self.services.globals.server_name().as_str()))
			&& round < AUTO_ROUNDS
			&& started.elapsed() < AUTO_TIME;

		said.push(Said {
			role: "assistant".into(),
			content: reply,
			command: None,
			output: None,
			ran: runs,
		});
		if !runs {
			break;
		}

		for command in proposed.into_iter().take(AUTO_PER_ROUND) {
			let output = if self.names_private_room(&command).await {
				NOT_RUN_PRIVATE.to_owned()
			} else {
				self.run_read_only(&command, admin).await
			};
			let content =
				format!("The server ran `{command}` for you. Output:\n```\n{output}\n```");
			history.push(Turn { role: "user".into(), content: content.clone() });
			said.push(Said {
				role: "user".into(),
				content,
				command: Some(command),
				output: Some(output),
				ran: false,
			});
		}
	}

	Ok(said)
}

/// One request to Venice with everything masked, and the reply unmasked.
#[implement(Service)]
async fn ask(&self, key: &str, model: &str, system: &str, history: &[Turn]) -> Result<String> {
	// One table for the whole request: a placeholder in the system prompt
	// and the same one in the reply always name the same thing.
	let names = self.names_for(system, history).await;
	let (system, turns) = {
		let mut masks = self.masks.lock().expect("locked");
		if masks.to.len() > MASKS_MAX {
			*masks = Masks::default();
		}
		let system = masks.mask(system, &names);
		let mut budget = HISTORY_CHARS;
		let mut turns: Vec<Turn> = history
			.iter()
			.rev()
			.take_while(|t| {
				let len = t.content.len();
				let fits = len <= budget;
				budget = budget.saturating_sub(len);
				fits
			})
			.map(|t| Turn { role: t.role.clone(), content: masks.mask(&t.content, &names) })
			.collect();
		turns.reverse();
		(system, turns)
	};

	let reply = venice::chat(&self.api()?, key, model, &system, &turns, Vec::new()).await?;
	let (text, cut) = from_dsml(&self.masks.lock().expect("locked").unmask(&reply));
	if !cut {
		return Ok(text);
	}

	// The service stopped the reply partway through a tool call, which it
	// does when a model writes one with no tools offered. Asked once more,
	// with what it wrote, for the command as a block.
	let mut again = turns;
	again.push(Turn { role: "assistant".into(), content: reply });
	again.push(Turn { role: "user".into(), content: CUT_OFF_ASK.into() });
	let retry = venice::chat(&self.api()?, key, model, &system, &again, Vec::new()).await?;
	let (retried, cut) = from_dsml(&self.masks.lock().expect("locked").unmask(&retry));
	if !cut && !retried.is_empty() {
		return Ok(retried);
	}

	Ok(format!("{text}\n\n{CUT_OFF_NOTE}").trim().to_owned())
}

/// Asked when a reply stopped in a tool call.
const CUT_OFF_ASK: &str = "Your reply was cut off in the middle of a tool call, so nothing ran. \
	 Write the command again as a ```command block, as the instructions say, not as a tool or \
	 function call.";

/// Shown when it stopped there twice.
const CUT_OFF_NOTE: &str = "(The AI started a command but its reply was cut off before it \
	 finished, so there's nothing to run. Ask again, or ask it for the command as a command block.)";

/// A DSML prefix on a tag, with either bar it's written with: the
/// `<｜DSML｜` of `<｜DSML｜invoke`, or the `</｜DSML｜` of a closing one.
const DSML: &str = r"<\s*(/?)\s*[｜|]\s*DSML\s*[｜|]\s*";

/// The admin command groups: an invoke named starting with one is named
/// for the command itself, not for a tool that carries it.
const COMMAND_GROUPS: &[&str] =
	&["appservices", "users", "rooms", "federation", "server", "media", "debug", "query", "token", "plugins"];

/// DeepSeek models were trained to call tools in their own markup, and
/// write it even when told to use ```command blocks. It comes in many shapes,
/// often half of it without the DSML prefix:
///
/// ```text
/// <｜DSML｜function_calls>
/// <｜DSML｜invoke name="run_command">
/// <｜DSML｜parameter name="command" string="true">users list-users</｜DSML｜parameter>
/// </｜DSML｜invoke>
/// </｜DSML｜function_calls>
///
/// <｜DSML｜ calls>
/// <｜DSML｜ invoke name="users list-joined-rooms">@a:x</parameter>
/// </invoke>
/// ```
///
/// Each invoke becomes a ```command block, so the panel, the chat history
/// and the read-only check all see one form. The command is the parameter
/// named like one, else the only one there is; else, under an invoke named
/// for a command, that name with what the invoke holds as its arguments. An
/// invoke without one is dropped rather than guessed at.
///
/// The service often stops a reply partway through the markup. What's left
/// of it is cut away, never shown, and the second value says so: a command
/// cut short isn't run, even a read-only one.
fn from_dsml(reply: &str) -> (String, bool) {
	static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(DSML).expect("valid regex"));
	static INVOKE: LazyLock<Regex> = LazyLock::new(|| {
		Regex::new(r#"(?s)<\s*invoke\s+name\s*=\s*"([^"]*)"\s*>(.*?)<\s*/\s*invoke\s*>"#)
			.expect("valid regex")
	});
	static PARAM: LazyLock<Regex> = LazyLock::new(|| {
		Regex::new(r#"(?s)<\s*parameter\s+name\s*=\s*"([^"]*)"[^>]*>(.*?)<\s*/\s*parameter\s*>"#)
			.expect("valid regex")
	});
	static TAG: LazyLock<Regex> = LazyLock::new(|| {
		Regex::new(r"(?i)<\s*/?\s*(parameter|invoke)\b[^>]*>").expect("valid regex")
	});
	// `function_calls`, `tool_calls`, and the broken ` calls` it also writes.
	static WRAPPER: LazyLock<Regex> = LazyLock::new(|| {
		Regex::new(r"(?i)<\s*/?\s*[a-z_ ]*calls\s*>").expect("valid regex")
	});
	static LEFTOVER: LazyLock<Regex> = LazyLock::new(|| {
		Regex::new(r"(?i)<\s*/?\s*(invoke|parameter|[a-z_]*calls)\b").expect("valid regex")
	});

	if !reply.contains("DSML") && !reply.contains("<invoke") {
		return (reply.to_owned(), false);
	}

	let plain = PREFIX.replace_all(reply, "<$1");
	let replaced = INVOKE.replace_all(&plain, |invoke: &regex::Captures<'_>| {
		let name = invoke[1].trim();
		let body = &invoke[2];
		let params: Vec<(String, String)> = PARAM
			.captures_iter(body)
			.map(|p| (p[1].to_lowercase(), p[2].trim().to_owned()))
			.collect();
		let first_line = |value: &str| value.lines().next().unwrap_or_default().trim().to_owned();
		let named_for_command = name
			.split_whitespace()
			.next()
			.is_some_and(|word| COMMAND_GROUPS.contains(&word.to_lowercase().as_str()));

		let command = params
			.iter()
			.find(|(name, _)| ["command", "cmd", "admin_command", "input", "query"].contains(&name.as_str()))
			.or_else(|| (params.len() == 1 && !named_for_command).then(|| &params[0]))
			.map(|(_, value)| first_line(value))
			.or_else(|| {
				// The command is the invoke's name, with what it holds, tags
				// and all, as the arguments.
				named_for_command.then(|| {
					let args: Vec<String> = if params.is_empty() {
						vec![first_line(&TAG.replace_all(body, " "))]
					} else {
						params.iter().map(|(_, value)| first_line(value)).collect()
					};
					std::iter::once(name.to_owned())
						.chain(args.into_iter().filter(|a| !a.is_empty()))
						.collect::<Vec<_>>()
						.join(" ")
				})
			})
			.filter(|command| !command.is_empty());

		command.map_or_else(String::new, |command| format!("\n```command\n{command}\n```\n"))
	});

	let text = WRAPPER.replace_all(&replaced, "");
	match LEFTOVER.find(&text) {
		| Some(rest) => (text[..rest.start()].trim().to_owned(), true),
		| None => (text.trim().to_owned(), false),
	}
}

/// Shown to the AI in place of a command's output when the command names a
/// private chat or an encrypted room.
const NOT_RUN_PRIVATE: &str = "Not run: it names a direct chat, a private room or an \
	 encrypted room, and what's in those isn't sent to the AI service. The admin can run it \
	 and read the output themselves.";

/// What a turn says in place of the output of a command the admin ran on a
/// private chat or an encrypted room.
const WITHHELD_PRIVATE: &str = "(The admin ran a command on a direct chat, a private room or an \
	 encrypted room. Its output stays on the server: what's in those isn't sent to the AI \
	 service.)";

/// The chat with the output of every command the admin ran on a private
/// chat or an encrypted room left out: the panel adds the output of a
/// command that was run as "I ran `<command>`. Output: ...".
#[implement(Service)]
async fn withhold_private(&self, history: &[Turn]) -> Vec<Turn> {
	static RAN: LazyLock<Regex> =
		LazyLock::new(|| Regex::new(r"(?s)^I ran `(.*?)`\. Output:").expect("valid regex"));

	let mut out = Vec::with_capacity(history.len());
	for turn in history {
		let private = match RAN.captures(&turn.content) {
			| Some(ran) if turn.role == "user" => self.names_private_room(&ran[1]).await,
			| _ => false,
		};
		out.push(if private {
			Turn { role: turn.role.clone(), content: WITHHELD_PRIVATE.into() }
		} else {
			turn.clone()
		});
	}

	out
}

/// Whether a command names a room whose content must not reach the AI
/// service (see [`Self::private_room`]): by its ID, by this server's alias for it,
/// or by an event in it.
#[implement(Service)]
async fn names_private_room(&self, command: &str) -> bool {
	let services = &self.services;
	let own = services.globals.server_name();
	for word in command.split_whitespace() {
		let word = word.trim_matches(['"', '\'', '`', ',', ';', '(', ')', '<', '>']);
		let room = match word.as_bytes().first() {
			| Some(b'!') => RoomId::parse(word).ok(),
			| Some(b'#') => match RoomAliasId::parse(word) {
				| Ok(alias) if alias.server_name() == own =>
					services.alias.resolve_local_alias(&alias).await.ok(),
				| _ => None,
			},
			| Some(b'$') => match EventId::parse(word) {
				| Ok(event) => services
					.timeline
					.get_pdu(&event)
					.await
					.ok()
					.map(|pdu| pdu.room_id),
				| Err(_) => None,
			},
			| _ => None,
		};

		if let Some(room) = room
			&& self.private_room(&room).await
		{
			return true;
		}
	}

	false
}

/// Whether what's said in a room stays away from the AI service: an
/// encrypted room, or one not open to anyone (a direct chat, a private
/// group) that the moderation settings don't list.
#[implement(Service)]
pub(super) async fn private_room(&self, room_id: &RoomId) -> bool {
	let state = &self.services.state_accessor;
	if state.is_encrypted_room(room_id).await {
		return true;
	}

	!(self.settings().extra_rooms.iter().any(|r| r == room_id)
		|| matches!(state.get_join_rules(room_id).await, JoinRule::Public)
		|| self.services.directory.is_public_room(room_id).await)
}

/// The display names of the people named in the system prompt and the chat,
/// each with whose it is, for the masking. A name that is also a word of the
/// instructions or the command list ("admin", "rooms") is left alone: masking
/// it would garble them.
#[implement(Service)]
async fn names_for(&self, system: &str, history: &[Turn]) -> Vec<(String, String)> {
	let mut users: Vec<OwnedUserId> = Vec::new();
	let texts = std::iter::once(system).chain(history.iter().map(|t| t.content.as_str()));
	for text in texts {
		let text = super::decode_links(text);
		for id in IDS.find_iter(&text) {
			if users.len() >= NAMES_LOOKED_UP {
				break;
			}
			if let Ok(user) = UserId::parse(id.as_str())
				&& !users.contains(&user)
			{
				users.push(user);
			}
		}
	}

	let lower = system.to_lowercase();
	let in_instructions = |name: &str| {
		let name = name.trim().to_lowercase();
		lower.match_indices(&name).any(|(at, _)| {
			let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
			!word(lower[..at].chars().next_back())
				&& !word(lower[at.saturating_add(name.len())..].chars().next())
		})
	};

	let users: Vec<&UserId> = users.iter().map(|u| &**u).collect();
	self.display_names(&users)
		.await
		.into_iter()
		.filter(|(name, _)| !in_instructions(name))
		.map(|(name, user)| (name, user.to_string()))
		.collect()
}

#[implement(Service)]
async fn run_read_only(&self, command: &str, admin: &UserId) -> String {
	let input = CommandInput {
		command: command.to_owned(),
		reply_id: None,
		sender: Some(admin.to_owned()),
	};

	let output = match self.services.admin.command_in_place(input).await {
		| Ok(output) => output
			.map(|o| o.as_str().to_owned())
			.unwrap_or_else(|| "Done, no output.".into()),
		| Err(output) => format!("Failed: {}", output.as_str()),
	};

	match output.char_indices().nth(OUTPUT_CHARS) {
		| Some((cut, _)) => format!("{}\n… (cut)", &output[..cut]),
		| None => output,
	}
}

/// The commands in a reply's ```command blocks.
fn proposed_commands(reply: &str) -> Vec<String> {
	static BLOCK: LazyLock<Regex> =
		LazyLock::new(|| Regex::new(r"```command[ \t]*\n([\s\S]*?)```").expect("valid regex"));

	BLOCK
		.captures_iter(reply)
		.map(|c| {
			let command = c[1].trim();
			command
				.strip_prefix("!admin ")
				.unwrap_or(command)
				.trim()
				.to_owned()
		})
		.filter(|c| !c.is_empty())
		.collect()
}

/// Whether a command is one line starting with a read-only command's words,
/// naming no other server's alias: this server's own aliases resolve from its
/// database, but another server's is looked up by asking that server.
fn is_read_only(command: &str, our_server: &str) -> bool {
	if command.contains('\n') {
		return false;
	}

	let words: Vec<&str> = command.split_whitespace().collect();
	let elsewhere = words.iter().any(|word| {
		word.trim_matches(['"', '\'', '`'])
			.strip_prefix('#')
			.is_some_and(|alias| alias.split_once(':').is_none_or(|(_, server)| server != our_server))
	});
	if elsewhere {
		return false;
	}

	READ_ONLY.iter().any(|allowed| {
		let allowed: Vec<&str> = allowed.split(' ').collect();
		words.len() >= allowed.len() && words[..allowed.len()] == allowed[..]
	})
}

/// The server's state, as the assistant is told it.
#[implement(Service)]
async fn snapshot(&self) -> Result<String> {
	let services = &self.services;
	let mut out = String::new();

	let uptime = services
		.server
		.started
		.elapsed()
		.map_or(0, |d| d.as_secs());
	// The software version and the account count are not published, so they are
	// not told to the AI service either.
	writeln!(out, "- Up for {}h {}m", uptime / 3600, (uptime % 3600) / 60)?;

	let path = &services.config.database_path;
	if let (Ok(total), Ok(free)) = (total_space(path), available_space(path)) {
		writeln!(out, "- Disk: {} GiB free of {} GiB", free >> 30, total >> 30)?;
	}

	let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
	let field = |name: &str| {
		meminfo
			.lines()
			.find_map(|l| l.strip_prefix(name))
			.and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
	};
	if let (Some(total), Some(free)) = (field("MemTotal:"), field("MemAvailable:")) {
		writeln!(out, "- RAM: {} GiB free of {} GiB", free >> 20, total >> 20)?;
	}

	let rooms = services.metadata.iter_ids().count().await;
	writeln!(out, "- Rooms this server knows: {rooms}")?;

	let config = &services.config;
	writeln!(
		out,
		"- Registration: {}; federation: {}",
		match (config.allow_registration, config.web_signup) {
			| (false, _) => "closed",
			| (true, false) => "apps need a token",
			| (true, true) => "anyone through the web sign-up page with a picture captcha; apps need a token",
		},
		if config.allow_federation { "on" } else { "off" },
	)?;
	writeln!(out, "- Cleanup limits: {}", serde_json::to_string(&services.cleanup.limits())?)?;

	let public: Vec<_> = services
		.directory
		.public_rooms()
		.map(ToOwned::to_owned)
		.collect()
		.await;
	writeln!(out, "- Public rooms listed here ({}):", public.len())?;
	for room in public.iter().take(ROOMS_LISTED) {
		let name = services
			.state_accessor
			.get_name(room)
			.await
			.unwrap_or_default();
		let members = services
			.state_cache
			.room_joined_count(room)
			.await
			.unwrap_or(0);
		let encrypted = services.state_accessor.is_encrypted_room(room).await;
		writeln!(
			out,
			"  - {room} \"{name}\": {members} members{}",
			if encrypted { ", encrypted" } else { "" }
		)?;
	}

	let s = &self.settings();
	writeln!(
		out,
		"- AI moderation: {}; images it judges clearly bad: {}; watching the public list: {}, \
		 any public room joined: {}, extra rooms: {}",
		if s.enabled { "on" } else { "off" },
		if s.media_mode == super::MediaMode::Hide { "hidden until review" } else { "only reported" },
		s.watch_directory,
		s.watch_public_joined,
		s.extra_rooms.len(),
	)?;

	let reports = self.reports(false, 20).await;
	writeln!(out, "- Open moderation reports ({}):", reports.len())?;
	for r in &reports {
		writeln!(
			out,
			"  - report {} (found by {}): {} {}, posted by {} in {}, event {}, {}{}, suggests {}{}: {}",
			r.id,
			r.source,
			r.severity,
			r.category,
			if r.sender.is_empty() { "unknown" } else { &r.sender },
			r.room_id,
			if r.event_id.is_empty() { "unknown" } else { &r.event_id },
			r.kind,
			r.mxc.as_deref().map(|m| format!(" {m}")).unwrap_or_default(),
			r.suggested,
			if r.hidden { ", media hidden" } else { "" },
			r.reason
		)?;
	}

	let notices = services.admin.notices(10).await;
	writeln!(out, "- Latest server notices:")?;
	for n in &notices {
		let body: String = n.body.chars().take(300).collect();
		writeln!(out, "  - {}", body.replace('\n', " "))?;
	}

	Ok(out)
}

/// Every admin command with its one-line description, from the command
/// tree itself.
#[implement(Service)]
fn command_list(&self) -> String {
	let Some(root) = self
		.services
		.admin
		.command
		.read()
		.expect("locked")
		.clone()
	else {
		return "(the command list isn't available)".into();
	};

	let mut out = String::new();
	walk(&root.clap(), "", &mut out);
	out
}

fn walk(command: &clap::Command, prefix: &str, out: &mut String) {
	for sub in command.get_subcommands() {
		let name = sub.get_name();
		if name == "help" || sub.is_hide_set() {
			continue;
		}

		let path = if prefix.is_empty() { name.to_owned() } else { format!("{prefix} {name}") };
		let about = sub
			.get_about()
			.map(|a| a.to_string())
			.unwrap_or_default();
		let about = about.lines().next().unwrap_or_default();

		if sub.has_subcommands() {
			let _ = writeln!(out, "{path}: {about}");
			walk(sub, &path, out);
		} else {
			let args: String = sub
				.get_arguments()
				.filter(|a| !a.is_hide_set() && a.get_id() != "help")
				.map(|a| match (a.get_long(), a.is_positional()) {
					| (Some(long), _) => format!(" [--{long}]"),
					| (None, true) => format!(" <{}>", a.get_id()),
					| _ => String::new(),
				})
				.collect();
			let _ = writeln!(out, "  {path}{args} — {about}");
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{Masks, is_read_only, proposed_commands};

	#[test]
	fn only_reads_run_by_themselves() {
		let reply = "Let me look.\n```command\n!admin query room-timeline last !r:x\n```\nand\n```command\nusers deactivate @a:x\n```";
		let proposed = proposed_commands(reply);
		assert_eq!(proposed, ["query room-timeline last !r:x", "users deactivate @a:x"]);
		let dsml = "Checking.\n<｜DSML｜function_calls>\n<｜DSML｜invoke name=\"run_command\">\n<｜DSML｜parameter name=\"command\" string=\"true\">users list-users</｜DSML｜parameter>\n</｜DSML｜invoke>\n<|DSML|invoke name=\"x\"><|DSML|parameter name=\"text\">rooms info !r:x</|DSML|parameter></|DSML|invoke>\n</｜DSML｜function_calls>";
		let (normal, cut) = super::from_dsml(dsml);
		assert_eq!(proposed_commands(&normal), ["users list-users", "rooms info !r:x"]);
		assert!(!normal.contains("DSML") && !cut);
		assert_eq!(super::from_dsml("no markup"), ("no markup".to_owned(), false));

		// Cut off by the service partway through: nothing shown, nothing run.
		let (text, cut) = super::from_dsml("Let me check.\n<\u{ff5c}DSML\u{ff5c} calls>\n<\u{ff5c}DSML\u{ff5c} invoke name=\"debug");
		assert_eq!((text.as_str(), cut), ("Let me check.", true));
		// The command written as the invoke's name.
		let (text, cut) = super::from_dsml("<|DSML| calls><|DSML|invoke name=\"rooms info !r:x\"></|DSML|invoke></|DSML| calls>");
		assert_eq!((proposed_commands(&text), cut), (vec!["rooms info !r:x".to_owned()], false));
		// Named for the command, its argument bare, closed without the prefix.
		let (text, cut) = super::from_dsml("<\u{ff5c}DSML\u{ff5c} calls>\n<\u{ff5c}DSML\u{ff5c} invoke name=\"federation remote-user-in-rooms\">@tod:x.se</parameter>\n</invoke>\n<invoke name=\"users list-joined-rooms\">@tod:x.se</parameter>\n</invoke>");
		assert_eq!(
			(proposed_commands(&text), cut),
			(vec!["federation remote-user-in-rooms @tod:x.se".to_owned(), "users list-joined-rooms @tod:x.se".to_owned()], false)
		);
		assert!(!text.contains('<'));

		let ro = |c: &str| is_read_only(c, "x");
		// Reads what people wrote: the admin clicks for it.
		assert!(!ro(&proposed[0]));
		assert!(!ro("debug get-room-state !r:x"));
		assert!(!ro("debug get-pdu $e:x"));
		assert!(ro("users list-users"));
		assert!(!ro(&proposed[1]));
		assert!(ro("rooms info !r:x"));
		assert!(ro("rooms info !r:elsewhere.org"));
		assert!(ro("rooms info #lobby:x"));
		assert!(!ro("rooms info #lobby:evil.example"));
		assert!(!ro("query room-alias resolve-alias #a:x"));
		assert!(ro("query room-alias resolve-local-alias #a:x"));
		assert!(!ro("rooms delete !r:x"));
		assert!(!ro("rooms listing"));
		assert!(!ro("rooms info !r:x\nsecond line"));
		assert!(!ro("server show-config"));
	}

	#[test]
	fn placeholders_turn_back_into_ids() {
		let mut masks = Masks::default();
		let sent = masks.mask("deactivate @bob:anoncat.gleeze.com, he spams !abc:x.org and @bob:anoncat.gleeze.com from 203.0.113.175", &[]);
		assert_eq!(sent, "deactivate @user-1, he spams !room-2 and @user-1 from [ip]");
		assert_eq!(
			masks.unmask("```command\nusers deactivate @user-1\n``` and @user-99"),
			"```command\nusers deactivate @bob:anoncat.gleeze.com\n``` and @user-99"
		);
	}

	#[test]
	fn links_hosts_and_names_are_masked_too() {
		let mut masks = Masks::default();
		let names = [("Bobby Tables".to_owned(), "@bob:example.org".to_owned())];
		let sent = masks.mask(
			"Bobby Tables said https://matrix.to/#/%40bob%3Aexample.org and matrix:r/lobby:example.org; \
			 block evil.example.net:8448, not photo.png",
			&names,
		);
		assert_eq!(
			sent,
			"@user-1 said @user-1 and #alias-2; block host-3.invalid, not photo.png"
		);
		assert_eq!(
			masks.unmask("federation block host-3.invalid"),
			"federation block evil.example.net:8448"
		);
		// A name inside a word is left.
		let names = [("Bob".to_owned(), "@bob:example.org".to_owned())];
		assert_eq!(masks.mask("Bobcat and Bob", &names), "Bobcat and @user-1");
	}

	#[test]
	fn media_placeholders_turn_back_however_written() {
		let mut masks = Masks::default();
		assert_eq!(masks.mask("who sent mxc://xmr.example/AbC_d-9", &[]), "who sent mxc://media-1");
		for written in ["mxc://media-1", "media-1", "+media-1", "mxc://mxc://media-1", "mxc://+media-1"] {
			assert_eq!(
				masks.unmask(&format!("media get-file-info {written}")),
				"media get-file-info mxc://xmr.example/AbC_d-9",
				"{written}"
			);
		}
	}
}
