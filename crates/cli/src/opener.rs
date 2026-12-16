use std::io;
use std::process::{Command, Stdio};

pub trait Opener {
    fn open(&self, url: &str) -> io::Result<()>;
}

pub struct XdgOpen;

impl Opener for XdgOpen {
    fn open(&self, url: &str) -> io::Result<()> {
        Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(drop)
    }
}
