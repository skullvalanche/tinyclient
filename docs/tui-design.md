# tinyclient-tui: a terminal client

Status: proposed, 2026-12-25. Nothing is built.

## Goal

A rich terminal client for every network chatd supports, covering text and emoji. It is a second
shell beside the GPUI window, not a replacement of anything in chatd.

First target: iTerm2 on macOS, run locally, no tmux. SSH and tmux are not goals.

## Not in scope

- Calls, screen share, the microphone, recording voice messages
- Inline video (open in the system player)
- Self-update, packaging, mobile, Linux and Windows polish
- Any change to `chatd`, `protocol` or the GPUI crate. If a task seems to need one, stop and
  report it.

## Shape

A new workspace crate, `crates/tui`, binary `tinytui`, depending on `protocol` and not on
`chatd` or `tinyclient`. The only edits outside it are the workspace `members` line and
`Cargo.lock`. This keeps rebasing on upstream cheap.

chatd stays the only thing that talks to networks, the database and the keychain.

Libraries: `ratatui`, `crossterm`, `ratatui-image`, `unicode-segmentation`, `unicode-width`.
Check current docs for their APIs and versions before writing code. No async runtime: blocking
threads and channels, as `CONTRIBUTING.md` asks. Say why beside each dependency in `Cargo.toml`.

## Talking to chatd

Read `docs/architecture.md` and `CONTRIBUTING.md` first. The contract is `crates/protocol`.
`crates/tinyclient/src/client.rs` is a working model of the client side.

- Frames: 4-byte length and JSON, at most 1 MiB. Use `protocol::{ChatStream, chat_sock_path,
  read_frame, write_frame}`.
- Start chatd with `protocol::launch::{chatd_answers, start_chatd}`, following the steps at the
  top of `launch.rs`. It looks for `chatd` beside the running binary.
- Ask `Status` for `seq`, then loop on `Wait {since}` on its own thread. It blocks up to 30 s.
  Use a 45 s read timeout.
- `Changes {reset: true}`, or a new `Status.started`, means read everything on screen again.
- Stored changes (`Conversation`, `Messages`, `Tree`, `Media`, ...) name what to ask for again.
  Ephemeral ones (`Typing`, `Presence`) carry their value.
- Send `Watch(Watching)` for what is on screen. It lapses 90 s after the last `Wait`.
- Everything is paged (200 rows), except a Tree page, which is up to 500 rows. Never assume a
  list is complete.

## Rules that are never broken

- `MarkRead` only when the terminal has focus, the conversation is open and the message is on
  screen. If focus cannot be determined, do not mark read. `Watching.focused` and `active`
  follow the same truth.
- Nothing is sent, reacted to, edited or set unless the user did it.
- No socket call, file read or image decode on the drawing thread.
- Idle means idle: no polling timer. Redraw on input, a chatd change, or a deadline that is
  actually pending (a typing line expiring).
- Never log message text or credentials.

## Layout

```
 networks | conversations        | messages
          | (inbox / home /      |
          |  space tree)         |------------------
          |                      | composer
 status / typing line
```

A thread opens in place of the message pane. Pickers (emoji, switcher, search) are overlays.
Everything is reachable from the keyboard; the mouse is optional.

## Modules

| File | Owns |
|---|---|
| `main.rs` | terminal setup and restore (also on panic), event loop |
| `client.rs` | socket, chatd launch, `Wait` thread, request threads |
| `app.rs` | state, the `Msg` enum, update |
| `ui/{sidebar,messages,composer,picker,search,signin,settings}.rs` | one pane or overlay each |
| `text.rs` | `text` + `spans` to styled lines, wrapping, widths |
| `media.rs` | `Fetch`, decode, image protocol, cache |
| `keys.rs` | key map |

All input (keys, focus, resize, chatd answers) arrives as `Msg` on one channel. Panes read state
and draw; they do not call the socket.

## Text and emoji

- `Message.text` is plain text. `Message.spans` are byte ranges for styles, links, mentions and
  custom emoji. Spoilers stay hidden until revealed.
- A custom emoji is `Style::Emoji {file}` and its text reads `:name:`, which is the fallback.
  Drawn as an image two cells wide and one high.
- Images: `Fetch {account, ids, size, retry, span}` for what is on screen; `Change::Media` brings the
  path. `size` is the longest side in device pixels.
- Unicode emoji are measured by grapheme cluster. Where iTerm2 disagrees with the measure, the
  terminal wins; record the cases found in Phase 0 and test them.

## Code to copy

Copy into `crates/tui`, with a header naming the source file. Do not refactor upstream to share.
All under `crates/tinyclient/src/gui/`:

- `picker/emoji.rs` and `picker/table.rs`: emoji table, search, skin tones, frequently used
- `conversation/rich.rs`: spans
- `composer/edit.rs`, `composer/format.rs`: editing and formatting
- `sidebar/inbox.rs`: inbox rows

`shot_demo.rs` and `view.rs` are useful references.

## Phases

Each phase ends with its acceptance list met. Phases 0 and 1 are one agent each, in order.

### Phase 0: rendering spike (gate)

Throwaway, no chatd, made-up data. A scrolling message list with inline custom emoji, Unicode
emoji (skin tones, joined sequences, flags), one large photo and one animated GIF.

Pass, judged by the user in iTerm2 (an agent cannot see the terminal):

1. Scrolling fast leaves no fragments and no flicker worth complaining about.
2. Text after any emoji stays aligned with the pane border.
3. Memory and idle CPU are reasonable; report the numbers.

If 1 fails, stop and report. The fallback is `:name:` in the list with images in a preview
overlay, or another terminal; the user chooses. Animation failing is not a blocker.

**Result, 2026-12-25 (iTerm2 3.7.10).** Alignment, custom emoji and native GIF animation work.
Images turn into solid blocks while scrolling and come back when it stops. the user accepts that:
Phase 0 has passed, and no placeholder or other scrolling work is required.

- Send a GIF once as the file itself and let iTerm2 animate it. A partly visible one is a still.
- Wrap every draw in synchronized output (mode 2026).
- The spike is `spikes/tui-render/` on branch `skull/tui-spike`.

### Phase 1: skeleton and read-only

Crate, `client.rs`, `app.rs`, event loop, inbox, one conversation, paging back, live updates,
reconnect. This fixes the `Msg` and state types that later work builds on.

Pass: against the demo, new messages appear without a keypress; killing chatd recovers; idle CPU
is near zero; the terminal is restored after a panic.

### Phase 2: parallel work

One agent and one worktree each. Each owns the files named; changes to `app.rs` and `keys.rs`
stay small and additive, and are merged one at a time.

| Task | Files | Requests | Done when |
|---|---|---|---|
| A. Rich text and media | `text.rs`, `media.rs` | `Fetch` | all span styles, custom emoji, images, file rows render |
| B. Composer | `ui/composer.rs` | `Send`, `Retry`, `Discard`, `Typing`, `SetDraft`, `Edit`, `Delete` | multiline, reply, mention and `:emoji:` completion, failed sends shown and retried |
| C. Reactions and pickers | `ui/picker.rs` | `React`, `Reactions`, `Catalog` | add and remove, custom emoji, stickers and GIFs; refusals shown in chatd's words |
| D. Navigation | `ui/sidebar.rs` | `Home`, `Folders`, `Spaces`, `Tree`, `Threads`, `Topics` | every network's structure browsable, threads and forum topics open, unread badges, `MarkRead` per the rule above |
| E. Command palette and search | `ui/search.rs` | `Find`, `SearchMessages`, `SearchNetwork`, `People`, `StartDirect` | one palette on `Ctrl+K`, see below |

Task E is a command palette. `Ctrl+K` opens it from anywhere, typing filters it, `Enter` runs the
entry, `Esc` closes it. It holds conversations and channels across all networks (`Find`), people
(`People`, `StartDirect`), commands (show one network or all, jump to the next unread, search
messages, quit) and message search results with a jump to the message. New commands are one entry
in a list. `Option`+number network filtering stays as the faster shortcut; both use the same
filter.

`client_id` for `Send` is digits, at most 25, unique.

### Phase 3: parity

Sign-in (`SignInBegin` / `SignInAnswer` for Telegram, Signal, Messages and Tiny, with QR codes
drawn in the terminal; `SignIn` for Slack, Discord and Teams, which opens `tinyclient-login`),
sign-out, settings, presence and status, profiles, members, pins, polls, scheduled send,
mute, star, leave. An incoming call shows a one-line notice and offers nothing else.

Compare against `docs/parity.md` and list what is still missing.

### Phase 4: standalone

Once Phase 3 sign-in works, drop the reliance on the desktop app so that someone can install and
use `tinytui` alone: ship `chatd` and whatever it needs to run with it, instead of borrowing the
installed app's.

## Testing

Never against real data while developing:

```sh
cargo build -p chatd -p tinyclient-tui
export TINYCLIENT_DIR=/tmp/tinyclient-tui-<task>
cargo run -p chatd -- --seed-demo=live
cargo run -p tinyclient-tui
```

One directory per agent, so parallel agents do not share a daemon. Keep the path short (Unix
socket limit). Stop only the chatd you started.

Unit-test layout and wrapping with ratatui's `TestBackend`; test client behaviour against the
demo chatd. `cargo test --workspace` passes. Do not run `cargo fmt` on files outside the crate.

## Open questions

Report findings; do not guess.

1. What happens with the GPUI window and the TUI on one chatd? `Watch` may be one shared state,
   which would affect notifications and subscriptions. Check in Phase 1.
2. An already running chatd of another version (the installed app's) may not understand a newer
   client. Phase 1 should detect this and say so. It must not stop that process on its own.
3. Do terminal focus events arrive reliably in iTerm2? `MarkRead` depends on it.
4. Which networks expose what the TUI needs for stickers and GIFs?
