use rustix::termios::{QueueSelector, tcflush};
use std::io;
use std::os::fd::AsFd;

pub trait Terminal {
    fn discard_input(&self) -> io::Result<()>;
}

impl<F: AsFd> Terminal for F {
    fn discard_input(&self) -> io::Result<()> {
        Ok(tcflush(self, QueueSelector::IFlush)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::pty::{OpenptFlags, grantpt, ioctl_tiocgptpeer, openpt, unlockpt};
    use std::fs::File;
    use std::io::{BufRead, BufReader, Write};

    fn line(from: &File) -> String {
        let mut line = String::new();
        BufReader::new(from).read_line(&mut line).unwrap();
        line
    }

    #[test]
    fn discards_the_lines_typed_and_not_yet_read() {
        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY;
        let master = openpt(flags).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let terminal = File::from(ioctl_tiocgptpeer(&master, flags).unwrap());
        let mut keyboard = File::from(master);
        keyboard.write_all(b"typed ahead\n").unwrap();
        line(&keyboard);

        terminal.discard_input().unwrap();
        keyboard.write_all(b"answer\n").unwrap();

        assert_eq!(line(&terminal), "answer\n");
    }
}
