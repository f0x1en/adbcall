# adbcall

Use your Android phone's SMS, calls, contacts and SIM from your Linux PC, over adb.
No app on the phone, no root.

Work in progress: the phone layer, the daemon, the CLI, the terminal UI and notification
mirroring work; Wi-Fi and Bluetooth call audio come next.

## What works

| Area | Read | Write |
|---|---|---|
| SMS | messages, threads, new-message events | send (single and multipart), pick the SIM, wait for sent/failed |
| Calls | call log, call state per SIM, ringing events | dial (pick the SIM), answer, hang up |
| Contacts | SIM, phone storage, app-synced (read-only) | create, edit, delete on the SIM and in phone storage |
| Notifications | all apps' notifications, new-notification events, desktop popups | |
| SIM | carrier, country, state, network, signal, default SIM for SMS/calls/data | |
| Phones | several at once, plugged in and out at any time | |

Tested against a Samsung phone with Android 13. System-call codes for Android 9 to 15 come
from AOSP sources; only Android 13 is verified on a real phone.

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

## Desktop notifications

`adbcall watch --desktop` prints events and shows phone notifications and ringing calls as
desktop notifications through `notify-send`. To start it with Sway:

```
exec adbcall watch --desktop
```

## Terminal UI

`adbcall tui` opens a full-screen view: conversations, call log and contacts in tabs. New
SMS and ringing calls show up live.

| Key | Action |
|---|---|
| `1` `2` `3`, `Tab` | Messages, Calls, Contacts |
| `j` `k`, arrows | move |
| `m`, `Enter` | write an SMS to the selected person (`Enter` sends, `Esc` cancels) |
| `c` | call the selected person |
| `a` / `e` | answer / end a call |
| `/` | filter contacts |
| `r` | reload |
| `q`, `Ctrl+C` | quit |

## Tests

```sh
cargo test --workspace                          # unit, property, fake-phone and end-to-end tests
cargo test --workspace -- --ignored             # against a real phone (some write a temporary contact)
```

Test data is synthetic; no real messages or contacts are in the repository.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
