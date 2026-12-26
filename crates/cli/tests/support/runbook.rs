use crate::support::{Outcome, Sandbox, Server, server_with};
use dedoduro_cli::Terminal;
use std::io::{self, Cursor};

pub struct Quiet;

impl Terminal for Quiet {
    fn discard_input(&self) -> io::Result<()> {
        Ok(())
    }
}

pub fn server_without_storage() -> Option<Server> {
    server_with(None)
}

pub fn run_interactive(sandbox: &Sandbox, arguments: &[&str], stdin: &str) -> Outcome {
    let mut input = Cursor::new(stdin.as_bytes().to_vec());
    sandbox.execute(sandbox.store.clone(), arguments, &mut input, Some(&Quiet))
}
