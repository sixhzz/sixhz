//! Passwords and sessions, kept by Windows with its other credentials. The phone has functions of
//! the same names over the key store of Android, in `android/src/vault.rs`.

use keyring::{Entry, Error, Result};

const SERVICE: &str = if cfg!(test) { "sixhz-test" } else { "sixhz" };
/// Windows keeps at most 2560 bytes in each, and a letter takes two.
const LARGEST: usize = 1200;

fn part(name: &str, i: usize) -> Result<Entry> {
    match i {
        0 => Entry::new(SERVICE, name),
        i => Entry::new(SERVICE, &format!("{name}#{i}")),
    }
}

pub fn load(name: &str) -> Option<String> {
    let mut all = String::new();
    for i in 0.. {
        let text = part(name, i).ok()?.get_password().ok()?;
        match text.strip_suffix('\u{1}') {
            Some(more) => all.push_str(more),
            None => return Some(all + &text),
        }
    }
    None
}

pub fn save(name: &str, text: &str) -> Result<()> {
    clear(name)?;
    let letters: Vec<char> = text.chars().collect();
    let parts: Vec<String> = match letters.is_empty() {
        true => vec![String::new()],
        false => letters
            .chunks(LARGEST)
            .map(|c| c.iter().collect())
            .collect(),
    };
    // The first one comes last: without it there is nothing.
    for (i, text) in parts.iter().enumerate().rev() {
        let more = if i + 1 < parts.len() { "\u{1}" } else { "" };
        part(name, i)?.set_password(&format!("{text}{more}"))?;
    }
    Ok(())
}

pub fn clear(name: &str) -> Result<()> {
    for i in 0.. {
        match part(name, i)?.delete_credential() {
            Ok(()) => {}
            Err(Error::NoEntry) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_secrets_come_back_whole_and_leave_nothing_behind() {
        let long: String = (0..5000)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        for text in [&long, "çedilha", ""] {
            save("vault-test", text).unwrap();
            assert_eq!(load("vault-test").as_deref(), Some(text));
        }
        assert_eq!(part("vault-test", 1).unwrap().get_password().ok(), None);
        clear("vault-test").unwrap();
        assert_eq!(load("vault-test"), None);
    }
}
