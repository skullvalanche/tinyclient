//! The only place that talks to chatd.
//!
//! One background thread follows the connection: `Status` for where `Wait` starts, then one
//! `Wait` at a time. A socket that goes away keeps what is on screen and starts chatd again,
//! within the restart budget `protocol::launch` documents. Every other request runs on a thread
//! of its own and answers the event loop as `Msg::Answer`.
//!
//! Nothing here runs on the drawing thread, and nothing polls while idle: the wait thread blocks
//! on chatd's socket, and the event loop blocks on its channel.

use crate::app::{Msg, StatusData, Stopped, Tag};
use protocol::{chat_sock_path, read_frame, write_frame, ChatStream, Request, Response};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

/// An answer chatd owes at once. `Wait` blocks up to 30 s on chatd's side; 45 s is the read
/// timeout the GPUI shell uses too.
pub const READ: Duration = Duration::from_secs(45);
/// `Status` at launch: chatd answers its socket before it reads the keychain, so a slow answer
/// means it is starting, not absent.
const STATUS_READ: Duration = Duration::from_secs(3);
/// Writing a request is local and immediate.
const WRITE: Duration = Duration::from_secs(5);
/// How often to look for a chatd this process has just started.
const POLL: Duration = Duration::from_millis(250);
/// How soon to ask again when chatd is there but did not answer.
const RETRY: Duration = Duration::from_secs(2);
/// A chatd started this recently is given time to open its socket before starting another.
const START_GRACE: Duration = Duration::from_secs(8);
/// Three starts inside this window and the client stops starting chatd.
const RESTART_WINDOW: Duration = Duration::from_secs(30);
const RESTARTS: usize = 3;

/// A socket call that did not answer, in the only classes the UI cares about.
#[derive(Debug)]
pub enum ClientError {
    /// chatd is not running or the socket broke.
    Gone,
    /// The read timed out: chatd holds the socket but did not answer.
    Slow,
    /// chatd answered with something this build cannot read, or answered the wrong request.
    OtherVersion,
    /// Anything else.
    Other,
}

impl ClientError {
    pub fn words(&self, action: &str) -> String {
        match self {
            ClientError::Gone => format!("Couldn't {action}: tinyclient's background service isn't running."),
            ClientError::Slow => "That took too long. Try again.".to_owned(),
            ClientError::OtherVersion => {
                "Parts of tinyclient are different versions. Quit and reopen tinyclient.".to_owned()
            }
            ClientError::Other => format!("Couldn't {action}. Try again."),
        }
    }
}

fn classify_io(err: io::Error) -> ClientError {
    use io::ErrorKind::*;
    match err.kind() {
        NotFound | ConnectionRefused | ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof => {
            ClientError::Gone
        }
        TimedOut | WouldBlock => ClientError::Slow,
        _ => ClientError::Other,
    }
}

/// A frame that could not be read as JSON, or was over the frame limit, is how another version
/// shows up: the length-prefixed framing itself succeeded, the shape did not.
fn classify_read(err: io::Error) -> ClientError {
    use io::ErrorKind::*;
    match err.kind() {
        TimedOut | WouldBlock => ClientError::Slow,
        NotFound | ConnectionRefused | ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof => {
            ClientError::Gone
        }
        InvalidData | Other => ClientError::OtherVersion,
        _ => ClientError::Other,
    }
}

/// One request, one connection, one answer. The GPUI client model: chatd reads a frame at once,
/// so a write never takes long.
pub fn ask_within(request: &Request, read_timeout: Option<Duration>) -> Result<Response, ClientError> {
    let mut stream = ChatStream::connect(&chat_sock_path()).map_err(classify_io)?;
    stream.set_read_timeout(read_timeout).map_err(classify_io)?;
    let _ = stream.set_write_timeout(Some(WRITE));
    write_frame(&mut stream, request).map_err(classify_io)?;
    read_frame::<Response>(&mut stream).map_err(classify_read)
}

/// A request with the ordinary 45 s read timeout.
pub fn ask(request: &Request) -> Result<Response, ClientError> {
    ask_within(request, Some(READ))
}

/// This process's id in `Wait` and `Watch`, so chatd keeps its entry apart from other shells.
pub fn id() -> String {
    format!("tui-{}", std::process::id())
}

/// With no `TINYCLIENT_CHATD` and no chatd beside this executable, points that variable at the
/// installed desktop app's chatd. Call before any thread starts.
pub fn use_installed_chatd() {
    if !cfg!(target_os = "macos") || protocol::launch::chatd_path().is_some() {
        return;
    }
    let mut applications = vec![PathBuf::from("/Applications")];
    applications.extend(std::env::var_os("HOME").map(|home| Path::new(&home).join("Applications")));
    if let Some(chatd) = installed_chatd(&applications) {
        std::env::set_var(protocol::launch::CHATD_ENV, chatd);
    }
}

fn installed_chatd(applications: &[PathBuf]) -> Option<PathBuf> {
    applications
        .iter()
        .map(|dir| dir.join("tinyclient.app/Contents/MacOS/chatd"))
        .find(|chatd| chatd.is_file())
}

/// Starts the connection thread. Call it again only after `Msg::Stopped`: the thread exits when
/// it gives up, so a retry starts a fresh one.
pub fn start(events: Sender<Msg>, client: String) {
    let _ = thread::Builder::new()
        .name("tinyclient-tui-chatd".into())
        .stack_size(512 * 1024)
        .spawn(move || connect(events, client));
}

/// Runs one request on its own thread and sends its answer to the event loop.
pub fn request(events: Sender<Msg>, tag: Tag, request: Request) {
    let fallback_events = events.clone();
    let fallback_tag = tag.clone();
    let spawned = thread::Builder::new()
        .name("tinyclient-tui-ask".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let result = ask(&request).map(Box::new);
            let _ = events.send(Msg::Answer { tag, result });
        });
    if spawned.is_err() {
        // The thread could not start; tell the app so it does not wait on the tag forever.
        let _ = fallback_events.send(Msg::Answer {
            tag: fallback_tag,
            result: Err(ClientError::Other),
        });
    }
}

#[derive(Default)]
struct Restarts {
    at: Vec<Instant>,
}

impl Restarts {
    fn allow(&mut self, now: Instant) -> bool {
        self.at.retain(|at| now.saturating_duration_since(*at) < RESTART_WINDOW);
        if self.at.len() >= RESTARTS {
            return false;
        }
        self.at.push(now);
        true
    }
}

fn launch(restarts: &mut Restarts, launched: &mut Option<Instant>) -> Result<(), Stopped> {
    if protocol::launch::chatd_path().is_none() {
        return Err(Stopped::CannotStart);
    }
    if !restarts.allow(Instant::now()) {
        return Err(Stopped::KeepsStopping);
    }
    match protocol::launch::start_chatd() {
        Ok(_pid) => {
            *launched = Some(Instant::now());
            Ok(())
        }
        Err(_) => Err(Stopped::CannotStart),
    }
}

fn sleep(duration: Duration) {
    thread::sleep(duration);
}

fn connect(events: Sender<Msg>, client: String) {
    let mut restarts = Restarts::default();
    let mut launched = None;

    // launch.rs step 1: Ping with a short timeout; if nobody answers, start chatd.
    if !protocol::launch::chatd_answers(Duration::from_millis(800)) {
        if let Err(why) = launch(&mut restarts, &mut launched) {
            let _ = events.send(Msg::Stopped(why));
            return;
        }
    }

    loop {
        match ask_within(&Request::Status, Some(STATUS_READ)) {
            Ok(Response::Status {
                networks,
                accounts,
                seq,
                keychain,
                started,
                ..
            }) => {
                let status = StatusData {
                    networks,
                    accounts,
                    keychain,
                    started,
                };
                if events.send(Msg::Status(status)).is_err() {
                    return;
                }
                let mut since = seq;
                match wait_loop(&events, &mut since, &client) {
                    WaitEnd::Closed => return,
                    WaitEnd::Stopped(why) => {
                        let _ = events.send(Msg::Stopped(why));
                        return;
                    }
                    WaitEnd::Gone => {
                        // The screen stays as it is; the app says "Reconnecting…".
                        if events.send(Msg::Disconnected).is_err() {
                            return;
                        }
                    }
                }
            }
            Ok(_) => {
                let _ = events.send(Msg::Stopped(Stopped::OtherVersion));
                return;
            }
            Err(ClientError::Slow) => {
                // chatd holds the socket and is still starting; look again shortly.
                sleep(RETRY);
            }
            Err(ClientError::Gone) => {
                let fresh = launched.is_some_and(|at| at.elapsed() < START_GRACE);
                if fresh {
                    sleep(POLL);
                } else {
                    match launch(&mut restarts, &mut launched) {
                        Ok(()) => sleep(POLL),
                        Err(why) => {
                            let _ = events.send(Msg::Stopped(why));
                            return;
                        }
                    }
                }
            }
            Err(ClientError::OtherVersion) => {
                // Another version of chatd holds the socket. Say so and never stop its process.
                let _ = events.send(Msg::Stopped(Stopped::OtherVersion));
                return;
            }
            Err(ClientError::Other) => {
                sleep(RETRY);
            }
        }
    }
}

enum WaitEnd {
    Gone,
    Stopped(Stopped),
    Closed,
}

fn wait_loop(events: &Sender<Msg>, since: &mut u64, client: &str) -> WaitEnd {
    loop {
        let request = Request::Wait { since: *since, client: client.to_owned() };
        match ask_within(&request, Some(READ)) {
            Ok(Response::Changes { seq, reset, changes }) => {
                *since = seq;
                // A wait that timed out with nothing new wakes nobody and draws nothing.
                if (reset || !changes.is_empty())
                    && events.send(Msg::Changes { reset, changes }).is_err()
                {
                    return WaitEnd::Closed;
                }
            }
            Ok(_) => return WaitEnd::Stopped(Stopped::OtherVersion),
            // A `Wait` that outlived the read timeout: chatd is there, ask again.
            Err(ClientError::Slow) => continue,
            Err(ClientError::Gone) => return WaitEnd::Gone,
            Err(ClientError::OtherVersion) => return WaitEnd::Stopped(Stopped::OtherVersion),
            Err(ClientError::Other) => return WaitEnd::Gone,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_installed_apps_chatd_is_found_in_the_first_folder_that_has_one() {
        let root = std::env::temp_dir().join(format!("tinyclient-tui-installed-{}", std::process::id()));
        let (system, user) = (root.join("system"), root.join("user"));
        let dirs = [system.clone(), user.clone()];
        assert_eq!(super::installed_chatd(&dirs), None);
        for dir in [&user, &system] {
            let macos = dir.join("tinyclient.app/Contents/MacOS");
            std::fs::create_dir_all(&macos).unwrap();
            std::fs::write(macos.join("chatd"), b"").unwrap();
            assert_eq!(super::installed_chatd(&dirs), Some(macos.join("chatd")));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    use super::*;
    use crate::app::Tag;
    use protocol::{Change, InboxFilter, Page};
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::Receiver;

    fn find_chatd() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os(protocol::launch::CHATD_ENV) {
            let path = PathBuf::from(path);
            if path.is_file() {
                return Some(path);
            }
        }
        let exe = std::env::current_exe().ok()?;
        let mut dir = exe.parent()?;
        for _ in 0..5 {
            let candidate = dir.join(format!("chatd{}", std::env::consts::EXE_SUFFIX));
            if candidate.is_file() {
                return Some(candidate);
            }
            dir = dir.parent()?;
        }
        None
    }

    struct Scratch {
        dir: PathBuf,
        child: Option<Child>,
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn recv_status(rx: &Receiver<Msg>, timeout: Duration) -> Option<StatusData> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Msg::Status(data)) => return Some(data),
                Ok(Msg::Stopped(why)) => panic!("client stopped: {}", why.words()),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        None
    }

    fn recv_answer(
        rx: &Receiver<Msg>,
        wanted: impl Fn(&Tag) -> bool,
        timeout: Duration,
    ) -> Response {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Msg::Answer { tag, result }) if wanted(&tag) => match result {
                    Ok(response) => return *response,
                    Err(err) => panic!("request failed: {:?}", err),
                },
                Ok(_) => {}
                Err(_) => break,
            }
        }
        panic!("no matching answer within {timeout:?}");
    }

    #[test]
    fn client_reaches_demo_chatd_with_live_updates_and_recovers_after_kill() {
        let Some(chatd) = find_chatd() else {
            eprintln!("skipping demo client test: build chatd beside the test executable first");
            return;
        };
        let dir = std::env::temp_dir().join(format!("tinyclient-tui-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("TINYCLIENT_DIR", &dir);
        std::env::set_var(protocol::launch::CHATD_ENV, &chatd);

        let mut scratch = Scratch {
            dir: dir.clone(),
            child: None,
        };
        let child = Command::new(&chatd)
            .args(["--seed-demo=live"])
            .env("TINYCLIENT_DIR", &dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("chatd starts");
        scratch.child = Some(child);

        let deadline = Instant::now() + Duration::from_secs(15);
        while !protocol::launch::chatd_answers(Duration::from_millis(200)) {
            if Instant::now() > deadline {
                panic!("chatd did not answer its socket");
            }
            thread::sleep(Duration::from_millis(100));
        }

        let (tx, rx) = std::sync::mpsc::channel::<Msg>();
        start(tx.clone(), id());
        let status = recv_status(&rx, Duration::from_secs(10)).expect("status arrived");
        assert!(!status.accounts.is_empty(), "demo accounts are listed");

        request(
            tx.clone(),
            Tag::Inbox {
                offset: 0,
                append: false,
                epoch: 0,
            },
            Request::Inbox {
                network: None,
                filter: InboxFilter::All,
                offset: 0,
                limit: protocol::PAGE_LIMIT,
            },
        );
        let Response::Conversations {
            conversations, ..
        } = recv_answer(
            &rx,
            |tag| matches!(tag, Tag::Inbox { .. }),
            Duration::from_secs(10),
        ) else {
            panic!("Inbox answered Conversations");
        };
        assert!(!conversations.is_empty(), "demo inbox has rows");
        let live = conversations
            .iter()
            .find(|row| row.title.contains("Yusuf"))
            .expect("the live demo conversation");
        let live_key = live.key.clone();

        request(
            tx.clone(),
            Tag::MessagesNewest {
                key: live_key.clone(),
            },
            Request::Messages {
                conversation: live_key.clone(),
                page: Page::Newest,
                limit: 50,
            },
        );
        let Response::Messages { messages, .. } = recv_answer(
            &rx,
            |tag| matches!(tag, Tag::MessagesNewest { .. }),
            Duration::from_secs(10),
        ) else {
            panic!("Messages answered Messages");
        };
        assert!(!messages.is_empty(), "the live conversation has messages");

        // The live demo puts a new message in this conversation every few seconds; Wait reports it
        // without any keypress or polling timer.
        let mut saw_live = false;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Msg::Changes { changes, .. }) => {
                    if changes.iter().any(|change| match change {
                        Change::Messages { conversation }
                        | Change::Conversation { conversation } => conversation == &live_key,
                        _ => false,
                    }) {
                        saw_live = true;
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(saw_live, "a live change arrived through Wait");

        // Sending a file against the demo data: the same Request::Send and OutgoingFile shape
        // the composer builds, chatd's upload progress Change::Upload, then the stored message
        // with its attachment. The file sits outside the scratch support directory.
        let upload_file = std::env::temp_dir().join(format!(
            "tinyclient-tui-demo-attachment-{}.txt",
            std::process::id()
        ));
        let payload = b"demo attachment payload";
        std::fs::write(&upload_file, payload).unwrap();
        let client_id = "demo-file-1".to_owned();
        request(
            tx.clone(),
            Tag::Send {
                conversation: live_key.clone(),
                client_id: client_id.clone(),
            },
            Request::Send {
                conversation: live_key.clone(),
                client_id: client_id.clone(),
                text: "demo attachment caption".into(),
                reply_to: None,
                with: protocol::Outgoing {
                    files: vec![protocol::OutgoingFile {
                        path: upload_file.to_string_lossy().into_owned(),
                        name: "demo-attachment.txt".into(),
                        ..protocol::OutgoingFile::default()
                    }],
                    ..protocol::Outgoing::default()
                },
            },
        );
        let sent = recv_answer(
            &rx,
            |tag| matches!(
                tag,
                Tag::Send { client_id: id, .. } if id == &client_id
            ),
            Duration::from_secs(10),
        );
        assert!(
            matches!(
                &sent,
                Response::Sent { message }
                    if message.attachments.iter().any(|a| a.name == "demo-attachment.txt")
            ),
            "the pending file send lists its attachment: {sent:?}"
        );
        let mut saw_upload = false;
        let mut saw_settled = false;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && !(saw_upload && saw_settled) {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Msg::Changes { changes, .. }) => {
                    for change in changes {
                        match change {
                            Change::Upload {
                                conversation,
                                client_id: id,
                                total,
                                ..
                            } if conversation == live_key
                                && id == client_id
                                && total == payload.len() as u64 =>
                            {
                                saw_upload = true;
                            }
                            Change::Messages { conversation } if conversation == live_key => {
                                saw_settled = true;
                            }
                            _ => {}
                        }
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(saw_upload, "the demo reported upload progress for the file");
        // Read the conversation until the settled message with its attachment is stored.
        let mut stored = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !stored {
            request(
                tx.clone(),
                Tag::MessagesNewest {
                    key: live_key.clone(),
                },
                Request::Messages {
                    conversation: live_key.clone(),
                    page: Page::Newest,
                    limit: 100,
                },
            );
            let Response::Messages { messages, .. } = recv_answer(
                &rx,
                |tag| matches!(tag, Tag::MessagesNewest { .. }),
                Duration::from_secs(10),
            ) else {
                panic!("Messages answered Messages");
            };
            stored = messages.iter().any(|message| {
                message.text == "demo attachment caption"
                    && message.attachments.iter().any(|attachment| {
                        attachment.name == "demo-attachment.txt"
                            && attachment.file.bytes == payload.len() as u64
                    })
            });
            if !stored {
                thread::sleep(Duration::from_millis(100));
            }
        }
        assert!(stored, "the file message and its attachment were stored by demo chatd");
        let _ = std::fs::remove_file(&upload_file);

        // Kill our chatd by pid; the client says it went away and starts a fresh one.
        if let Some(mut child) = scratch.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let mut saw_disconnected = false;
        let mut restarted = None;
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Msg::Disconnected) => saw_disconnected = true,
                Ok(Msg::Status(data)) if data.started != status.started => {
                    restarted = Some(data);
                    break;
                }
                Ok(Msg::Stopped(why)) => panic!("client gave up: {}", why.words()),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(saw_disconnected, "the client noticed chatd went away");
        assert!(restarted.is_some(), "a restarted chatd answered Status");

        // Stop the connection thread before asking the restarted chatd to exit, so it cannot
        // start a second one, then shut our own daemon down cleanly.
        drop(rx);
        let _ = ask(&Request::Shutdown);
        thread::sleep(Duration::from_millis(300));
    }
}
