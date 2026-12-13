use super::{ExchangeDirectory, read_output};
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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct InvocationCrate {
    index: u32,
    directory: PathBuf,
    environment: BTreeMap<String, String>,
}

type SessionSlot = Arc<Mutex<Result<Session, String>>>;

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

    pub(super) fn expand(
        &self,
        executable: &Path,
        name: &str,
        attributes: &TokenStream,
        input: &TokenStream,
        invocation: &ProcMacroInput,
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
                Arc::new(Mutex::new(flux_metadata::flib::time(
                    "macro host start",
                    || Session::start(executable, invocation, self.protocol),
                )))
            })
            .clone();
        let mut session = session.lock().expect("local macro session poisoned");
        let result = session.as_mut().map_err(|error| error.clone())?.expand(
            name,
            attributes,
            input,
            invocation,
            Duration::from_secs(60),
        );
        if let Err(error) = &result {
            // Losing the process also loses macro state already registered in
            // this crate. Further invocations must report that failure.
            *session = Err(error.clone());
        }
        result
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
        invocation: &ProcMacroInput,
        protocol: SessionProtocol,
    ) -> Result<Self, String> {
        let directory = ExchangeDirectory::create()?;
        let reply = match protocol {
            SessionProtocol::Marker => None,
            SessionProtocol::Pipe => reply_pipe(&directory.0.join("ready"))
                .map_err(|error| format!("cannot open procedural macro reply pipe: {error}"))?,
        };
        let mut child = Command::new(executable)
            .arg(&directory.0)
            .current_dir(&invocation.current_dir)
            .envs(&invocation.environment)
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

    pub(super) fn expand(
        &mut self,
        name: &str,
        attributes: &TokenStream,
        input: &TokenStream,
        invocation: &ProcMacroInput,
        timeout: Duration,
    ) -> Result<TokenStream, String> {
        let directory = &self.directory.0;
        let request = format!(
            "{name}\n{}\n{}\n{}\n{}\n",
            invocation.range_base,
            invocation.call.start(),
            invocation.call.end(),
            invocation.mixed_context
        );
        std::fs::write(directory.join("request"), request)
            .and_then(|()| std::fs::write(directory.join("attribute"), attributes.to_wire()))
            .and_then(|()| std::fs::write(directory.join("input"), input.to_wire()))
            .map_err(|error| format!("cannot write procedural macro request: {error}"))?;
        let same_source = self
            .last_source
            .as_ref()
            .is_some_and(|previous| Arc::ptr_eq(previous, &invocation.source));
        if !same_source {
            std::fs::write(directory.join("source"), invocation.source.text())
                .and_then(|()| {
                    std::fs::write(
                        directory.join("source-path"),
                        invocation.source.path.as_os_str().as_encoded_bytes(),
                    )
                })
                .map_err(|error| format!("cannot write procedural macro request: {error}"))?;
            self.last_source = Some(Arc::clone(&invocation.source));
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
                    Ok(1) if byte[0] == b'r' => return read_output(&directory.join("output")),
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
                return read_output(&directory.join("output"));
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
