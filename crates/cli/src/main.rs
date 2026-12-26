use dedoduro_cli::{
    Context, Dirs, NotifySend, Services, Streams, SystemClock, SystemKeyring, SystemSystemctl,
    SystemdTimers, Terminal, XdgOpen, run,
};
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

fn main() -> ExitCode {
    let hook = std::env::args_os()
        .nth(1)
        .is_some_and(|word| word == "hook");
    let dirs = match Dirs::system() {
        Ok(dirs) => dirs,
        Err(_) if hook => Dirs::unavailable(),
        Err(error) => {
            eprintln!("dedo: cannot find the home folder: {error}");
            return ExitCode::FAILURE;
        }
    };
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(_) if hook => PathBuf::new(),
        Err(error) => {
            eprintln!("dedo: cannot read the current folder: {error}");
            return ExitCode::FAILURE;
        }
    };
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(_) if hook => PathBuf::new(),
        Err(error) => {
            eprintln!("dedo: cannot find the dedo executable: {error}");
            return ExitCode::FAILURE;
        }
    };
    let timers = SystemdTimers::from_environment(executable.clone());
    let services = Services {
        timers: &timers,
        desktop: &NotifySend,
        systemctl: &SystemSystemctl,
        clock: &SystemClock,
        executable,
    };
    let stdin = io::stdin();
    let context = Context {
        dirs: &dirs,
        store: Arc::new(SystemKeyring),
        opener: &XdgOpen,
        notify: &services,
        cwd,
        terminal: stdin.is_terminal().then_some(&stdin as &dyn Terminal),
    };
    let mut streams = Streams {
        stdin: &mut stdin.lock(),
        stdout: &mut io::stdout().lock(),
        stderr: &mut io::stderr().lock(),
    };
    ExitCode::from(run(std::env::args_os(), &context, &mut streams))
}
