//! Network folders of Windows, Samba and most network disks, which Android does not open by itself.
//! The PC reads them through Windows and has no need of this.

use crate::blocks::BlockFile;
use crate::reach::SILENT;
use crate::servers::{Item, Server, Tree};
use anyhow::{Result, anyhow, bail};
use smb2::{ClientConfig, ErrorKind, FileReader, SmbClient};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::runtime::{Builder, Runtime};

/// From 1601, where the times of Windows begin, to 1970, in seconds.
const EPOCH: u64 = 11_644_473_600;
const PATIENCE: Duration = Duration::from_secs(10);

type Link = (SmbClient, smb2::Tree);

/// A shared folder, or one inside it. One connection serves everything.
pub struct Share(Arc<State>);

struct State {
    /// Declared before the runtime, which it needs until it is gone.
    link: Mutex<Option<Link>>,
    run: Arc<Runtime>,
    config: ClientConfig,
    share: String,
    /// The folder in the share, with a `/` at its end unless it is all of it.
    base: String,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn said(e: &smb2::Error) -> anyhow::Error {
    match e.kind() {
        ErrorKind::AuthRequired | ErrorKind::GuestSessionRefused => {
            anyhow!("O servidor recusou o usuário ou a senha")
        }
        ErrorKind::AccessDenied => anyhow!("Este usuário não pode abrir a pasta"),
        ErrorKind::NotFound | ErrorKind::InvalidName => {
            anyhow!("Não há uma pasta com esse nome no servidor")
        }
        ErrorKind::ConnectionLost
        | ErrorKind::TimedOut
        | ErrorKind::HostLookupFailed
        | ErrorKind::Io => anyhow!(SILENT),
        _ => anyhow!("O servidor não abriu a pasta: {e}"),
    }
}

impl Share {
    pub fn new(server: &Server, password: &str) -> Result<Share> {
        let mut parts = server.address.splitn(3, '/');
        let (Some(host), Some(share)) = (parts.next(), parts.next()) else {
            bail!("Escreva o computador e a pasta, como 192.168.0.10/Musicas");
        };
        let base = parts.next().map_or(String::new(), |b| format!("{b}/"));
        let addr = match host.contains(':') {
            true => host.to_string(),
            false => format!("{host}:445"),
        };
        // A domain is written as Windows does, `casa\ana`.
        let user = server.user.replace('\\', "/");
        let (domain, user) = user.split_once('/').unwrap_or(("", &user));
        let config = ClientConfig {
            addr,
            timeout: PATIENCE,
            username: user.into(),
            password: password.into(),
            domain: domain.into(),
            auto_reconnect: true,
            ..Default::default()
        };
        let mut run = Builder::new_multi_thread();
        run.worker_threads(1).enable_all();
        Ok(Share(Arc::new(State {
            link: Mutex::new(None),
            run: Arc::new(run.build()?),
            config,
            share: share.into(),
            base,
        })))
    }
}

impl State {
    /// Runs something on the share, over a new connection when there is none or it was lost.
    fn on<T>(&self, work: impl Fn(&Runtime, &mut Link) -> smb2::Result<T>) -> smb2::Result<T> {
        let mut held = lock(&self.link);
        let is_new = held.is_none();
        for again in [!is_new, false] {
            let mut link = match held.take() {
                Some(link) => link,
                None => self.run.block_on(async {
                    let mut client = SmbClient::connect(self.config.clone()).await?;
                    let tree = client.connect_share(&self.share).await?;
                    Ok::<_, smb2::Error>((client, tree))
                })?,
            };
            match work(&self.run, &mut link) {
                // What the server refuses, it would refuse again.
                Err(e) if again && !refuses(&e) => continue,
                result => {
                    if result.as_ref().err().is_none_or(refuses) {
                        *held = Some(link);
                    }
                    return result;
                }
            }
        }
        Err(smb2::Error::Disconnected)
    }
}

fn refuses(e: &smb2::Error) -> bool {
    use ErrorKind::{AccessDenied, InvalidName, NotADirectory, NotFound};
    matches!(
        e.kind(),
        AccessDenied | InvalidName | NotADirectory | NotFound
    )
}

/// An open file, closed on the server when it is let go of.
struct Open {
    reader: Option<FileReader>,
    run: Arc<Runtime>,
}

impl Drop for Open {
    fn drop(&mut self) {
        if let Some(reader) = self.reader.take() {
            self.run.spawn(reader.close());
        }
    }
}

impl Tree for Share {
    fn list(&self, folder: &str) -> Result<Vec<Item>> {
        let path = format!("{}{folder}", self.0.base);
        let path = path.trim_end_matches('/');
        let all = self.0.on(|run, (client, tree)| {
            let list = client.list_directory(tree, path);
            run.block_on(async { tokio::time::timeout(PATIENCE * 3, list).await })
                .unwrap_or(Err(smb2::Error::Timeout))
        });
        let all = all.map_err(|e| said(&e))?.into_iter();
        Ok(all
            .filter(|e| !matches!(&*e.name, "." | ".."))
            .map(|e| Item {
                name: e.name,
                folder: e.is_directory,
                size: e.size,
                modified: (e.modified.0 / 10_000_000).saturating_sub(EPOCH),
            })
            .collect())
    }

    fn open(&self, path: &str, size: u64, block: usize) -> Result<BlockFile> {
        let path = format!("{}{path}", self.0.base);
        let state = self.0.clone();
        let file: Mutex<Option<Open>> = Mutex::new(None);
        let fetch = move |at: u64, n: usize| {
            let failed = |e: smb2::Error| match e.kind() {
                ErrorKind::NotFound => io::Error::from(io::ErrorKind::NotFound),
                _ => io::Error::other(e.to_string()),
            };
            let mut held = lock(&file);
            let open = match held.take() {
                Some(open) => open,
                None => {
                    let reader = state.on(|run, (client, tree)| {
                        let open = client.open_file_reader(tree, &path);
                        run.block_on(async { tokio::time::timeout(PATIENCE, open).await })
                            .unwrap_or(Err(smb2::Error::Timeout))
                    });
                    Open {
                        reader: Some(reader.map_err(failed)?),
                        run: state.run.clone(),
                    }
                }
            };
            let Some(reader) = &open.reader else {
                return Err(io::ErrorKind::NotConnected.into());
            };
            let read = reader.read_at(at, n as u64);
            let bytes = (state.run)
                .block_on(async { tokio::time::timeout(PATIENCE * 3, read).await })
                .unwrap_or(Err(smb2::Error::Timeout))
                .map_err(failed)?;
            // Kept only while it works: the next try opens it again.
            *held = Some(open);
            Ok((at, bytes))
        };
        Ok(BlockFile::new(Arc::new(fetch), size, block))
    }
}
