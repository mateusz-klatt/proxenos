Output "docs/demo/proxenos.gif"
# TODO: VHS 0.12.1 invokes ffmpeg for .webp outputs, and Homebrew ffmpeg 9.1 on this
# machine has no libwebp encoder ("Encoder not found", which aborts all outputs).
# After rendering the GIF, convert it with:
#   gif2webp -q 85 docs/demo/proxenos.gif -o docs/demo/proxenos.webp
# Output "docs/demo/proxenos.webp"

Require proxenos
Require sed
Require claude
Require jq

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
Type `unset PROMPT_COMMAND; export PS1='$ '; mask() { sed -e "s#$HOME#~#g"; }; clear` Enter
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

# Frame 3: real delegation from Claude Code to the Proxenos codex tool
# TODO: Stream-json event shape and mcp__plugin_proxenos_proxenos__codex tool name were
# verified against the installed Claude Code 2.1.333 binary schemas and Proxenos source
# without running a live model turn; confirm live output, line wrapping, and Claude
# tool-permission settings when rendering the full tape.
Type@8ms `claude -p "Use the proxenos codex tool with model gpt-6.1-terra and effort low to answer: reply with the single word OK. Then report its answer." --model haiku --output-format stream-json --verbose | jq -c 'if .type == "assistant" then .message.content[]? | select(.type == "tool_use" and (.name | test("^mcp__(plugin_proxenos_)?proxenos__codex$"))) | {type, name, input} elif .type == "user" then .message.content[]? | select(.type == "tool_result") | (.content | (if type == "array" then map(select(.type == "text") | .text) | add else . end) | strings | fromjson? // empty) | objects | select(has("observed") and has("reported")) | {type: "tool_result", failure, reported: {content: .reported.content}, observed: {duration_ms: .observed.duration_ms}} elif .type == "result" then {type, result: (.result // .errors)} else empty end' | mask` Enter
Wait+Line@60s /^\$$/
Sleep 4.5s
