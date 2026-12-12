//! A small log file in the data folder, for crashes and for what could not be saved or read.

use chrono::Local;
use std::backtrace::Backtrace;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const NAME: &str = "sixhz.log";
/// A full file becomes the old one, and the old one before it is gone.
const FULL: u64 = 1024 * 1024;

/// Not set in tests, which then write nothing.
static FOLDER: OnceLock<PathBuf> = OnceLock::new();
static WRITING: Mutex<()> = Mutex::new(());

/// Begins logging to `folder`, crashes included.
pub fn start(folder: PathBuf) {
    let _ = FOLDER.set(folder);
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        // The place and the message are both in `info`.
        write(&format!(
            "crash in thread {}: {info}\n{}",
            thread.name().unwrap_or("without a name"),
            Backtrace::force_capture()
        ));
        usual(info);
    }));
}

pub fn path(folder: &Path) -> PathBuf {
    folder.join(NAME)
}

/// Never fails: there is nowhere left to report that.
pub fn write(text: &str) {
    if let Some(folder) = FOLDER.get() {
        let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let _ = append(folder, text, FULL);
    }
}

fn append(folder: &Path, text: &str, full: u64) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let path = path(folder);
    let line = format!(
        "{} sixhz {}: {}\n",
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        env!("CARGO_PKG_VERSION"),
        without_secrets(text)
    );
    let size = std::fs::metadata(&path).map_or(0, |m| m.len());
    if size > 0 && size + line.len() as u64 > full {
        std::fs::rename(&path, path.with_extension("old.log"))?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    file.write_all(line.as_bytes())
}

/// The message of an error may quote an address with a password in it, or an e-mail.
fn without_secrets(text: &str) -> String {
    text.split_inclusive(char::is_whitespace)
        .map(|word| {
            let bare = word.trim_end();
            let space = &word[bare.len()..];
            let email = bare.split_once('@').is_some_and(|(name, rest)| {
                let host = rest.split(['\\', '/']).next().unwrap_or_default();
                !name.is_empty() && host.contains('.')
            });
            if bare.contains("://") {
                let address = bare.split(['?', '#']).next().unwrap_or_default();
                // A name and password can also come before the host.
                let secret = address.contains('@');
                format!("{}{space}", if secret { "<address>" } else { address })
            } else if email {
                format!("<e-mail>{space}")
            } else {
                word.to_string()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::temp;

    #[test]
    fn a_full_log_is_set_aside_once() {
        let dir = temp("log");
        let _ = std::fs::remove_dir_all(&dir);
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        append(&dir, "first", 120).unwrap();
        append(&dir, "second", 120).unwrap();
        assert!(read(NAME).contains("first") && read(NAME).contains("second"));
        assert!(read(NAME).contains(env!("CARGO_PKG_VERSION")));
        append(&dir, &"x".repeat(100), 120).unwrap();
        assert!(read("sixhz.old.log").contains("second"));
        append(&dir, "last", 120).unwrap();
        assert!(read("sixhz.old.log").contains("xxx"));
        assert!(read(NAME).contains("last") && !read(NAME).contains("xxx"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }

    #[test]
    fn secrets_stay_out_of_the_log() {
        assert_eq!(
            without_secrets("GET https://a.com/login?email=ana@b.com&password=1\nby ana@b.com end"),
            "GET https://a.com/login\nby <e-mail> end"
        );
        assert_eq!(
            without_secrets("https://ana:1@a.com/x"),
            "<address>",
            "a password before the host"
        );
        let path = r"C:\Músicas\@ana\a.flac";
        assert_eq!(without_secrets(path), r"C:\Músicas\@ana\a.flac");
    }
}
