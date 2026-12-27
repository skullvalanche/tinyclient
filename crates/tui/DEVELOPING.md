# Developing tinytui

Using the client is covered in [README.md](README.md). This is the reference for behaviour, safety
rules and code layout. The client talks to `chatd` through `crates/protocol` only.

## Safety rules

- `MarkRead` is sent only when the terminal has said it is focused, a conversation or thread is
  open and focused, a sent message is on screen, and that pane is actually visible: never while
  the palette or the picker covers it, never for a pane replaced in a narrow terminal, and never
  for a pane that does not have focus. When focus is unknown no `MarkRead` is sent. `Watching`
  carries the same focus truth and names the focused conversation or thread, and only the
  visible rows and conversation.
- Nothing is sent, reacted to, edited or deleted without an explicit key press or click. Picking an
  emoji in the picker inserts it into the composer draft; picking a sticker or GIF closes the
  picker and opens a visible confirmation in the composer (`Send this? It is not sent until
  you confirm.`) and only `y`, `Y` or `Enter` sends it. Any other key cancels the confirmation
  without sending. `Delete` and `Discard` use a confirmation prompt too.
- The palette's `StartDirect` is a separate, visible confirmation: the first `Enter` on a new
  person asks, a second `Enter` starts the conversation, and `Esc` cancels.
- Channel actions (`m` mute/unmute, `*` star/unstar, `M` mark as read, `L` leave, or the
  palette's channel commands) act only on an explicit key press or palette choice, on the
  selected Inbox/navigation row or the open conversation, and only where the desktop offers
  them. `Leave` opens a visible confirmation naming the channel and its network; only `y`, `Y`
  or `Enter` sends `Request::Leave`, and any other key cancels without sending. The explicit
  `M`/palette `Mark as read` sends `MarkRead` with an empty message id and may mark an unopened
  conversation; the automatic `MarkRead` guards above are unchanged.
- A starred row is marked `♥` and a muted one `⊘` (`row_marks`, `titled` in `src/ui/sidebar.rs`);
  dimming alone does not show on the selected or open row.

- An unjoined public channel opens only as a read-only preview through `PreviewChannel` (where
  the account's `browse_channels` capability allows it). A preview never sends `MarkRead` and
  cannot focus the composer, type, send, react, reply, edit, delete, start a thread, or run the
  picker; its composer shows `Previewing … — read-only`. `Join` is sent only after `J` opens the
  visible `Join this channel?` prompt and the user confirms with `y`, `Y` or `Enter`; `Esc` or any
  other key cancels without sending.
- Opening links and files requires an explicit key press or click. Only `http`, `https` and
  `mailto` links open, through the desktop client's destination, scheme, look-alike/user-name
  warning and address-only `mailto` rules; `file:` and custom schemes never open. A
  masked link whose words differ from its destination, or a link with a destination warning,
  shows the real destination in the chooser before it opens. Files open only for known safe
  extensions; apps, scripts, `.command`, `.terminal`, `.pkg`, `.dmg`, `.webloc`, `.inetloc`
  and unknown types are refused with a notice instead, and every opened file is named,
  marked as downloaded (quarantined) and passed to `/usr/bin/open` directly, never a shell or
  an option. Links under an unrevealed spoiler are not opened. Audio, video, voice messages
  and calls are never opened or played here.
- Composer drafts are kept per conversation key, and a thread is its own conversation key with
  its own compose box. Text in the thread box is sent only to the thread, never to the parent
  conversation, and the parent's unsent text stays parked with the parent. Opening another
  conversation (palette jump, network filter, list navigation) parks the half-typed message
  with its original conversation, and closes an open thread. Unsent text lasts only while the
  client runs: drafts are never saved to or loaded from chatd. Sending happens only on an
  explicit `Enter` in a composer; paste only inserts text or stages files, never sends.
- Attachments belong to their conversation's composer (the thread composer is its own
  conversation) and never move to another conversation. Nothing is uploaded until `Enter` is
  pressed on a composer that visibly lists the attachment(s), name and size, and shows the
  destination (its title and `Sending as` line). A pasted path to an existing file (shell
  escaped, possibly several) is staged as an attachment instead of text; ordinary text, a
  missing path, or a mixed paste that is not all existing paths stays text. The path prompt
  (`Ctrl+G` in a composer, `a` in a conversation, or the palette's `Attach file…`) accepts `~`
  expansion and Tab completion off the drawing thread, and `Ctrl+Enter`/`Option+Enter` or the
  palette's `Insert path as text…` keeps a path as ordinary text. Audio and video are sent as
  plain files when the network allows, with no playback or recording. Failed sends keep their
  chips for retry or discard; a refusal shows chatd's words. Nothing here reads a file on the
  drawing thread: size/kind checks and path completion run on the attachment worker, and
  drawing only shows the staged chip metadata.
- Typing in the composer, the picker or the palette is text: printable characters, digits,
  the characters iTerm2 composes with Option on a US layout (`¡ ™ £ ¢ ∞ § ¶ • ª º`) and
  Option+digits are inserted into the text/query and never trigger a command or a network
  filter. Buttons are keys with Ctrl/Enter/Esc only as listed below. `Ctrl+C` quits everywhere,
  `Ctrl+K` opens the palette from anywhere (while the palette is open it closes it), and
  `Ctrl+O` opens the emoji/sticker/GIF picker.

## Files and boundaries

| File | Owns |
|---|---|
| `src/main.rs` | Terminal setup and restore (also on panic), panicked/driven test hook, input and client threads, the channel loop, synchronized output (mode 2026) around every draw, media worker. |
| `src/client.rs` | Socket calls, chatd launch and restart budget, the `Status` / `Wait` thread, one thread per request, error classes. With no `TINYCLIENT_CHATD` and no chatd beside the executable, `use_installed_chatd` (macOS) points that variable at the installed app's. Nothing here draws. |
| `src/app.rs` | `App` state, `Msg`, `Tag` (what an answer belongs to), `update`, timers, watching, `MarkRead` gate, request outbox, palette/picker/composer/nav wiring. |
| `src/keys.rs` | `KeyContext`, `KeyAction`, `ComposerAction`, `map`. |
| `src/text.rs` | Wrapping, widths, `message_lines`/`rich_lines` for `Message.spans`, spoilers, custom emoji slots and file rows. |
| `src/media.rs` | `Fetch`, decode worker, ratatui-image protocol, bounded cache, attachment rows, custom emoji image constants. |
| `src/open.rs` | Link/file extraction from a message, scheme and file-type guards, quarantine marking, `/usr/bin/open` launcher seam, chooser state. |
| `src/time.rs` | Local clock and day labels copied from `gui/time.rs` and `conversation/when.rs`. |
| `src/ui/mod.rs` | `panes(width, height)`, `draw`, status line and hints, shared layout helpers. |
| `src/ui/sidebar.rs` | One-row network filter bar across the top, Inbox list and Apps fold, Home, Folders, Spaces, Tree, Threads and Topics views, unread badges, watching rows. |
| `src/ui/browse.rs` | Channel browser overlay for a Space's public channels: filtered, paged `BrowseChannels` results with joined state, drawing, keys and clicks. |
| `src/ui/messages.rs` | Conversation header/list, rich message layout, reactions, media boxes, selection highlight, `visible_newest`, paging display, thread root + reply layout. |
| `src/ui/thread.rs` | Thread pane drawing, sharing the message and composer drawing with the conversation column. |
| `src/ui/open.rs` | Link/file chooser overlay drawing and shared click geometry. |
| `src/ui/composer.rs` + `composer/{edit,format,mention}.rs` | Multiline composer (conversation and thread), sending, staged attachment chips and upload progress, reply, edit, delete/discard confirmations, mention and `:name:` completion, typing notices, failed send retry, picker choices. The emoji table is shared from `ui/picker/emoji.rs` (one copy). |
| `src/ui/picker.rs` + `picker/{emoji,table}.rs` | Emoji, sticker and GIF picker; message selection; reactions; custom emoji drawing from media; the single emoji table and search. |
| `src/ui/search.rs` | Command palette and message search (`Ctrl+K`), `Find`, `People`, `SearchMessages`, `SearchNetwork`, `StartDirect` confirmation. |
| `src/ui/help.rs` | `?` help screen: the table of every key binding and mouse action, scrolling, drawing; a test checks the table against `keys::map`. |
| `src/channel.rs` + `src/ui/channel.rs` | Channel actions on the selected row or open conversation (mute/unmute, star/unstar, mark read, leave), the desktop's capability/kind conditions, the leave confirmation overlay and its explicit `Request::Leave`. |
| `src/attach.rs` + `src/ui/attach.rs` | File attachment staging: shell-escaped pasted path parsing, `~` expansion, per-network size/count/archive refusals, the attachment worker (size/kind checks, directory completion), the attach-path prompt overlay and drawing. |
| `src/ui/{signin,settings}.rs` | Reserved for Phase 3. |

All input (keys, focus, resize, pasted text, chatd answers, media events) arrives as `Msg` on
one `mpsc` channel and goes through `App::update`. `update` and `on_timer` never touch a
socket: they push `Ask { tag, request }` into an outbox; `main.rs` drains it into
`client::request`, which runs the blocking call on its own thread and returns
`Msg::Answer { tag, result }`. Panes read `App` and draw. No socket call, file read or image
decode happens on the drawing thread.

Watch requests are debounced in `App` (`WATCH_QUIET` 200 ms, at most `WATCH_LATEST` 1 s), and an
unchanged watch is re-sent only at `WATCH_REFRESH` (45 s), so the event loop has no polling timer.
`App::next_deadline` only reports deadlines that are genuinely pending: typing expiry, the
5-minute `active` idle drop, the pending watch send, the 45-second watch re-assert, composer
typing and the picker/palette search debounce.

Each TUI process sends `client: "tui-<pid>"` on `Watch` and `Wait`, so `chatd` keeps its entry
apart from the desktop app's (the desktop sends no `client`). Its `Wait` loop refreshes the entry
every 30 s, well inside chatd's 90 s TTL, and `WATCH_REFRESH` re-sends an unchanged `Watch` after
45 s so an entry lost to sleep or a chatd restart comes back. On a clean exit the TUI sends an
empty `Watch` with its id to drop the entry at once. Running both together, the focused or
last-focused client decides which conversation and server get live extras; the other still
receives messages. This needs a `chatd` built from this branch, not the one inside
`/Applications/tinyclient.app`. Against an older `chatd` this relies on serde ignoring the unknown
`client` field; that older `chatd` still keeps one global watch, so the two clients overwrite each
other there.

## Network marks

Each network has its own shape and colour (`▲` Discord, `■` Slack, `★` Tiny, `◆` Mattermost), so
colour is never the only difference. When the iTerm2 profile's font is a Nerd Font, Discord,
Slack, Teams, Telegram and Messages show their logos instead. `TINYCLIENT_ICONS=nerd` or
`shapes` overrides the detection. `⚠` after a tab's name means that network is not connected.
The number keys still filter in tab order.

## Mouse

Mouse capture is on while the client runs (enabled at startup and disabled on normal exit, quit
and panic restore). With mouse capture on, iTerm2's normal click-and-drag text selection is
taken by the app; hold **Option** while dragging to select text the terminal's normal way. This
is the expected iTerm2 behaviour and is **not** something that was observed in iTerm2 while
building this.

- A click never sends a message, deletes or discards a message, or starts a direct chat without
  the same explicit confirmation the keyboard requires. Clicking a sticker or GIF in the
  composer picker opens the same visible send confirmation (only `y`/`Y`/`Enter` sends).
  Clicking a new person in the palette only opens the visible StartDirect confirmation prompt;
  clicking the same entry again confirms, like the second `Enter`. Clicking a reaction chip or
  a reaction-picker entry sends `React` directly, which is an explicit reaction action.
- The list pane ends with a rule and a link to the other view (`draw_view_link`): `→ Home` in the
  Inbox, `→ Inbox` elsewhere; clicking it does what `n` or `I` does. Rows use `list_area`, which
  leaves those two lines out.
- In Home and the other browse views a network choice (bar, number key or palette) moves the view
  to that network (`nav_follow_network`; Folders and Spaces stay what they are, others go to
  Home), and `All` returns to the Inbox. The bar highlights the view's network.
- Click an entry in the network bar across the top to filter the Inbox to it (same
  `App::set_inbox_filter` as its number key); click `All` to show all networks. Clicking the
  active network again is the same as pressing its number again: it keeps that filter.
- Click the `Apps` row to open or close it, `Show N more` to list all its apps, or one of its apps
  to open that conversation, through the same path as `Enter`.
- Click `All` or `Unread N` on the Inbox title line to choose that Inbox filter; the active one is
  highlighted and bracketed and `N` is the unread count. It combines with the network filter and
  does not close an open conversation.
- Click an Inbox row or a navigation row (Home, Folders, Spaces, Tree, Threads, Topics) to
  select and open it through the same path as `Enter`. Headers and empty space do nothing.
- Click inside the conversation composer or the thread composer to focus that box; the focused
  composer's title says `focused`. It never sends and never cancels a confirmation.
- Click a message line to select that message and focus that pane (conversation or thread). Click
  a covered spoiler to reveal spoilers in both panes (`show_spoilers`, the same state `s`
  toggles). Click a reaction chip to toggle that reaction on its message. Click a
  `↪ N replies in thread` line in the conversation to open that message's thread in the thread
  pane. Click a link in message text or a file row/image to open that one; a masked link goes
  through the chooser so its real destination is shown first, and refused files/channels show
  a notice. In the open link/file chooser, click a row to open that entry.
- Click a palette entry to run/open it with the same rules as `Enter`. Click a picker cell or
  list row to choose it (reaction picker reacts; composer picker inserts emoji, or opens the
  send confirmation for a sticker/GIF). In the channel browser, click a channel row to open it
  (or preview it) as `Enter` does; clicking outside closes the browser.
- In the channel browser, the mouse wheel moves the selection one row per notch. Over the help
  screen it scrolls the help three lines per notch; clicks do nothing while the help covers the
  panes.
- The mouse wheel scrolls the pane under the pointer. Over either message pane (conversation or
  thread) it scrolls three lines per notch through the same scroll path as the keys, including
  loading older pages when near the top and MarkRead gating. Over the Inbox or a navigation list
  it moves the selection three rows per notch; over the palette one entry per notch; over the
  open picker one grid row or list item per notch. It never moves keyboard focus, never opens a
  conversation, and never touches a composer draft.
- Hit-testing uses the same layout functions the drawing uses (shared row/top calculations,
  shared message layout and viewport range, shared picker and palette geometry), so drawing and
  clicks cannot drift.
- While the leave confirmation is showing, clicks and the wheel do nothing; only the keyboard
  confirms (`y`, `Y`, `Enter`) or cancels (any other key).
- Mouse movement, hover, drag (without a button-down click) and button release change nothing,
  return false from `App::update` and cause no redraw: idle and hover write zero bytes to the
  terminal.

## Column widths

The columns (the conversation list, the conversation/composer column and, while a thread is
open, the thread/composer column at the far right) can be resized with the mouse. The network
bar is a single row across the top and has no resizable width. Drag the border between the list
and the conversation, or between the conversation and the thread pane, left or right. Dragging
a border never clicks, opens or selects anything under it. Minimum widths are 12 cells for the
conversation list and 20 for each of the conversation and thread columns; a drag clamps at
those limits and redraws during the drag only when a column width actually changes. The width
the old Networks column used now goes to the message column. When the terminal is too narrow
for both the conversation and the thread column, the thread takes the conversation pane's
place and the conversation column is not drawn.

Double-click the border to reset all widths to their defaults (32 for the list and 44 for the
thread pane). The chosen widths are saved when a drag ends in a small file named `tui-layout`
inside the support directory from `protocol::support_dir()` (so `TINYCLIENT_DIR` runs keep
their own). Writing happens on a worker thread, not the drawing thread; a missing or bad file
means the defaults. A file saved by the version with the Networks rail, including its
`networks` width, still loads: that legacy width is kept in the file and ignored for drawing,
and an older file without a thread width uses the default thread width.

When the terminal window shrinks, the widths are clamped for drawing and hit-testing so every
column stays usable, without overwriting the saved preference; growing the window restores the
preference. Drawing, clicks, wheel scrolling, message wrapping, image boxes, paging and the
`MarkRead` visibility calculation all use the same `ui::panes_for(app)` geometry. When column
widths change, the screen is cleared and redrawn once so images that moved or resized leave no
leftover pieces.

## Complete key table

A key is listed under the pane that has focus. The same letter can mean different things in
different panes (for example `t` is Threads in the Inbox/navigation list and Retry failed in
a conversation); within one pane every key has one meaning.

### Global (any pane or overlay)

| Key | Action |
|---|---|
| `Ctrl+C` | Quit (while a confirmation prompt is showing, it still quits). |
| `Ctrl+K` | Open the command palette (`:` too, outside text fields); while the palette is open, close it. While the picker is open, close the picker and open the palette. |
| `Ctrl+O` | Open the emoji/sticker/GIF picker for the open conversation (not in the palette). |
| `?` | Open the help screen where keys are not text (Inbox, conversation or thread pane). In a composer, the palette, a channel-browser filter or a search box it is just text. |

### Inbox and navigation list (the network bar has no keyboard focus; the list has focus)

| Key | Action |
|---|---|
| `j` / `Down`, `k` / `Up` | Move selection down / up. |
| `PgDn`, `PgUp` | Move selection one page down / up. |
| `g` / `Home`, `G` / `End` | First / last selectable row. |
| `Enter`, `l`, `Right` | Open the selected conversation, folder, Space, group, Threads or Topics view; open or close the Apps row; show all its apps. |
| `Space` | Collapse/expand the selected group. |
| `u` | Toggle the Inbox between `All` and `Unread`; works with the network filter and keeps an open conversation open. |
| `n` | Browse the network Home. |
| `f` | Browse Folders. |
| `s` | Browse Spaces. |
| `t` | Browse Threads. |
| `b` | Browse public channels in the Space whose tree is open (or the selected Space), where the account allows channel browsing. |
| `m` | Mute/unmute the selected conversation (`SetMute`; offered on Discord, Slack, Teams, Telegram and Tiny, as the desktop row menu). |
| `*` | Star/unstar the selected conversation (`Star`). |
| `M` | Mark the selected unread conversation as read explicitly (`MarkRead` with an empty message id; works on an unopened row). |
| `L` | Leave the selected conversation after a confirmation naming it and its network (groups except paired Messages, and Telegram/Slack channels). |
| `I` | Back to Inbox view. |
| `Esc`, `h`, `Left`, `Backspace` | Back one navigation view, close the open conversation, or fold an open Apps row back when in the Inbox. |
| `1`–`9`, `Option+1`–`Option+9` | Filter the Inbox to that network (numbered in tab order) (`Option` is optional; the iTerm2-composed `¡ ™ £ ¢ ∞ § ¶ • ª` count as the same digits). |
| `0`, `Option+0`, `º` | Clear the network filter and show all networks. |
| `r` | Retry the connection when chatd is down. |
| `q` | Quit. |

### Conversation (message pane, composer not focused)

| Key | Action |
|---|---|
| `j` / `Down`, `k` / `Up` | Scroll messages down / up one line. |
| `d`, `u` | Scroll half a page down / up. |
| `PgDn`, `f`, `Space` | Scroll one page down. |
| `PgUp`, `b` | Scroll one page up. |
| `g` / `Home`, `G` / `End` | Scroll to the top / bottom. |
| `[`, `]` | Select the previous / next message (the first `[` or `]` selects the newest). |
| `R` | Reply to the selected message (the newest when none is selected) and focus the composer. |
| `e` | Edit the selected own sent message and focus the composer. |
| `x` | Delete the selected own message (or discard a failed own send) after a confirmation. |
| `t` | Retry the selected failed send (or the newest failed send). |
| `+` or `=` | Open the reaction picker for the selected message (the newest when none is selected). |
| `T` | Open the selected message's thread in the thread pane (or start a thread there when the desktop client allows it for a message with no thread yet). |
| `o` | Open the selected message's link or file (the newest when none is selected). With more than one link/file (text links, previews/cards, attachments), or a masked/risky link, show the chooser first. |
| `J` | In a read-only channel preview, ask `Join this channel?`; `y`, `Y` or `Enter` confirms and sends `Join`, any other key cancels. |
| `a` | Open the attach-path prompt for this conversation or thread (Tab completes, Enter attaches, `Ctrl+Enter`/`Option+Enter` inserts as text). |
| `m` | Mute/unmute this conversation where its network offers it (Discord, Slack, Teams, Telegram, Tiny). |
| `*` | Star/unstar this conversation. |
| `M` | Mark this unread conversation as read explicitly (`MarkRead` with an empty message id). |
| `L` | Leave this conversation after a confirmation naming it and its network. |
| `Ctrl+T` | While a thread is open, switch focus between the conversation composer and the thread composer. |
| `s` | Toggle showing spoilers. |
| `Enter`, `i` | Focus this pane's composer (conversation or thread). |
| `Esc`, `h`, `Left`, `Backspace` | Close the thread pane first if one is open, otherwise leave the conversation back to the list. |
| `1`–`9`, `Option+1`–`Option+9`, `0`, `Option+0` | Network filter, as in the Inbox. |
| `r` | Retry the connection when chatd is down. |
| `q` | Quit. |

### Thread pane (thread messages focused)

Keys are the same as the Conversation pane for scrolling, `[` / `]` selection, `R` reply,
`e` edit, `x` delete, `t` retry, `+` / `=` reactions, `s` spoilers and `o` open link/file, but
every action acts on the thread's own conversation: its messages and its key never touch the
parent conversation. `T` does not open a thread inside a thread. `Enter` / `i` focuses the
thread composer, and `Ctrl+T` switches back to the conversation composer. `Esc`, `h`, `Left`
and `Backspace` close the thread pane.

### Thread composer (focused, typing into the thread)

The same keys as the Composer section below. Its text, edits, deletes, reactions, replies and
Up-arrow "edit my last sent message" all belong to the thread conversation only, and the
parent conversation's draft stays parked. `Esc` runs the usual composer steps (completion,
edit, reply, then leaving the box); once the box is no longer focused, the next `Esc` closes
the thread pane. `Ctrl+T` switches focus back to the conversation composer.

### Composer (focused, typing a message)

| Key | Action |
|---|---|
| Printable characters, digits, `¡ ™ £ ¢ ∞ § ¶ • ª º`, `Option+<char>` / `Option+<digit>` | Insert as text; never a command or a network filter. |
| `Enter` | Send (or accept the open completion, or save the edit when editing). |
| `Shift+Enter`, `Option+Enter`, `Ctrl+Enter` | New line. |
| `Esc` | Dismiss a completion, cancel an edit, or leave the composer back to the conversation. |
| `Tab` / `Shift+Tab` (`BackTab`) | Accept the selected completion / step to the previous completion. |
| `Up` in an empty composer | Edit your last sent message; `Enter` saves, `Esc` cancels. |
| `Up`, `Down` (and `Shift+Up/Down`) | Move through the completion list when it is open; otherwise move the cursor / select lines. |
| `Left`, `Right` (and `Shift+Left/Right`) | Move / select by character. |
| `Option+Left`, `Option+Right` (and `Shift` variants) | Move / select by word. |
| `Home`, `End` (and `Shift` variants) | Start / end of line (select with Shift). |
| `Ctrl+Home`, `Ctrl+End` (and `Ctrl+Shift` variants) | Start / end of the message (select with Shift). |
| `Backspace`, `Delete` | Delete left / right. |
| `Ctrl+W`, `Option+Backspace`, `Ctrl+Backspace` | Delete the word to the left. |
| `Option+Delete` | Delete the word to the right. |
| `Ctrl+U` | Delete to the start of the line. |
| `Ctrl+A`, `Ctrl+E` | Start / end of line. |
| `Ctrl+Shift+A` | Select all. |
| `Ctrl+B`, `Ctrl+F` | Move left / right. |
| `Ctrl+H` | Backspace. |
| `Ctrl+D`, `Ctrl+Delete` | Delete right. |
| `Ctrl+Z`, `Ctrl+Shift+Z`, `Ctrl+Y` | Undo / redo / redo. |
| `Ctrl+G` | Open the attach-path prompt for this composer (Tab completes, Enter attaches, `Ctrl+Enter`/`Option+Enter` inserts as text). |
| `Ctrl+X` | Remove the last staged attachment from this composer. |
| `Ctrl+O` | Open the emoji/sticker/GIF picker (choice is inserted, or asks to confirm a sticker/GIF). |
| `Ctrl+K` | Open the command palette (the draft is parked with this conversation or thread). |
| `Ctrl+T` | Switch focus to the other composer (conversation or thread) while a thread is open. |
| `Ctrl+C` | Quit. |

`:name:` completion offers the shared emoji table plus custom emoji from the account's
Catalog (asked lazily when a `:name:` trigger appears); `@name` completion offers people and
channels in the conversation.

### Attach path prompt (`Ctrl+G`, `a`, or the palette's `Attach file…` / `Insert path as text…`)

| Key | Action |
|---|---|
| Printable characters, digits | Type the path as text (`~` expands to your home directory); `?` is just text here. |
| `Tab` | Complete the path; the directory listing runs on the attachment worker, not the drawing thread. |
| `Enter` | Attach the path (or insert it as text when the prompt was opened as Insert path as text). |
| `Ctrl+Enter`, `Option+Enter` | Insert the path into the composer as ordinary text instead of attaching it. |
| `Backspace` | Delete the last path character. |
| `Ctrl+U` | Clear the path. |
| `Esc` | Close without attaching or inserting anything. |
| `Ctrl+K` | Close the prompt and open the command palette. |
| `Ctrl+C` | Quit. |

### Help screen (`?`)

| Key | Action |
|---|---|
| `Up` / `k`, `Down` / `j` | Scroll up / down one line. |
| `PgUp`, `PgDn` | Scroll up / down one page. |
| `Home` / `g`, `End` / `G` | Jump to the top / bottom. |
| `Esc`, `?` | Close the help. |
| `Ctrl+C` | Quit. |

The help lists every key binding and mouse action grouped by context and scrolls with the mouse
wheel too. Its table is tested against `keys::map`, and the status hints name `? help`.

### Link/file chooser (`o` with more than one target, or a masked/risky link)

| Key | Action |
|---|---|
| `Up` / `k`, `Down` / `j` | Move selection up / down. |
| `PgUp`, `PgDn` | Move selection up / down by 5. |
| `Enter` | Open the selected link or file (for a file not on disk yet, fetch it first). |
| `Esc`, `q` | Close without opening anything. |
| `Ctrl+K` | Close the chooser and open the command palette (it closes the palette when open). |
| `Ctrl+C` | Quit. |

Each row shows a link's real destination URL (with its masked label when it differs) or a file's
name, so a masked link or unsafe file is visible before choosing. Clicking a row opens that one.

### Confirmation prompt (delete, discard, sticker/GIF send, channel join, leave)

| Key | Action |
|---|---|
| `y`, `Y`, `Enter` | Confirm (sends the `Delete`, `Discard`, `Send` with the chosen sticker/GIF, `Join`, or `Leave`). |
| Any other key (`n`, `Esc`, ...) | Cancel; nothing is sent. |

### Channel browser (`b`, or the palette's `Browse channels`)

| Key | Action |
|---|---|
| Printable characters, digits, composed characters, `Option+<char>`/`Option+<digit>` | Type the channel filter query; each change asks `BrowseChannels` again. Never triggers a command or network filter. |
| `Backspace` | Delete the last filter character. |
| `Ctrl+U` | Clear the filter. |
| `Up`, `Down` | Move selection up / down; near the end loads the next page with the cursor. |
| `PgUp`, `PgDn` | Move selection up / down by 8. |
| `Home`, `End` | First / last channel. |
| `Enter` | Open the selected channel: joined channels open directly; unjoined ones open a read-only preview where supported. |
| `Esc` | Close the browser without opening anything. |
| `Ctrl+K` | Close the browser and open the command palette. |
| `Ctrl+C` | Quit. |

### Picker (emoji, sticker and GIF picker — reaction or composer)

| Key | Action |
|---|---|
| Printable characters, digits, composed `¡ ™ £ ¢ ∞ § ¶ • ª º`, `Option+<digit>`/`Option+<char>` | Type into the picker search; never a command or network filter. |
| `Backspace` | Delete the last search character. |
| `Left`, `Right` | Move across the Emoji grid. |
| `Up`, `Down` | Move through the grid/list. |
| `PgUp`, `PgDn` | Previous/next emoji section or a page of the list. |
| `Home`, `End` | First / last entry. |
| `Tab`, `Shift+Tab` (`BackTab`) | Next / previous tab (Emoji, GIFs, Stickers where the account supports them). |
| `Ctrl+T` | Cycle skin tone on the Emoji tab. |
| `Enter` | Pick: in the reaction picker it sends `React` for the message; in the composer picker a Unicode/custom emoji is inserted into the draft (nothing sends), and a sticker or GIF opens the visible send confirmation. |
| `Esc` | Close without picking anything. |
| `Ctrl+K` | Close the picker and open the command palette. |
| `Ctrl+C` | Quit. |

### Command palette (`Ctrl+K`)

| Key | Action |
|---|---|
| Printable characters, digits, composed characters, `Option+<char>`/`Option+<digit>` | Type the filter/search query as text; never runs a command. |
| `Backspace` | Delete the last query character. |
| `Ctrl+U` | Clear the query. |
| `Up` / `Ctrl+P`, `Down` / `Ctrl+N` | Move selection up / down. |
| `PgUp`, `PgDn` | Move selection up / down by 8. |
| `Enter` | Run the selected command, open the selected conversation/person, or confirm a new direct chat; in Messages mode with no selection, search networks. |
| `Esc` | Cancel a confirmation if one is showing, otherwise close the palette. |
| `Ctrl+K` | Close the palette. |
| `Ctrl+C` | Quit. |

Commands include `Show all networks`, one `Show <network>` per signed-in network (same
`App::set_inbox_filter` as `Option`+number), `Browse Home`, `Browse Folders`, `Browse Spaces`,
`Browse Threads`, `Browse channels`, `Toggle Unread filter`, `Jump to next unread`,
`Search messages`, the channel actions offered for the selected row or open conversation
(`Mute notifications`/`Unmute notifications`, `Star conversation`/`Unstar conversation`,
`Mark as read`, `Leave channel`/`Leave group`), `Attach file…` and `Insert path as text…`
(when a composer is available where file attachment is allowed / text can be inserted) and
`Quit`. Channel actions appear only where
the desktop offers them: mute on Discord, Slack, Teams, Telegram and Tiny; star everywhere;
mark read for an unread conversation; leave for groups (except paired Messages) and
Telegram/Slack channels. Choosing Leave from the palette opens the same confirmation rather
than sending immediately. The status line also names `n home`, `f folders`, `s spaces` and
`b channels` in the Inbox/list pane, `Esc back  I Inbox  … b channels` while browsing a view,
and `? help` where `?` opens help. Conversations and channels from `Find` open through
`App::open_key`, the same path navigation uses, so Space conversations and threads behave the
same from both; an unjoined channel opens a read-only preview through `PreviewChannel` where
the account supports it.

## Networks and inbox filtering

The one-row bar across the top shows `All` and each signed-in network with its mark (see Network
marks); each Inbox row carries the same mark. Number keys follow the tab order, from 1. The active
filter is shown with brackets and a highlighted background, `•` after a network marks unread
activity, and a network that is offline, expired or signed out is red with `⚠`. The network of the
highlighted Inbox row (or the open conversation) is bold and underlined. When the names do not fit,
they are shortened evenly, and at the narrowest widths only the marks, bullets and brackets remain.
The bar has no keyboard focus of its own; its click targets are the same filters as the number keys.

Option+1 through Option+9 filter the Inbox to that network; Option+0 clears the filter and
shows all networks. Plain digits and the iTerm2 Option-composed characters work the same way
while no text input has focus. Filtering sends `Request::Inbox` with its `network` field rather
than hiding rows locally, clears the cursor and scroll, reloads the first page, refreshes
`Watching.rows`, and leaves an open conversation open. The Inbox title also shows the active
filter. Clicking a bar entry applies its filter; clicking `All` clears it.

`u` toggles the Inbox's `All` / `Unread` filter, and the title line shows both choices with the
unread count and highlights the active one. The toggle is sent to chatd as `InboxFilter::Unread`
(or `All`) together with the network filter; it stays selected across live updates, reconnects,
paging, network-filter changes and MarkRead while a conversation is open. A row that is read while
open stays in the Unread list with its badge cleared until the filter changes, so neither the
selection nor the open conversation jumps.

Bots and apps in the Inbox are folded into one `Apps` row, as on the desktop: they are ordered
newest first and the row shows only while an app is unread or the user has opened it (in the All
list it sits after the people of its day group; in Unread it sits at the end). Opening the row
lists up to eight apps and `Show N more` reveals the rest; `Esc` folds it back. The command
palette's `Find` results still include every bot.

Real Alt+digit events work in both panes. iTerm2's default Option setting composes characters
instead of sending Alt: on a US layout Option+1..9 and Option+0 produce `¡ ™ £ ¢ ∞ § ¶ • ª º`,
which are accepted as the filter keys only while no text input has focus. Plain digits 0-9 are
also accepted for the same filter while no text input has focus. Inside the composer, the
picker and the palette those keys are text (see the key table).

## Browsing channels

In a Space's tree (or with a Space selected in Home, Spaces or Folders), `b` or the palette's
`Browse channels` opens a browser of that Space's public channels, including ones the user has
not joined, using `Request::BrowseChannels` with a text filter and cursor paging (`limit` 100).
This is offered only when the Space's account advertises `Capabilities::browse_channels`; in the
adapters that is Slack and Teams (other networks refuse with a notice and no request). Every
row says `joined` or `not joined` (plus `private` / `archived` when set). `Enter` or a click on a
joined channel opens it directly; on an unjoined channel it sends `Request::PreviewChannel` and
opens a read-only preview where supported. The preview asks for messages only after
`PreviewChannel` answers, never sends `MarkRead`, and blocks composing, sending, reactions,
replies, edits, deletes, threads and the picker. `J` in the preview opens the visible
`Join this channel?` confirmation; only `y`, `Y` or `Enter` sends `Request::Join`, and any other
key cancels.

## Sending files and images

Attaching uses the desktop's path: `Request::Send` with `Outgoing.files` of `OutgoingFile { path,
name }`; chatd streams the bytes from disk and reports `Change::Upload` progress, which the
composer shows as `Uploading …`. Bytes never cross the socket and the TUI never reads a file on
the drawing thread: the attachment worker stats files off-thread for size and kind/existence,
and completion lists directories there too.

- A pasted path to an existing file (absolute, `~/…`, `./…`, shell-escaped with quotes or
  backslashes, or several dragged paths together) stages one chip per file in the destination
  composer. Ordinary text, a missing path, or a paste with any missing path stays ordinary
  text. A path pasted while the message pane (not composer) is focused still stages in the open
  conversation's composer; paste never sends.
- The path prompt opens with `Ctrl+G` in either composer, `a` in a conversation or thread, or
  the palette's `Attach file…`. It supports `~` expansion and Tab completion with a common
  prefix and a candidate list. `Ctrl+Enter`/`Option+Enter`, or the palette's `Insert path as
  text…`, inserts the typed path as ordinary text instead (keeping a path as text).
- Each chip shows the file's name and size (and any refusal reason in red); `Ctrl+X` removes the
  last one. Audio and video files are not special: they go as plain files when the network
  allows, with no playback or recording.
- Files are admitted within `Capabilities::max_files` clamped to `ATTACHMENTS_LIMIT` (an album
  in one `Outgoing.files` list) and `Capabilities::max_file_bytes` with the conversation's
  `max_file_bytes` override; the desktop's refusal wording is used for folders, missing files,
  size limits and Tiny archives on a scanning server (`file_scan` without `allow_archives`).
  Networks with `max_file_bytes == 0` refuse attachments and the prompt is not offered. The
  composer's text is the caption alongside the files; an empty caption with files is allowed.
  Chatd's own refusals (for example `images_only`, read-only channels or offline file sends)
  are shown in chatd's words and the chips stay for retry or discard.
- Attachments are kept per conversation key (the thread composer has its own key), never move
  to another conversation, and are not drafts: they are never saved to or loaded from chatd.
  A successful send clears its chips; a refused send keeps them.

## Test hooks

- `TINYCLIENT_TUI_PANIC=1` panics after the first frame, to check that the terminal is restored.
- `cargo test -p tinyclient-tui` covers wrapping, rich text and media layout, key decoding and
  text-input typing, inbox filtering and watching, navigation, composer send/reply/edit/delete/
  draft/retry, picker/reactions, palette routing and search, `MarkRead` gating under overlays,
  composer draft isolation across jumps/filters/navigation, mouse clicks/wheel/hover
  hit-testing and its safety rules, drag-to-resize column widths, saved-width parsing and
  clamping, the Inbox All/Unread toggle and Apps fold, the channel browser (capability gating,
  query filter, cursor paging, joined vs unjoined opening), read-only preview safety and Join
  confirmation, palette view/filter/channel commands and status hints, opening links and files
  with their scheme/file-type/masked-link/option-like guards,
  the chooser, fetch-then-open and failures, channel actions and their capability/kind
  conditions, explicit MarkRead from an unopened row, the leave confirmation and its
  no-send-until-confirmed rule, the palette channel commands, pasted file paths (single,
  several, missing, ordinary text, refusals, albums, captions), the path prompt's completion
  and attach-as-text mode, attachment isolation across conversations and threads, upload
  progress and failed-send retention, the `?` help screen and its table checked against the
  real key map, and layout with ratatui's `TestBackend`
  (including the network bar's content, clicks and narrow-width shortening). The demo chatd
  test in `client.rs` runs when `chatd` has been built beside the test executable
  (`cargo build -p chatd --no-default-features`), sends a file through
  `Request::Send`/`Outgoing.files` against the demo data and checks `Change::Upload` and the
  stored attachment, and is skipped otherwise.
