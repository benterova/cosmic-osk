// SPDX-License-Identifier: GPL-3.0-only

//! Words of the user, which are left alone and offered like those of the dictionary.
//!
//! They are kept in a file that only the user can read, one word per line, and nowhere else. A
//! word is learned when the user insists on it, or types it several times.

use std::{
    collections::{BTreeMap, HashMap},
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
};

/// A word is learned when it is typed this many times
const TIMES: u8 = 3;
/// Largest number of words that are kept, and of others that are counted
const MOST: usize = 5000;
const MOST_COUNTED: usize = 500;

#[derive(Default)]
pub struct Learned {
    file: Option<PathBuf>,
    /// As they are written, by lower case
    words: BTreeMap<String, String>,
    /// How often unknown words were typed since the start
    counted: HashMap<String, u8>,
}

impl Learned {
    pub fn load() -> Self {
        let data = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| Some(env::home_dir()?.join(".local/share")));
        data.map(|data| Self::read(data.join("cosmic-osk/learned-words")))
            .unwrap_or_default()
    }

    fn read(file: PathBuf) -> Self {
        let text = fs::read_to_string(&file).unwrap_or_else(|err| {
            if err.kind() != io::ErrorKind::NotFound {
                log::warn!("cannot read the learned words: {err}");
            }
            String::new()
        });
        let words = text.lines().map(str::trim).filter(|word| !word.is_empty());
        Self {
            words: (words.take(MOST))
                .map(|word| (word.to_lowercase(), word.to_string()))
                .collect(),
            file: Some(file),
            counted: HashMap::new(),
        }
    }

    pub fn knows(&self, word: &str) -> bool {
        self.words.contains_key(&word.to_lowercase())
    }

    pub fn all(&self) -> impl Iterator<Item = &str> {
        self.words.values().map(String::as_str)
    }

    /// Words that begin like this
    pub fn beginning(&self, start: &str) -> impl Iterator<Item = &str> {
        let start = start.to_lowercase();
        (self.words.range(start.clone()..))
            .take_while(move |(word, _)| word.starts_with(&start))
            .map(|(_, word)| word.as_str())
    }

    /// An unknown word was typed and nothing came of it
    pub fn count(&mut self, word: &str) {
        if self.counted.len() >= MOST_COUNTED {
            self.counted.clear();
        }
        let times = self.counted.entry(word.to_lowercase()).or_default();
        *times += 1;
        if *times >= TIMES {
            self.learn(word);
        }
    }

    pub fn learn(&mut self, word: &str) {
        let key = word.to_lowercase();
        self.counted.remove(&key);
        if self.words.len() < MOST && !self.words.contains_key(&key) {
            self.words.insert(key, word.to_string());
            self.save();
        }
    }

    pub fn forget(&mut self, word: &str) {
        if self.words.remove(&word.to_lowercase()).is_some() {
            self.save();
        }
    }

    fn save(&self) {
        if let Err(err) = self.write() {
            log::warn!("cannot save the learned words: {err}");
        }
    }

    fn write(&self) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        if let Some(directory) = file.parent() {
            (fs::DirBuilder::new().recursive(true).mode(0o700)).create(directory)?;
        }
        // Another name first, so that the words are never half written
        let new = file.with_extension("new");
        _ = fs::remove_file(&new);
        let mut out = (OpenOptions::new().write(true).create_new(true))
            .mode(0o600)
            .open(&new)?;
        let mut text = String::new();
        for word in self.words.values() {
            text.push_str(word);
            text.push('\n');
        }
        out.write_all(text.as_bytes())?;
        fs::rename(new, file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn words_are_learned_and_kept_for_the_user_only() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("words/learned-words");
        let mut learned = Learned::read(file.clone());
        learned.learn("Zapfast");
        for _ in 0..TIMES - 1 {
            learned.count("yeehaw");
        }
        assert!(learned.knows("zapfast") && !learned.knows("yeehaw"));
        learned.count("yeehaw");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mut learned = Learned::read(file.clone());
        assert!(learned.knows("Yeehaw"));
        assert_eq!(learned.beginning("zap").collect::<Vec<_>>(), ["Zapfast"]);
        learned.forget("ZAPFAST");
        assert_eq!(fs::read_to_string(file).unwrap(), "yeehaw\n");
    }
}
