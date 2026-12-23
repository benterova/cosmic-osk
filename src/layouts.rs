// SPDX-License-Identifier: GPL-3.0-only

//! Layouts of the tablet keyboard that depend on what is typed into. They are files, described in
//! `res/layouts/README.md`. The ones that come with the keyboard are built in as well, so that it
//! works without them.

use cosmic::iced::{
    futures::{self, SinkExt, StreamExt, channel::mpsc::Sender},
    stream,
};
use notify::{RecursiveMode, Watcher};
use rust_embed::RustEmbed;
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose;

use crate::tablet::{Cap, Key, Page};

/// The layout that is there without any file
pub const NORMAL: &str = "normal";
/// Rows for the keyboard's own switch for terminal keys
pub const TERMINAL_ROW: &str = "terminal-row";
const DIR: &str = "cosmic-osk";

#[derive(RustEmbed)]
#[folder = "res/layouts/"]
struct Shipped;

/// Keys that have a name instead of a character: the name in files, the one in xkb keymaps and
/// whether the key repeats while it is held
const NAMED: &[(&str, &str, bool)] = &[
    ("Esc", "ESC", false),
    ("Tab", "TAB", false),
    ("Enter", "RTRN", false),
    ("Space", "SPCE", false),
    ("Backspace", "BKSP", true),
    ("Delete", "DELE", true),
    ("Insert", "INS", false),
    ("Home", "HOME", false),
    ("End", "END", false),
    ("PageUp", "PGUP", true),
    ("PageDown", "PGDN", true),
    ("Left", "LEFT", true),
    ("Right", "RGHT", true),
    ("Up", "UP", true),
    ("Down", "DOWN", true),
    ("Menu", "COMP", false),
    ("Print", "PRSC", false),
    ("Pause", "PAUS", false),
    ("F1", "FK01", false),
    ("F2", "FK02", false),
    ("F3", "FK03", false),
    ("F4", "FK04", false),
    ("F5", "FK05", false),
    ("F6", "FK06", false),
    ("F7", "FK07", false),
    ("F8", "FK08", false),
    ("F9", "FK09", false),
    ("F10", "FK10", false),
    ("F11", "FK11", false),
    ("F12", "FK12", false),
];

/// Name in files of a key with an xkb name
pub fn key_name(xkb: &str) -> &'static str {
    NAMED
        .iter()
        .find_map(|(name, key, _)| (*key == xkb).then_some(*name))
        .unwrap_or_default()
}

fn named(name: &str) -> Option<(&'static str, bool)> {
    NAMED.iter().find_map(|(known, key, repeats)| {
        known.eq_ignore_ascii_case(name).then_some((*key, *repeats))
    })
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum Modifier {
    Shift,
    Ctrl,
    Alt,
    Super,
}

impl Modifier {
    pub const ALL: [Self; 4] = [Self::Shift, Self::Ctrl, Self::Alt, Self::Super];

    pub fn xkb_name(self) -> &'static str {
        match self {
            Self::Shift => "LFSH",
            Self::Ctrl => "LCTL",
            Self::Alt => "LALT",
            Self::Super => "LWIN",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Shift => "Shift",
            Self::Ctrl => "Ctrl",
            Self::Alt => "Alt",
            Self::Super => "Super",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChordKey {
    Char(char),
    /// Name in xkb keymaps
    Named(&'static str),
}

/// A key pressed together with modifiers
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Chord {
    pub mods: Vec<Modifier>,
    pub key: ChordKey,
}

impl Chord {
    fn parse(text: &str) -> Result<Self, String> {
        // The key itself may be a plus
        let (mods, key) = match text.strip_suffix('+') {
            Some("") => ("", "+"),
            Some(mods) => (mods.strip_suffix('+').ok_or("a chord ends in a plus")?, "+"),
            None => text.rsplit_once('+').unwrap_or(("", text)),
        };
        let mods = mods
            .split('+')
            .filter(|name| !name.is_empty())
            .map(|name| {
                Modifier::ALL
                    .into_iter()
                    .find(|modifier| modifier.label().eq_ignore_ascii_case(name))
                    .ok_or(format!("unknown modifier {name:?} in {text:?}"))
            })
            .collect::<Result<_, _>>()?;
        let mut chars = key.chars();
        let key = match (chars.next(), chars.next()) {
            // Shift is written out, so Ctrl+C is not Ctrl+Shift+C
            (Some(c), None) => ChordKey::Char(c.to_lowercase().next().unwrap_or(c)),
            _ => ChordKey::Named(
                named(key)
                    .ok_or(format!("unknown key {key:?} in {text:?}"))?
                    .0,
            ),
        };
        Ok(Self { mods, key })
    }

    fn label(&self) -> String {
        let key = match self.key {
            ChordKey::Char(c) => c.to_uppercase().to_string(),
            ChordKey::Named(name) => key_name(name).to_string(),
        };
        match (self.mods.as_slice(), self.key) {
            // As terminals write it
            ([Modifier::Ctrl], ChordKey::Char(_)) => format!("^{key}"),
            _ => self
                .mods
                .iter()
                .map(|modifier| modifier.label().to_string())
                .chain([key])
                .collect::<Vec<_>>()
                .join("+"),
        }
    }
}

/// Commands of the keyboard itself
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
enum Command {
    Hide,
    Talk,
    Letters,
    Symbols,
    MoreSymbols,
    Language,
    Layouts,
    KeysOnly,
    Taller,
    Shorter,
}

/// A key as it is written in a file
#[derive(Clone, Debug, Deserialize, PartialEq)]
enum KeySpec {
    Char(char),
    Key(String),
    Chord(String),
    Modifier(Modifier),
    Text(String),
    Layout(String),
    Command(Command),
    /// The key that is replaced
    Same,
    With {
        key: Box<KeySpec>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        width: Option<f32>,
        #[serde(default)]
        hold: Option<Vec<KeySpec>>,
    },
}

impl KeySpec {
    fn key(&self) -> Result<Key, String> {
        let cap = match self {
            Self::Char(c) => {
                let mut upper = c.to_uppercase();
                let shifted = match (upper.next(), upper.next()) {
                    (Some(upper), None) => upper,
                    _ => *c,
                };
                Cap::Char { base: *c, shifted }
            }
            Self::Key(name) => match named(name).ok_or(format!("unknown key {name:?}"))? {
                (key, true) => Cap::Hold(key),
                (key, false) => Cap::Tap(key),
            },
            Self::Chord(text) => {
                let chords = text
                    .split_whitespace()
                    .map(Chord::parse)
                    .collect::<Result<Vec<_>, _>>()?;
                if chords.is_empty() {
                    return Err("an empty chord".into());
                }
                let label = chords
                    .iter()
                    .map(Chord::label)
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut key = Key::new(Cap::Chord(chords), 1.0);
                key.label = Some(label);
                return Ok(key);
            }
            Self::Modifier(Modifier::Shift) => Cap::Shift,
            Self::Modifier(modifier) => Cap::Mod(*modifier),
            Self::Text(text) => Cap::Text(text.clone()),
            Self::Layout(id) => Cap::Layout(id.clone()),
            Self::Command(command) => match command {
                Command::Hide => Cap::Hide,
                Command::Talk => Cap::Voice,
                Command::Letters => Cap::Page(Page::Letters),
                Command::Symbols => Cap::Page(Page::Symbols),
                Command::MoreSymbols => Cap::Page(Page::MoreSymbols),
                Command::Language => Cap::NextLayout,
                Command::Layouts => Cap::Layouts,
                Command::KeysOnly => Cap::KeysOnly,
                Command::Taller => Cap::Resize(10),
                Command::Shorter => Cap::Resize(-10),
            },
            Self::Same => return Err("Same can only stand for a replaced key".into()),
            Self::With {
                key,
                label,
                width,
                hold,
            } => {
                let mut key = key.key()?;
                if let Some(label) = label {
                    key.label = Some(label.clone());
                }
                if let Some(width) = width {
                    if !(0.25..=20.0).contains(width) {
                        return Err(format!("the width {width} is not between 0.25 and 20"));
                    }
                    key.width = *width;
                }
                if let Some(hold) = hold {
                    key.hold = Some(keys(hold)?);
                }
                return Ok(key);
            }
        };
        Ok(Key::new(cap, 1.0))
    }
}

fn keys(specs: &[KeySpec]) -> Result<Vec<Key>, String> {
    specs.iter().map(KeySpec::key).collect()
}

fn rows(specs: &[Vec<KeySpec>]) -> Result<Vec<Vec<Key>>, String> {
    if specs.iter().any(Vec::is_empty) {
        return Err("a row without keys".into());
    }
    specs.iter().map(|row| keys(row)).collect()
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
enum StripSpec {
    Row(Vec<KeySpec>),
    /// Rows that take turns in one place
    Pages(Vec<Vec<KeySpec>>),
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct LayoutFile {
    name: Option<String>,
    listed: Option<bool>,
    extends: Option<String>,
    above: Vec<StripSpec>,
    rows: Option<Vec<Vec<KeySpec>>>,
    append: BTreeMap<usize, Vec<KeySpec>>,
    replace: BTreeMap<String, Vec<KeySpec>>,
    max_height: Option<f32>,
    max_width: Option<f32>,
}

/// By name of the replaced key, in lower case. `None` stands for that key itself.
type Replace = HashMap<String, Vec<Option<Key>>>;

/// A layout with everything that it takes from others
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub id: String,
    pub name: Option<String>,
    /// Offered when choosing a layout by hand
    pub listed: bool,
    /// Rows above the letters, each with its pages
    pub strips: Vec<Vec<Vec<Key>>>,
    /// Instead of the letters and the row below them
    pub rows: Option<Vec<Vec<Key>>>,
    /// Keys at the end of rows of letters, by index
    pub append: Vec<(usize, Vec<Key>)>,
    replace: Vec<Replace>,
    /// Largest share of the display's height
    pub max_height: Option<f32>,
    pub max_width: Option<f32>,
}

fn replace_keys(row: &mut Vec<Key>, replace: &Replace) {
    if replace.is_empty() {
        return;
    }
    *row = std::mem::take(row)
        .into_iter()
        .flat_map(|key| match replace.get(&key.name()) {
            Some(new) => new
                .iter()
                .map(|new| new.clone().unwrap_or_else(|| key.clone()))
                .collect(),
            None => vec![key],
        })
        .collect();
}

impl Layout {
    fn normal() -> Self {
        Self {
            id: NORMAL.into(),
            listed: true,
            ..Self::default()
        }
    }

    /// Exchange the keys of a normal row that the layout replaces
    pub fn replace(&self, row: &mut Vec<Key>) {
        for replace in &self.replace {
            replace_keys(row, replace);
        }
    }

    fn extend(mut self, id: &str, file: &LayoutFile) -> Result<Self, String> {
        // Only a new version of the same layout keeps its name and its place in the list
        let same = self.id == id;
        self.id = id.into();
        self.name = file.name.clone().or(self.name.filter(|_| same));
        self.listed = file.listed.unwrap_or(same && self.listed);
        if file.max_height.is_some() {
            self.max_height = file.max_height.map(|share| share.clamp(0.1, 0.9));
        }
        if file.max_width.is_some() {
            self.max_width = file.max_width.map(|width| width.max(200.0));
        }

        let mut replace = Replace::new();
        for (name, specs) in &file.replace {
            let new = specs
                .iter()
                .map(|spec| match spec {
                    KeySpec::Same => Ok(None),
                    spec => spec.key().map(Some),
                })
                .collect::<Result<_, _>>()?;
            replace.insert(name.to_lowercase(), new);
        }
        for row in self
            .strips
            .iter_mut()
            .flatten()
            .chain(self.rows.iter_mut().flatten())
        {
            replace_keys(row, &replace);
        }
        if !replace.is_empty() {
            self.replace.push(replace);
        }

        if let Some(specs) = &file.rows {
            if specs.is_empty() {
                return Err("rows without a row".into());
            }
            self.rows = Some(rows(specs)?);
        }
        let mut strips = file
            .above
            .iter()
            .map(|strip| match strip {
                StripSpec::Row(row) => rows(std::slice::from_ref(row)),
                StripSpec::Pages(pages) if pages.is_empty() => Err("pages without a page".into()),
                StripSpec::Pages(pages) => rows(pages),
            })
            .collect::<Result<Vec<_>, _>>()?;
        strips.append(&mut self.strips);
        self.strips = strips;
        for (row, specs) in &file.append {
            let index = row.checked_sub(1).ok_or("the first row has the number 1")?;
            self.append.push((index, keys(specs)?));
        }
        Ok(self)
    }
}

/// Kind of a text field, as in the text-input protocol
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
pub enum Purpose {
    #[default]
    Normal,
    Alpha,
    Digits,
    Number,
    Phone,
    Url,
    Email,
    Name,
    Password,
    Pin,
    Date,
    Time,
    Datetime,
    Terminal,
}

impl From<ContentPurpose> for Purpose {
    fn from(purpose: ContentPurpose) -> Self {
        match purpose {
            ContentPurpose::Alpha => Self::Alpha,
            ContentPurpose::Digits => Self::Digits,
            ContentPurpose::Number => Self::Number,
            ContentPurpose::Phone => Self::Phone,
            ContentPurpose::Url => Self::Url,
            ContentPurpose::Email => Self::Email,
            ContentPurpose::Name => Self::Name,
            ContentPurpose::Password => Self::Password,
            ContentPurpose::Pin => Self::Pin,
            ContentPurpose::Date => Self::Date,
            ContentPurpose::Time => Self::Time,
            ContentPurpose::Datetime => Self::Datetime,
            ContentPurpose::Terminal => Self::Terminal,
            _ => Self::Normal,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Rule {
    #[serde(default)]
    app: Vec<String>,
    #[serde(default)]
    purpose: Vec<Purpose>,
    layout: String,
}

impl Rule {
    fn matches(&self, app: Option<&str>, purpose: Purpose) -> bool {
        (self.app.is_empty()
            || app.is_some_and(|app| {
                let app = app.to_lowercase();
                self.app
                    .iter()
                    .any(|pattern| matches_pattern(&pattern.to_lowercase(), &app))
            }))
            && (self.purpose.is_empty() || self.purpose.contains(&purpose))
    }
}

/// Whether a text matches a pattern in which `*` stands for any characters
fn matches_pattern(pattern: &str, text: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == text,
        Some((start, rest)) => text.strip_prefix(start).is_some_and(|text| {
            text.char_indices()
                .map(|(index, _)| index)
                .chain([text.len()])
                .any(|index| matches_pattern(rest, &text[index..]))
        }),
    }
}

/// Where files are, from the most important place to the least. The built-in ones come last.
fn dirs() -> Vec<PathBuf> {
    let data = env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    config_dir()
        .into_iter()
        .chain(env::split_paths(&data).map(|dir| dir.join(DIR)))
        .collect()
}

fn config_dir() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".config")))
        .map(|dir| dir.join(DIR))
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    ron::Options::default()
        .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
        .from_str(text)
        .map_err(|err| err.to_string())
}

/// All layouts and the rules that choose one
#[derive(Clone, Debug, PartialEq)]
pub struct Layouts {
    layouts: BTreeMap<String, Arc<Layout>>,
    rules: Vec<Rule>,
}

impl Default for Layouts {
    fn default() -> Self {
        Self::from_dirs(&[])
    }
}

impl Layouts {
    pub fn load() -> Self {
        Self::from_dirs(&dirs())
    }

    fn from_dirs(dirs: &[PathBuf]) -> Self {
        let mut rules = Vec::new();
        let mut files: BTreeMap<String, Vec<LayoutFile>> = BTreeMap::new();
        let mut add = |place: &str, name: &str, text: &str| {
            let result = match name.strip_suffix(".ron") {
                Some("rules") => parse::<Vec<Rule>>(text).map(|mut new| rules.append(&mut new)),
                Some(id) => parse(text).map(|file| {
                    files.entry(id.to_string()).or_default().push(file);
                }),
                None => Ok(()),
            };
            if let Err(err) = result {
                log::warn!("ignoring the keyboard layout file {place}/{name}: {err}");
            }
        };
        for dir in dirs {
            for (name, text) in read_dir(dir) {
                add(&dir.to_string_lossy(), &name, &text);
            }
        }
        for name in Shipped::iter() {
            if let Some(file) = Shipped::get(&name) {
                add("(built in)", &name, &String::from_utf8_lossy(&file.data));
            }
        }

        let mut layouts = BTreeMap::from([(NORMAL.to_string(), Arc::new(Layout::normal()))]);
        for (id, versions) in &files {
            // A file with a mistake leaves the next one with the same name in place
            for index in 0..versions.len() {
                match resolve(&files, id, index, 0) {
                    Ok(layout) => {
                        layouts.insert(id.clone(), Arc::new(layout));
                        break;
                    }
                    Err(err) => log::warn!("ignoring a keyboard layout {id:?}: {err}"),
                }
            }
        }
        rules.retain(|rule| {
            let known = layouts.contains_key(&rule.layout);
            if !known {
                log::warn!("a rule asks for the unknown layout {:?}", rule.layout);
            }
            known
        });
        Self { layouts, rules }
    }

    pub fn get(&self, id: &str) -> Option<Arc<Layout>> {
        self.layouts.get(id).cloned()
    }

    pub fn choose(&self, app: Option<&str>, purpose: Purpose) -> &str {
        self.rules
            .iter()
            .find(|rule| rule.matches(app, purpose))
            .map_or(NORMAL, |rule| rule.layout.as_str())
    }

    /// Layouts to choose from by hand, the normal one first
    pub fn listed(&self) -> impl Iterator<Item = &Arc<Layout>> {
        self.layouts
            .get(NORMAL)
            .into_iter()
            .chain(self.layouts.values().filter(|layout| layout.id != NORMAL))
            .filter(|layout| layout.listed)
    }
}

fn resolve(
    files: &BTreeMap<String, Vec<LayoutFile>>,
    id: &str,
    index: usize,
    depth: usize,
) -> Result<Layout, String> {
    if depth > 8 {
        return Err("the layouts extend each other in a circle".into());
    }
    let Some(file) = files.get(id).and_then(|versions| versions.get(index)) else {
        return if id == NORMAL {
            Ok(Layout::normal())
        } else {
            Err(format!("there is no layout {id:?} to extend"))
        };
    };
    // A layout that extends its own name changes the one that it hides
    let base = match file.extends.as_deref().unwrap_or(NORMAL) {
        base if base == id => resolve(files, id, index + 1, depth + 1)?,
        base => resolve(files, base, 0, depth + 1)?,
    };
    base.extend(id, file)
}

/// Names and contents of the layout files in a directory
fn read_dir(dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !name.ends_with(".ron") || name.starts_with('.') {
                return None;
            }
            match fs::read_to_string(entry.path()) {
                Ok(text) => Some((name, text)),
                Err(err) => {
                    log::warn!("cannot read {:?}: {err}", entry.path());
                    None
                }
            }
        })
        .collect();
    files.sort();
    files
}

/// Loads the layouts again whenever their files change
pub fn changes() -> impl futures::Stream<Item = Layouts> {
    stream::channel(1, |mut output: Sender<Layouts>| async move {
        let (mut sender, mut events) = futures::channel::mpsc::channel(1);
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if event.is_ok_and(|event| !event.kind.is_access()) {
                // When it is full, the files are going to be read anyway
                _ = sender.try_send(());
            }
        });
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(err) => {
                log::warn!("cannot watch the keyboard layouts: {err}");
                return;
            }
        };
        // A directory has to exist to be watched
        if let Some(dir) = config_dir()
            && let Err(err) = fs::create_dir_all(&dir)
        {
            log::warn!("cannot create {dir:?}: {err}");
        }
        for dir in dirs().iter().filter(|dir| dir.is_dir()) {
            if let Err(err) = watcher.watch(dir, RecursiveMode::NonRecursive) {
                log::warn!("cannot watch {dir:?}: {err}");
            }
        }
        while events.next().await.is_some() {
            // Editors write a file in several steps
            tokio::time::sleep(Duration::from_millis(200)).await;
            while events.try_recv().is_ok() {}
            if output.send(Layouts::load()).await.is_err() {
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, text: &str) {
        fs::write(dir.join(name), text).unwrap();
    }

    fn names(row: &[Key]) -> Vec<String> {
        row.iter().map(Key::name).collect()
    }

    #[test]
    fn shipped_files_are_valid() {
        let mut count = 0;
        for name in Shipped::iter() {
            let text = String::from_utf8(Shipped::get(&name).unwrap().data.to_vec()).unwrap();
            if !name.ends_with(".ron") {
                continue;
            }
            if name == "rules.ron" {
                parse::<Vec<Rule>>(&text).unwrap();
            } else {
                parse::<LayoutFile>(&text).unwrap_or_else(|err| panic!("{name}: {err}"));
                count += 1;
            }
        }
        // None is dropped, and normal is not a file
        assert_eq!(Layouts::default().layouts.len(), count + 1);
    }

    #[test]
    fn rules_choose_by_purpose_and_app() {
        let layouts = Layouts::default();
        assert_eq!(layouts.choose(None, Purpose::Normal), NORMAL);
        assert_eq!(layouts.choose(None, Purpose::Terminal), "terminal");
        assert_eq!(
            layouts.choose(Some("com.system76.CosmicTerm"), Purpose::Normal),
            "terminal"
        );
        assert_eq!(
            layouts.choose(Some("org.mozilla.firefox"), Purpose::Url),
            "url"
        );
        assert_eq!(layouts.choose(Some("foot"), Purpose::Pin), "pin");
    }

    #[test]
    fn patterns() {
        assert!(matches_pattern("foot", "foot"));
        assert!(!matches_pattern("foot", "footclient"));
        assert!(matches_pattern("foot*", "footclient"));
        assert!(matches_pattern("*.term*", "org.ü.terminal"));
        assert!(!matches_pattern("*.term", "org.terminal"));
    }

    #[test]
    fn chords() {
        let chord = Chord::parse("ctrl+shift+C").unwrap();
        assert_eq!(chord.mods, [Modifier::Ctrl, Modifier::Shift]);
        assert_eq!(chord.key, ChordKey::Char('c'));
        assert_eq!(Chord::parse("Ctrl++").unwrap().key, ChordKey::Char('+'));
        assert_eq!(Chord::parse("+").unwrap().key, ChordKey::Char('+'));
        assert_eq!(Chord::parse("%").unwrap().label(), "%");
        assert_eq!(Chord::parse("Ctrl+B").unwrap().label(), "^B");
        assert_eq!(
            Chord::parse("Shift+Tab").unwrap().key,
            ChordKey::Named("TAB")
        );
        assert!(Chord::parse("Hyper+A").is_err());
        assert!(Chord::parse("Ctrl+Foo").is_err());
        assert!(Chord::parse("Ctrl+").is_err());
    }

    #[test]
    fn own_files_change_the_shipped_ones() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = [dir.path().to_path_buf()];
        write(
            dir.path(),
            "terminal.ron",
            r#"(extends: "terminal", above: [Row([Char('$')])], replace: {"~": [Same, Text("cd ")], "|": []})"#,
        );
        write(
            dir.path(),
            "rules.ron",
            r#"[(app: ["org.example.*"], layout: "terminal")]"#,
        );
        let shipped = Layouts::default().get("terminal").unwrap();
        let layouts = Layouts::from_dirs(&dirs);
        let own = layouts.get("terminal").unwrap();
        assert_eq!(own.strips.len(), shipped.strips.len() + 1);
        assert_eq!(names(&own.strips[0][0]), ["$"]);
        let row = names(&own.strips[1][0]);
        let tilde = row.iter().position(|name| name == "~").unwrap();
        assert_eq!(row[tilde + 1], "cd ");
        assert!(!row.contains(&"|".to_string()));
        assert_eq!(own.max_height, shipped.max_height);
        assert!(own.listed);
        assert_eq!(
            layouts.choose(Some("org.example.App"), Purpose::Normal),
            "terminal"
        );
    }

    #[test]
    fn mistakes_leave_the_shipped_layout() {
        let shipped = Layouts::default();
        for text in [
            "(above: [Row([Key(\"Nope\")])])",
            "(typo: 1)",
            "(extends: \"missing\")",
            "(extends: \"url\", replace: {\"a\": [Chord(\"\")]})",
            "((",
        ] {
            let dir = tempfile::tempdir().unwrap();
            write(dir.path(), "terminal.ron", text);
            let layouts = Layouts::from_dirs(&[dir.path().to_path_buf()]);
            assert_eq!(layouts, shipped, "{text}");
        }
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.ron", "(extends: \"b\")");
        write(dir.path(), "b.ron", "(extends: \"a\")");
        assert_eq!(Layouts::from_dirs(&[dir.path().to_path_buf()]), shipped);
    }

    #[test]
    fn the_example_in_the_readme_works() {
        let readme = include_str!("../res/layouts/README.md");
        let example = readme.split_once("## Example").unwrap().1;
        let blocks: Vec<String> = example
            .split("\n\n")
            .filter(|block| block.starts_with("    "))
            .map(str::to_string)
            .collect();
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "terminal.ron", &blocks[0]);
        write(dir.path(), "rules.ron", &blocks[1]);
        let layouts = Layouts::from_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(layouts.get("terminal").unwrap().strips.len(), 2);
        assert_eq!(
            layouts.choose(Some("org.example.App"), Purpose::Normal),
            "terminal"
        );
    }
}
