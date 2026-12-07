# adbcall

[![Android emulators](https://github.com/f0x1en/adbcall/actions/workflows/emulator.yml/badge.svg)](https://github.com/f0x1en/adbcall/actions/workflows/emulator.yml)

Text, call and see notifications from your Android phone on your Linux PC, over USB or
Wi-Fi. Like KDE Connect, but with **no app on the phone and no root**: it talks to the phone
through adb, which every Android already has.

![adbcall terminal UI: conversations, a reply, a call answered, notifications](docs/demo.gif)

*Recorded on the built-in demo phone; all names and messages are made up.*

## Try it

Without a phone (a made-up phone that gets messages and calls while you watch):

```sh
cargo install --path crates/adbcalld
cargo install --path crates/adbcall
adbcalld --demo &
adbcall
```

With your phone: turn on USB debugging (Settings > About phone > tap "Build number" 7
times, then Developer options > USB debugging), plug it in, allow the PC, then:

```sh
adbcalld &      # or the systemd unit below
adbcall
```

## Compared with KDE Connect

| | adbcall | KDE Connect |
|---|---|---|
| App on the phone | none (USB debugging on) | KDE Connect app |
| SMS: read, send, reply from a popup | yes | yes |
| Calls: see ringing, answer, hang up, dial | yes | ringing only (answer on phone) |
| Call log, contacts (read and edit) | yes | contacts read |
| Phone notifications on the PC | yes | yes, plus reply in some apps |
| Battery, signal, unread in the bar | yes (waybar) | yes (tray) |
| Wi-Fi | yes (adb over Wi-Fi) | yes |
| Send files and links to the phone | yes | yes |
| Clipboard, media control | no (screen and clipboard: use [scrcpy](https://github.com/Genymobile/scrcpy)) | yes |
| Desktop | any; made for Sway (waybar, mako, fuzzel) + a terminal UI | KDE, GNOME via GSConnect |

## What works

| Area | Read | Write |
|---|---|---|
| SMS | messages, threads, new-message events | send (single and multipart), pick the SIM, wait for sent/failed |
| Calls | call log, call state per SIM, ringing events | dial (pick the SIM), answer, hang up |
| Contacts | SIM, phone storage, app-synced (read-only) | create (phone storage by default), edit, delete; export and import vCard |
| Notifications | all apps' notifications, new-notification events, desktop popups | |
| Battery | level, charging, change events | |
| SIM | carrier, country, state, network, signal, default SIM for SMS/calls/data | |
| Phones | several at once, plugged in and out at any time, over USB or Wi-Fi | |

Tested on a real Samsung phone (Android 13) and, in CI, on Android emulators for each
version below: SMS in and out, answering, dialing and hanging up, contacts, notifications.

| Android | 9 | 11 | 13 | 15 |
|---|---|---|---|---|
| SIMs, battery, status | yes | yes | yes | yes |
| Calls: answer, dial, hang up | yes | yes | yes | yes |
| Call log | no¹ | no¹ | yes | yes |
| SMS read and send | no¹ | yes | yes | yes |
| Contacts | yes | yes | yes | yes |
| Notifications | yes² | yes | yes | yes |

¹ The phone does not let adb read it on that version (`READ_SMS` / `READ_CALL_LOG`).
² Not covered by CI (the emulator cannot post a test notification before Android 10).

## How it works

```
adbcall (CLI and TUI)    ──JSON-RPC over a Unix socket──>  adbcalld
                                                              │
                                     adbcall-core: SMS, calls, contacts, SIM
                                                              │
                                     adbcall-adb: the adb server protocol (TCP 5037)
                                                              │
                                                     adb server ── USB ── phone
```

- `adbcall-adb` speaks the adb server protocol directly (device tracking, shell v2 with exit
  codes) instead of spawning `adb` for every command.
- `adbcall-core` reads the phone's content providers exactly: `content query` output has no
  escaping, so every list is checked against an id-only query (and SQL `length()` where the
  provider allows it), and suspicious rows are fetched again column by column.
- Sending SMS and answering calls use the phone's own system services (`isms`, `telecom`)
  as the adb shell user, with transaction codes per Android version.
- `adbcalld` tracks phones, serves JSON-RPC 2.0 (one message per line) and polls each phone
  cheaply for new messages, call changes and notifications, which it pushes as events.
  Notifications come from `dumpsys notification --noredact`; ongoing ones (music, sync)
  and group summaries are not events.

## Run the daemon

```sh
cargo install --path crates/adbcalld
mkdir -p ~/.config/systemd/user
cp contrib/systemd/adbcalld.service ~/.config/systemd/user/
systemctl --user enable --now adbcalld
journalctl --user -u adbcalld -f
```

The socket is `$XDG_RUNTIME_DIR/adbcall.sock`, readable by your user only. Try it:

```sh
echo '{"jsonrpc":"2.0","id":1,"method":"sims.list"}' | socat - UNIX-CONNECT:$XDG_RUNTIME_DIR/adbcall.sock
```

Methods and events are listed in [`crates/adbcall-proto/src/methods.rs`](crates/adbcall-proto/src/methods.rs)
and [`events.rs`](crates/adbcall-proto/src/events.rs).

## Wi-Fi

The phone and the PC must be on the same network. Two ways:

- Any Android: plug the phone in once and run `adbcall wifi enable`. Then unplug it. This
  lasts until the phone reboots.
- Android 11 and newer: turn on Developer options > Wireless debugging > Pair device with
  pairing code, then `adbcall wifi pair HOST:PORT CODE` and
  `adbcall wifi connect HOST:PORT` (the address on the Wireless debugging screen, not the
  pairing one). Paired phones survive reboots; the adb server finds them again by itself.

The daemon remembers each address in `$XDG_STATE_HOME/adbcall/wifi` and reconnects it
every 10 seconds when it drops. `adbcall wifi disconnect HOST:PORT` forgets it. A phone on
USB and Wi-Fi at once counts once; `adbcall devices` shows the other link as `second link`.

## Desktop

Made for Sway with waybar, mako and fuzzel (any notification daemon with actions works).

**Popups.** `adbcall watch --desktop` shows phone notifications, ringing calls and new SMS
as desktop popups. Clicking a ringing popup answers; clicking an SMS popup opens a fuzzel
prompt and sends the reply. Decline is the second action: with mako, open it with
`makoctl menu fuzzel --dmenu`. The phone's own SMS app popup is skipped, so a message
shows once. Start it with Sway:

```
exec adbcall watch --desktop
```

**Bar.** `adbcall status --waybar` keeps printing JSON lines for a waybar `custom` module:
battery and unread SMS as text; model, link, battery and SIMs in the tooltip; classes
`disconnected`, `charging`, `low` and `unread` for styling. See
[`contrib/waybar/`](contrib/waybar/). `adbcall status` prints the same once.

**Menu.** `adbcall menu` opens fuzzel with: Send SMS, Call, Answer, Hang up, Wi-Fi: enable,
Open TUI. Contacts are listed by name; a typed number works too. Bind it in Sway, e.g.
`bindsym $mod+p exec adbcall menu`, or use it as the waybar click.

**Send to phone.** `adbcall send FILE...` copies files to the phone's Download folder (the
gallery and file apps see them at once); `adbcall send https://...` opens a link on the
phone. For a file manager's "Open with" menu, install
[`contrib/adbcall-send.desktop`](contrib/adbcall-send.desktop) to
`~/.local/share/applications/`; it shows a popup when done.

**Photos.** `adbcall photos [DIR]` copies new camera photos and videos from the phone to
`DIR` (default `~/Pictures/Phone`). Files already there with the same name and size are
skipped, so running it again copies only new ones.

**Camera.** `adbcall camera [OUT]` takes a photo with the phone's camera, straight to the PC;
`--front` uses the front camera, `--video SECONDS` records a clip instead (`--video 0` runs
until Ctrl+C), and `--audio` adds the microphone to a video. `OUT` is a file or folder
(default `~/Pictures/Phone/cam-<time>.jpg|.mp4`). The phone's screen stays off and no camera
app opens. Needs [scrcpy](https://github.com/Genymobile/scrcpy) (and ffmpeg for a photo), and
the camera over adb works only on Android 12 and newer.

**Contacts.** `adbcall contacts add NAME NUMBER` saves to phone storage, which the phone's
Contacts app shows (`--sim` saves to the SIM instead). `adbcall contacts export FILE.vcf` saves
every contact, from the SIM, phone storage and synced apps, to one vCard file; the same person
in several places becomes one card. `adbcall contacts import FILE.vcf` adds a vCard file (from
`export` or another phone's export) to phone storage and skips anyone whose number is already
there. To move SIM contacts into phone storage: export, then import.

## Terminal UI

Run `adbcall` with nothing after it (or `adbcall tui`): conversations, call log, contacts
and the phone's notifications in tabs. The top line shows model, link, battery, signal per
SIM and unread SMS; tabs show unread and notification counts. Everything updates live.
The mouse works: click a tab or a row, click a row again to act on it, scroll lists and
chats with the wheel.

| Key | Action |
|---|---|
| `Enter` | the obvious thing: reply (Messages), call back (Calls), write (Contacts) |
| `n` | new message: type a name or number, `Enter` to write |
| `c` | call the selected person |
| `a` / `e` | answer / end a call |
| `/` | search the list on any tab (`Esc` clears) |
| `1`–`4`, `Tab` | switch tabs |
| `?` | all keys |
| `q` | quit |

## Tests

```sh
cargo test --workspace                          # unit, property, fake-phone and end-to-end tests
cargo test --workspace -- --ignored             # against a real phone (some write a temporary contact)
```

Test data is synthetic; no real messages or contacts are in the repository.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
