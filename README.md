# anoncat

<!-- ANCHOR: catchphrase -->

A small, private Matrix homeserver

<!-- ANCHOR_END: catchphrase -->

<!-- ANCHOR: body -->

anoncat is the [Matrix](https://matrix.org/) homeserver behind `anoncat.gleeze.com`. It works with any Matrix app (Element, FluffyChat, [Whisker](https://github.com/anti-ghostsec/whisker) and others) and federates with the rest of Matrix.

It started from a copy of [Tuwunel](https://github.com/matrix-construct/tuwunel)'s source (Apache 2.0). The homeserver underneath is their work, and conduwuit's and Conduit's before them; what anoncat adds is ours. **Please don't take anoncat questions or bugs to the Tuwunel developers.**

### What anoncat adds

- No client IP addresses stored, logs kept in memory only, and idle connections forgotten after an hour
- Location and camera details stripped from uploaded pictures and videos
- Deleting a message deletes its attachment from this server too, forwards here included
- Optional automatic deletion of old messages and files (30 and 90 days in the template)
- Push notifications that carry no message text, sender or room name
- Presence off, and new private rooms encrypted by default
- All data in an encrypted container that needs a passphrase after every restart
- An admin panel reachable only from the server itself, with backups, plugins and server-wide blocks
- Web sign-up with the server's own captcha, and an optional onion address
- Optional AI moderation, off by default ([what it sends](docs/anoncat-details.md))

[docs/anoncat-details.md](docs/anoncat-details.md) has the full list.

### Using it

Sign up at <https://anoncat.gleeze.com/register>, or enter `anoncat.gleeze.com` as the server in any Matrix app. Read the [rules and privacy page](https://anoncat.gleeze.com/rules) first. Turn on end-to-end encryption wherever it matters: it keeps what you say from the server and its admins.

### Running your own

anoncat builds and runs like Tuwunel, so most of the [Tuwunel documentation](https://matrix-construct.github.io/tuwunel/) applies. Start from `ops/config/anoncat.toml`, and use `ops/install/anoncat-install` to set up the encrypted container, systemd units and config. Before opening it to people, go through [the privacy settings not to skip](docs/anoncat-details.md#running-your-own-privacy-settings-not-to-skip). The `debian/`, `rpm/`, `arch/`, `nix/`, `docker/` and `quadlet/` folders are still Tuwunel's and haven't been adapted.

### Reporting a problem

For security problems, use **Report a vulnerability** on the Security tab so the report stays private ([SECURITY.md](SECURITY.md)). For anything else, open an issue.

<!-- ANCHOR_END: body -->

<!-- ANCHOR: footer -->

<!-- ANCHOR_END: footer -->
