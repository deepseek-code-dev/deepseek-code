#![cfg(unix)]
//! CPython in this process as `python3` and `python` for Bash scripts, for iOS,
//! where no program can be started. The library is loaded on first use. Every call gets an interpreter of its own, so
//! calls share no modules or state and can form a pipeline.

use std::ffi::{c_char, c_int, c_long, c_ulong, c_void, CString};
use std::fs::File;
use std::io::Write as _;
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use deepseek_code_core::tools::host_commands::{HostCall, HostCommand};

mod library;
pub use library::Library;

const DRIVER: &str = include_str!("driver.py");
/// Deep recursion in Python uses the stack of its thread.
const STACK: usize = 16 * 1024 * 1024;
/// How long an ended script may take to stop before it is left behind.
const GRACE: Duration = Duration::from_secs(3);

pub struct Files {
    pub library: PathBuf,
    pub home: PathBuf,
    /// Where `pip install` puts packages.
    pub packages: PathBuf,
    /// Where compiled modules are kept: the app's own files are read-only.
    pub cache: PathBuf,
}

type Object = *mut c_void;
type ThreadState = *mut c_void;

/// `PyInterpreterConfig`
#[repr(C)]
struct InterpreterConfig {
    use_main_obmalloc: c_int,
    allow_fork: c_int,
    allow_exec: c_int,
    allow_threads: c_int,
    allow_daemon_threads: c_int,
    check_multi_interp_extensions: c_int,
    gil: c_int,
}

/// `PyStatus`
#[repr(C)]
struct Status {
    kind: c_int,
    func: *const c_char,
    message: *const c_char,
    exit_code: c_int,
}

symbols!(Api {
    PyInitConfig_Create: fn() -> *mut c_void;
    PyInitConfig_Free: fn(*mut c_void);
    PyInitConfig_HasOption: fn(*mut c_void, *const c_char) -> c_int;
    PyInitConfig_SetStr: fn(*mut c_void, *const c_char, *const c_char) -> c_int;
    PyInitConfig_SetInt: fn(*mut c_void, *const c_char, i64) -> c_int;
    PyInitConfig_GetError: fn(*mut c_void, *mut *const c_char) -> c_int;
    Py_InitializeFromInitConfig: fn(*mut c_void) -> c_int;
    PyEval_SaveThread: fn() -> ThreadState;
    PyEval_RestoreThread: fn(ThreadState);
    PyGILState_Ensure: fn() -> c_int;
    PyGILState_Release: fn(c_int);
    PyThreadState_Get: fn() -> ThreadState;
    PyThreadState_Swap: fn(ThreadState) -> ThreadState;
    PyThreadState_GetInterpreter: fn(ThreadState) -> *mut c_void;
    PyThreadState_New: fn(*mut c_void) -> ThreadState;
    PyThreadState_Clear: fn(ThreadState);
    PyThreadState_DeleteCurrent: fn();
    PyThreadState_SetAsyncExc: fn(c_ulong, Object) -> c_int;
    PyThread_get_thread_ident: fn() -> c_ulong;
    Py_NewInterpreterFromConfig: fn(*mut ThreadState, *const InterpreterConfig) -> Status;
    Py_EndInterpreter: fn(ThreadState);
    PyRun_SimpleString: fn(*const c_char) -> c_int;
    PySys_GetObject: fn(*const c_char) -> Object;
    PyLong_AsLong: fn(Object) -> c_long;
    PyErr_Clear: fn();
});

struct Python {
    api: Api,
    /// The class `KeyboardInterrupt`.
    interrupt: Object,
}

unsafe impl Send for Python {}
unsafe impl Sync for Python {}

pub fn commands(files: Files) -> Vec<HostCommand> {
    let files = Arc::new(files);
    let about = "Python 3 with the standard library, run inside this app: `python3 FILE`, `-c`, `-m` and a script on standard input work. \
        `python3 -m pip install NAME` installs packages that are pure Python; others need a build for this system. \
        `subprocess`, `os.fork` and `multiprocessing` fail, as no program can be started.";
    let command = |name, about: String| {
        let files = files.clone();
        HostCommand { name, about, run: Box::new(move |call| run(&files, call)) }
    };
    vec![command("python3", about.into()), command("python", "The same as `python3`.".into())]
}

fn run(files: &Arc<Files>, call: HostCall<'_>) -> u8 {
    let name = call.name.to_owned();
    let mut complaint = call.stderr.try_clone().map(File::from).ok();
    let mut complain = |problem: &dyn std::fmt::Display| {
        if let Some(stderr) = &mut complaint {
            let _ = writeln!(stderr, "{name}: {problem}");
        }
        1
    };
    let python = match python(files) {
        Ok(python) => python,
        Err(error) => return complain(&error),
    };
    let fds = [&call.stdin, &call.stdout, &call.stderr].map(|fd| fd.as_raw_fd());
    let request = serde_json::json!({
        "args": call.args,
        "env": call.env,
        "cwd": call.cwd,
        "fds": fds,
        "packages": files.packages,
        "pip": bundled_pip(&files.home),
        "executable": executable(files),
    });
    // The driver's source has no other way in: `PyRun_SimpleString` takes only code.
    let hex: String = request.to_string().bytes().map(|byte| format!("{byte:02x}")).collect();
    let code = CString::new(format!("{DRIVER}\nmain(bytes.fromhex('{hex}'))\n")).expect("no NUL");
    let cwd = call.cwd.to_owned();
    let script = Arc::new(Script::default());
    let (done, finished) = mpsc::channel();
    let streams = Arc::new(Mutex::new(Some([call.stdin, call.stdout, call.stderr])));
    let started = std::thread::Builder::new().name("python3".into()).stack_size(STACK).spawn({
        let (script, streams) = (script.clone(), streams.clone());
        move || {
            let result = enter_directory(&cwd).and_then(|()| python.run(&code, &script));
            // Whoever reads the output waits for its end.
            drop(streams.lock().unwrap_or_else(|error| error.into_inner()).take());
            let _ = done.send(result);
        }
    });
    if let Err(error) = started {
        return complain(&error);
    }
    let mut ended: Option<Instant> = None;
    loop {
        match finished.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(status)) => return status,
            Ok(Err(error)) => return complain(&error),
            Err(mpsc::RecvTimeoutError::Disconnected) => return complain(&"stopped by an internal error"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if (call.ended)() {
            // It may catch the first one.
            script.interrupt(python);
            if ended.get_or_insert_with(Instant::now).elapsed() > GRACE {
                // Its thread stays, for example in a read that never ends, and
                // may still use the numbers. Nobody may wait for its output.
                if let Some(streams) = &*streams.lock().unwrap_or_else(|error| error.into_inner()) {
                    let _ = silence(streams);
                }
                return 143;
            }
        }
    }
}

/// The value of `sys.executable`. On iOS, Python looks for the frameworks of its
/// extension modules next to it, so there it has to be the app's own program.
fn executable(files: &Files) -> PathBuf {
    let app = cfg!(target_os = "ios").then(|| std::env::current_exe().ok()).flatten();
    app.unwrap_or_else(|| files.home.join("bin/python3"))
}

/// Points the descriptors at the null device, keeping their numbers.
fn silence(streams: &[OwnedFd]) -> std::io::Result<()> {
    let null = File::options().read(true).write(true).open("/dev/null")?;
    for stream in streams {
        if unsafe { libc::dup2(null.as_raw_fd(), stream.as_raw_fd()) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The `pip` that comes with Python, which runs from its archive.
fn bundled_pip(home: &Path) -> Option<PathBuf> {
    let lib = std::fs::read_dir(home.join("lib")).ok()?.flatten();
    lib.filter_map(|entry| std::fs::read_dir(entry.path().join("ensurepip/_bundled")).ok())
        .flat_map(|dir| dir.flatten())
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|extension| extension == "whl"))
}

/// Sets the working directory of this thread. That of the process stays.
fn enter_directory(dir: &Path) -> Result<()> {
    #[cfg(target_vendor = "apple")]
    let done = {
        extern "C" {
            fn pthread_chdir_np(path: *const c_char) -> c_int;
        }
        let path = CString::new(dir.as_os_str().as_encoded_bytes())?;
        unsafe { pthread_chdir_np(path.as_ptr()) == 0 }
    };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let done =
        unsafe { libc::unshare(libc::CLONE_FS) == 0 } && std::env::set_current_dir(dir).is_ok();
    if !done {
        bail!("cannot enter {}: {}", dir.display(), std::io::Error::last_os_error());
    }
    Ok(())
}

fn python(files: &Files) -> Result<&'static Python> {
    static PYTHON: OnceLock<Python> = OnceLock::new();
    static STARTING: Mutex<()> = Mutex::new(());
    if let Some(python) = PYTHON.get() {
        return Ok(python);
    }
    let _starting = STARTING.lock().unwrap_or_else(|error| error.into_inner());
    if PYTHON.get().is_none() {
        let python = Python::start(files)?;
        let _ = PYTHON.set(python);
    }
    Ok(PYTHON.get().expect("just set"))
}

/// The running script, to interrupt it from another thread.
#[derive(Default)]
struct Script {
    /// Held while the interpreter can end.
    interpreter: Mutex<usize>,
    thread: AtomicUsize,
}

impl Script {
    fn interrupt(&self, python: &Python) {
        // Taken while its thread waits for the GIL: the next round tries again.
        let Ok(interpreter) = self.interpreter.try_lock() else {
            return;
        };
        if *interpreter == 0 {
            return;
        }
        let api = &python.api;
        unsafe {
            let state = (api.PyThreadState_New)(*interpreter as *mut c_void);
            if state.is_null() {
                return;
            }
            (api.PyEval_RestoreThread)(state);
            let thread = self.thread.load(Ordering::Acquire) as c_ulong;
            (api.PyThreadState_SetAsyncExc)(thread, python.interrupt);
            (api.PyThreadState_Clear)(state);
            (api.PyThreadState_DeleteCurrent)();
        }
    }

    /// Without the GIL, or the thread that interrupts could never let go.
    fn set(&self, python: &Python, interpreter: *mut c_void) {
        let api = &python.api;
        unsafe {
            let state = (api.PyEval_SaveThread)();
            *self.interpreter.lock().unwrap_or_else(|error| error.into_inner()) = interpreter as usize;
            (api.PyEval_RestoreThread)(state);
        }
    }
}

impl Python {
    fn start(files: &Files) -> Result<Self> {
        let library = Library::open(&files.library)?;
        let api = Api::load(&library)?;
        let home = CString::new(files.home.as_os_str().as_encoded_bytes())?;
        let cache = CString::new(files.cache.as_os_str().as_encoded_bytes())?;
        unsafe {
            let config = (api.PyInitConfig_Create)();
            if config.is_null() {
                bail!("not enough memory");
            }
            let mut fine = (api.PyInitConfig_SetStr)(config, c"home".as_ptr(), home.as_ptr()) == 0;
            fine &= (api.PyInitConfig_SetStr)(config, c"pycache_prefix".as_ptr(), cache.as_ptr()) == 0;
            for (name, value) in [
                (c"utf8_mode", 1),
                (c"write_bytecode", 1),
                // iOS: print would go to the system log.
                (c"use_system_logger", 0),
            ] {
                if (api.PyInitConfig_HasOption)(config, name.as_ptr()) == 1 {
                    fine &= (api.PyInitConfig_SetInt)(config, name.as_ptr(), value) == 0;
                }
            }
            fine = fine && (api.Py_InitializeFromInitConfig)(config) == 0;
            let mut message = std::ptr::null();
            (api.PyInitConfig_GetError)(config, &mut message);
            let problem = text(message);
            (api.PyInitConfig_Free)(config);
            if !fine {
                bail!("Python did not start: {problem}");
            }
            let interrupt = *library.get::<*mut Object>(c"PyExc_KeyboardInterrupt")?;
            (api.PyEval_SaveThread)();
            Ok(Self { api, interrupt })
        }
    }

    /// Runs the code in a new interpreter on this thread.
    fn run(&self, code: &CString, script: &Script) -> Result<u8> {
        let api = &self.api;
        let config = InterpreterConfig {
            use_main_obmalloc: 1,
            allow_fork: 0,
            allow_exec: 0,
            allow_threads: 1,
            // They would still run when the interpreter ends.
            allow_daemon_threads: 0,
            // Shared GIL: also modules that know only one interpreter can load.
            check_multi_interp_extensions: 0,
            gil: 1,
        };
        unsafe {
            let gil = (api.PyGILState_Ensure)();
            let main = (api.PyThreadState_Get)();
            let mut state = std::ptr::null_mut();
            let status = (api.Py_NewInterpreterFromConfig)(&mut state, &config);
            if status.kind != 0 || state.is_null() {
                (api.PyThreadState_Swap)(main);
                (api.PyGILState_Release)(gil);
                bail!("Python did not start: {}", text(status.message));
            }
            script.thread.store((api.PyThread_get_thread_ident)() as usize, Ordering::Release);
            script.set(self, (api.PyThreadState_GetInterpreter)(state));
            let failed = (api.PyRun_SimpleString)(code.as_ptr()) != 0;
            let object = (api.PySys_GetObject)(c"exit_status_".as_ptr());
            let status = match object.is_null() {
                true => 1,
                false => (api.PyLong_AsLong)(object),
            };
            (api.PyErr_Clear)();
            script.set(self, std::ptr::null_mut());
            // Waits for the threads that the script started.
            (api.Py_EndInterpreter)(state);
            (api.PyThreadState_Swap)(main);
            (api.PyGILState_Release)(gil);
            Ok(if failed && status == 0 { 1 } else { status as u8 })
        }
    }
}

unsafe fn text(text: *const c_char) -> String {
    match text.is_null() {
        true => anyhow!("unknown error").to_string(),
        false => std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned(),
    }
}
