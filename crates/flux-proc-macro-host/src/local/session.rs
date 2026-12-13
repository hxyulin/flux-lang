use super::{ExchangeDirectory, read_output};
use flux_hir::ProcMacroInput;
use flux_proc_macro::TokenStream;
use std::collections::BTreeMap;
use std::io::Write;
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

/// Exports of one host share its process for each invocation crate.
#[derive(Debug, Default)]
pub(crate) struct Catalog {
    sessions: Mutex<BTreeMap<InvocationCrate, SessionSlot>>,
}

impl Catalog {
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
            .or_insert_with(|| Arc::new(Mutex::new(Session::start(executable, invocation))))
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
    directory: ExchangeDirectory,
    /// The last source file written into `directory/source` and `directory/source-path`.
    /// `SourceFile` is immutable behind `Arc`, so pointer equality skips rewriting
    /// the full source text on repeated macro invocations from the same file.
    last_source: Option<Arc<flux_hir::SourceFile>>,
}

impl Session {
    pub(super) fn start(executable: &Path, invocation: &ProcMacroInput) -> Result<Self, String> {
        let directory = ExchangeDirectory::create()?;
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
        // The child writes the reply marker after closing the output file. Its
        // stdout and stderr stay available for diagnostics from macro code.
        let ready = directory.join("ready");
        let start = Instant::now();
        loop {
            if ready.try_exists().map_err(|error| error.to_string())? {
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
            if start.elapsed() >= timeout {
                return Err(format!("procedural macro `{name}` timed out"));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
