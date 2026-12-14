//! Whether the replies of a macro host can depend on anything but its
//! requests, which decides if flux may reuse them between runs.
//!
//! The host is a program flux compiled, so flux knows every function a
//! macro can reach and which of them the operating system provides. A host
//! whose macros only reach functions that work on the process's own memory
//! cannot read a file, a clock or a socket, and cannot write one either.

use flux_hir::Hir;
use flux_mir::FileMir;
use flux_proc_macro_host::local::{Export, Purity};
use flux_ty::{Instance, Signatures};

/// Foreign functions that read and change only the memory and the locks of
/// the process that calls them, or end it.
const INERT: &[&str] = &[
    "malloc",
    "calloc",
    "realloc",
    "free",
    "posix_memalign",
    "aligned_alloc",
    "memcpy",
    "memmove",
    "memset",
    "memcmp",
    "bcmp",
    "memchr",
    "memrchr",
    "strlen",
    "__error",
    "__errno_location",
    "strerror_r",
    "abort",
    "exit",
    "_exit",
    "pthread_self",
    "pthread_main_np",
    "pthread_threadid_np",
    "pthread_getspecific",
    "pthread_setspecific",
    "pthread_key_create",
    "pthread_key_delete",
    "pthread_mutex_init",
    "pthread_mutex_lock",
    "pthread_mutex_trylock",
    "pthread_mutex_unlock",
    "pthread_mutex_destroy",
    "pthread_cond_init",
    "pthread_cond_wait",
    "pthread_cond_signal",
    "pthread_cond_broadcast",
    "pthread_cond_destroy",
    "__ulock_wait",
    "__ulock_wake",
    "_tlv_atexit",
    "__cxa_thread_atexit_impl",
];

/// Foreign functions that read what a host process is started with: its
/// environment variables and working directory. A reply that depends on
/// them is reused only for a process started with the same ones.
const ENVIRONMENT: &[&str] = &["getenv", "getcwd", "_NSGetEnviron"];

/// The purity of the host whose macros are `exports`, or `None` when a
/// macro can reach a function that is in neither list, or assembly.
///
/// `hir`, `typed` and `mir` are the whole host program, built to abort on a
/// panic: the analysis does not look past a function that never returns.
pub(crate) fn of(
    hir: &Hir,
    sigs: &Signatures,
    mir: &FileMir,
    exports: &[Export],
) -> Option<Purity> {
    let items = &hir.items;
    let main = items.main_crate();
    let name = flux_intern::Symbol::intern("__flux_macro_exports");
    let &(_, host) = items.crates[main.0 as usize]
        .dependencies
        .iter()
        .find(|(dependency, _)| *dependency == name)?;
    let root = items.module_of(host);
    let mut roots = Vec::with_capacity(exports.len());
    for export in exports {
        let (function, _) = items.functions.iter().find(|(_, data)| {
            data.loc.module == root && data.owner.is_none() && data.name.as_str() == export.function
        })?;
        roots.push(Instance {
            function,
            args: &[],
        });
    }
    // Three functions are not followed, because what they do is accounted
    // for elsewhere.
    //
    // The runtime's `span_location` is how a macro reads its place in the
    // invocation's file. It reports each such read with the reply, and the
    // session records nothing from then on.
    let runtime = flux_intern::Symbol::intern("proc_macro");
    let &(_, runtime) = items.crates[main.0 as usize]
        .dependencies
        .iter()
        .find(|(dependency, _)| *dependency == runtime)?;
    let runtime = items.module_of(runtime);
    let (location, _) = items.functions.iter().find(|(_, data)| {
        data.loc.module == runtime && data.owner.is_none() && data.name.as_str() == "span_location"
    })?;
    let mut accounted = vec![location];
    // `flush_stdout` runs when the thread ends, and writes what `print!`
    // left in its buffer. A macro that can print reaches `write` itself.
    accounted.extend(
        items
            .lang_fns
            .get(&flux_intern::Symbol::intern("flush_stdout")),
    );
    // `RandomState::entropy` seeds a thread's hash builders. The runner
    // replaces the seed of its only thread before any macro runs
    // (`generate_runner`), and `pthread_create` is not in `INERT`.
    accounted.extend(items.functions.iter().find_map(|(id, data)| {
        (data.name.as_str() == "entropy"
            && items.is_std(data.loc.module)
            && items.function_path(data) == "RandomState::entropy")
            .then_some(id)
    }));
    // Every macro is a root at once: a function pointer one of them stores
    // in a static is one another can call.
    let workers = flux_codegen::workers::limit().get();
    let started = std::time::Instant::now();
    let uses = flux_mir::foreign::reachable(hir, sigs, mir, &roots, &accounted, workers).ok()?;
    if std::env::var_os("FLUX_DEBUG_HOST_FOREIGN").is_some() {
        eprintln!(
            "host foreign: {} roots in {:?}, opaque {}\n  functions: {}\n  statics: {}",
            roots.len(),
            started.elapsed(),
            uses.opaque,
            uses.functions
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" "),
            uses.statics
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    if uses.opaque {
        return None;
    }
    let mut reads_environment = false;
    for function in &uses.functions {
        if ENVIRONMENT.contains(&function.as_str()) {
            reads_environment = true;
        } else if !INERT.contains(&function.as_str()) {
            return None;
        }
    }
    for symbol in &uses.statics {
        if symbol == "environ" {
            reads_environment = true;
        } else {
            return None;
        }
    }
    Some(Purity { reads_environment })
}
