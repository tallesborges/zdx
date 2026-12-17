# Telegram posts

This job's final output is not posted to Telegram. When the job sends a message to Telegram, post it with `zdx telegram post` or the Telegram tool's `post` action, and write the text as the guide below says: it is rendered the same way as a chat reply in Telegram. Use `send-message` only when the job asks for raw HTML or plain text, and `send-document` for files. On the command line, pass the text from a file (`--text "$(cat FILE)"`): backticks inside a double-quoted argument run as commands.
