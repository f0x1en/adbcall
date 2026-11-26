# adbcall

Use your Android phone's SMS, calls, contacts and SIM from your Linux PC, over adb. No app on the phone.

Work in progress. Planned:

- `adbcalld`: a daemon that owns the adb connection, tracks phones as they come and go, caches data and pushes events (new SMS, incoming call) to clients over JSON-RPC on a Unix socket.
- `adbcall`: CLI and terminal UI on top of the daemon.
- SMS (read, send), calls (log, dial, answer, hang up), contacts on the phone and the SIM (create, read, update, delete), SIM and network info, notification mirroring, Wi-Fi adb, Bluetooth call audio on the PC.

Speaks the adb server protocol directly instead of spawning `adb` for each command.
Root is never needed.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
