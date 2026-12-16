//! Running a program under keel's JIT instead of linking an executable.
//!
//! A JIT image stands in for an executable: its first line, `#!FLUXC
//! __jit-exec`, makes the kernel start fluxc with the image's path, and the
//! rest holds the program's object files. fluxc then loads them with
//! [`run_image`]. Test runners and other programs start an image as they
//! would an executable. Flux starts one with [`command`].

use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use flux_hir::{NativeKind, NativeLibrary};

use crate::{NativeLink, ObjectInput};

/// Follows the `#!` line.
const MAGIC: &[u8; 12] = b"FLUX-JIT-v2\n";
const PADDED_MAGIC: &[u8; 12] = b"FLUX-JIT-v3\n";
const OBJECT_ALIGNMENT: usize = 4096;
static OBJECT_PADDING: [u8; OBJECT_ALIGNMENT] = [0; OBJECT_ALIGNMENT];

fn object_padding(length: usize) -> usize {
    (OBJECT_ALIGNMENT - length % OBJECT_ALIGNMENT) % OBJECT_ALIGNMENT
}

/// The argument after fluxc's path in an image's `#!` line.
pub const EXEC_ARGUMENT: &str = "__jit-exec";

/// The longest `#!` line that the kernel reads.
const MAX_LINE: usize = 512;

/// How the `#!` line can name `interpreter`. `None` for a path that the line
/// cannot hold.
fn line_path(interpreter: &Path) -> Option<&str> {
    interpreter
        .to_str()
        .filter(|path| !path.contains(char::is_whitespace) && path.len() < 400)
}

/// Whether [`write_image`] can write images that `interpreter` runs here.
pub fn supports(interpreter: &Path) -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64")) && line_path(interpreter).is_some()
}

/// A command that starts the program at `path`, an executable or an image.
///
/// macOS examines every new file that the kernel is asked to execute, and
/// takes about 250 ms for that. This starts an image as the kernel does after
/// it has read the first line, so the kernel executes fluxc and not the image.
pub fn command(path: &Path) -> Command {
    let Some(interpreter) = interpreter(path) else {
        return Command::new(path);
    };
    let mut command = Command::new(interpreter);
    // The command may get another working directory.
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    command.arg(EXEC_ARGUMENT).arg(path);
    command
}

/// The fluxc executable that the image at `path` names.
fn interpreter(path: &Path) -> Option<PathBuf> {
    let file = std::fs::File::open(path).ok()?;
    let mut line = Vec::new();
    BufReader::with_capacity(MAX_LINE, file.take(MAX_LINE as u64))
        .read_until(b'\n', &mut line)
        .ok()?;
    let line = std::str::from_utf8(&line).ok()?;
    let interpreter = line
        .strip_prefix("#!")?
        .strip_suffix('\n')?
        .strip_suffix(EXEC_ARGUMENT)?
        .strip_suffix(' ')?;
    Some(PathBuf::from(interpreter))
}

/// Libraries every program has loaded already.
fn system(library: &NativeLibrary) -> bool {
    library.kind != NativeKind::Static
        && matches!(
            library.name.as_str(),
            "c" | "m" | "System" | "pthread" | "c++"
        )
}

/// Writes `objects` to `output` as an image that `interpreter`, a fluxc
/// executable, runs.
///
/// # Errors
/// Returns an error for an interpreter path that a `#!` line cannot hold,
/// or when writing fails.
pub fn write_image(
    objects: &[ObjectInput<'_>],
    native: &NativeLink,
    interpreter: &Path,
    output: &Path,
) -> Result<(), String> {
    Image::new(objects, native, interpreter)?.write(output)
}

/// A JIT image's headers and borrowed object bytes.
pub struct Image<'a> {
    header: Vec<u8>,
    objects: Vec<(Vec<u8>, &'a [u8])>,
    padded: bool,
}

impl<'a> Image<'a> {
    /// Prepares the image's headers in file order.
    ///
    /// # Errors
    /// Returns an error if the interpreter path cannot be used in a shebang.
    pub fn new(
        objects: &[ObjectInput<'a>],
        native: &NativeLink,
        interpreter: &Path,
    ) -> Result<Self, String> {
        Self::from_objects(objects, native, interpreter, false)
    }

    /// Rounds each object's storage size to 4 KiB, keeping later objects at
    /// their offsets when an edit changes the payload within that space.
    ///
    /// # Errors
    /// Returns an error if the interpreter path cannot be used in a shebang.
    pub fn padded(
        objects: &[ObjectInput<'a>],
        native: &NativeLink,
        interpreter: &Path,
    ) -> Result<Self, String> {
        Self::from_objects(objects, native, interpreter, true)
    }

    fn from_objects(
        objects: &[ObjectInput<'a>],
        native: &NativeLink,
        interpreter: &Path,
        padded: bool,
    ) -> Result<Self, String> {
        let interpreter = line_path(interpreter).ok_or_else(|| {
            format!(
                "--jit needs a fluxc path without spaces, not {}",
                interpreter.display()
            )
        })?;
        let mut header = format!("#!{interpreter} {EXEC_ARGUMENT}\n").into_bytes();
        header.extend_from_slice(if padded { PADDED_MAGIC } else { MAGIC });
        write_native(&mut header, native).expect("writing to a vector succeeds");
        header.extend_from_slice(&(objects.len() as u32).to_le_bytes());
        let objects = objects
            .iter()
            .map(|object| {
                let mut header = Vec::with_capacity(12 + object.name.len());
                header.extend_from_slice(&(object.name.len() as u32).to_le_bytes());
                header.extend_from_slice(object.name.as_bytes());
                header.extend_from_slice(&(object.bytes.len() as u64).to_le_bytes());
                (header, object.bytes)
            })
            .collect();
        Ok(Self {
            header,
            objects,
            padded,
        })
    }

    /// The file header, then each object's header, payload and padding.
    pub fn parts(&self) -> impl Iterator<Item = &[u8]> {
        std::iter::once(self.header.as_slice()).chain(self.objects.iter().flat_map(
            |(header, bytes)| {
                let padding = if self.padded {
                    object_padding(bytes.len())
                } else {
                    0
                };
                [header.as_slice(), *bytes, &OBJECT_PADDING[..padding]]
            },
        ))
    }

    /// Publishes the image as an executable.
    ///
    /// # Errors
    /// Returns an error if writing or publishing fails.
    pub fn write(&self, output: &Path) -> Result<(), String> {
        crate::native::install_executable(output, |file| {
            let mut image = BufWriter::new(file);
            for part in self.parts() {
                image.write_all(part)?;
            }
            image.flush()
        })
        .map_err(|error| format!("cannot write {}: {error}", output.display()))
    }
}

fn write_native(mut image: impl Write, native: &NativeLink) -> io::Result<()> {
    fn string(image: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
        image.write_all(&(bytes.len() as u32).to_le_bytes())?;
        image.write_all(bytes)
    }
    let libraries: Vec<_> = native.libraries.iter().filter(|l| !system(l)).collect();
    image.write_all(&(libraries.len() as u32).to_le_bytes())?;
    for library in libraries {
        image.write_all(&[match library.kind {
            NativeKind::Dylib => 0,
            NativeKind::Static => 1,
            NativeKind::Framework => 2,
        }])?;
        string(&mut image, library.name.as_str().as_bytes())?;
    }
    for paths in [&native.search_paths, &native.framework_paths] {
        image.write_all(&(paths.len() as u32).to_le_bytes())?;
        for path in paths {
            string(&mut image, path.as_os_str().as_encoded_bytes())?;
        }
    }
    Ok(())
}

/// What [`write_image`] wrote: native libraries and objects, which borrow
/// from the image.
#[derive(Debug, Default, PartialEq, Eq)]
struct Program<'a> {
    native: NativeLink,
    objects: Vec<(String, &'a [u8])>,
}

fn parse(image: &[u8]) -> Option<Program<'_>> {
    let newline = image.iter().position(|&b| b == b'\n')?;
    let payload = &image[newline + 1..];
    let (padded, mut rest) = if let Some(rest) = payload.strip_prefix(PADDED_MAGIC.as_slice()) {
        (true, rest)
    } else {
        (false, payload.strip_prefix(MAGIC.as_slice())?)
    };
    let mut take = |n: usize| {
        let (head, tail) = rest.split_at_checked(n)?;
        rest = tail;
        Some(head)
    };
    let mut program = Program::default();
    let libraries = u32::from_le_bytes(take(4)?.try_into().ok()?);
    for _ in 0..libraries {
        let kind = match take(1)?[0] {
            0 => NativeKind::Dylib,
            1 => NativeKind::Static,
            2 => NativeKind::Framework,
            _ => return None,
        };
        let length = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
        let name = std::str::from_utf8(take(length)?).ok()?;
        program.native.libraries.push(NativeLibrary {
            name: flux_intern::Symbol::intern(name),
            kind,
        });
    }
    for paths in [
        &mut program.native.search_paths,
        &mut program.native.framework_paths,
    ] {
        for _ in 0..u32::from_le_bytes(take(4)?.try_into().ok()?) {
            let length = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            let path = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(take(length)?);
            paths.push(std::path::PathBuf::from(path));
        }
    }
    for _ in 0..u32::from_le_bytes(take(4)?.try_into().ok()?) {
        let length = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
        let name = String::from_utf8(take(length)?.to_vec()).ok()?;
        let length = usize::try_from(u64::from_le_bytes(take(8)?.try_into().ok()?)).ok()?;
        program.objects.push((name, take(length)?));
        if padded {
            take(object_padding(length))?;
        }
    }
    Some(program)
}

/// Runs the image at `path` in this process, with `args`, the program name
/// first. A program that calls `exit` ends this process.
///
/// # Errors
/// Returns an error when `path` is not an image or loading fails.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn run_image(path: &Path, args: &[String]) -> Result<i32, String> {
    // Mapped, not read: the loader reads each object once. `write_image`
    // replaces images by renaming, so a running image's mapping stays valid.
    // SAFETY: flux never writes into an image file. `write_image` builds a
    // new file and renames it over the old one, and the mapping keeps the old
    // file, so the mapped bytes do not change while `image` is alive.
    let image = unsafe { keel_jit::MappedFile::open(path) }
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let program =
        parse(image.bytes()).ok_or_else(|| format!("{} is not a JIT image", path.display()))?;
    // `std::env::current_exe()` names the image, so a program that starts
    // itself again starts the image.
    let executable = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    load_and_run(&program.native, program.objects, args, Some(&executable))
}

/// The JIT runs on arm64 macOS only.
///
/// # Errors
/// Always.
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub fn run_image(_: &Path, _: &[String]) -> Result<i32, String> {
    Err("JIT images run only on arm64 macOS".into())
}

/// Loads `objects`, Mach-O object bytes that together define `main`, into a
/// new JIT image and calls `main` with `args`, the program name first. A
/// program that calls `exit` ends this process.
///
/// # Errors
/// Returns an error when a native library or the objects cannot be loaded.
pub fn run(
    objects: &[ObjectInput<'_>],
    native: &NativeLink,
    args: &[String],
) -> Result<i32, String> {
    load_and_run(
        native,
        objects
            .iter()
            .map(|object| (object.name.to_owned(), object.bytes))
            .collect(),
        args,
        None,
    )
}

/// Publishes an executable using a previously linked native debug library.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub struct NativeSplitLinker {
    entry: Vec<u8>,
    libraries: Vec<keel_link::Dylib>,
    sdk_version: u32,
    root_exports: Option<Vec<String>>,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl NativeSplitLinker {
    /// Reads the library's actual export trie and the SDK link interfaces.
    pub fn new(
        library: &Path,
        sdk: &Path,
        native: &NativeLink,
        root_exports: Option<Vec<String>>,
    ) -> Result<Self, String> {
        // SAFETY: the caller finished writing `library` before this call and
        // replaces it only by renaming, and `mapped` is dropped when this
        // function returns: `Dylib::from_macho` copies what it keeps.
        let mapped =
            unsafe { keel_jit::MappedFile::open(library) }.map_err(|error| error.to_string())?;
        let stable = keel_link::Dylib::from_macho(&library.to_string_lossy(), mapped.bytes())
            .map_err(|error| error.to_string())?;
        let mut resolved =
            crate::native::darwin_at(native, sdk.to_owned()).map_err(|error| error.to_string())?;
        resolved.dylibs.insert(0, stable);
        let entry = keel_asm::assemble_object(".text\n.globl _main\n_main:\n b _fent\n")
            .map_err(|error| error.to_string())?;
        Ok(Self {
            entry,
            libraries: resolved.dylibs,
            sdk_version: resolved.sdk_version,
            root_exports,
        })
    }

    /// Links and atomically installs the entry point and current edited object.
    pub fn write(&self, hot: &[u8], output: &Path) -> Result<(), String> {
        self.write_with_dependency(hot, None, output)
    }

    /// Link the entry and its optional private dependency in the same image.
    pub fn write_with_dependency(
        &self,
        hot: &[u8],
        dependency: Option<&[u8]>,
        output: &Path,
    ) -> Result<(), String> {
        self.write_with_dependencies(hot, dependency, output)
    }

    /// Link current private objects in their original link order.
    pub fn write_with_dependencies<'a>(
        &self,
        hot: &[u8],
        dependencies: impl IntoIterator<Item = &'a [u8]>,
        output: &Path,
    ) -> Result<(), String> {
        let mut inputs = vec![
            keel_link::Input {
                name: "entry.o",
                bytes: &self.entry,
            },
            keel_link::Input {
                name: "edit.o",
                bytes: hot,
            },
        ];
        inputs.extend(dependencies.into_iter().map(|bytes| keel_link::Input {
            name: "dependency.o",
            bytes,
        }));
        keel_link::link_signed(
            &inputs,
            keel_link::Options {
                dylibs: self.libraries.clone(),
                sdk_version: self.sdk_version,
                dead_strip: self.root_exports.is_some(),
                required_exports: self.root_exports.clone().unwrap_or_default(),
                ..keel_link::Options::default()
            },
            output,
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn load_and_run(
    native: &NativeLink,
    objects: Vec<(String, &[u8])>,
    args: &[String],
    executable: Option<&Path>,
) -> Result<i32, String> {
    let jit = keel_jit::Jit::new(keel_jit::Options::default())?;
    if executable.is_some() {
        jit.set_executable_path(executable)?;
    }
    for library in native.libraries.iter().filter(|l| !system(l)) {
        let name = library.name.as_str();
        match library.kind {
            NativeKind::Dylib => {
                jit.load_library(name, keel_jit::LibraryKind::Dylib, &native.search_paths)?;
            }
            NativeKind::Framework => {
                let paths = &native.framework_paths;
                jit.load_library(name, keel_jit::LibraryKind::Framework, paths)?;
            }
            NativeKind::Static => {
                let file = format!("lib{name}.a");
                let path = (native.search_paths.iter())
                    .map(|directory| directory.join(&file))
                    .find(|path| path.is_file())
                    .ok_or_else(|| format!("cannot find native library {file}"))?;
                let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                jit.add_archive(path.to_string_lossy(), bytes);
            }
        }
    }
    let units = objects
        .into_iter()
        .map(|(name, bytes)| keel_jit::Unit::MachO {
            name,
            bytes: bytes.into(),
        })
        .collect();
    jit.load(units)?;
    jit.run_main(args)
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn load_and_run(
    _: &NativeLink,
    _: Vec<(String, &[u8])>,
    _: &[String],
    _: Option<&Path>,
) -> Result<i32, String> {
    Err("--jit is only supported on arm64 macOS".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_images_start_through_their_interpreter() {
        let directory =
            std::env::temp_dir().join(format!("flux-jit-command-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let program = directory.join("program");
        let fluxc = std::path::Path::new("/bin/fluxc");
        super::write_image(&[], &Default::default(), fluxc, &program).unwrap();
        let command = super::command(&program);
        assert_eq!(command.get_program(), fluxc);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [super::EXEC_ARGUMENT.as_ref(), program.as_os_str()]
        );
        let long = format!("#!/{} {}\n", "x".repeat(600), super::EXEC_ARGUMENT);
        for other in [
            "",
            "#!",
            "#!/bin/sh\necho",
            "#!/bin/fluxc __jit-exec",
            &long,
        ] {
            std::fs::write(&program, other).unwrap();
            let command = super::command(&program);
            assert_eq!(command.get_program(), program.as_os_str());
            assert_eq!(command.get_args().len(), 0);
        }
        std::fs::remove_dir_all(&directory).unwrap();
        assert_eq!(super::command(&program).get_program(), program.as_os_str());
    }

    #[test]
    fn images_keep_their_objects() {
        let directory = std::env::temp_dir().join(format!("flux-jit-image-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let output = directory.join("program");
        let inputs = [
            crate::ObjectInput {
                name: "a-0",
                bytes: b"first",
            },
            crate::ObjectInput {
                name: "b",
                bytes: b"",
            },
        ];
        let library = |name, kind| flux_hir::NativeLibrary {
            name: flux_intern::Symbol::intern(name),
            kind,
        };
        let native = crate::NativeLink {
            libraries: vec![
                library("c", flux_hir::NativeKind::Dylib),
                library("z", flux_hir::NativeKind::Dylib),
                library("CoreFoundation", flux_hir::NativeKind::Framework),
            ],
            search_paths: vec!["/opt/lib".into()],
            ..Default::default()
        };
        let layout =
            super::Image::new(&inputs, &native, std::path::Path::new("/bin/fluxc")).unwrap();
        layout.write(&output).unwrap();
        let image = std::fs::read(&output).unwrap();
        assert_eq!(layout.parts().flatten().copied().collect::<Vec<_>>(), image);
        assert!(image.starts_with(b"#!/bin/fluxc __jit-exec\n"));
        let program = super::parse(&image).unwrap();
        // The system's libraries are loaded already.
        assert_eq!(program.native.libraries, native.libraries[1..]);
        assert_eq!(program.native.search_paths, native.search_paths);
        assert_eq!(
            program.objects,
            [
                ("a-0".to_owned(), &b"first"[..]),
                ("b".to_owned(), &b""[..])
            ]
        );
        let padded =
            super::Image::padded(&inputs, &native, std::path::Path::new("/bin/fluxc")).unwrap();
        padded.write(&output).unwrap();
        let padded = std::fs::read(&output).unwrap();
        assert_eq!(
            padded.len(),
            image.len() + super::OBJECT_ALIGNMENT - b"first".len()
        );
        assert_eq!(super::parse(&padded), Some(program));
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
