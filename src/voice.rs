// SPDX-License-Identifier: GPL-3.0-only

//! Voice typing for the tablet layout: records while a key is held, or after a tap until the next
//! one, and types the text sentence by sentence while the user speaks.
//!
//! Recording and recognition are done by the service behind the `tablet-dictate` command. This
//! runs `tablet-dictate talk`, which connects its standard input and output with the service. It
//! gives lines: "started", "final N TEXT" (piece number N does not change any more), "live TEXT"
//! (words that still may) and "end STATUS". It takes "stop", "cancel" and "got N" (N pieces are
//! typed, so the service can forget them). When its input is closed it stops the recording and
//! keeps the text, so nothing records for a keyboard that is gone, and nothing is lost.
//!
//! A piece is typed as soon as it is final. Then the text is in the application, where the user
//! sees it and where it is safe, however long the dictation gets, and at the end only the last
//! sentence is missing. Applications without a text field for input methods get text as key
//! presses, which would take very long for a whole dictation. If the text field is not there any
//! more, pieces wait for the same window to come back, and are offered in the row above the keys
//! meanwhile.

use cosmic::{
    app::Task,
    iced::{
        futures::{StreamExt, channel::mpsc},
        touch::Finger,
    },
};
use std::{
    env, fmt,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ContentHint, ContentPurpose,
};

use crate::{App, Message, field, fl};

const PROGRAM: &str = "tablet-dictate";

/// A shorter press is a tap, after which the recording goes on without the finger
const TAP: Duration = Duration::from_millis(400);
/// Leaving the key with the finger discards a recording that is shorter, and ends a longer one
const DISCARD: Duration = Duration::from_secs(10);
/// Another window may have the focus for this long, such as a menu, before the recording ends
const AWAY: Duration = Duration::from_secs(1);
const GIVE_UP: Duration = Duration::from_secs(3);
const NOTICE: Duration = Duration::from_millis(2500);
/// Longest text of one `ei_text.utf8` request, in bytes
pub const MAX_TEXT: usize = 254;

/// Why the last press typed nothing
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Notice {
    Cancelled,
    NoMicrophone,
    NoSpeech,
    Failed,
}

/// Dictated text, which stays out of the log
#[derive(Clone, PartialEq)]
pub struct Text(String);

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Text({} bytes)", self.0.len())
    }
}

/// What the helper says
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Started,
    Final(Text),
    Live(Text),
    End(String),
}

impl Line {
    fn parse(line: &str) -> Option<Self> {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        Some(match word {
            "started" => Self::Started,
            "final" => Self::Final(Text(clean_text(rest.split_once(' ')?.1))),
            "live" => Self::Live(Text(clean_text(rest))),
            "end" => Self::End(rest.to_string()),
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    Said(u64, Line),
    /// The helper has ended
    Ended(u64),
    /// A second is over
    Tick(u64),
    /// Look again whether the window has come back
    Away(u64),
    /// The display stays on, until this is given back
    Awake(u64, u32),
    NoticeOver(u64),
    /// Identifiers of the windows that have the focus
    Windows(Vec<String>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Starting,
    Listening,
    Transcribing,
    /// Waits for the helper to end and ignores what it says
    Cancelled,
}

struct Session {
    id: u64,
    /// The finger that holds the key. The recording goes on without one after a tap.
    finger: Option<Finger>,
    locked: bool,
    phase: Phase,
    pressed: Instant,
    /// The windows that it is typed into
    windows: Vec<String>,
    /// The application had a text field that is known
    in_field: bool,
    /// Closing it ends the recording
    helper: Option<ChildStdin>,
    /// Number of pieces that have come, and those that are not typed yet
    pieces: usize,
    waiting: Vec<String>,
    typed: bool,
    live: String,
    /// What keeps the display on
    awake: Option<u32>,
}

/// Text that could not be typed, because its window or text field was gone
struct Kept {
    text: String,
    windows: Vec<String>,
    in_field: bool,
    /// It goes on after text that was typed
    follows: bool,
    pieces: usize,
    /// The service forgets the text only when it is told to, in case that this process ends
    helper: Option<ChildStdin>,
}

/// What the key shows
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Look {
    Idle,
    Starting,
    Listening,
    /// The same, and a tap ends it
    Locked,
    Transcribing,
    Failed,
}

/// What the row above the keys shows
#[derive(Debug, Eq, PartialEq)]
pub enum Row<'a> {
    /// Time of the recording, and the last words
    Dictating(Option<Duration>, &'a str),
    /// Text that can be typed now
    Kept(&'a str),
}

#[derive(Default)]
pub struct Voice {
    program: Option<PathBuf>,
    session: Option<Session>,
    kept: Option<Kept>,
    /// Whether the service was asked for text that the last keyboard has left
    asked: Option<u64>,
    last_id: u64,
    notice: Option<(u64, Notice)>,
    /// The text before the cursor was dictated
    joined: bool,
    /// The focused text field asks for a secret
    sensitive: bool,
    /// Windows that have the focus. There is none on the lock screen.
    windows: Vec<String>,
}

impl Voice {
    fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    /// Something was typed by hand
    pub fn typed(&mut self) {
        self.joined = false;
    }

    /// Whether a window has the focus, which rules out the lock screen, and its text field asks for
    /// no secret
    pub fn is_harmless(&self) -> bool {
        !self.sensitive && !self.windows.is_empty()
    }

    pub fn look(&self) -> Look {
        match (&self.session, self.notice) {
            (Some(session), _) if session.phase == Phase::Starting => Look::Starting,
            (Some(session), _) if session.phase == Phase::Listening && session.locked => {
                Look::Locked
            }
            (Some(session), _) if session.phase == Phase::Listening => Look::Listening,
            (Some(session), _) if session.phase == Phase::Transcribing => Look::Transcribing,
            (_, Some((_, Notice::Cancelled))) | (_, None) => Look::Idle,
            (_, Some(_)) => Look::Failed,
        }
    }

    /// Shown on the space bar, because the finger covers the key
    pub fn label(&self) -> Option<String> {
        match self.look() {
            Look::Listening | Look::Locked => Some(fl!("voice-listening")),
            Look::Transcribing => Some(fl!("voice-transcribing")),
            Look::Starting => None,
            Look::Idle | Look::Failed => self.notice.map(|(_, notice)| match notice {
                Notice::Cancelled => fl!("voice-cancelled"),
                Notice::NoMicrophone => fl!("voice-no-microphone"),
                Notice::NoSpeech => fl!("voice-no-speech"),
                Notice::Failed => fl!("voice-failed"),
            }),
        }
    }

    /// The row above the keys, if it is about voice typing now
    pub fn row(&self) -> Option<Row<'_>> {
        if !self.is_harmless() {
            return None;
        }
        match (&self.session, &self.kept) {
            (Some(session), _) if session.phase != Phase::Cancelled => {
                let time = (session.phase != Phase::Starting).then(|| session.pressed.elapsed());
                Some(Row::Dictating(time, &session.live))
            }
            (None, Some(kept)) => Some(Row::Kept(&kept.text)),
            _ => None,
        }
    }

    /// Whether the row has to be there although there are no words above the keys. A held key can
    /// do without.
    pub fn needs_row(&self) -> bool {
        self.row().is_some() && self.session.as_ref().is_none_or(|session| session.locked)
    }
}

/// Whether a text field asks for something that should not be spoken aloud
pub fn is_sensitive(hint: ContentHint, purpose: ContentPurpose) -> bool {
    hint.intersects(ContentHint::HiddenText | ContentHint::SensitiveData)
        || matches!(purpose, ContentPurpose::Password | ContentPurpose::Pin)
}

fn find_program() -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .chain([PathBuf::from("/usr/local/bin")])
        .map(|dir| dir.join(PROGRAM))
        .find(|path| {
            path.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// Start the helper. Its messages end with `Msg::Ended`.
fn run_helper(
    program: &Path,
    left: bool,
    id: u64,
) -> std::io::Result<(ChildStdin, mpsc::UnboundedReceiver<Msg>)> {
    let mut child = Command::new(program)
        .arg("talk")
        .args(left.then_some("--left"))
        // Signals for the keyboard's process group must not reach the helper
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
    let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
        unreachable!("both are piped");
    };
    let (sender, receiver) = mpsc::unbounded();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(line) = Line::parse(&line) {
                _ = sender.unbounded_send(Msg::Said(id, line));
            }
        }
        _ = child.wait();
        _ = sender.unbounded_send(Msg::Ended(id));
    });
    Ok((stdin, receiver))
}

fn tell(helper: &mut Option<ChildStdin>, line: &str) {
    if let Some(helper) = helper {
        // If the helper is gone, its end is about to be reported
        _ = helper.write_all(format!("{line}\n").as_bytes());
    }
}

/// Split text into parts of at most `max` bytes, after a space if there is one
pub fn split_text(mut text: &str, max: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    while text.len() > max {
        let end = text.floor_char_boundary(max);
        let end = text[..end].rfind(' ').map_or(end, |space| space + 1);
        let (part, rest) = text.split_at(end);
        parts.push(part);
        text = rest;
    }
    if !text.is_empty() {
        parts.push(text);
    }
    parts
}

/// The text without the line end of the command's output and without control characters
fn clean_text(text: &str) -> String {
    text.trim_end()
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// The end of a text that is shown on one line, with at most `max` characters
pub fn end_of(text: &str, max: usize) -> String {
    let Some((at, _)) = text.char_indices().rev().nth(max.saturating_sub(1)) else {
        return text.to_string();
    };
    if at == 0 {
        return text.to_string();
    }
    let end = &text[at..];
    let end = end.split_once(' ').map_or(end, |(_, end)| end);
    format!("…{end}")
}

/// Minutes and seconds, and hours if there are any
pub fn clock(time: Duration) -> String {
    let (minutes, seconds) = (time.as_secs() / 60, time.as_secs() % 60);
    if minutes < 60 {
        format!("{minutes}:{seconds:02}")
    } else {
        format!("{}:{:02}:{seconds:02}", minutes / 60, minutes % 60)
    }
}

fn after(duration: Duration, msg: Msg) -> Task<Message> {
    Task::future(async move {
        tokio::time::sleep(duration).await;
        cosmic::action::app(Message::Voice(msg))
    })
}

impl App {
    /// Whether voice typing could be offered in this session. Nobody is logged in when the
    /// greeter runs the keyboard, which it does as an overlay.
    fn voice_enabled(&self) -> bool {
        self.config.tablet_layout
            && self.config.voice_typing
            && self.voice.program.is_some()
            && !matches!(self.layer, crate::Layer::Overlay)
            && env::var_os("XDG_SESSION_CLASS").is_none_or(|class| class != "greeter")
    }

    /// Look for the command each time that the keyboard is shown, so that it can be installed later
    pub fn find_voice_program(&mut self) {
        self.voice.program = find_program();
    }

    /// Show or remove the key after something changed that it depends on
    pub fn refresh_voice(&mut self) -> Task<Message> {
        let offered = self.voice_enabled() && self.voice.is_harmless();
        self.offer_voice_key(offered);
        if offered {
            // Its row may come with the key
            let resized = self.resize_for_voice();
            return Task::batch([self.fetch_left_voice(), self.type_waiting_voice(), resized]);
        }
        // The recording ends when nothing shows any more that it is going on. Only one that goes on
        // by itself is given a moment, in case that the window comes back.
        let held = (self.voice.session.as_ref()).is_some_and(|session| !session.locked);
        if held || self.voice.sensitive || !self.voice_enabled() {
            self.stop_voice();
        }
        self.resize_for_voice()
    }

    /// The keyboard is hidden
    pub fn reset_voice(&mut self) -> Task<Message> {
        self.voice.notice = None;
        self.voice.joined = false;
        // Nothing may record for a hidden keyboard. What was said is typed.
        self.stop_voice();
        self.refresh_voice()
    }

    /// A text field was enabled or disabled
    pub fn voice_field_changed(&mut self, sensitive: bool) -> Task<Message> {
        self.voice.sensitive = sensitive;
        self.voice.joined = false;
        let refreshed = self.refresh_voice();
        // The text field itself may be known only a little later
        let waits = self.voice.kept.is_some() || self.voice.session.is_some();
        let later = waits.then(|| after(field::LAG, Msg::Away(0)));
        Task::batch([refreshed].into_iter().chain(later))
    }

    fn voice_windows_changed(&mut self) -> Task<Message> {
        self.voice.joined = false;
        let away = match &self.voice.session {
            Some(session) if session.windows != self.voice.windows => {
                after(AWAY, Msg::Away(session.id))
            }
            _ => Task::none(),
        };
        Task::batch([away, self.refresh_voice()])
    }

    fn voice_notice(&mut self, notice: Notice) -> Task<Message> {
        let id = self.voice.next_id();
        self.voice.notice = Some((id, notice));
        after(NOTICE, Msg::NoticeOver(id))
    }

    /// The row above the keys may come or go
    fn resize_for_voice(&mut self) -> Task<Message> {
        if self.config.tablet_layout {
            self.resize_tablet()
        } else {
            Task::none()
        }
    }

    /// Discard what was not typed yet
    pub fn cancel_voice(&mut self) -> Task<Message> {
        let id = match &mut self.voice.session {
            Some(session) if session.phase != Phase::Cancelled => {
                session.phase = Phase::Cancelled;
                session.waiting.clear();
                tell(&mut session.helper, "cancel");
                session.id
            }
            Some(_) => return Task::none(),
            None => {
                if let Some(mut kept) = self.voice.kept.take() {
                    tell(&mut kept.helper, &format!("got {}", kept.pieces));
                }
                return self.resize_for_voice();
            }
        };
        // Only a new press may start the next one
        self.release_voice_key();
        Task::batch([
            // It ends at once, unless something hangs
            after(GIVE_UP, Msg::Ended(id)),
            self.voice_notice(Notice::Cancelled),
            self.resize_for_voice(),
        ])
    }

    /// Ask once for text that a keyboard before this one has left
    fn fetch_left_voice(&mut self) -> Task<Message> {
        if self.voice.asked.is_some() || self.voice.session.is_some() {
            return Task::none();
        }
        let Some(program) = self.voice.program.clone() else {
            return Task::none();
        };
        let id = self.voice.next_id();
        self.voice.asked = Some(id);
        let Ok((helper, messages)) = run_helper(&program, true, id) else {
            return Task::none();
        };
        // It belongs to no window, so it is only offered
        self.voice.kept = Some(Kept {
            text: String::new(),
            windows: Vec::new(),
            in_field: false,
            follows: false,
            pieces: 0,
            helper: Some(helper),
        });
        Task::stream(messages.map(|msg| cosmic::action::app(Message::Voice(msg))))
    }

    pub fn press_voice(&mut self, finger: Option<Finger>) -> Task<Message> {
        if let Some(session) = &self.voice.session {
            if session.locked && matches!(session.phase, Phase::Starting | Phase::Listening) {
                self.stop_voice();
            }
            // If the last one has not ended yet, this one starts after it
            return Task::none();
        }
        let Some(program) = self.voice.program.clone() else {
            return Task::none();
        };
        self.voice.notice = None;
        let id = self.voice.next_id();
        match run_helper(&program, false, id) {
            Ok((helper, messages)) => {
                self.voice.session = Some(Session {
                    id,
                    finger,
                    locked: false,
                    phase: Phase::Starting,
                    pressed: Instant::now(),
                    windows: self.voice.windows.clone(),
                    in_field: field::look().active,
                    helper: Some(helper),
                    pieces: 0,
                    waiting: Vec::new(),
                    typed: false,
                    live: String::new(),
                    awake: None,
                });
                Task::batch([
                    Task::stream(messages.map(|msg| cosmic::action::app(Message::Voice(msg)))),
                    self.keep_awake(id),
                ])
            }
            Err(err) => {
                log::warn!("failed to run {program:?}: {err}");
                self.voice_notice(Notice::Failed)
            }
        }
    }

    /// The display must not turn off while somebody speaks
    fn keep_awake(&self, id: u64) -> Task<Message> {
        let Some(conn) = self.dbus.clone() else {
            return Task::none();
        };
        Task::future(async move {
            let reply = conn
                .call_method(
                    Some("org.freedesktop.ScreenSaver"),
                    "/org/freedesktop/ScreenSaver",
                    Some("org.freedesktop.ScreenSaver"),
                    "Inhibit",
                    &("Voice typing", "Somebody is dictating"),
                )
                .await;
            let cookie = reply.and_then(|reply| reply.body().deserialize::<u32>());
            cosmic::action::app(match cookie {
                Ok(cookie) => Message::Voice(Msg::Awake(id, cookie)),
                Err(err) => {
                    log::info!("the display may turn off while dictating: {err}");
                    Message::None
                }
            })
        })
    }

    fn end_awake(&self, cookie: Option<u32>) -> Task<Message> {
        let (Some(conn), Some(cookie)) = (self.dbus.clone(), cookie) else {
            return Task::none();
        };
        Task::future(async move {
            let result = conn
                .call_method(
                    Some("org.freedesktop.ScreenSaver"),
                    "/org/freedesktop/ScreenSaver",
                    Some("org.freedesktop.ScreenSaver"),
                    "UnInhibit",
                    &cookie,
                )
                .await;
            if let Err(err) = result {
                log::warn!("failed to let the display turn off again: {err}");
            }
            cosmic::action::app(Message::None)
        })
    }

    /// The finger was lifted from the key
    pub fn release_voice(&mut self, finger: Option<Finger>, since: Instant) -> Task<Message> {
        if let Some(session) = &mut self.voice.session
            && !session.locked
            && session.finger == finger
            && matches!(session.phase, Phase::Starting | Phase::Listening)
        {
            if since.elapsed() >= TAP {
                self.stop_voice();
            } else {
                session.locked = true;
                return self.resize_for_voice();
            }
        }
        Task::none()
    }

    /// The finger slid off the key or its touch was cancelled
    pub fn abort_voice(&mut self, finger: Option<Finger>) -> Task<Message> {
        match &self.voice.session {
            Some(session)
                if !session.locked
                    && session.finger == finger
                    && matches!(session.phase, Phase::Starting | Phase::Listening) =>
            {
                if session.pressed.elapsed() < DISCARD {
                    return self.cancel_voice();
                }
                self.stop_voice();
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub fn stop_voice(&mut self) {
        if let Some(session) = &mut self.voice.session
            && matches!(session.phase, Phase::Starting | Phase::Listening)
        {
            tell(&mut session.helper, "stop");
            session.phase = Phase::Transcribing;
        }
    }

    /// The key on the right of the row: end the recording, or type what was kept
    pub fn finish_voice(&mut self) -> Task<Message> {
        if self.voice.session.is_some() {
            self.stop_voice();
            return Task::none();
        }
        if !self.voice.is_harmless() {
            return Task::none();
        }
        let Some(mut kept) = self.voice.kept.take() else {
            return Task::none();
        };
        if !self.type_dictated(&kept.text, kept.follows) {
            self.voice.kept = Some(kept);
            return self.voice_notice(Notice::Failed);
        }
        tell(&mut kept.helper, &format!("got {}", kept.pieces));
        self.resize_for_voice()
    }

    /// Whether dictated text can go where it belongs
    fn can_type_voice(&self, windows: &[String], in_field: bool) -> bool {
        self.voice.is_harmless()
            && windows == self.voice.windows
            && (!in_field || field::look().active)
    }

    /// Type a piece of dictated text. `follows` tells that it goes on after another one.
    fn type_dictated(&mut self, text: &str, follows: bool) -> bool {
        // After something else was typed or tapped, the text field knows best
        let open = || {
            let before = field::look().text?.before;
            Some(before.ends_with(|c: char| !c.is_whitespace()))
        };
        let space = self.voice.joined
            || self.wants_space_after_glide()
            || follows && open().unwrap_or(true);
        let text = format!("{}{text}", if space { " " } else { "" });
        let typed = self.type_text(&text);
        self.voice.joined = typed;
        typed
    }

    /// Type what has waited for its window or its text field
    fn type_waiting_voice(&mut self) -> Task<Message> {
        if let Some(session) = &self.voice.session
            && !session.waiting.is_empty()
            && self.can_type_voice(&session.windows, session.in_field)
        {
            let (text, follows) = (session.waiting.join(" "), session.typed);
            if self.type_dictated(&text, follows)
                && let Some(session) = &mut self.voice.session
            {
                session.waiting.clear();
                session.typed = true;
            }
        }
        if self.voice.session.is_none()
            && let Some(kept) = &self.voice.kept
            && !kept.windows.is_empty()
            && !kept.text.is_empty()
            && self.can_type_voice(&kept.windows, kept.in_field)
        {
            return self.finish_voice();
        }
        self.resize_for_voice()
    }

    fn voice_ended(&mut self, status: &str) -> Task<Message> {
        let waiting = self.type_waiting_voice();
        let Some(mut session) = self.voice.session.take() else {
            return waiting;
        };
        log::debug!("voice typing ended in {:?}: {status}", session.phase);
        let awake = self.end_awake(session.awake);
        let next = match (session.phase, status) {
            (Phase::Cancelled, _) => Task::none(),
            _ if !session.waiting.is_empty() => {
                // After one that is older, so that nothing is lost
                let older = self.voice.kept.take().map(|kept| kept.text);
                let texts: Vec<String> = older.into_iter().chain(session.waiting).collect();
                self.voice.kept = Some(Kept {
                    text: texts.join(" "),
                    windows: session.windows,
                    in_field: session.in_field,
                    follows: session.typed,
                    pieces: session.pieces,
                    helper: session.helper.take(),
                });
                // The application may just be opening its text field again
                after(AWAY, Msg::Away(session.id))
            }
            (_, "ok") => Task::none(),
            (_, "silent") if session.pieces == 0 => self.voice_notice(Notice::NoSpeech),
            (_, "microphone") => self.voice_notice(Notice::NoMicrophone),
            _ => self.voice_notice(Notice::Failed),
        };
        tell(&mut session.helper, &format!("got {}", session.pieces));
        // A finger that came down meanwhile
        let again = match self.held_voice_key() {
            Some(finger) => self.press_voice(finger),
            None => Task::none(),
        };
        Task::batch([waiting, awake, next, again, self.resize_for_voice()])
    }

    /// The helper that asks for text of an earlier keyboard said something
    fn left_voice_said(&mut self, line: Line) -> Task<Message> {
        let Some(kept) = &mut self.voice.kept else {
            return Task::none();
        };
        match line {
            Line::Final(text) => {
                kept.pieces += 1;
                if !kept.text.is_empty() {
                    kept.text.push(' ');
                }
                kept.text.push_str(&text.0);
            }
            Line::End(_) => {
                self.voice.kept.take_if(|kept| kept.text.is_empty());
                return self.resize_for_voice();
            }
            _ => {}
        }
        Task::none()
    }

    pub fn update_voice(&mut self, msg: Msg) -> Task<Message> {
        let current = |id: u64, voice: &Voice| {
            (voice.session.as_ref()).is_some_and(|session| session.id == id)
        };
        match msg {
            Msg::Said(id, line) if current(id, &self.voice) => {
                let Some(session) = &mut self.voice.session else {
                    return Task::none();
                };
                match line {
                    Line::Started if session.phase == Phase::Starting => {
                        session.phase = Phase::Listening;
                        return after(Duration::from_secs(1), Msg::Tick(id));
                    }
                    Line::Final(text) if session.phase != Phase::Cancelled => {
                        session.pieces += 1;
                        session.waiting.push(text.0);
                        session.live.clear();
                        return self.type_waiting_voice();
                    }
                    Line::Live(text) => session.live = text.0,
                    Line::End(status) => return self.voice_ended(&status),
                    _ => {}
                }
            }
            Msg::Said(id, line) if self.voice.asked == Some(id) => {
                return self.left_voice_said(line);
            }
            Msg::Said(..) => {}
            Msg::Ended(id) if current(id, &self.voice) => return self.voice_ended("failed"),
            Msg::Ended(_) => {
                self.voice.kept.take_if(|kept| kept.text.is_empty());
            }
            Msg::Tick(id) => {
                if current(id, &self.voice) && self.voice.look() != Look::Transcribing {
                    let waiting = self.type_waiting_voice();
                    return Task::batch([waiting, after(Duration::from_secs(1), Msg::Tick(id))]);
                }
            }
            Msg::Away(id) => {
                if let Some(session) = &self.voice.session
                    && session.id == id
                    && session.windows != self.voice.windows
                {
                    self.stop_voice();
                    // A finger that is still down must not go on in the other window
                    self.release_voice_key();
                }
                return self.type_waiting_voice();
            }
            Msg::Awake(id, cookie) => match &mut self.voice.session {
                Some(session) if session.id == id => session.awake = Some(cookie),
                _ => return self.end_awake(Some(cookie)),
            },
            Msg::NoticeOver(id) => {
                self.voice.notice.take_if(|(notice, _)| *notice == id);
            }
            Msg::Windows(windows) => {
                if windows != self.voice.windows {
                    self.voice.windows = windows;
                    return self.voice_windows_changed();
                }
            }
        }
        Task::none()
    }

    /// Commit text to the focused text field. If the application has none, the compositor types it
    /// with a temporary keymap. Returns whether that is possible.
    pub fn type_text(&mut self, text: &str) -> bool {
        let mut context = self.glide_context();
        self.voice.typed();
        self.glide.typed();
        self.writing.pressed();
        if field::commit(text) {
            text.chars().for_each(|c| context.push(c));
            self.set_glide_context(context);
            return true;
        }
        let (Some((device, ei_text)), Some(conn)) = (&self.ei_text, &self.ei_conn) else {
            return false;
        };
        for part in split_text(text, MAX_TEXT) {
            ei_text.utf8(part);
            device.frame(conn.serial(), 1);
        }
        if let Err(err) = conn.flush() {
            log::warn!("failed to send text: {err}");
            return false;
        }
        text.chars().for_each(|c| context.push(c));
        self.set_glide_context(context);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_split_between_words() {
        assert_eq!(split_text("", 8), Vec::<&str>::new());
        assert_eq!(split_text("eins zwei", 9), ["eins zwei"]);
        assert_eq!(split_text("eins zwei drei", 9), ["eins ", "zwei drei"]);
        // Never within a character
        assert_eq!(split_text("äöüß", 3), ["ä", "ö", "ü", "ß"]);
        let long = "Grüße 🎤 ".repeat(200);
        let parts = split_text(&long, MAX_TEXT);
        assert!(parts.iter().all(|part| part.len() <= MAX_TEXT));
        assert_eq!(parts.concat(), long);
    }

    #[test]
    fn text_keeps_line_breaks_but_no_control_characters() {
        assert_eq!(clean_text("Grüße 🎤\nzwei\n"), "Grüße 🎤\nzwei");
        assert_eq!(clean_text("a\x1b[2Jb\r\n"), "a[2Jb");
        assert_eq!(clean_text(" \n"), "");
    }

    #[test]
    fn lines_of_the_helper() {
        assert_eq!(Line::parse("started"), Some(Line::Started));
        let text = |text: &str| Text(text.to_string());
        assert_eq!(
            Line::parse("final 3 Grüße, \u{7}eins."),
            Some(Line::Final(text("Grüße, eins.")))
        );
        assert_eq!(Line::parse("live "), Some(Line::Live(text(""))));
        assert_eq!(Line::parse("end ok"), Some(Line::End("ok".into())));
        assert_eq!(Line::parse("final 3"), None);
        assert_eq!(Line::parse(""), None);
        // It stays out of the log
        assert!(!format!("{:?}", Line::parse("live secret")).contains("secret"));
    }

    #[test]
    fn the_row_shows_the_end_and_the_time() {
        assert_eq!(end_of("eins zwei", 9), "eins zwei");
        assert_eq!(end_of("eins zwei drei", 9), "…drei");
        assert_eq!(end_of("äöüßäöüß", 3), "…öüß");
        assert_eq!(clock(Duration::from_secs(0)), "0:00");
        assert_eq!(clock(Duration::from_secs(1805)), "30:05");
        assert_eq!(clock(Duration::from_secs(3725)), "1:02:05");
    }

    #[test]
    fn secrets_are_sensitive() {
        assert!(is_sensitive(ContentHint::None, ContentPurpose::Password));
        assert!(is_sensitive(ContentHint::None, ContentPurpose::Pin));
        assert!(is_sensitive(
            ContentHint::SensitiveData | ContentHint::Lowercase,
            ContentPurpose::Normal
        ));
        assert!(!is_sensitive(
            ContentHint::Spellcheck,
            ContentPurpose::Normal
        ));
    }
}
