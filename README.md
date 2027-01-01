# GitHub Copilot for Qt Creator

Inline code-completion suggestions from GitHub Copilot directly in the
Qt Creator code editor. Stop typing for a moment at the cursor position and
a suggestion appears as ghost text: press **Tab** to accept it, or use
*Next/Previous Copilot Suggestion* to cycle through alternatives.

Under the hood, a small Rust service handles signing in to GitHub and
talking to the Copilot service.

> This plugin is experimental, as with most tools based on Generative AI.

## Requirements

- Qt Creator 21.0 or newer
- An active GitHub Copilot [subscription](https://github.com/features/copilot)

## Installing

Install the plugin from the Qt Creator extension registry
(*Settings ⇒ Extensions*), or download a release archive from
[GitHub Releases](https://github.com/timblechmann/qt-creator-copilot-rs/releases)
and install it from file in the same dialog. Then enable **CopilotRs** in the
extensions list and restart Qt Creator.

This plugin can be installed alongside Qt's built-in Copilot plugin, but
enable only one of them at a time to avoid duplicate suggestions.

## Getting started

1. Open *Settings ⇒ AI ⇒ Copilot (Rust)*.
2. Click **Sign In** and follow the instructions in your browser to authorize
   access with your GitHub account.
3. Tick **Enable Copilot** and close the settings.

A Copilot toggle appears in the status bar, from where you can enable or
disable suggestions at any time. You can also enable Copilot per project
from the project's settings.

## Settings

- **Auto request** — request a suggestion automatically 150 ms after you stop
  typing (on by default). When off, trigger one manually with
  *Request Copilot Suggestion*.
- **Display delay** — how long after your last keystroke an automatically
  requested suggestion appears at the earliest (500 ms by default, 0 to show it
  as soon as it arrives). Suggestions you ask for yourself are not delayed.
- **Suggest next edits** — on by default, see below.
- **Use context from other open files** — send content from more files than the
  one you are editing to improve suggestions (on by default): similar parts of
  other open files of the same language, recent edits made to open files, and
  the header or source file belonging to the current one, even if it is not
  open. Only files for which Copilot is enabled are used.
- **Model** — the completion model to use; *Automatic* takes the service's
  default.
- **GitHub Enterprise URL** — for GitHub Enterprise Server instances.
- **Proxy / Reject unauthorized** — use a proxy server for the connection,
  and whether to accept certificates the proxy presents.

Your code context is sent to GitHub's Copilot service to produce suggestions.
This includes the text around the cursor, the file's path within the project,
nearby diagnostics, and your recent edits to it. When a suggestion is displayed,
the one that would follow it may be requested ahead of time (not on the free
plan).

## Next edit suggestions

With **Suggest next edits** ticked, Copilot predicts the change which follows
your edits, such as updating the other uses of what you just renamed, including
rewrites and deletions a few lines around the cursor. The lines to be replaced
are highlighted, the new ones are previewed below them, and a mark appears in
the margin.

If there is nothing to change around the cursor, Copilot is asked where in the
file you are likely to edit next, and for the edit at that place. It is often
out of view; a hint at the cursor's line then names the line of the edit.

When you rename an identifier and none of the lines around the cursor uses the
old name, Copilot is first asked about the nearest line which still does, and
after applying that edit about the next one.

- **Tab** goes to the edit if the cursor is elsewhere, and applies it if the
  cursor is on the edited lines. One undo step takes it back.
- **Esc** dismisses it.

With the hint, **Tab** goes to the edit, where a second **Tab** applies it, and
**Esc** dismisses it. *Go Back* (Alt+Left) returns to where you were. Moving the
cursor off the hint's line removes the hint. Without it, both keys keep their
usual meaning while the edit is out of view.

A completion at the cursor goes first: no next edit is shown while there is one.
Requests are made after you edit, or when you move the cursor near a recent
edit, and only with *Auto request* on (*Request Copilot Suggestion* asks for
both at any time). With FakeVim, Tab and Esc keep their meaning in command mode.

Finding an edit away from the cursor takes up to two further requests, which
send the same as below, with up to about 3000 tokens of the file to ask for the
place.

Each request sends the file you are editing (up to about 1500 tokens around the
cursor or the predicted place), its path within the project and your recent
edits. With *Use context from other open files* on, it also sends your recent
edits to other open files and the code around them. Content exclusion applies as
for completions, plain text files and files which commonly hold secrets (such as
`.env` or private keys) are never used as context for other files.

Next edit suggestions need a model the service offers to your account for this,
and another one to predict the place of edits away from the cursor.
They are not available on plans with a limited quota, such as the free plan, as
the requests would use it up without you asking.

If your organization configures
[content exclusion](https://docs.github.com/en/copilot/how-tos/configure-content-exclusion),
excluded files are neither completed nor sent as context. Nothing is sent when
the rules cannot be determined. Determining them needs `git` for files in a
repository, and `ssh` for remotes which name an SSH host alias.
Sign out any time from the settings page; this removes your stored sign-in.

## Troubleshooting

To see what becomes of next edit suggestions, and why there is none, enable the
debug messages of the categories `qtc.copilotrs.client` (the service) and
`qtc.copilotrs.nextedit` (the editor), either by starting Qt Creator with
`QT_LOGGING_RULES="qtc.copilotrs.*.debug=true"` set, or in
*Tools ⇒ Debug Qt Creator ⇒ Show Logs*.

## License

The plugin is available under the [GPL-3.0 license with the Qt GPL
exception](LICENSE); the Rust service is licensed under
[MIT](agent/LICENSE-MIT).
