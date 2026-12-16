use dedoduro_cli::{Context, Dirs, Streams, SystemKeyring, XdgOpen, run};
use std::io::{self, IsTerminal};
use std::process::ExitCode;

fn main() -> ExitCode {
    let dirs = match Dirs::system() {
        Ok(dirs) => dirs,
        Err(error) => {
            eprintln!("dedo: cannot find the home folder: {error}");
            return ExitCode::FAILURE;
        }
    };
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(error) => {
            eprintln!("dedo: cannot read the current folder: {error}");
            return ExitCode::FAILURE;
        }
    };
    let context = Context {
        dirs: &dirs,
        store: &SystemKeyring,
        opener: &XdgOpen,
        cwd,
        interactive: io::stdin().is_terminal(),
    };
    let mut streams = Streams {
        stdin: &mut io::stdin().lock(),
        stdout: &mut io::stdout().lock(),
        stderr: &mut io::stderr().lock(),
    };
    ExitCode::from(run(std::env::args_os(), &context, &mut streams))
}
