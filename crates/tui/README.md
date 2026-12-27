# tinytui

A terminal client for tinyclient. It shows the same accounts and messages as the desktop app, in
iTerm2, with a keyboard and mouse. It talks to tinyclient's background service, `chatd`, which
does the actual networking.

It covers text, emoji, images and files. Calls, audio and video are left out on purpose.

## Requirements

- macOS and iTerm2, run locally. Other terminals, tmux, SSH, Linux and Windows are untested.
- The tinyclient desktop app, the same version as this client, with your accounts signed in.
  Sign-in is done there; the terminal client cannot do it yet.
- To build: Rust 1.100.1 or newer.
- Optional: a [Nerd Font](https://www.nerdfonts.com/) for network logos.

## Build and run

From the repository root:

```sh
cargo build --release -p tinyclient-tui
./target/release/tinytui
```

If no `chatd` is running, `tinytui` starts one: the file named in `TINYCLIENT_CHATD`, else a
`chatd` beside `tinytui`, else the one inside `tinyclient.app` in `/Applications` or
`~/Applications`.

If the client reports different versions, rebuild it from the source matching your desktop app,
or quit and reopen tinyclient.

To try it with made-up data, without touching your accounts:

```sh
cargo build -p chatd -p tinyclient-tui
export TINYCLIENT_DIR=/tmp/tt-demo
./target/debug/chatd --seed-demo=live &
./target/debug/tinytui
```

## The screen

A row of network tabs across the top, the inbox on the left, the conversation and compose box in
the middle, and an open thread on the right. Drag a border to resize; double-click it to reset.

The inbox lists conversations you might answer, not only unread ones: direct and group messages,
starred ones, what the network lists for you, and channels that recently mentioned you. Press `u`
to show only unread. Bots are folded into one `Apps` row.

## Keys

Press **`?`** for the full list. `q` quits from the lists and messages; `Ctrl+C` quits anywhere.

### Getting around

| Key | Does |
|---|---|
| `j` / `k`, arrows | Move in a list, or scroll messages |
| `Enter` | Open the selected conversation |
| `Esc` | Back, or close what is open |
| `Ctrl+K` or `:` | Command palette: jump to a conversation or person, search messages, run commands |
| `1`–`9`, `0` | Show one network, or all (also with `Option`). In Home and other lists, a number moves the list to that network; `0` returns to the Inbox |
| `u` | All / unread |
| `n`, `f`, `s`, `t` | Home, Folders, Spaces, Threads (from a list) |
| `I` | Back to the Inbox (from a list) |
| `b` | Browse a Space's public channels (Slack and Teams only) |

### Messages

| Key | Does |
|---|---|
| `i` or `Enter` | Write a message |
| `[` `]` | Select the previous or next message |
| `R` | Reply |
| `e`, `x` | Edit or delete your message |
| `+` | React |
| `T` | Open the thread. On a message with no replies this can start one; on Discord that happens at once |
| `Ctrl+T` | Switch between the conversation and thread compose boxes |
| `o` | Open a link or file |
| `s` | Show or hide spoilers |
| `t` | Retry a failed send |

### Writing

| Key | Does |
|---|---|
| `Enter` | Send |
| `Shift+Enter` or `Option+Enter` | New line |
| `Up`, in an empty box | Edit your last message |
| `Ctrl+O` | Emoji, stickers and GIFs |
| `:name`, `@name` | Complete an emoji or a mention |
| `Ctrl+G` | Attach a file by path (or drag it onto the window) |
| `Ctrl+X` | Remove the last attachment |
| `Esc` | Leave the box |

### Channels

`m` mute, `*` star, `M` mark as read, `L` leave (asks first; Enter means yes). Each appears only
where the network allows it.
A starred conversation shows `♥` in the lists and beside its name above the messages; a muted one
shows `⊘`.

## Mouse

The bottom line of the list pane switches view: `→ Home` from the Inbox (the network of the
highlighted row), `→ Inbox` from any other list.

Click tabs, conversations, messages, reactions, thread counts, links and files. The wheel scrolls
whatever is under the pointer. To select text, hold `Option` while dragging.

## Network marks

Each network has its own shape or logo as well as a colour, so you never need colour to tell them
apart. Without a Nerd Font: `▲` Discord, `■` Slack, `★` Tiny, `◆` Mattermost, `▼` Telegram,
`✚` Teams, `◉` Signal, `◈` Messages. A red tab with `⚠` is not connected.

Logos appear when your iTerm2 profile's font is named as a Nerd Font. To choose yourself, set
`TINYCLIENT_ICONS=nerd` or `TINYCLIENT_ICONS=shapes`.

## Good to know

- Nothing is sent until you press `Enter`. Pasting never sends.
- Unsent text stays with its conversation until you quit. It is not saved as a draft.
- Messages are marked read only when the window has focus and they are on screen.
- Only `http`, `https` and `mailto` links open. Scripts, apps, installers and unknown file types
  are refused.

## Not yet available

Sign-in and sign-out, settings, presence and status, profiles, member lists, pins, polls,
scheduled send, and per-file options such as spoiler or alt text.

## Roadmap

- Sign in from the terminal, then stop relying on the desktop app, so that `tinytui` is all you
  need to install.

## Known limitations

- Running the desktop window and this client together: the focused or last-focused client decides
  which conversation and server get live extras; the other still receives messages. This needs a
  `chatd` built from this branch (per-client watching), not the one inside
  `/Applications/tinyclient.app`; against that older `chatd` the two still overwrite each other's
  watching state.
- Muting on Tiny may not last; the desktop app keeps Tiny mutes itself.

## Developing

See [DEVELOPING.md](DEVELOPING.md). Keep both files current when behaviour changes.
