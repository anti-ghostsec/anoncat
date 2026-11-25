# Automatic failover

anoncat runs on the VPS. The home PC is the standby: every 15 minutes it pulls
the VPS's database backups (both servers), new uploads, config, keys,
certificates and the anoncat binary (`ops/install/anoncat-vps-pull`). If the
VPS goes down, home takes over on its own, serving through the relay, so the
home address is never exposed.

```
normal:     people ──▶ VPS (anoncat.gleeze.com + anoncat.cc)
                        │ backups every 15 min, over WireGuard
                        ▼
                       home (standby, nothing served)

failover:   people ──▶ relay ──WireGuard inside Proton──▶ home
                                                  (haproxy → both servers)
```

## Who decides

- **Home** (`anoncat-failover watch`, every 30 s) fetches the VPS's versions
  page through Proton, like anyone on the internet would.
- **The relay** (`anoncat-probe`, every 20 s) does the same from Iceland.
  Home reads its result through the tunnel, with a key that can only `cat`
  that one file.
- Home takes over **through the relay** when both have seen the VPS down for
  7 minutes (`FAILOVER_AFTER` in `/etc/anoncat/failover.env`), with the vault
  unlocked. If only home can't reach the VPS while the relay still sees it,
  nothing happens.
- If the relay can't be reached either, but the internet answers from home,
  home takes over **direct** after 10 minutes (`FAILOVER_DIRECT_AFTER`). That
  is the way anoncat ran before the relay: Proton's port forward, with
  anoncat-netd keeping DNS on its address and port. It's always behind the
  VPN, so the home address stays hidden. The relay only ever saved the
  changing port. anoncat.cc needs port 443, so in direct mode it keeps
  running for the twins but can't be reached from outside.
- While home serves, it switches between the two on its own. If the relay's
  tunnel has no handshake for 7 minutes, it goes direct. Once the relay is
  back for 90 seconds, it returns to the relay.

## Only one copy serves

- On takeover, home first tells the VPS to stop (`vps-fence fence`), if the
  tunnel still reaches it.
- Otherwise the VPS stops itself. Every minute, `vps-fence` asks Cloudflare
  and Google (DNS over HTTPS) where both names point. If both resolvers agree
  on two checks in a row that a name points away from the VPS, it stops
  anoncat, anoncat.cc, haproxy and the onions. Drop-ins keep them stopped
  until `vps-fence release`. A failed or empty answer never counts.
- After a reboot the VPS's vault is locked anyway, so nothing serves until
  it's unlocked by hand.

## What a takeover does (`anoncat-failover takeover [relay|direct]`)

1. Fences the VPS (above), and stops pulling from it.
2. Installs the VPS's binary, then copies its config, secrets, certificates
   and onion keys into this vault. The old home config is kept as
   `anoncat.toml.standby`.
3. Restores both databases from their newest backup. Up to 15 minutes are
   lost. The current databases are kept aside as `db.before-restore-*`.
4. Starts both servers, haproxy on the relay tunnel (10.77.0.2:8449), and the
   three onions with their usual addresses.
5. Once anoncat answers, points anoncat.gleeze.com (Dynu) and anoncat.cc
   (Njalla, AAAA removed) at the relay. In direct mode it starts anoncat-netd
   instead, and haproxy also takes the forwarded port on wg0.
6. Runs backups every 15 minutes, plus certificate renewal for both names.

If a step fails, the state becomes `failed`, and the watcher doesn't try
again. Fix the problem, then run `anoncat-failover takeover` or `giveback`.

## Handing back (by hand only)

With the VPS up and its vault unlocked:

```sh
sudo anoncat-failover giveback
```

This stops anoncat at home, copies both databases, new uploads and renewed
certificates to the VPS, and releases the fence there, which starts the VPS
with 20 minutes' grace while DNS catches up. It then points DNS back and
resumes pulling.

## Setting it up

1. **Relay:** reinstall the relay VPS from the provider's console (fresh
   Debian, your SSH key), then from home:
   `ssh root@<relay> 'ANONCAT_WATCH_IP=<vps-ip> bash -s' < ops/relay/relay-setup`.
   This prints the relay's tunnel key (`PUB=`).
2. **VPS:** `sudo stage/ops/failover/vps-side`, which sets up the fence, the
   binary copy and anoncat.cc's backups.
3. **Home:** `sudo ops/failover/anoncat-failover install <vps-ip> <relay-ip> 39214 <relay-PUB>`
   - It makes new tunnel and probe keys.
   - It prepares, and masks, everything needed to serve from home.
   - It starts the watcher.
   - Then it prints what to run on the relay: `relay-peer <home key>`, and
     relay-setup again with the probe key.
4. **Home again:** `sudo ops/install/anoncat-vps-pull <vps-ip>` (re-run, so it
   also pulls anoncat.cc's uploads).

`sudo anoncat-failover status` shows where anoncat runs, both views of the
VPS, the tunnel, the vault and the last pull. The watcher's log is in
`journalctl --namespace=anoncat -u anoncat-failover`.
