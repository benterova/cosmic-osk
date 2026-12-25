// SPDX-License-Identifier: GPL-3.0-only

//! Voice typing for the tablet layout: records while a key is held and types the text.
//!
//! Recording and recognition are done by the `tablet-dictate` command. A small shell script runs
//! it, takes one word on its standard input ("stop") and cancels the recording when the input is
//! closed instead. The commands therefore never overlap, whatever the finger does while the
//! recording is still starting, and a recording ends even when this process is killed.

use cosmic::{
    app::Task,
    iced::{
        futures::{StreamExt, channel::mpsc},
        touch::Finger,
    },
};
use std::{
    env, fmt,
    io::{BufRead, BufReader, Read, Write},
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
/// Exit status of `HELPER` when no recording was started
const NOT_STARTED: i32 = 3;
const HELPER: &str = r#"
timeout 10 "$0" start </dev/null >/dev/null || {
    timeout 10 "$0" cancel </dev/null >/dev/null
    exit 3
}
# The keyboard may be gone by now, which must not keep the recording from being cancelled
trap '' PIPE; echo started; trap - PIPE
read -r word
if [ "$word" = stop ]; then
    timeout 120 "$0" stop </dev/null
    status=$?
    [ $status -ge 124 ] && timeout 10 "$0" cancel </dev/null >/dev/null
    exit $status
fi
timeout 10 "$0" cancel </dev/null >/dev/null
"#;

/// A shorter press records nothing
const MIN_PRESS: Duration = Duration::from_millis(300);
/// `tablet-dictate` drops recordings of two minutes, so transcribe before that
const MAX_RECORDING: Duration = Duration::from_secs(110);
const NOTICE: Duration = Duration::from_millis(2500);
/// Longest text of one `ei_text.utf8` request, in bytes
pub const MAX_TEXT: usize = 254;

/// Why the last press typed nothing
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Notice {
    TooShort,
    Cancelled,
    FocusMoved,
    NoMicrophone,
    NoSpeech,
    Failed,
}

/// Dictated text, which stays out of the log
#[derive(Clone)]
pub struct Text(String);

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Text({} bytes)", self.0.len())
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    /// The recording is running
    Started(u64),
    /// The helper ended with this status, or was killed, and this text
    Ended(u64, Option<i32>, Text),
    Full(u64),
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
    finger: Option<Finger>,
    phase: Phase,
    /// Closing it cancels the recording
    helper: Option<ChildStdin>,
}

/// What the key shows
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Look {
    Idle,
    Starting,
    Listening,
    Transcribing,
    Failed,
}

#[derive(Default)]
pub struct Voice {
    program: Option<PathBuf>,
    session: Option<Session>,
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
            (Some(session), _) if session.phase == Phase::Listening => Look::Listening,
            (Some(session), _) if session.phase == Phase::Transcribing => Look::Transcribing,
            (_, Some((_, Notice::TooShort | Notice::Cancelled))) | (_, None) => Look::Idle,
            (_, Some(_)) => Look::Failed,
        }
    }

    /// Shown on the space bar, because the finger covers the key
    pub fn label(&self) -> Option<String> {
        match self.look() {
            Look::Listening => Some(fl!("voice-listening")),
            Look::Transcribing => Some(fl!("voice-transcribing")),
            Look::Starting => None,
            Look::Idle | Look::Failed => self.notice.map(|(_, notice)| match notice {
                Notice::TooShort => fl!("voice-hold"),
                Notice::Cancelled => fl!("voice-cancelled"),
                Notice::FocusMoved => fl!("voice-focus-moved"),
                Notice::NoMicrophone => fl!("voice-no-microphone"),
                Notice::NoSpeech => fl!("voice-no-speech"),
                Notice::Failed => fl!("voice-failed"),
            }),
        }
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
    id: u64,
) -> std::io::Result<(ChildStdin, mpsc::UnboundedReceiver<Msg>)> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(HELPER)
        .arg(program)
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
        let mut stdout = BufReader::new(stdout);
        let mut line = String::new();
        let mut text = Vec::new();
        if stdout.read_line(&mut line).is_ok() && line == "started\n" {
            _ = sender.unbounded_send(Msg::Started(id));
            if let Err(err) = stdout.read_to_end(&mut text) {
                log::warn!("failed to read the dictated text: {err}");
            }
        }
        let status = child.wait().ok().and_then(|status| status.code());
        let text = Text(String::from_utf8_lossy(&text).into_owned());
        _ = sender.unbounded_send(Msg::Ended(id, status, text));
    });
    Ok((stdin, receiver))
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
            Task::none()
        } else {
            self.cancel_voice(None)
        }
    }

    /// The keyboard is hidden
    pub fn reset_voice(&mut self) -> Task<Message> {
        self.voice.notice = None;
        self.voice.joined = false;
        // The key may still be offered, but nothing may record or type for a hidden keyboard
        let cancelled = self.cancel_voice(None);
        Task::batch([cancelled, self.refresh_voice()])
    }

    /// A text field was enabled or disabled
    pub fn voice_field_changed(&mut self, sensitive: bool) -> Task<Message> {
        self.voice.sensitive = sensitive;
        self.voice_focus_moved()
    }

    fn voice_focus_moved(&mut self) -> Task<Message> {
        self.voice.joined = false;
        let task = self.cancel_voice(Some(Notice::FocusMoved));
        Task::batch([task, self.refresh_voice()])
    }

    fn voice_notice(&mut self, notice: Notice) -> Task<Message> {
        let id = self.voice.next_id();
        self.voice.notice = Some((id, notice));
        after(NOTICE, Msg::NoticeOver(id))
    }

    /// End a recording or ignore the text of the last one
    fn cancel_voice(&mut self, notice: Option<Notice>) -> Task<Message> {
        match &mut self.voice.session {
            Some(session) if session.phase != Phase::Cancelled => {
                session.phase = Phase::Cancelled;
                session.helper = None;
            }
            _ => return Task::none(),
        }
        // Only a new press may start the next one
        self.release_voice_key();
        match notice {
            Some(notice) => self.voice_notice(notice),
            None => Task::none(),
        }
    }

    pub fn press_voice(&mut self, finger: Option<Finger>) -> Task<Message> {
        // If the last one was cancelled and has not ended yet, this one starts after it
        if self.voice.session.is_some() {
            return Task::none();
        }
        let Some(program) = self.voice.program.clone() else {
            return Task::none();
        };
        self.voice.notice = None;
        let id = self.voice.next_id();
        match run_helper(&program, id) {
            Ok((helper, messages)) => {
                self.voice.session = Some(Session {
                    id,
                    finger,
                    phase: Phase::Starting,
                    helper: Some(helper),
                });
                Task::batch([
                    Task::stream(messages.map(|msg| cosmic::action::app(Message::Voice(msg)))),
                    after(MAX_RECORDING, Msg::Full(id)),
                ])
            }
            Err(err) => {
                log::warn!("failed to run {program:?}: {err}");
                self.voice_notice(Notice::Failed)
            }
        }
    }

    /// The finger was lifted from the key
    pub fn release_voice(&mut self, finger: Option<Finger>, since: Instant) -> Task<Message> {
        let short = since.elapsed() < MIN_PRESS;
        match &self.voice.session {
            Some(session)
                if session.finger == finger
                    && matches!(session.phase, Phase::Starting | Phase::Listening) =>
            {
                if short {
                    self.cancel_voice(Some(Notice::TooShort))
                } else {
                    self.stop_voice();
                    Task::none()
                }
            }
            // Released before it could start
            Some(session) if session.phase == Phase::Cancelled && short => {
                self.voice_notice(Notice::TooShort)
            }
            _ => Task::none(),
        }
    }

    /// The finger slid off the key or its touch was cancelled
    pub fn abort_voice(&mut self, finger: Option<Finger>) -> Task<Message> {
        match &self.voice.session {
            Some(session)
                if session.finger == finger
                    && matches!(session.phase, Phase::Starting | Phase::Listening) =>
            {
                self.cancel_voice(Some(Notice::Cancelled))
            }
            _ => Task::none(),
        }
    }

    fn stop_voice(&mut self) {
        if let Some(session) = &mut self.voice.session
            && let Some(mut helper) = session.helper.take()
        {
            // If the helper is gone, its end is about to be reported
            _ = helper.write_all(b"stop\n");
            session.phase = Phase::Transcribing;
        }
    }

    fn voice_ended(&mut self, session: Session, status: Option<i32>, text: Text) -> Task<Message> {
        log::debug!("voice typing ended in {:?}: {status:?}", session.phase);
        match (session.phase, status) {
            (Phase::Cancelled, _) => match self.held_voice_key() {
                Some(finger) => self.press_voice(finger),
                None => Task::none(),
            },
            (_, Some(NOT_STARTED)) => self.voice_notice(Notice::NoMicrophone),
            (Phase::Transcribing, Some(0 | 1)) => {
                let mut text = clean_text(&text.0);
                if text.trim().is_empty() {
                    return self.voice_notice(Notice::NoSpeech);
                }
                if self.voice.joined || self.wants_space_after_glide() {
                    text.insert(0, ' ');
                }
                if !self.type_text(&text) {
                    return self.voice_notice(Notice::Failed);
                }
                self.voice.joined = true;
                Task::none()
            }
            _ => self.voice_notice(Notice::Failed),
        }
    }

    pub fn update_voice(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::Started(id) => {
                if let Some(session) = &mut self.voice.session
                    && session.id == id
                    && session.phase == Phase::Starting
                {
                    session.phase = Phase::Listening;
                }
            }
            Msg::Ended(id, status, text) => {
                if let Some(session) = self.voice.session.take_if(|session| session.id == id) {
                    return self.voice_ended(session, status, text);
                }
            }
            Msg::Full(id) => {
                if self
                    .voice
                    .session
                    .as_ref()
                    .is_some_and(|session| session.id == id)
                {
                    self.stop_voice();
                }
            }
            Msg::NoticeOver(id) => {
                self.voice.notice.take_if(|(notice, _)| *notice == id);
            }
            Msg::Windows(windows) => {
                if windows != self.voice.windows {
                    self.voice.windows = windows;
                    return self.voice_focus_moved();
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
