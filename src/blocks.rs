//! A file that is somewhere else, read a block at a time, so that the decoder uses it as if it were
//! on a disk. The next block is asked for before it is needed.

use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use symphonia::core::io::MediaSource;

/// Gives the bytes from a place on, about as many as asked for, and the place they really are from:
/// some servers only give the whole file.
pub type Fetch = dyn Fn(u64, usize) -> io::Result<(u64, Vec<u8>)> + Send + Sync;

/// For playing, and for only reading what a file says about itself.
pub const PLAY: usize = 512 << 10;
pub const TAGS: usize = 96 << 10;
const KEPT: usize = 6;
const TRIES: [u64; 3] = [0, 400, 1500];

type Part = (u64, Vec<u8>);
/// In a lock only because a stream of the decoder has to be one that threads could share.
type Coming = Mutex<Receiver<io::Result<Part>>>;

pub struct BlockFile {
    fetch: Arc<Fetch>,
    length: u64,
    position: u64,
    block: usize,
    parts: VecDeque<Part>,
    ahead: Option<(u64, Coming)>,
}

impl BlockFile {
    pub fn new(fetch: Arc<Fetch>, length: u64, block: usize) -> BlockFile {
        BlockFile {
            fetch,
            length,
            position: 0,
            block,
            parts: VecDeque::new(),
            ahead: None,
        }
    }

    /// The part with the byte at `at`.
    fn held(&self, at: u64) -> Option<&Part> {
        let here = |p: &&Part| p.0 <= at && at < p.0 + p.1.len() as u64;
        self.parts.iter().find(here)
    }

    /// A network that fails for a moment does not end the music.
    fn ask(fetch: &Fetch, at: u64, size: usize) -> io::Result<Part> {
        let mut last = io::Error::from(ErrorKind::TimedOut);
        for wait in TRIES {
            std::thread::sleep(Duration::from_millis(wait));
            match fetch(at, size) {
                Ok((from, bytes)) if from <= at && at < from + bytes.len() as u64 => {
                    return Ok((from, bytes));
                }
                Ok(_) => last = ErrorKind::UnexpectedEof.into(),
                Err(e) if e.kind() == ErrorKind::NotFound => return Err(e),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn size_at(&self, at: u64) -> usize {
        (self.length - at).min(self.block as u64) as usize
    }

    fn bring(&mut self, at: u64) -> io::Result<()> {
        if self.held(at).is_some() {
            return Ok(());
        }
        let part = match self.ahead.take() {
            Some((from, coming)) if from <= at && at < from + self.block as u64 => {
                let coming = coming.into_inner().unwrap_or_else(|e| e.into_inner());
                coming.recv().map_err(io::Error::other)??
            }
            _ => {
                let start = at - at % self.block as u64;
                BlockFile::ask(&*self.fetch, start, self.size_at(start))?
            }
        };
        self.keep(part);
        match self.held(at) {
            Some(_) => Ok(()),
            None => Err(ErrorKind::UnexpectedEof.into()),
        }
    }

    fn keep(&mut self, part: Part) {
        if self.parts.len() >= KEPT {
            self.parts.pop_front();
        }
        self.parts.push_back(part);
    }

    /// Asks for what comes after the part being read, once its second half is reached.
    fn look_ahead(&mut self) {
        let Some((from, bytes)) = self.held(self.position) else {
            return;
        };
        let (middle, next) = (from + bytes.len() as u64 / 2, from + bytes.len() as u64);
        if self.position < middle || next >= self.length || self.held(next).is_some() {
            return;
        }
        if self.ahead.as_ref().is_some_and(|a| a.0 == next) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (fetch, size) = (self.fetch.clone(), self.size_at(next));
        self.ahead = Some((next, Mutex::new(rx)));
        std::thread::spawn(move || {
            let _ = tx.send(BlockFile::ask(&*fetch, next, size));
        });
    }
}

impl Read for BlockFile {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.length || out.is_empty() {
            return Ok(0);
        }
        self.bring(self.position)?;
        let Some((from, bytes)) = self.held(self.position) else {
            return Err(ErrorKind::UnexpectedEof.into());
        };
        let here = &bytes[(self.position - from) as usize..];
        let n = here.len().min(out.len());
        out[..n].copy_from_slice(&here[..n]);
        self.look_ahead();
        self.position += n as u64;
        Ok(n)
    }
}

impl Seek for BlockFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.length.checked_add_signed(d),
            SeekFrom::Current(d) => self.position.checked_add_signed(d),
        };
        self.position = target.ok_or_else(|| io::Error::from(ErrorKind::InvalidInput))?;
        Ok(self.position)
    }
}

impl MediaSource for BlockFile {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.length)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    #[test]
    fn it_reads_the_same_as_a_file_on_a_disk() {
        let all = bytes(1_000_003);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (from, seen) = (all.clone(), asked.clone());
        let fetch = move |at: u64, size: usize| {
            let mut seen = seen.lock().unwrap();
            seen.push(at);
            // It fails once in a while, as Wi-Fi does.
            if seen.len() == 2 {
                return Err(ErrorKind::ConnectionReset.into());
            }
            Ok((at, from[at as usize..][..size].to_vec()))
        };
        let mut file = BlockFile::new(Arc::new(fetch), all.len() as u64, 65_536);
        let mut read = Vec::new();
        file.read_to_end(&mut read).unwrap();
        assert!(read == all);
        let blocks = all.len().div_ceil(65_536);
        assert_eq!(asked.lock().unwrap().len(), blocks + 1, "each once");
        let mut some = [0; 100];
        for at in [999_900, 5, 700_000, 65_530] {
            file.seek(SeekFrom::Start(at)).unwrap();
            file.read_exact(&mut some).unwrap();
            assert_eq!(some[..], all[at as usize..][..100]);
        }
        assert_eq!(file.seek(SeekFrom::End(0)).unwrap(), all.len() as u64);
        assert_eq!(file.read(&mut some).unwrap(), 0);
    }

    #[test]
    fn a_server_that_only_gives_all_of_it_is_asked_once() {
        let all = bytes(300_000);
        let asked = Arc::new(Mutex::new(0));
        let (from, seen) = (all.clone(), asked.clone());
        let fetch = move |_: u64, _: usize| {
            *seen.lock().unwrap() += 1;
            Ok((0, from.clone()))
        };
        let mut file = BlockFile::new(Arc::new(fetch), all.len() as u64, 65_536);
        file.seek(SeekFrom::Start(200_000)).unwrap();
        let mut read = Vec::new();
        file.read_to_end(&mut read).unwrap();
        assert!(read == all[200_000..]);
        assert_eq!(*asked.lock().unwrap(), 1);
    }
}
