# tinyclient-tui

The terminal client (`tinyclient-tui`) talks to `chatd` through `crates/protocol` only. Phase 1
is the skeleton and read-only view: the Inbox, one conversation, scrolling and paging back,
live updates, typing expiry and reconnect. It sends no message, reaction, edit or other action,
and sends `MarkRead` only when the terminal has said it is focused, a conversation is open and a
sent message is on screen; when focus is unknown it sends none.

## Files and boundaries

| File | Owns |
|---|---|
| `src/main.rs` | Terminal setup and restore (also on panic), panicked/driven test hook, input and client threads, the channel loop, synchronized output (mode 2026) around every draw. |
| `src/client.rs` | Socket calls, chatd launch and restart budget, the `Status` / `Wait` thread, one thread per request, error classes. Nothing here draws. |
| `src/app.rs` | `App` state, `Msg`, `Tag` (what an answer belongs to), `update`, timers, watching, `MarkRead` gate, request outbox. |
| `src/keys.rs` | `KeyContext`, `KeyAction`, `map`. |
| `src/text.rs` | `wrap`, `display_width`, `truncate`, `message_lines` (Phase 1 plain text; `:name:` custom emoji fallback). |
| `src/time.rs` | Local clock and day labels copied from `gui/time.rs` and `conversation/when.rs`. |
| `src/ui/mod.rs` | `panes(width, height)`, `draw`, status line, shared layout helpers. |
| `src/ui/sidebar.rs` | Networks rail and Inbox list. |
| `src/ui/messages.rs` | Conversation header/list, message layout, `visible_newest`, paging display. |
| `src/ui/composer.rs` | Composer placeholder (read-only). |
| `src/ui/{picker,search,signin,settings}.rs` | Reserved overlays/panes for later phases. |
| `src/media.rs` | Reserved for Phase 2 media. |

All input (keys, focus, resize, chatd answers) arrives as `Msg` on one `mpsc` channel and goes
through `App::update`. `update` and `on_timer` never touch a socket: they push `Ask { tag,
request }` into an outbox; `main.rs` drains it into `client::request`, which runs the blocking
call on its own thread and returns `Msg::Answer { tag, result }`. Panes read `App` and draw.

Watch requests are debounced in `App` (`WATCH_QUIET` 200 ms, at most `WATCH_LATEST` 1 s) so the
event loop has no polling timer. `App::next_deadline` only reports deadlines that are genuinely
pending: typing expiry, the 5-minute `active` idle drop, and the pending watch send.

## Networks and inbox filtering

Each signed-in network gets a number in the Networks pane, in pane order from 1, and each Inbox
row carries the matching number in front. Option+1 through Option+9 filter the Inbox to that
network; Option+0 clears the filter and shows all networks. Filtering sends `Request::Inbox` with
its `network` field rather than hiding rows locally, clears the cursor and scroll, reloads the
first page, refreshes `Watching.rows`, and leaves an open conversation open. The Networks pane
title and the Inbox title show the active filter, and the filtered network is marked in the
Networks pane.

Real Alt+digit events work in both panes. iTerm2's default Option setting composes characters
instead of sending Alt: on a US layout Option+1..9 and Option+0 produce `¡ ™ £ ¢ ∞ § ¶ • ª º`,
which are accepted as the filter keys only while no text input has focus. Plain digits 0-9 are
also accepted for the same filter while no text input has focus.

## Where Phase 2 plugs in

- **A. Rich text and media:** replace the plain body of `text::message_lines` with styled runs
  for `Message.spans` and the block rules from `tinyclient/src/gui/conversation/rich.rs`; extend
  `ui/messages.rs` for attachments/file rows; implement `media.rs` (`Fetch`, decode,
  ratatui-image, cache), adding `ratatui-image` to `Cargo.toml`, a `Tag::Fetch`/`Tag::Media`
  pair and handling `Change::Media` in `App::apply_change`. Custom emoji images replace the
  `:name:` fallback only after the image is ready.
- **B. Composer:** replace `ui/composer.rs`'s placeholder with the editor copied from
  `gui/composer/{edit,format}.rs`; add draft/edit state to `App`, new `KeyAction` variants in
  `keys.rs`, and `Tag`/request handling for `Send`, `Retry`, `Discard`, `Typing`, `SetDraft`,
  `Edit`, `Delete`. Generate `client_id` as unique digits, at most 25.
- **C. Reactions and pickers:** add overlay state to `App`, draw in `ui/picker.rs`, add
  `Tag`/handling for `React`, `Reactions`, `Catalog`; copy `gui/picker/{emoji,table}.rs`.
- **D. Navigation:** grow `ui/sidebar.rs` (Home, Folders, Spaces, `Tree`, Threads, Topics) and
  the matching state/`Change` arms in `app.rs`. `wanted_watching` is where `Watching.space`,
  `members`, `people` and more `rows` sources are gathered; keep the MarkRead rule in
  `maybe_mark_read` as the single gate (active/focused terminal, open conversation, message
  actually on screen).
- **E. Search and switcher:** add overlay in `ui/search.rs`, `Tag`/handling for `Find`,
  `SearchMessages`, `SearchNetwork`, `People`, `StartDirect`.

Phase 3 adds sign-in (`ui/signin.rs`) and settings/presence (`ui/settings.rs`). `client.rs`
needs no change for any of these: every request already goes through `Tag` and
`App::on_answer`.

## Test hooks

- `TINYCLIENT_TUI_PANIC=1` panics after the first frame, to check that the terminal is restored.
- `cargo test -p tinyclient-tui` covers wrapping, key decoding and release/repeat handling,
  inbox filtering and watching, app update/MarkRead/paging and layout with ratatui's
  `TestBackend`. The demo chatd test in `client.rs` runs when `chatd` has been built beside the
  test executable (`cargo build -p chatd --no-default-features`), and is skipped otherwise.
