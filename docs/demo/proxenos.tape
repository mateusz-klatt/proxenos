Output "proxenos.gif"

Require proxenos
Require sed

Set Shell "bash"
Set FontFamily "Menlo"
Set FontSize 18
Set Width 1180
Set Height 640
Set Padding 20
Set Framerate 20
Set Theme "GitHub Dark"
Set TypingSpeed 35ms

Hide
Type `unset PROMPT_COMMAND; export PATH="$HOME/bin:/usr/bin:/bin"; export PS1='$ '; mask() { sed -e "s#$HOME#~#g"; }; clear` Enter
Wait+Line@5s /^\$$/
Show
Sleep 500ms

# Frame 1: check installed Proxenos version
Type "proxenos --version" Enter
Wait+Line@5s /^\$$/
Sleep 2s

# Frame 2: verify client integration, provider CLIs, and MCP handshake
Type "proxenos doctor | mask" Enter
Wait+Line@15s /^\$$/
Sleep 4.5s

# Show the sanitized result captured from one real MCP call.
Type "# Recorded live Proxenos MCP call" Enter
Wait+Line@5s /^\$$/
Type "cat live-display.jsonl" Enter
Wait+Line@5s /^\$$/
Sleep 5s
