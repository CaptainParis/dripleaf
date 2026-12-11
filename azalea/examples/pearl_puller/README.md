# pearl_puller

A bot that waits next to your stasis chambers and pulls your ender pearl
when you ask, so you teleport back to it from anywhere.

```sh
cargo run --example pearl_puller -- config.json
```

To turn ZenithProxy pearl bots on a VPS into Dripleaf pearl pullers, see
[Installing on a VPS](#installing-on-a-vps). To keep an eye on them, see
[The admin screen](#the-admin-screen).

## Using it

Whisper the bot (`/msg`). Public chat commands are off by default, because
nickname plugins can make anyone look like anyone there; see
[Chat](#chat) to turn them on.

- `pull` pulls your nearest chamber (`load`, `pearl`, `tp`, `teleport`,
  `warp` and `home` work too). The bot answers `on my way, 2 pearls
  left` (or `on my way, last pearl`).
- `pull <label>` pulls your nearest chamber with that label. A word that
  names none of your chambers (`load pls`, `load base` for an unnamed
  pearl) pulls your nearest one; in public chat only when you have just one
  chamber (so `pull up` said to a friend doesn't spend a pearl), else it's
  ignored. Over the API the same: an unknown label pulls the nearest. The
  hub (`--hub`) still needs the exact label to find the bot.
- `label <name>` names your newest chamber (`name` and `set` work too), so
  `name base` and then `load base` pulls that one.
- `forget [label]` drops your nearest chamber (with that label).

There's no cooldown between pulls: a request is queued at once. The bot
answers at most once per `cooldown_s` per player (so nobody can make it
spam); a command inside that still works, it just gets no answer. It
doesn't reply at all to players who aren't in the tab list or on the
whitelist.

The bot walks to the chamber (it never breaks or places blocks on the way,
and it clicks the trapdoor from within `reach` even through another
trapdoor or glass), flips the trapdoor, waits for the pearl to go,
whispers you the result and walks back home. It runs one pull at a time and
queues the rest.

## Setting up a chamber

1. Build a normal stasis chamber: a water (or bubble) column that holds a
   thrown pearl, with a wooden or copper trapdoor in the same column within
   5 blocks of where the pearl floats. Iron trapdoors are ignored, the bot
   can't open them by hand. With two trapdoors in the column (an open one
   on top that pearls drop through and a waterlogged one in the water where
   the pearl floats), the bot flips the waterlogged one.
2. Stand where the bot can see you and throw your pearl into it. The bot
   reads who threw it from the spawn packet; it never guesses the owner from
   who is standing nearby. If it can't see the thrower within about 2
   seconds, that pearl is never pullable.
3. After about 5 seconds the chamber is registered to you and the bot
   whispers `chat.messages.saved` (`pearl saved` by default). A trapdoor with
   pearls from more than one person (or an unknown thrower) is ignored.

Chambers are saved to `chambers.json` (readable by the bot's user only);
the bot won't start if that file is corrupt. A chamber in that file with the nil UUID
(`00000000-0000-0000-0000-000000000000`) as `pearl_uuid` is an imported one
(the installer writes them from ZenithProxy's pearl loader): the first pearl
the bot sees settle at its trapdoor without a known thrower becomes its
pearl. A chamber is forgotten when its trapdoor is no longer a wooden or
copper trapdoor, after it was pulled, when the server removes its pearl
while the bot is within 16 blocks and you stay online, or when you whisper
`forget [label]` (your own chambers only). A pearl removed because you
logged out doesn't count: since 1.21.2 your pearl leaves the world while
you're offline and comes back when you log in.

If the pearl isn't there when the bot arrives, it waits up to 40 server
ticks for it, then tells you it's missing and keeps the chamber. Use
`forget` to drop a chamber you know is empty.

A pull counts as done only when the server removes the pearl entity and
you're still online about 20 server ticks later; if you logged out instead,
the pearl went with you, so the bot reports that and keeps the chamber. If the
bot is kicked, respawns or changes dimension during a job, the job fails.
One job (walk there, clicking, walk back) takes at most 90 seconds, and the
bot skips the walk home when someone else is waiting.

## Config

A JSON file, every field optional:

```json
{
  "server": "localhost",
  "account": "pearl_puller",
  "auth": "offline",
  "auth_cache": "azalea-auth.json",
  "home": [100, 64, -20],
  "reach": 4.5,
  "whitelist": ["069a79f4-44e9-4726-a5be-fca90e38aaf5"],
  "verify_ticks": 40,
  "max_clicks": 4,
  "cooldown_s": 30,
  "queue_cap": 8,
  "chambers_file": "chambers.json",
  "drop_pearls": 1,
  "pearl_limit": 10,
  "anti_afk": { "enabled": true, "every_s": 60 },
  "auto_look": { "enabled": true, "range": 12.0 },
  "auto_totem": true,
  "auto_kill": { "enabled": false, "range": 3.5, "mobs": [], "skip_named": true },
  "supplies": {
    "barrel": [104, 64, -20],
    "keep_pearls": 16,
    "keep_food": 16,
    "eat_below": 14,
    "restock_every_s": 60
  },
  "api": {
    "enabled": false,
    "bind": "127.0.0.1:8095",
    "users": { "069a79f4-44e9-4726-a5be-fca90e38aaf5": "a long random password" },
    "admin_password": ""
  },
  "chat": {
    "public_commands": false,
    "prefix": "",
    "reply_to": "whisper",
    "notify_to": "whisper",
    "whisper_format": "/msg {player} {message}",
    "public_format": "{player}, {message}",
    "anti_spam": {
      "enabled": false,
      "length": 8,
      "chars": "abcdefghijklmnopqrstuvwxyz0123456789",
      "format": " [{}]",
      "whispers": true
    },
    "commands": {
      "pull": ["pull", "load", "pearl", "tp", "teleport", "warp", "home"],
      "label": ["label", "name", "set"],
      "forget": ["forget"]
    },
    "messages": {
      "saved": "pearl saved",
      "on_my_way": "on my way, {left}",
      "failed": "failed: {reason}",
      "reasons": { "stuck": "the server is lagging, try again" }
    }
  }
}
```

- `auth_cache`, `chambers_file`: file names inside the bot's folder (no
  absolute paths, no `..`).
- `auth`: `offline` (default; `account` is the name) or `microsoft`
  (`account` is the account's email, only used to tell cached logins
  apart). A Microsoft login is cached in `auth_cache` and refreshed by
  itself; run `pearl_puller config.json --login` once to log in (it prints a
  link and a code to enter at microsoft.com/link) and exit. `--check`
  only checks the config and the chambers file. If the cached
  login ever stops working, the bot prints the same link in its log and
  waits.
- `home`: where the bot waits and walks back to after a pull. Without it,
  home is where the bot stands when it first goes out to pull, once it
  stands near one of its chambers (not where it spawns: on a server with a
  queue, like 2b2t, that's the queue). A home more than 100 blocks (in x or
  z) from that spot and from every chamber is replaced by that spot, with a
  log line: it would walk off after each pull.
- `whitelist`: player UUIDs. If not empty, only these players may use the
  bot. Everyone can only ever pull their own chambers. Someone not on it
  gets no answer at all, not even `pearl saved` (the log says so: `... but
  they aren't on the whitelist`, `ignored a command from ...`). This list is
  only for using the bot; it doesn't control who joins anything.
- `cooldown_s`: per-player time between answers (wall-clock: it runs on
  while the bot is offline). Pulls themselves have no cooldown. At most 86400, like `anti_afk.every_s` and
  `supplies.restock_every_s`.
- `queue_cap` (1 to 256, default 8): jobs waiting at once.
- `reach` (over 0, at most 6, default 4.5, vanilla's block reach): how
  close the bot's eyes get to a trapdoor or barrel. A chamber already in
  reach is clicked without a step, so park `home` within 4.5 blocks of
  your chambers for the fastest pulls.
- `max_clicks` (1 to 4, default 4): clicks per pull. The bot clicks again
  only after the server has acked the last click and the trapdoor it
  reports still hasn't moved 10 server ticks later, so a lagging server
  never gets a second click that would shut the trapdoor again. Server time
  only arrives every 20 ticks and counting starts at the first update after
  the ack, so a retry really comes 20 to 40 server ticks after the ack.
- `drop_pearls`: pearls the bot drops to you after a pull, so you can
  stash a new one right away; 0 drops none. Skipped when another pull
  is waiting, so that one starts at once.
- `supplies`: see [Supplies](#supplies).
- `pearl_limit`: chambers one player may have (0 is no limit). A pearl
  past the limit isn't saved and its owner is told so.
- `anti_afk`, `auto_look`, `auto_totem`, `auto_kill`: see
  [Between pulls](#between-pulls).
- `verify_ticks`: server ticks to wait for the pearl once the trapdoor
  flipped. Time is counted from the server's time updates, not the bot's
  clock. After 30 seconds the bot gives up and tells you it's stuck.
- `chat`: see [Chat](#chat).

## Chat

- `public_commands`: also take commands from public chat, like `load base`.
  Only signed-in player chat counts (a chat packet that carries the
  sender's UUID, checked against the name). `/say`, server broadcasts and
  plugin-formatted chat that arrives as a system message are ignored, so
  nobody can pass as you. Use it only on servers where display names can't
  be faked.
- `public_system_chat`: on servers that send public chat as plain
  `<Name> text` lines instead of signed player chat (2b2t does), also take
  those, the name looked up in the tab list. This is what ZenithProxy's
  Pearl+ plugin does. Off by default: a server or plugin message, a
  nickname or a chat bridge showing `<Name>` passes as that player (who can
  still only load their own pearls), so use it only where public chat isn't
  signed and names can't be changed.
  dripleaf-setup turns it on for bots that had Pearl+.
- `prefix`: a public command must start with this, e.g. `"!"` for
  `!load base`. Whispers never need it. No spaces.
- `reply_to`: where answers to commands go. `"whisper"` (default) always
  whispers, even for a command said in public chat, `"same"` answers
  where the command came from, `"public"` always says it in public chat.
- `notify_to`: where the messages nobody asked for right then go (pearl
  saved, pull done or failed, pearl limit). `"whisper"` (default);
  `"same"` follows the player's last command, and whispers if they
  haven't sent one yet (so one player can get some messages by whisper
  and some in public); `"public"`.
- `whisper_format`: how the bot whispers: a command with `{player}` and
  `{message}`, e.g. `"/w {player} {message}"` or `"/tell {player}
  {message}"` for servers where `/msg` is taken.
- `public_format`: how a public answer looks; must contain `{message}`
  and may contain `{player}`.
- `anti_spam`: appends a random tag to every line the bot sends, so
  servers' repeated-message filters don't block it. `length` (1 to 64)
  characters picked from `chars`, put into `format` where `{}` is (exactly
  one `{}`), e.g. `" {{}]"` gives `on my way {mrqtl7b71hj4]`. `whispers`:
  tag whispers too. Lines are cut to 256 characters, keeping the tag.
- `commands`: the words for each command, single words without spaces, no
  word in two lists. Matching ignores case.
- `messages`: every line the bot says. Set only the ones you want to
  change; `""` turns that message off. Placeholders in braces are filled in:

  | key | default | placeholders |
  |---|---|---|
  | `saved` | pearl saved | |
  | `limit_reached` | you already have {limit} pearls saved, not this one | `{limit}` |
  | `on_my_way` | on my way, {left} | `{left}` |
  | `queued` | queued #{place}, {left} | `{place}`, `{left}` |
  | `pearls_none_left` | last pearl | |
  | `pearls_one_left` | 1 pearl left | |
  | `pearls_left` | {count} pearls left | `{count}` |
  | `labelled` | newest chamber named {label} | `{label}` |
  | `no_chamber` | you own no pearl here | |
  | `forgot` | forgot chamber {label} | `{label}` |
  | `unknown_chamber` | you have no pearl by that name (`forget`) | |
  | `not_online` | you must be online | |
  | `busy` | busy | |
  | `pull_cooldown` | (unused: pulls have no cooldown) | |
  | `already_queued` | already queued | |
  | `queue_full` | queue full, try later | |
  | `reply_cooldown` | (unused: no answer inside `cooldown_s`) | |
  | `pulled` | pulled | |
  | `pulled_public` | (empty: off) said in public chat after a pull worked, e.g. `Member of divinity has been pulled!` | `{player}` |
  | `failed` | failed: {reason} | `{reason}` |

  `{left}` is one of the three `pearls_*` lines. `{reason}` comes from
  `messages.reasons`: `owner_offline`, `unreachable`, `pearl_missing`,
  `disconnected`, `flipped`, `no_change`, `stuck`, `combat`, `owner_left`,
  `attached`, `expired`, `cancelled` (a cancel isn't whispered: you asked
  for it). The HTTP API and webhooks don't use `messages`: their
  reasons are the default English text, whatever `messages` says. Scripts
  should go by the `reason` codes in `/status` (`owner_left`, ...), not
  this text.

## HTTP API

Off by default. With `api.enabled` the bot listens on `api.bind` (localhost
by default) and refuses to start without users or with an empty password.
Log in with HTTP Basic auth: your UUID (or your name while you're in the tab
list) and the password from `api.users`. The whitelist still applies. The
API is just another way to queue a pull: same ownership checks,
queue and safety rules as a whisper.

```sh
# pull (optionally by label); waits for the result
curl -u Notch:password -X POST 'http://127.0.0.1:8095/pull?label=base'
# {"result":"pulled"} or {"result":"failed","reason":"..."}
# don't wait: 202 {"result":"queued","place":1}, then poll /status
curl -u Notch:password -X POST 'http://127.0.0.1:8095/pull?label=base&wait=0'
# armed pull: works while you're offline; the bot waits at the chamber and
# pulls on the first tick your pearl is back after you join; 120 s
curl -u Notch:password -X POST 'http://127.0.0.1:8095/arm?label=base'
# 202 {"result":"armed","place":1}
# standby: the bot walks to the chamber and holds there for 120 s without
# pulling, even while you're online; a /pull then pulls at once
curl -u Notch:password -X POST 'http://127.0.0.1:8095/standby?label=base'
# 202 {"result":"standby","place":1}
# cancel your armed pull or standby (only before it has started clicking)
curl -u Notch:password -X POST http://127.0.0.1:8095/cancel
# {"result":"cancelled"}; 409 {"result":"failed","reason":"nothing to cancel"}
curl -u Notch:password http://127.0.0.1:8095/status
# {"connected":true,"attached":false,"in_queue":false,"queue_len":0,"last_failure":null,
#  "pull":{"kind":"arm","label":"base","state":"ready","reason":null,"expires_in":95,"updated":1796615000}}
curl -u Notch:password http://127.0.0.1:8095/chambers   # [{"label":"base","seen_at":1796610000}]
# detach the client attached to the bot (see Attach below)
curl -u Notch:password -X POST http://127.0.0.1:8095/detach
# {"result":"detached"}; 409 if nobody is attached, 404 if attach is off
```

Armed pulls and standbys both hold the bot at your chamber; at most two
can wait at once (queued or running). While yours is held and hasn't
started clicking:

- another `/arm` or `/standby` extends it to 120 s from now:
  `202 {"result":"extended","expires_in":120}`. No cooldown, but at most one
  extension every 10 s (`429 {"result":"failed","reason":"too soon"}`), and
  nothing is held more than 15 minutes after it was first made
  (`409 {"result":"failed","reason":"hold limit"}`).
- `/pull` (no label, or the same chamber's) pulls a standby straight away,
  with no cooldown and no "already queued"; the reply is a normal pull
  reply.
- if you go offline during a standby it becomes an armed pull: the bot
  pulls the moment you're back and your pearl is there. `/status` then says
  `"kind":"arm"`.
- `/cancel` ends it. `/status` shows `"state":"failed","reason":"cancelled"`.

If nothing happens before the time runs out it ends as
`"state":"expired"`. `pull.kind` in `/status` is `pull`, `arm` or
`standby`. Each player may make 12 pulls, arms, standbys and cancels a
minute in all (`429 {"result":"failed","reason":"slow down"}`).

With `api.admin_password` set, the user name `admin` with that password is
the admin login (the [admin screen](#the-admin-screen) uses it). It sees the
whole bot and never pulls, arms, holds or cancels (403):

```sh
curl -u admin:password http://127.0.0.1:8095/status
# {"admin":true,"connected":true,"online_since":1796615000,"username":"PearlBot",
#  "attached":false,"busy":false,"running":null,"queue_len":0,
#  "server_queue":null,"queue_server":false,"chambers":3,
#  "pearls":16,"food":16,"health":20.0,"hunger":20,"position":[11,-49,3],
#  "home":[11,-49,3],"pulls_done":4,"pulls_failed":1,
#  "last_pull":{"player":"Notch","result":"failed","reason":"your pearl isn't there","time":1796615074}}
curl -u admin:password http://127.0.0.1:8095/chambers   # every chamber
curl -u admin:password 'http://127.0.0.1:8095/chat?after=0'   # chat seen, {"lines":[{seq,time,text}],"last":N}
curl -u admin:password --data-binary '/msg Alice hi' http://127.0.0.1:8095/chat   # say it as the bot
```

`server_queue` is `{"position":42,"eta_s":3600,"queued_s":900}` while the
server holds the bot in a queue (2b2t's "Position in queue"), else `null`;
`queue_server` says the server queued it at some point since the program
started, so a restart would cost the wait again.

The API may run with only an admin and no `users`. A player named `admin`
logs in with their UUID.

Errors: 401 bad or missing login, 403 not whitelisted, 404 no such chamber,
409 already queued or running or not online, 429 a hold extended too soon or too many failed
logins (5 less than 30 s apart lock that IP out for 30 s; a good login
doesn't reset the count), 503 queue full, too many armed pulls, or busy
(someone is attached, or the bot is offline), 504 the job
didn't report back in time. Requests are capped (8 KiB of headers, 1 KiB of
body, 10 s to send them, 16 connections at a time, 8 from one address).

**No browser may use the API.** A request with an `Origin` header or any
`Sec-Fetch-*` header gets a bare 403 before its login is even looked at, so
a web page you visit can't make your browser pull, arm or cancel through
the bot (no cross-site requests, no DNS rebinding). curl, scripts, the
client mod and the hub don't send those headers. Every answer is JSON with
`Cache-Control: no-store` and `X-Content-Type-Options: nosniff`.

**Basic auth sends the password in plaintext.** `api.bind` must be loopback
or a Tailscale address; `"allow_public_bind": true` lifts that, only for a
TLS reverse proxy in front of it. Behind a reverse proxy every client shares the proxy's IP, so
the failed-login lockout locks them all out together.

## Attach

With an `attach` section the bot runs an [`azalea-attach`](../../../azalea-attach)
listener: a vanilla 1.21.4 client can connect to it, take the bot over
without the server seeing a reconnect, and hand it back by disconnecting.

```json
"attach": {
  "bind": "127.0.0.1:25570",
  "client_auth": "online",
  "allow": ["069a79f4-44e9-4726-a5be-fca90e38aaf5"],
  "refresh": "on"
}
```

- **`allow` grants full control of the bot's account** to everyone on it
  while they're attached. Empty (the default) lets nobody in.
- `bind` must be loopback or a private address unless
  `"allow_public_bind": true`. `client_auth` is `online` (checked with
  Mojang's session server, no offline fallback) or `offline` (loopback
  binds only). Bad settings refuse to start.
- `refresh`: `on` makes the bot lower and restore its view distance once
  per attach so the client gets complete chunks; the server sees those two
  settings changes. `off` sends nothing extra.
- `server_list`: what the listener shows in a client's multiplayer list,
  as ZenithProxy does. Every field optional:

  ```json
  "server_list": {
    "motd_game": "§8[§b{name}§8] §aIn game §8| §7online §f{online}\n§7pilot: §f{pilot}",
    "motd_queue": "§8[§b{name}§8] §eIn queue §f{position} §8| §7ETA §f{eta}\n§7queued §f{queued} §8| §7online §f{online}",
    "motd_offline": "§8[§b{name}§8] §cOffline §8| §7reconnecting",
    "icon": "head"
  }
  ```

  `§` colour codes work and `\n` starts the second line. `{name}` is the
  bot, `{online}` the time since it connected, `{pilot}` who is attached
  (`nobody`). The queue line is used while the server says `Position in
  queue: N` (2b2t, in chat, the action bar or the tab list header):
  `{position}`, `{queued}` (time in the queue) and `{eta}`, estimated
  from how fast the position went down over the last 20 minutes (`?`
  until it has moved). The queue ends at `Connected to the server` or
  after 90 s without a position. `icon`: `"head"` is the bot's face from
  its skin (fetched from Mojang's texture server only; Steve's face for
  accounts without one), `"none"`, or the path of a 64x64 PNG.

While someone is attached the bot starts no pulls (queued ones wait), a
pull that was running (or the walk home after one) stops where it is and
fails with `attached`, and new requests (whispers and `POST /pull`) get
`busy`. The bot's own chat doesn't reach the server while a person drives,
so whisper replies from that time (`busy`, `failed: bot is being
controlled`) are held, at most 8, and sent after the detach, one a second. `POST /detach` (any API
user) disconnects the attached client and gives the bot back.

## Supplies

The bot carries pearls to drop after pulls and food to eat. With
`supplies.barrel` set to a barrel (or chest) it can reach, it restocks when
idle:

- it walks to the barrel when it has fewer than `keep_pearls` pearls (only
  if `drop_pearls` is above 0) or fewer than `keep_food` food items, takes
  whole stacks until it has enough, and walks home. At most one trip every
  `restock_every_s` seconds, so an empty barrel isn't visited over and over.
- it eats when its food bar (0 to 20) is below `eat_below` (0 never eats).
  It eats anything with food value except chorus fruit (it teleports),
  rotten flesh, spider eyes, poisonous potatoes, pufferfish, suspicious stew
  and golden apples.

Restocking and eating only happen while no pull is queued or running and
nobody is attached; an attach stops a trip where it is.

A barrel is optional: pulls never need one. Without it the bot drops and
eats what it carries, and with no pearls left it skips the drop (a pull
then ends without the one-second hand-over wait). On a Hard server give
it some food so it can't starve over a long uptime: walking and healing
slowly drain its food bar.

## Speed

The bot clicks on the first client tick it can: an armed pull or a fired
standby the moment the owner's pearl is back in its world, a plain pull as
soon as it's in reach. To shave the rest:

- Park `home` within `reach` (4.5) of your chambers: no walk at all.
- Use Smart Standby (addon) or `/standby`: the bot already holds at the
  chamber, so a pull is one click.
- A pull that comes in while the bot walks home after the last one starts
  from where it is.
- "Pulled" is confirmed half a second after the pearl is gone (if its
  owner is still online), which frees the bot for the next pull.

## Between pulls

While nothing is queued or running and nobody is attached, the bot:

- `anti_afk`: swings its arm every `every_s` seconds so the server doesn't
  kick it for being AFK;
- `auto_look`: looks at the nearest player within `range` blocks;
- `auto_kill` (off by default): attacks the nearest mob within `range`
  blocks (at most 6; vanilla reach is 3) with its best sword or axe (moved
  to the first hotbar slot if it's in the main inventory), one full-strength
  hit each time its attack cooldown runs out. `mobs` picks the targets:
  living entity ids such as `"zombified_piglin"` (items, XP orbs and other
  non-living entities are never hit), plus `"hostile"` for every
  hostile mob except endermen and zombified piglins. Empty (the default)
  means `["hostile"]`; an unknown id stops the bot at startup. Players are
  never attacked. With `skip_named` (on by default) mobs with a name tag
  are left alone.

  For a gold farm, park the bot at the kill spot (set `home` there) and
  give it a sword:

  ```json
  "home": [100, 128, -40],
  "auto_kill": { "enabled": true, "range": 3.0, "mobs": ["zombified_piglin"] }
  ```

  It only fights while idle: during a pull, or while someone is attached,
  it stops. Angry piglins hit back, so keep `auto_totem` on and give it
  food (`supplies`).

`auto_totem` (on by default) keeps a totem of undying in the offhand
whenever nobody is attached, also during pulls.

`pull.state`: `queued`, `walking`, `ready` (at the chamber; an armed pull
waits here), `pulling`, `pulled`, `failed` (`reason`: `owner_offline`,
`unreachable`, `pearl_missing`, `disconnected`, `flipped`, `no_change`,
`stuck`, `combat`, `owner_left`, `attached`, `cancelled`) or `expired`. At
most 2 armed pulls and standbys queue at once (each holds the bot 2
minutes, longer when extended, never past 15).

**Players and peers never get coordinates**: chambers are labels only.
Only the admin login sees positions.

### Hub (many bots, one endpoint)

`sudo dripleaf-setup --hub` on each VPS (needs Tailscale up): every bot gets
a second listener, `api.peer_bind`, on the VPS's Tailscale address (100.x,
config refuses any other) with a random `api.peer_password`. That listener
takes only the `peer` login, and the `peer` login works nowhere else. It
writes `/opt/dripleaf/hub-peers.json` (secret: copy over SSH only). On the
VPS that runs the hub: `sudo dripleaf-setup --hub --peers other-vps.json`
(that VPS needs no bots of its own, and systemd 247 or newer). Peers are
named `HOST.BOT`, the host part shortened to keep the name within 32
characters.
The hub (`vps/dripleaf_hub.py`, standard library, `dripleaf-hub.service`)
runs as its own throwaway user (`DynamicUser`, config passed by systemd, the
bots' folder hidden), listens on 127.0.0.1:8098; give players HTTPS with `sudo tailscale funnel
--bg 8098`.

Players log in with their Minecraft account, the same check a server does:

```sh
POST /auth/start  {"name":"Notch"}                 # {"nonce":"<32 hex>"}, one use, 60 s
# client: serverId = mcHexDigest(sha1("dripleaf-hub|" + nonce)), then a
# Mojang session join with that serverId (the token stays with Mojang)
POST /auth/finish {"name":"Notch","nonce":...}     # {"token":...,"uuid":...,"expires_in":3600}
GET  /pearls   Authorization: Bearer TOKEN   # {"pearls":[{bot,server,label,seen_at,online}],"unreachable":0}
POST /pull     {"bot":"vps1.zenbot","label":"base"}   # 202 {"result":"queued","place":1}
POST /arm      {"bot":"vps1.zenbot","label":"base"}   # 202 {"result":"armed","place":1,"expires_in":120}
POST /standby  {"bot":"vps1.zenbot","label":"base"}   # 202 {"result":"standby","place":1,"expires_in":120}
POST /cancel   {}                                     # 200 {"result":"cancelled"}
GET  /status   # {"pulls":[{bot,kind,label,state,reason,expires_in,updated}]}
```

`mcHexDigest` is how Minecraft prints a server id: the SHA-1 read as a
signed number in hex (Java's `new BigInteger(digest).toString(16)`, a `-`
in front when negative, no leading zeros). The hub never picks the server
id itself, so a hub run by someone else can't hand your client a real
server's login to pass on. `name` in `/auth/start` is optional; given, the
nonce works only for that name.

`bot` may be left out: `/pull` and `/cancel` then go to the bot holding
your armed pull or standby (as its `/status` says), and otherwise the
request goes to the one bot with a chamber of yours by that label (409
`say which bot` if several have one). Extending, firing and cancelling work
through the hub exactly as above.

The hub passes on only these fields (never coordinates), keeps only token
hashes, logs paths without queries, rate-limits per IP (logins 10/min,
reads 120/min, logins 600/min in all) and per player (pulls, arms,
standbys and cancels 6/min), caps connections (32 in all, 8 from one
non-loopback address), closes any request still open after 20 s, and
refuses browsers (any `Origin` or `Sec-Fetch-*` header: 403) like the bot.

Peer API (what the hub calls, `peer` login, peer listener only):
`GET /info`, `GET /status?player=UUID`, `GET /chambers?player=UUID`,
`POST /pull?player=UUID&label=L`, `POST /arm?player=UUID&name=NAME&label=L`,
`POST /standby?player=UUID&name=NAME&label=L`, `POST /cancel?player=UUID`.
The whitelist still applies; requests answer at once (202).

## Webhooks

With a `webhooks` list the bot POSTs a JSON message to each URL when
something happens:

```json
"webhooks": [
  { "url": "https://discord.com/api/webhooks/...", "format": "discord",
    "events": ["pull_done", "pull_failed", "attached"] },
  { "url": "http://127.0.0.1:8096/hook" }
]
```

- `url`: `https://`, or `http://` to a loopback address only. Treat a
  Discord webhook URL as a password; the bot never logs it.
- `format`: `json` (default) sends the event itself, `discord` sends a
  Discord message that can't ping anyone (`allowed_mentions` is empty and
  markdown in names and labels is escaped).
- `events`: which events to send; empty or missing means all of them.
- `coords`: `true` adds chamber coordinates; off by default (a leaked
  webhook would leak your stash).

| Event | Fields |
|---|---|
| `connected` | `bot` |
| `disconnected` | `bot`, `reason` |
| `pull_queued` | `player`, `uuid`, `place` (1 is next), `via` (`whisper` or `api`) |
| `pull_done` | `player`, `uuid`, `trapdoor` |
| `pull_failed` | `player`, `uuid`, `trapdoor`, `reason` (the whispered text) |
| `chamber_added` | `owner`, `owner_name`, `trapdoor` |
| `chamber_forgotten` | `owner`, `trapdoor`, `label`, `why` (`forget`, `trapdoor_gone`, `pearl_gone`, `mixed_owners`) |
| `attached` | `player`, `uuid` |
| `detached` | |

Every JSON message also has `event` (the name above) and `time` (Unix
seconds), for example
`{"event":"pull_done","player":"Notch","uuid":"...","trapdoor":[8,-60,0],"time":1796615074}`.
A pulled chamber sends `pull_done` only, not `chamber_forgotten` as well.

Sending never holds up the bot. Each URL gets its own queue of 64 events
(new events are dropped when it's full) and its events go out in order.
A 429 is retried after its `Retry-After` (at most 30 s), a 5xx or network
error after 2 s, three tries in all; any other answer is final.

## Installing on a VPS

`vps/` has a setup program that turns the ZenithProxy pearl bots on a
Linux VPS into Dripleaf pearl pullers (or adds new ones), and `dripleaf`,
a small admin screen to watch and control them (Python 3.8 or newer,
standard library only; the installer checks). One command, as root:

```sh
curl -fsSL https://raw.githubusercontent.com/CaptainParis/dripleaf/main/azalea/examples/pearl_puller/vps/install.sh | sudo sh
```

It asks a few questions per bot (Enter takes the suggestion): its name,
where it stands, who may use it, a Discord webhook. A wrong answer is asked
again with what's wrong (coordinates that aren't three numbers or a height
outside -64..320, a server address that isn't one, a link that isn't a
Discord webhook, a player name Mojang doesn't know, a name already taken).
Each bot's answers are then shown together with "Is this right?"; no goes
through them again with the earlier answers as suggestions. Before
anything changes, it lists every bot ("Go ahead?"); no lets you type a
bot's name to change it, or stop with nothing done. Then, per bot:

1. **Finds ZenithProxy** in `/root`, `/home`, `/opt`, `/srv` and Docker
   containers of `ghcr.io/rfresh2/zenithproxy` (`--search DIR` for other
   places): any folder whose `config.json` is ZenithProxy's. It shows how
   each one runs: systemd, Docker, pm2, tmux, screen or a plain terminal,
   and any `@reboot` cron line.
2. **Takes over** from ZenithProxy's `config.json`:
   - the account: `authentication.accountType` `offline` stays offline
     (`authentication.username`), every other type becomes `"auth":
     "microsoft"`;
   - the server (`client.server.address` and `port`);
   - the whitelist (`server.extra.whitelist.whitelist[].uuid`, if enabled;
     it asks first);
   - the pearl loader's pearls (`client.extra.pearlLoader.pearls`, each
     `{id, x, y, z}`): `id` is the owner's player name, and `Name-label`
     becomes that player's chamber with that label. Names on ZenithProxy's
     own player lists (whitelist, friends) are taken as they are. Any other
     name is only used after you confirm it (an id like `base` could be a
     stranger's account; `--yes` skips them), then looked up with the
     offline-mode UUID for offline accounts, else Mojang.
     They're written to `chambers.json` as imported chambers (see [Setting
     up a chamber](#setting-up-a-chamber)) that the bot claims when it sees
     the pearl. ZenithProxy stores the block it clicks, so a pearl behind a
     lever or button is dropped once the bot sees it isn't a trapdoor;
   - any Discord webhook URL anywhere in the config or the container's
     environment (ZenithProxy itself has none, so it asks for one), as
     `{"format": "discord"}` webhooks;
   - the home: ZenithProxy saves none, so it offers a waypoint called home,
     stash, base or similar, or else where the bot logs in.
   Every generated config has `chat.public_commands: false` (bots that had
   Pearl+: public commands and plain `<Name>` lines on, words `load` and
   `pull` only) and whispers all answers (`reply_to` and `notify_to` `"whisper"`), the API on
   `127.0.0.1` from port 8095 up with a random `admin_password` (a port
   whose peer port, 100 higher, is free too, for `--hub`). It has no
   `supplies` section: a bot runs fully without a barrel (see
   [Supplies](#supplies)); add `supplies.barrel` later with `e` in
   `sudo dripleaf` if you want it to restock.
   Pass-through: when ZenithProxy's own server was on with a whitelist (and
   the account is a Microsoft one), it asks to keep it: an `attach` section
   on ZenithProxy's port (`0.0.0.0`, `allow_public_bind`, `client_auth`
   `online`) that lets the whitelisted players log in as the bot with a
   Minecraft 1.21.4 client (see [Attach](#attach)). ZenithProxy that let
   anyone in gets none.
3. **Backs up** ZenithProxy's settings (the files at the top of its folder,
   up to 20 MB each, and `plugins/`; not its program, logs or replays) to
   `/opt/dripleaf/backups/`, once.
4. **Signs in** a Microsoft account (`pearl_puller --login`): it shows a link
   and waits while you sign in on any device. This happens before
   ZenithProxy stops, so the account is offline for seconds only.
5. **Stops ZenithProxy and keeps it stopped**: `systemctl disable --now`
   (units that point at its folder, and the unit its processes actually run
   in), `docker update --restart=no` and `docker stop`, `pm2 stop` and
   `pm2 save` (as the user pm2 runs as), the `@reboot` cron line commented
   out (the crontab is backed up first), and SIGTERM (then SIGKILL after
   30 s) to ZenithProxy's own processes: its program, and java, python or a
   shell running its launcher, plus what they started. Then it watches for
   15 s that nothing starts it again. An editor, `less` or `tail` open in the
   folder is left alone, and so are tmux and screen sessions, SSH logins and
   shells. Nothing in ZenithProxy's folder is deleted or edited.
6. **Starts the bot** as `dripleaf-NAME.service` (user `dripleaf`,
   `Restart=always`, its folder the only writable one), and checks it gets
   online. If it doesn't within 45 s, it shows the lines of the bot's log
   that matter and what they likely mean (an address that doesn't exist,
   nothing answering on that port, a ban, a whitelist, a sign-in that isn't
   accepted, the account playing elsewhere) and offers to change the server
   address, then restarts the bot and checks again.

At the end it checks every bot (also any time with `sudo dripleaf-setup
--verify`): running, starting at boot, on its server (or in its queue), its
old ZenithProxy still stopped, and says what to do for any that isn't.

The program comes from the newest `pearl-puller-v*` GitHub release
(`pearl_puller-ARCH-linux.tar.gz` with a `.sha256`, built by
`.github/workflows/pearl-puller-release.yml` on such a tag); it's tried
once before it's installed, since it needs glibc 2.35 (Ubuntu 22.04, Debian
12) or newer. Without a download for this system (an older glibc, another
architecture), it installs Rust (rustup, in `/opt/dripleaf/rust`) and builds
that release's source, with temporary swap space on servers under 4 GB.
`install.sh` takes the setup from the same release, so the setup never
writes config the program doesn't know. With `--from-source`, or
`DRIPLEAF_REF` set to a branch other than `main`, everything comes from the
branch instead, built here. Everything lives in
`/opt/dripleaf`: `bin/`, `bots/NAME/` (config, chambers, Microsoft token),
`backups/`, `state.json`.

It's safe to stop and run again: each step checks what's done (backups have
a `.complete` marker, existing configs are kept, imported chambers aren't
added twice) and an interrupted run carries on with the same bot names. A
ZenithProxy that's running again after the move is offered to be stopped.

```sh
sudo dripleaf-setup                # find ZenithProxy bots and move them
sudo dripleaf-setup --add          # a new bot, from a few questions
sudo dripleaf-setup --login NAME   # sign a bot in to Microsoft again
sudo dripleaf-setup --update       # the newest dripleaf and program (see Updates)
sudo dripleaf-setup --auto-update on   # update by itself once a day (off: stop)
dripleaf-setup --dry-run --yes     # show everything it would do, change nothing
```

### Updates

`sudo dripleaf-setup --update` (or `u`, `u` in `sudo dripleaf`):

1. Finds the newest `pearl-puller-v*` release of the repository it was
   installed from (`state.json`; drafts and prereleases don't count).
2. Downloads `dripleaf_setup.py` and `dripleaf_tui.py` from that release's
   tag, checks they're whole Python, and replaces the installed ones. If
   the setup changed, the new one carries on; if the admin screen changed,
   it restarts itself.
3. Replaces the pearl puller program if that release isn't the one
   installed (the version, a release tag, `git:COMMIT` or `file:SHA256`, is
   in `state.json`). A system the download doesn't run on builds the
   release's source instead. Installed from a branch, it follows the
   branch's newest commit and builds it.
4. Restarts the bots still running the old program, each only once it
   isn't pulling, has no one waiting and no one attached (up to 10 minutes;
   a bot still busy is restarted by the next update run). A bot the server
   made wait in a queue (2b2t without priority) would wait again, so the
   automatic update never restarts it and `--update` asks first (default
   no); the admin screen's top line names such bots until you restart them
   with `r` when it suits.

Each bot is its own process (`dripleaf-NAME.service`), so adding an account
(`a` in the admin screen, or `--add`) starts only the new one: the others
keep their place in the queue.

`--auto-update on` adds `dripleaf-update.timer`, which runs
`dripleaf-setup --update --auto` once a day (at a random time within two
hours of midnight, or at boot if a day was missed), asks nothing, and logs
to `journalctl -u dripleaf-update`. The first setup offers to turn it on.
Only one setup runs at a time (`/opt/dripleaf/.setup.lock`). When GitHub
doesn't answer or a download fails, an update keeps what's installed and
tries again next time; it never falls back to building for that.

Going back: `sudo systemctl disable --now dripleaf-NAME` (so the bot doesn't
start again after a reboot) and start ZenithProxy the way you did before;
its folder is as it was.

To try it without a VPS, `vps/tests/fake_zenith.py DIR` makes a fake server
with two ZenithProxy installs (one offline with a whitelist, pearls, a
waypoint and an `@reboot` line; one Microsoft with a webhook and a systemd
unit), and `--root DIR` runs the setup inside it: files go under `DIR`, and
system commands (`systemctl`, `kill`, `docker`, `useradd`) are only
printed.

For a run with real systemd, `vps/tests/fake_vps/run.sh PATH/TO/pearl_puller`
starts a throwaway Ubuntu 24.04 container (Docker, systemd inside) holding
five running ZenithProxy installs, set up the awkward ways: tmux with a cron
line, a systemd unit, a unit running a wrapper script, a restart loop in
screen, an editor and `tail -f` open in a ZenithProxy folder. Then
`docker exec -it dripleaf-vps python3 /src/dripleaf_setup.py --binary
/root/pearl_puller` and `docker exec -it dripleaf-vps dripleaf`. The fake
bots are offline accounts on `127.0.0.1:25565` (a local test server).

```sh
python3 vps/tests/fake_zenith.py /tmp/fakevps
python3 vps/dripleaf_setup.py --root /tmp/fakevps --dry-run --yes --no-network
python3 vps/dripleaf_setup.py --root /tmp/fakevps --yes --no-network --binary path/to/pearl_puller
```

`python3 -m unittest discover -s vps/tests` runs the setup (in test mode),
hub and admin screen tests; none of them goes on the network.

## The admin screen

```text
 dripleaf 2/3 online                                          21:31:10
──────────────────────────────────────────────────────────────────────
   BOT            STATE     QUEUE CHMBR PEARLS  FOOD  LAST PULL
   stevebot       ○ stopped     -     -      -     -
 > zenbot         ● online      0     1     16    16  pulled Alice 2m ago
   testworld      ● online      0     0      -     -  no pulls yet (limited view)
──────────────────────────────────────────────────────────────────────
 s start  x stop  r restart  l logs  e edit  t texts  m sign in  a add bot  u update  q quit
```

`sudo dripleaf` shows every bot in `/opt/dripleaf/bots`, refreshed every 2
seconds: its state (online, joining, starting, stopped, crashed, attached,
or sign-in when a Microsoft login needs renewing), queue, chambers, pearls
and food it carries, and the last pull or failure. The numbers come from the
bot's API with the admin login (`GET /status`, `GET /chambers`); a bot
without `admin_password` is read with its first player login (fewer
numbers). The state comes from systemd.

Keys (shown at the bottom): arrows, `j`/`k` or `1`-`9` pick a bot.

- `Enter` (or `i`): info. State, player and position, account, server, API
  address and port, admin login (`p` shows the password), attach address,
  home, whitelist, chat mode, webhooks, chambers, pulls, systemd unit (PID,
  start time, boot, restarts), program version, folder, config path,
  source ZenithProxy. From there: `c` `l` `e` `t` `r`, `Esc` back.
- `c`: console. Live chat the bot sees (last 300 lines, each cut at 1024
  bytes) and an input line:
  Enter sends it as the bot, `/cmd` runs a command (`/msg Name hi`). Needs
  the admin login. `Esc` back.
- `s` start, `x` stop (asks), `r` restart (asks if the bot queued).
- `l` log (`journalctl -f`, Ctrl+C back).
- `e` config in `$EDITOR` (nano), checked with `pearl_puller --check`
  before saving, then offers a restart.
- `t` chat texts (`chat.messages`): Enter alone keeps, `off` disables,
  `d` default.
- `m` Microsoft login, `a` add bot, `u` update (`u` now, `a` auto-update
  on/off), `q` quit.

Top line: `update: ... (u)` when newer tools or program exist, names of bots
still on the old program, or `auto-update on`.

Narrower than 72 columns, each bot takes two lines (`q0 c1 p16 f16`) and the
keys wrap, so it fits a phone in Termux (40 columns). `dripleaf --once`
prints the same as plain text.

**Why Python and curses:** both programs are Python 3.8+ with only the
standard library. Python 3 is already on nearly every VPS image (the
installer adds it if not) and in Termux (`pkg install python`), and curses
comes with it, so there's nothing to compile, no pip and no packages to
keep in sync: the install is two files. A Rust or Go TUI would need a
build or a download per architecture for something that only draws text,
and a shell script couldn't parse ZenithProxy's JSON or draw a live screen
reliably.

## Releases

Installs and the updater take the program from GitHub releases tagged
`pearl-puller-v*`. To make one, tag a commit on `main` and push the tag:

```sh
git tag pearl-puller-v0.2.0
git push origin pearl-puller-v0.2.0
```

`.github/workflows/pearl-puller-release.yml` then builds the program for
x86_64 and aarch64 Linux on Ubuntu 22.04 (so it runs on glibc 2.35 and
newer), checks that it starts, and uploads `pearl_puller-ARCH-linux.tar.gz`
with its `.sha256`. The release is a draft until both builds have uploaded,
so the updater never picks up a release without the program. VPSes with
auto-update on install it within a day; bots restart when they're idle.

## Combat hooks

`combat.rs` has a `Combat` trait the bot asks before walking, before each
click, every tick during a job, and when the server says the bot was hit.
It answers `Go`, `Pause` or `Abort`. The example ships `NoCombat`, which
always says go; put your own in `State::combat`. Paused time still counts
toward the 30 second click limit and the job deadline, and an abort fails
the pull.

The example uses an offline-mode account; see the other examples for
Microsoft accounts.

## Credits

Design inspired by ShaysBot's auto pearl (MIT) and PearlPlus.
