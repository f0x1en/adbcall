# Records docs/demo.gif from the demo phone (no real data): `vhs contrib/demo.tape`
# Needs adbcall and adbcalld on PATH (cargo install --path crates/adbcall{,d}).

Output docs/demo.gif
Set Shell "bash"
Set FontSize 15
Set Width 1280
Set Height 620
Set Padding 16
Set TypingSpeed 70ms

Hide
Type "export ADBCALL_SOCKET=$XDG_RUNTIME_DIR/adbcall-vhs.sock; adbcalld --demo --socket $ADBCALL_SOCKET 2>/dev/null & sleep 1; clear"
Enter
Show

Type "adbcall"
Sleep 400ms
Enter
Sleep 2.5s

# browse conversations
Down
Sleep 900ms
Down
Sleep 900ms
Up
Sleep 900ms
Up
Sleep 3s

# a new SMS arrives (the demo phone sends one ~8 s in); reply to it
Enter
Sleep 600ms
Type "on my way!"
Sleep 500ms
Enter
Sleep 2s

# calls tab; the phone starts ringing ~16 s in
Type "2"
Sleep 3.5s
Type "a"
Sleep 3s

# search contacts, then notifications
Type "3"
Sleep 800ms
Type "/"
Type "sa"
Sleep 1.5s
Escape
Type "4"
Sleep 3s
Type "?"
Sleep 2.5s
Type "q"
Sleep 300ms
Type "q"
Sleep 500ms

Hide
Type "kill %1"
Enter
