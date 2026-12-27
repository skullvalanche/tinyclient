//! tinytui: the terminal client. Terminal setup and restore, the event loop, and the one
//! channel every input reaches `App::update` on.
//!
//! Idle writes nothing and uses no timer: the loop blocks on the channel until a key, a chatd
//! answer, or a deadline the app says is actually pending (a typing line ending, `active`
//! going idle, or a debounced `Watch`).

mod app;
mod attach;
mod channel;
mod client;
mod columns;
mod icons;
mod keys;
mod message_merge;
mod media;
mod open;
mod text;
mod time;
mod ui;

use app::{App, Msg};
use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event,
};
use crossterm::terminal::{
    disable_raw_mode, BeginSynchronizedUpdate, EndSynchronizedUpdate, LeaveAlternateScreen,
};
use crossterm::execute;
use std::io::{self, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Instant;

fn main() -> io::Result<()> {
    protocol::crash::install_panic_hook("tinytui");
    time::init();
    client::use_installed_chatd();
    // Query the terminal before input starts reading from stdin, as ratatui-image requires.
    let picker = media::query_picker();
    let mut terminal = ratatui::try_init()?;
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // A worker thread panicking must not tear down the terminal under the UI.
        if std::thread::current().name() == Some("main") {
            restore_terminal();
        }
        previous(info);
    }));
    if let Err(err) = execute!(
        io::stdout(),
        EnableFocusChange,
        EnableBracketedPaste,
        EnableMouseCapture
    ) {
        restore_terminal();
        return Err(err);
    }
    let columns = columns::load_off_thread();
    open::clear_opened(&protocol::support_dir().join("tui-open"));
    let result = run(&mut terminal, picker, columns);
    restore_terminal();
    result
}

fn run(
    terminal: &mut ratatui::DefaultTerminal,
    picker: Option<ratatui_image::picker::Picker>,
    columns: columns::Columns,
) -> io::Result<()> {
    let size = terminal.size()?;
    let mut app = App::new_with_columns(size.width, size.height, columns);
    app.nerd_icons = icons::detect_nerd_font();
    let (tx, rx) = mpsc::channel::<Msg>();
    if let Some(picker) = picker {
        let font = picker.font_size();
        let worker = media::spawn_worker(picker, tx.clone());
        app.configure_media(font, worker);
    }
    let attach_worker = attach::spawn_worker(tx.clone());
    app.configure_attach_worker(attach_worker);
    spawn_input(tx.clone());
    client::start(tx.clone(), app.client.clone());
    let mut dirty = true;
    let mut last_layout: Option<(u16, u16, u16, bool)> = None;
    loop {
        if dirty {
            flush_requests(&mut app, &tx);
            let panes = ui::panes_for(&app);
            if needs_screen_clear(last_layout, &panes) {
                // Moving images and resized panes must not leave pieces behind. `resize` clears
                // the fullscreen backend and resets ratatui's back buffer for a full repaint
                // without the cursor-position query `Terminal::clear` makes.
                terminal.resize(ratatui::layout::Rect::new(0, 0, app.width, app.height))?;
            }
            last_layout = Some(layout_signature(&panes));
            draw_frame(terminal, &app)?;
            dirty = false;
            // Test hook: lets a driven test confirm the panic hook restores the terminal.
            if std::env::var_os("TINYCLIENT_TUI_PANIC").is_some() {
                panic!("TINYCLIENT_TUI_PANIC set");
            }
            if app.quit {
                break;
            }
        }

        if let Some(deadline) = app.next_deadline() {
            let now = Instant::now();
            if deadline <= now {
                if app.on_timer(now) {
                    dirty = true;
                }
                continue;
            }
        }

        let msg = match app.next_deadline() {
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeoutError::Timeout) => {
                        if app.on_timer(Instant::now()) {
                            dirty = true;
                        }
                        None
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => break,
            },
        };
        if let Some(msg) = msg {
            let now = Instant::now();
            if app.update(msg, now) {
                dirty = true;
            }
            while let Ok(msg) = rx.try_recv() {
                if app.update(msg, Instant::now()) {
                    dirty = true;
                }
            }
            flush_requests(&mut app, &tx);
            if app.quit {
                break;
            }
        }
    }
    if app.quit {
        // Drop this shell's watch entry at once rather than waiting for chatd's TTL.
        let empty = protocol::Watching { client: app.client.clone(), ..protocol::Watching::default() };
        let _ = client::ask_within(&protocol::Request::Watch(empty), Some(std::time::Duration::from_millis(500)));
    }
    Ok(())
}

fn flush_requests(app: &mut App, tx: &mpsc::Sender<Msg>) {
    for ask in app.drain_requests() {
        client::request(tx.clone(), ask.tag, ask.request);
    }
    if let Some(worker) = app.attach_worker() {
        for job in app.take_attach_jobs() {
            let _ = worker.send(job);
        }
    }
    if app.take_restart_client() {
        client::start(tx.clone(), app.client.clone());
    }
    if let Some(columns) = app.take_save_columns() {
        columns::save_off_thread(columns);
    }
}

fn layout_signature(panes: &ui::Panes) -> (u16, u16, u16, bool) {
    (
        panes.bar.width,
        panes.conversations.width,
        panes.messages.width,
        panes.too_small,
    )
}

fn needs_screen_clear(previous: Option<(u16, u16, u16, bool)>, panes: &ui::Panes) -> bool {
    previous.is_some_and(|previous| previous != layout_signature(panes))
}

fn spawn_input(tx: mpsc::Sender<Msg>) {
    let _ = thread::Builder::new()
        .name("tinyclient-tui-input".into())
        .stack_size(256 * 1024)
        .spawn(move || loop {
            match event::read() {
                Ok(Event::Key(key)) => {
                    if tx.send(Msg::Key(key)).is_err() {
                        break;
                    }
                }
                Ok(Event::Resize(width, height)) => {
                    if tx.send(Msg::Resize(width, height)).is_err() {
                        break;
                    }
                }
                Ok(Event::FocusGained) => {
                    if tx.send(Msg::Focus(true)).is_err() {
                        break;
                    }
                }
                Ok(Event::FocusLost) => {
                    if tx.send(Msg::Focus(false)).is_err() {
                        break;
                    }
                }
                Ok(Event::Paste(text)) => {
                    if tx.send(Msg::Paste(text)).is_err() {
                        break;
                    }
                }
                Ok(Event::Mouse(mouse)) => {
                    if tx.send(Msg::Mouse(mouse)).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        });
}

fn draw_frame(terminal: &mut ratatui::DefaultTerminal, app: &App) -> io::Result<()> {
    let mut out = io::stdout();
    // Phase 0 found flicker and tearing without synchronized output (mode 2026).
    execute!(out, BeginSynchronizedUpdate)?;
    let result = terminal.draw(|frame| ui::draw(frame, app)).map(|_| ());
    let end = execute!(out, EndSynchronizedUpdate);
    result?;
    end?;
    Ok(())
}

/// Best-effort restore, also called from the panic hook. Every command is idempotent.
fn restore_terminal() {
    let _ = disable_raw_mode();
    let mut out = io::stdout();
    let _ = execute!(
        out,
        EndSynchronizedUpdate,
        DisableBracketedPaste,
        DisableFocusChange,
        DisableMouseCapture,
        LeaveAlternateScreen,
        Show
    );
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_clears_only_after_column_widths_change() {
        let first = ui::panes(100, 30);
        let same = ui::panes(100, 30);
        let narrow = ui::panes_with(60, 30, columns::Columns::new(30, 50));
        assert!(!needs_screen_clear(None, &first));
        assert!(!needs_screen_clear(Some(layout_signature(&first)), &same));
        assert!(needs_screen_clear(
            Some(layout_signature(&first)),
            &narrow
        ));
    }
}
