# What anoncat adds, in detail


**Privacy**

- Client IP addresses are never stored, and are kept out of logs. Logs live in memory only.
  The server still sees an address while a connection is open (it has to, to answer), and the
  kernel forgets an idle connection after an hour rather than five days. The hosting provider and
  the networks in between can see addresses too, as with any website; Tor or a VPN hides them.
- The server's software version and user count are not published.
- Location and camera details are removed from uploaded JPEG, PNG and WebP pictures. Other picture
  formats are not cleaned yet.
- Uploaded videos (MP4, MOV, WebM, MKV, AVI and others) lose their location, camera, dates, titles,
  chapters and GPS tracks; the picture and sound are copied untouched. If a video can't be cleaned,
  the upload stops with a warning that it may still carry those details; sending the same video
  again within 10 minutes sends it as it is. Videos over the video size limit (128 MiB by default) are too big to clean and are
  stored as they are, metadata included.
- Old messages and files can be deleted automatically. The template deletes messages after 30 days
  and ones with a picture, video or file after 90 (encrypted messages can't be told apart, so they
  go after 30). anoncat.gleeze.com keeps its history instead, and moves old files to an archive.
- Deleting a message you sent deletes its attachment from this server too, so forwards here stop
  showing it. A file still in use stays: your profile picture, a room's picture, or an emoji or
  sticker pack. Other servers may keep a copy they already fetched. Encrypted messages hide their
  files from the server, so Whisker asks for that itself.
- The original text of a deleted message is dropped at once, not kept for a week.
- Presence (who is online) is off.
- Push notifications carry only the event and room IDs and the unread count, whatever the app asks
  for. The push service and the phone vendor never see the message, who sent it, or the room's name.
- New invite-only rooms and direct chats are end-to-end encrypted by default.
- Profiles are only for signed-in users. Other servers may look them up (names, pictures, and the
  keys Whisker needs to encrypt to people here).
- All data (database, media, keys, logs) lives in an encrypted container that is locked after
  every restart and needs a passphrase to open.

**Running the server**

- An admin panel, reachable only from the server machine itself: users, rooms, reports, media,
  cleanup, backups, plugins and logs. Admins can send a message to everyone from it; each person
  gets it in their own notices room, which stays on this server.
- An optional onion address for apps and the web pages, set up with `ops/install/anoncat-onion`.
  Tor only connects outwards, so nothing is forwarded or published for it. Other servers still
  use the normal address.
- Sign-up from a web page with a captcha drawn by the server itself (no third-party captcha
  service), limited to a number of accounts an hour. Matrix apps signing up directly still need a
  registration token.
- Daily online database backups inside the encrypted container.
- Plugins that run in a WebAssembly sandbox, with each capability approved by an admin.
- Live updates that keep the listening socket open.
- Scripts for running the server from a home machine behind a VPN with a forwarded port
  (`ops/`).

**Moderation**

- Admins can block users, servers and rooms for the whole server. Blocked media is replaced with a
  stand-in picture.
- Optional AI moderation, off unless an admin turns it on. When it is on, content is sent to a
  third-party, no-retention AI service to be checked. Matrix user IDs, room IDs,
  aliases and event IDs in it are swapped for placeholders first, and no server's name is sent,
  but the content itself has to be sent as it is, so the service can read it. What can be sent:
  - the text of messages, and pictures and video frames, in rooms that aren't end-to-end
    encrypted;
  - pictures and videos uploaded here, and ones fetched from other servers when someone here opens
    them, wherever they were posted (end-to-end encrypted files can't be read, so they aren't);
  - a room's name, topic, join rules, the words of its address (`#name`, without the server),
    and how many servers its members are on, when someone here joins it or they change,
    encrypted rooms included, since those aren't encrypted; and its latest messages when the room
    isn't encrypted;
  - what people report with their app's Report button, and the reason they give;
  - the admin's notes on judging, and the reported case a note was written about;
  - for the admin panel's assistant, the admin's questions, a summary of the server's state, and
    the output of the commands it runs.

  End-to-end encrypted messages can't be read by the server, so they are never sent.

**Speed**

- The database cache is warmed at start-up, compaction output can be cached, and joined rooms load
  in parallel during sync.
- `ops/bench` holds a repeatable benchmark used to choose the settings in `ops/config/anoncat.toml`.

## Running your own: privacy settings not to skip

`ops/install/anoncat-install` (and `ops/vps/vps-setup` and `ops/relay/relay-setup` for a VPS
or relay in front) sets these up. If you set a server up some other way, check each one:

- **Idle connections forgotten after an hour.** The kernel keeps each open connection's address in
  memory, by default for up to five days once it goes quiet. Put
  `net.netfilter.nf_conntrack_tcp_timeout_established = 3600` in `/etc/sysctl.d/` and run
  `sysctl --system`.
- **Logs in memory only.** journald with `Storage=volatile` and a short `MaxRetentionSec`, and no
  rsyslog. Empty `/var/log/wtmp`, `btmp` and `lastlog`.
- **No access logs in front.** A reverse proxy logs every visitor's address unless told not to;
  `ops/vps/router/haproxy.cfg` sends its log to `/dev/null`.
- **The real client address, not a header.** `ip_source = "connect_info"` unless a proxy you run
  sets the header, and `ip_source_trust_loopback = false` when a proxy on the same machine passes
  connections through, so clients can't name their own address. With a proxy passing TLS through,
  the server then sees every client as the proxy, so limits are for everyone together, not per
  person: the sign-up limit already counts everyone, and the per-address limits only apply to
  email and single sign-on, which anoncat doesn't use. Don't turn on the PROXY protocol to get
  addresses back; that brings real client addresses to the server.
- **Deleted text not kept.** `redaction_retention_seconds = 0`.
- **Retention.** Decide how long messages and files stay (the `cleanup_*` settings) and say so on
  your rules page. Less kept is less to leak.
- **Presence off,** and profiles only for signed-in users (`require_auth_for_profile_requests`).
- **Swap in RAM** (zram), so memory never reaches the disk unencrypted.
- **Everything inside the encrypted container,** opened by hand after a restart.
- **SSH not open to the internet,** keys only.
