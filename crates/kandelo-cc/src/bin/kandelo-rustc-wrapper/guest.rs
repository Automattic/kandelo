//! The guest's half of a native rustc.

use kandelo_cc::delegate::client::{Event, Session};
use kandelo_cc::delegate::rustc::{self, Messages, message};
use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr, OsString, c_char, c_int, c_void};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// As much as rustc gives the thread it runs macros on.
const MACRO_STACK_BYTES: usize = 8 << 20;

const RTLD_LAZY: c_int = 1;

unsafe extern "C" {
    fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

/// The program `rustc` names, as a shell would find it.
fn find(rustc: &OsStr) -> Option<PathBuf> {
    let found = if Path::new(rustc).components().count() > 1 {
        PathBuf::from(rustc)
    } else {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(rustc))
            .find(|path| path.is_file())?
    };
    std::fs::canonicalize(found).ok()
}

/// The native compiler's exit status; `None` to run the guest's instead.
pub fn run_natively(rustc: &OsStr, args: &[OsString]) -> Option<i32> {
    let compiler = find(rustc)?;
    // Cargo also runs clippy-driver this way, which is another compiler.
    if compiler.file_name()? != "rustc" {
        return None;
    }
    let args = args
        .iter()
        .map(|arg| Some(arg.to_str()?.to_string()))
        .collect::<Option<Vec<_>>>()?;
    let session = Session::start(rustc::WRAPPER, &args, &[("rustc", compiler.to_str()?)])?;
    let mut guest = Guest {
        session,
        messages: Messages::default(),
        libraries: HashMap::new(),
    };
    Some(match guest.receive() {
        Err(status) => status,
        // Most runs need nothing more. The others get a thread for the rest
        // of the run, since a macro needs more stack than this one has.
        Ok(first) => on_thread(&mut guest, |guest| {
            let mut next = first;
            loop {
                if let Err(status) = guest.serve(next) {
                    return status;
                }
                match guest.receive() {
                    Ok(message) => next = message,
                    Err(status) => return status,
                }
            }
        }),
    })
}

fn on_thread<T: Send>(guest: &mut Guest, work: impl FnOnce(&mut Guest) -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(MACRO_STACK_BYTES)
            .spawn_scoped(scope, move || work(guest))
            .expect("cannot start a thread for procedural macros")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

struct Guest {
    session: Session,
    messages: Messages,
    /// The macro libraries this process has loaded, by path.
    libraries: HashMap<Vec<u8>, usize>,
}

impl Guest {
    /// The compiler's next message, or its exit status once it has ended.
    fn receive(&mut self) -> Result<(u8, Vec<u8>), i32> {
        loop {
            if let Some(message) = self.messages.next() {
                return Ok(message);
            }
            match self.session.next() {
                Event::Exit(status) => return Err(status),
                Event::Request(bytes) => self.messages.add(&bytes),
            }
        }
    }

    /// A connection that fails here is reported by the next `receive`.
    fn send(&mut self, kind: u8, body: &[u8]) {
        let _ = self.session.answer(&rustc::encode_message(kind, body));
    }

    fn serve(&mut self, (kind, body): (u8, Vec<u8>)) -> Result<(), i32> {
        match kind {
            message::RUN_MACRO => match self.run_macro(&body) {
                Ok(output) => self.send(message::DONE, &output),
                Err(reason) => self.send(message::FAILED, reason.as_bytes()),
            },
            message::RUN_PROGRAM => {
                let ended = self.run_program(&body);
                self.send(message::ENDED, &ended);
            }
            _ => {
                eprintln!(
                    "{}: unknown request {kind} from the native rustc",
                    rustc::WRAPPER
                );
                return Err(1);
            }
        }
        Ok(())
    }

    fn run_program(&mut self, body: &[u8]) -> Vec<u8> {
        let output = self.session.without_forwarding(|| {
            let wanted = rustc::decode_program(body).map_err(std::io::Error::other)?;
            let mut command = Command::new(&wanted.program);
            command.args(&wanted.args).envs(wanted.set);
            for name in &wanted.remove {
                command.env_remove(name);
            }
            command.stdin(Stdio::inherit()).output()
        });
        let (how, number, stdout, stderr) = match output {
            Ok(output) => match output.status.signal() {
                Some(signal) => (1, signal, output.stdout, output.stderr),
                None => (
                    0,
                    output.status.code().unwrap_or(1),
                    output.stdout,
                    output.stderr,
                ),
            },
            Err(error) => (
                2,
                error.raw_os_error().unwrap_or(EIO),
                Vec::new(),
                error.to_string().into_bytes(),
            ),
        };
        let mut ended = vec![how];
        ended.extend((number as u32).to_le_bytes());
        ended.extend((stdout.len() as u32).to_le_bytes());
        ended.extend(stdout);
        ended.extend(stderr);
        ended
    }

    fn library(&mut self, path: &[u8]) -> Result<*mut c_void, String> {
        if let Some(&library) = self.libraries.get(path) {
            return Ok(library as *mut c_void);
        }
        let name = CString::new(path).map_err(|error| error.to_string())?;
        // SAFETY: loading a macro library runs its initializers, as it does
        // in the guest's rustc. dlerror follows a failed call of this thread,
        // the only one that runs.
        let library = unsafe {
            let library = dlopen(name.as_ptr(), RTLD_LAZY);
            if library.is_null() {
                return Err(CStr::from_ptr(dlerror()).to_string_lossy().into_owned());
            }
            library
        };
        self.libraries.insert(path.to_vec(), library as usize);
        Ok(library)
    }

    fn run_macro(&mut self, body: &[u8]) -> Result<Vec<u8>, String> {
        let mut rest = body;
        let mut take = |length: usize| {
            let (taken, after) = rest
                .split_at_checked(length)
                .ok_or("a malformed macro request")?;
            rest = after;
            Ok::<_, String>(taken)
        };
        let number = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().unwrap()) as usize;
        let length = number(take(4)?);
        let path = take(length)?;
        let length = number(take(4)?);
        let symbol = CString::new(take(length)?).map_err(|error| error.to_string())?;
        let index = number(take(4)?);
        let force_show_panics = take(1)?[0] != 0;
        let library = self.library(path)?;
        // SAFETY: `library` is open.
        let macros = unsafe { dlsym(library, symbol.as_ptr()) } as *const &[bridge::Macro];
        if macros.is_null() {
            return Err(format!(
                "{} has no {}",
                String::from_utf8_lossy(path),
                symbol.to_string_lossy()
            ));
        }
        // SAFETY: the symbol holds the library's list of macros, as rustc
        // itself reads it (`rustc_metadata::host_dylib`).
        let run = *unsafe { *macros }
            .get(index)
            .ok_or_else(|| format!("{} has no macro {index}", symbol.to_string_lossy()))?;
        let config = bridge::BridgeConfig {
            input: bridge::Buffer::new(rest.to_vec()),
            dispatch: bridge::Closure {
                call: dispatch,
                env: (self as *mut Guest).cast(),
            },
            force_show_panics,
        };
        Ok(run(config).into_bytes())
    }
}

/// For a failure that has no number of its own.
const EIO: i32 = 5;

/// Answer the running macro's call, which the compiler does.
extern "C" fn dispatch(guest: *mut c_void, call: bridge::Buffer) -> bridge::Buffer {
    // SAFETY: `run_macro` passed its own exclusive reference, and waits for
    // the macro that makes this call.
    let guest = unsafe { &mut *guest.cast::<Guest>() };
    guest.send(message::CALL, &call.into_bytes());
    loop {
        match guest.receive() {
            Ok((message::REPLY, reply)) => return bridge::Buffer::new(reply),
            // To answer, the compiler needs another macro. A library keeps
            // its running macro's state in the thread, so that one gets a
            // thread of its own, as in rustc.
            Ok(nested) => {
                if let Err(status) = on_thread(guest, move |guest| guest.serve(nested)) {
                    std::process::exit(status);
                }
            }
            // The compiler ended, and nobody waits for the macro.
            Err(status) => std::process::exit(status),
        }
    }
}

/// The types a compiler and a macro library share, which
/// `proc_macro::bridge` in Rust's standard library declares `repr(C)` and
/// keeps private. The compiler checks that the guest's standard library is
/// its own release, and this layout is the one that release has
/// (docs/sdk-guide.md, "Running rustc natively").
mod bridge {
    use super::c_void;

    pub type Macro = extern "C" fn(BridgeConfig) -> Buffer;

    #[repr(C)]
    pub struct BridgeConfig {
        pub input: Buffer,
        pub dispatch: Closure,
        pub force_show_panics: bool,
    }

    #[repr(C)]
    pub struct Closure {
        pub call: extern "C" fn(*mut c_void, Buffer) -> Buffer,
        pub env: *mut c_void,
    }

    /// Bytes with the functions of whoever allocated them.
    #[repr(C)]
    pub struct Buffer {
        data: *mut u8,
        len: usize,
        capacity: usize,
        reserve: extern "C" fn(Buffer, usize) -> Buffer,
        drop: extern "C" fn(Buffer),
    }

    impl Buffer {
        pub fn new(bytes: Vec<u8>) -> Buffer {
            extern "C" fn reserve(buffer: Buffer, more: usize) -> Buffer {
                // SAFETY: only `Buffer::new` names this function, for a
                // vector of this program.
                let mut bytes =
                    unsafe { Vec::from_raw_parts(buffer.data, buffer.len, buffer.capacity) };
                bytes.reserve(more);
                Buffer::new(bytes)
            }
            extern "C" fn drop(buffer: Buffer) {
                // SAFETY: as above.
                unsafe { Vec::from_raw_parts(buffer.data, buffer.len, buffer.capacity) };
            }
            let mut bytes = std::mem::ManuallyDrop::new(bytes);
            Buffer {
                data: bytes.as_mut_ptr(),
                len: bytes.len(),
                capacity: bytes.capacity(),
                reserve,
                drop,
            }
        }

        pub fn into_bytes(self) -> Vec<u8> {
            // SAFETY: a buffer holds `len` bytes at `data`, and its own
            // function frees them.
            let bytes = unsafe { std::slice::from_raw_parts(self.data, self.len) }.to_vec();
            (self.drop)(self);
            bytes
        }
    }
}
