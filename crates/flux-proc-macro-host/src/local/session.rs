use super::ExchangeDirectory;
use super::cache::{Chain, Purity, Request, Store};
use flux_hir::ProcMacroInput;
use flux_proc_macro::TokenStream;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{CWD, Mode, OFlags, openat};
use rustix::io::Errno;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct InvocationCrate {
    index: u32,
    directory: PathBuf,
    environment: BTreeMap<String, String>,
}

type Slot = Mutex<Result<Exchange, String>>;
type SessionSlot = Arc<Slot>;

/// Sessions that record replies, so [`save_expansions`] can write them.
static RECORDING: Mutex<Vec<Weak<Slot>>> = Mutex::new(Vec::new());

/// Writes the replies that idle hosts gave since the last call, for the next
/// run to reuse. Sessions also do this when they end, which a process that
/// exits first never reaches.
pub fn save_expansions() {
    let sessions: Vec<_> = {
        let mut recording = RECORDING.lock().unwrap_or_else(|error| error.into_inner());
        recording.retain(|session| session.strong_count() > 0);
        recording.iter().filter_map(Weak::upgrade).collect()
    };
    for session in sessions {
        // A session that is answering a request belongs to a crate that has
        // not reached its own call yet.
        if let Ok(mut session) = session.try_lock()
            && let Ok(exchange) = &mut *session
        {
            exchange.save();
        }
    }
}

/// Whether recorded replies may answer requests. `FLUX_NO_EXPANSION_REUSE`
/// makes every request run its host, for comparing the two.
fn reuse_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("FLUX_NO_EXPANSION_REUSE").is_none())
}

/// What the sessions of a catalog did with their requests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    /// Answered from recorded replies, without the host.
    reused: u32,
    /// Answered by the host.
    expanded: u32,
    /// Sent again to a host started after their replies were reused.
    replayed: u32,
}

/// Where a request is in its file, which a host learns only by asking.
#[derive(Debug, Clone)]
pub(super) struct Place {
    pub(super) source: Arc<flux_hir::SourceFile>,
    pub(super) range_base: u32,
    pub(super) origin: Option<u32>,
}

/// Recorded replies of one host, and where the host would be in them.
#[derive(Debug)]
struct Reuse {
    store: Store,
    chain: Chain,
    /// Requests answered from the store since the session began, with the
    /// digest of each reply. A host started later must receive them first,
    /// since it may keep state between requests.
    answered: Vec<(Request, Place, [u8; 32])>,
    /// A reply depended on more than the requests, so nothing more is
    /// recorded for this session.
    stopped: bool,
}

/// The requests of one invocation crate to one host, answered from recorded
/// replies while they match and by the host process after that.
#[derive(Debug)]
struct Exchange {
    executable: PathBuf,
    protocol: SessionProtocol,
    directory: PathBuf,
    environment: BTreeMap<String, String>,
    host: Option<Session>,
    reuse: Option<Reuse>,
    counts: Counts,
    reported: Counts,
}

impl Exchange {
    fn expand(
        &mut self,
        request: Request,
        place: Place,
        timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        let next = self.reuse.as_ref().map(|reuse| reuse.chain.then(&request));
        if self.host.is_none()
            && let (Some(reuse), Some(next)) = (&mut self.reuse, next)
            && !reuse.stopped
            && let Some(reply) = reuse.store.get(next)
        {
            let reply = reply.to_vec();
            reuse
                .answered
                .push((request, place, flux_metadata::flib::digest(&reply)));
            reuse.chain = next;
            self.counts.reused += 1;
            return Ok(reply);
        }
        if self.host.is_none() {
            let mut host = flux_metadata::flib::time("macro host start", || {
                Session::start(
                    &self.executable,
                    &self.directory,
                    &self.environment,
                    self.protocol,
                )
            })?;
            if let Some(reuse) = &mut self.reuse {
                for (earlier, place, expected) in std::mem::take(&mut reuse.answered) {
                    let (reply, located) = host.expand(&earlier, &place, timeout)?;
                    self.counts.replayed += 1;
                    if located || flux_metadata::flib::digest(&reply) != expected {
                        // The host does not repeat itself, so its replies
                        // depend on something no request carries, and the
                        // ones this crate already used may not agree with
                        // what the host says from here on. None is recorded
                        // again until flux rebuilds the host.
                        reuse.store.clear();
                        reuse.store.save();
                        reuse.stopped = true;
                        super::cache::forget_purity(&self.executable);
                        return Err(format!(
                            "procedural macro `{}` did not repeat its reply to a repeated request; \
                             its stored replies are discarded, so build again",
                            earlier.name
                        ));
                    }
                }
            }
            self.host = Some(host);
        }
        let host = self.host.as_mut().expect("started host");
        let (reply, located) = host.expand(&request, &place, timeout)?;
        self.counts.expanded += 1;
        if let (Some(reuse), Some(next)) = (&mut self.reuse, next) {
            // What a host learned about its place can shape every later reply.
            reuse.stopped |= located;
            if !reuse.stopped {
                reuse.store.insert(next, reply.clone());
                reuse.chain = next;
            }
        }
        Ok(reply)
    }

    fn save(&mut self) {
        if let Some(reuse) = &mut self.reuse {
            reuse.store.save();
        }
        if self.counts != self.reported && flux_metadata::flib::timings_enabled() {
            self.reported = self.counts;
            eprintln!(
                "macro host reuse: {} for {}: reused {}, expanded {}, replayed {}",
                self.executable.display(),
                self.environment
                    .get("CARGO_CRATE_NAME")
                    .or_else(|| self.environment.get("CARGO_PKG_NAME"))
                    .map_or("an unnamed crate", String::as_str),
                self.counts.reused,
                self.counts.expanded,
                self.counts.replayed,
            );
        }
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.save();
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum SessionProtocol {
    Marker,
    Pipe,
}

/// Exports of one host share its process for each invocation crate.
#[derive(Debug)]
pub(crate) struct Catalog {
    sessions: Mutex<BTreeMap<InvocationCrate, SessionSlot>>,
    protocol: SessionProtocol,
}

impl Catalog {
    pub(crate) fn new(protocol: SessionProtocol) -> Self {
        Self {
            sessions: Mutex::default(),
            protocol,
        }
    }

    /// Answers `request` for the invocation's crate. `reuse` gives the
    /// host's content hash and what flux proved about it, if its replies
    /// may be recorded; it is asked once per session.
    pub(super) fn expand(
        &self,
        executable: &Path,
        request: Request,
        origin: Option<u32>,
        invocation: &ProcMacroInput,
        reuse: impl FnOnce() -> Option<([u8; 32], Purity)>,
    ) -> Result<TokenStream, String> {
        let key = InvocationCrate {
            index: invocation.invocation_crate,
            directory: invocation.current_dir.clone(),
            environment: invocation.environment.clone(),
        };
        let session = self
            .sessions
            .lock()
            .expect("local macro catalog poisoned")
            .entry(key)
            .or_insert_with(|| {
                // Only the reply pipe tells a location read from a plain reply.
                let reuse = (reuse_enabled() && matches!(self.protocol, SessionProtocol::Pipe))
                    .then(reuse)
                    .flatten()
                    .map(|(hash, purity)| Reuse {
                        store: Store::open(
                            executable,
                            &hash,
                            &invocation.current_dir,
                            &invocation.environment,
                        ),
                        chain: Chain::start(
                            &hash,
                            purity,
                            &invocation.current_dir,
                            &invocation.environment,
                        ),
                        answered: Vec::new(),
                        stopped: false,
                    });
                let recording = reuse.is_some();
                let session = Arc::new(Mutex::new(Ok(Exchange {
                    executable: executable.to_owned(),
                    protocol: self.protocol,
                    directory: invocation.current_dir.clone(),
                    environment: invocation.environment.clone(),
                    host: None,
                    reuse,
                    counts: Counts::default(),
                    reported: Counts::default(),
                })));
                if recording {
                    RECORDING
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(Arc::downgrade(&session));
                }
                session
            })
            .clone();
        let mut session = session.lock().expect("local macro session poisoned");
        let place = Place {
            source: Arc::clone(&invocation.source),
            range_base: invocation.range_base,
            origin,
        };
        let result = session.as_mut().map_err(|error| error.clone())?.expand(
            request,
            place,
            Duration::from_secs(60),
        );
        match result {
            Ok(reply) => super::parse_output(&reply),
            Err(error) => {
                // Losing the process also loses macro state already registered in
                // this crate. Further invocations must report that failure.
                *session = Err(error.clone());
                Err(error)
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct Session {
    child: Child,
    stdin: ChildStdin,
    reply: Option<File>,
    directory: ExchangeDirectory,
    /// The last source file written into `directory/source` and `directory/source-path`.
    /// `SourceFile` is immutable behind `Arc`, so pointer equality skips rewriting
    /// the full source text on repeated macro invocations from the same file.
    last_source: Option<Arc<flux_hir::SourceFile>>,
}

impl Session {
    pub(super) fn start(
        executable: &Path,
        current_dir: &Path,
        environment: &BTreeMap<String, String>,
        protocol: SessionProtocol,
    ) -> Result<Self, String> {
        let directory = ExchangeDirectory::create()?;
        let reply = match protocol {
            SessionProtocol::Marker => None,
            SessionProtocol::Pipe => reply_pipe(&directory.0.join("ready"))
                .map_err(|error| format!("cannot open procedural macro reply pipe: {error}"))?,
        };
        let mut child = flux_codegen::jit::command(executable)
            .arg(&directory.0)
            .current_dir(current_dir)
            .envs(environment)
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|error| format!("cannot run procedural macro host: {error}"))?;
        let stdin = child.stdin.take().expect("piped macro host input");
        Ok(Self {
            child,
            stdin,
            reply,
            directory,
            last_source: None,
        })
    }

    /// Sends `request` and returns the reply's bytes, and whether the macro
    /// read where it was invoked (`place`). A host that cannot report that
    /// is taken to have read it.
    pub(super) fn expand(
        &mut self,
        request: &Request,
        place: &Place,
        timeout: Duration,
    ) -> Result<(Vec<u8>, bool), String> {
        let directory = &self.directory.0;
        let name = request.name.as_str();
        let header = format!(
            "{name}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            place.range_base,
            place.origin.unwrap_or(0),
            place.origin.is_some() as u32,
            request.call.0,
            request.call.1,
            request.mixed_context
        );
        std::fs::write(directory.join("request"), header)
            .and_then(|()| std::fs::write(directory.join("attribute"), &request.attributes))
            .and_then(|()| std::fs::write(directory.join("input"), &request.input))
            .map_err(|error| format!("cannot write procedural macro request: {error}"))?;
        let same_source = self
            .last_source
            .as_ref()
            .is_some_and(|previous| Arc::ptr_eq(previous, &place.source));
        if !same_source {
            std::fs::write(directory.join("source"), place.source.text())
                .and_then(|()| {
                    std::fs::write(
                        directory.join("source-path"),
                        place.source.path.as_os_str().as_encoded_bytes(),
                    )
                })
                .map_err(|error| format!("cannot write procedural macro request: {error}"))?;
            self.last_source = Some(Arc::clone(&place.source));
        }
        self.stdin
            .write_all(&[0])
            .map_err(|error| format!("cannot send procedural macro request: {error}"))?;
        // The child signals after closing the output file. Its stdout and
        // stderr stay available for diagnostics from macro code.
        let ready = directory.join("ready");
        let start = Instant::now();
        loop {
            if let Some(reply) = &mut self.reply {
                let mut byte = [0];
                match reply.read(&mut byte) {
                    Ok(1) if matches!(byte[0], b'r' | b'l') => {
                        return Ok((
                            super::read_output_bytes(&directory.join("output"))?,
                            byte[0] == b'l',
                        ));
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::WouldBlock | ErrorKind::Interrupted
                        ) => {}
                    Err(error) => {
                        return Err(format!("cannot read procedural macro reply: {error}"));
                    }
                    Ok(_) => return Err("invalid procedural macro reply".into()),
                }
            } else if ready.try_exists().map_err(|error| error.to_string())? {
                std::fs::remove_file(&ready).map_err(|error| error.to_string())?;
                return Ok((super::read_output_bytes(&directory.join("output"))?, true));
            }
            if let Some(status) = self
                .child
                .try_wait()
                .map_err(|error| format!("cannot wait for procedural macro: {error}"))?
            {
                return Err(format!(
                    "procedural macro `{name}` exited before replying ({status})"
                ));
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err(format!("procedural macro `{name}` timed out"));
            }
            if let Some(reply) = &self.reply {
                // The parent holds the pipe open. Periodically check for a
                // child that exited without sending a reply.
                let wait = remaining.min(Duration::from_millis(20));
                let timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: wait.subsec_nanos().into(),
                };
                match poll(&mut [PollFd::new(reply, PollFlags::IN)], Some(&timeout)) {
                    Ok(_) | Err(Errno::INTR) => {}
                    Err(error) => {
                        return Err(format!("cannot wait for procedural macro reply: {error}"));
                    }
                }
            } else {
                std::thread::sleep(remaining.min(Duration::from_millis(2)));
            }
        }
    }
}

fn reply_pipe(path: &Path) -> std::io::Result<Option<File>> {
    #[cfg(target_vendor = "apple")]
    {
        // macOS provides mkfifo but not mkfifoat in rustix.
        let created = Command::new("/usr/bin/mkfifo")
            .args(["-m", "600"])
            .arg(path)
            .output()
            .is_ok_and(|result| result.status.success());
        if !created {
            if path.try_exists()? {
                std::fs::remove_file(path)?;
            }
            return Ok(None);
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    match rustix::fs::mkfifoat(CWD, path, Mode::RUSR | Mode::WUSR) {
        Ok(()) => {}
        Err(Errno::OPNOTSUPP | Errno::NOSYS) => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    // A read-write handle keeps a single pipe available between requests.
    let flags = OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(Some(File::from(openat(CWD, path, flags, Mode::empty())?)))
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
