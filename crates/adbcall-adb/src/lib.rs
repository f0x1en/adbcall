//! Async client for the adb server protocol.
//!
//! Talks to the `adb` server (normally `127.0.0.1:5037`) directly over TCP instead of spawning
//! the `adb` binary for every command.
