//! Operating system support for supervision, integration and accounting.

use std::io;
use std::process::{Command, Stdio};

pub enum Input {
    Closed,
    Piped,
}

impl Input {
    fn attach(self, command: &mut Command) -> io::Result<Option<io::PipeWriter>> {
        match self {
            Self::Closed => {
                command.stdin(Stdio::null());
                Ok(None)
            }
            Self::Piped => {
                let (reader, writer) = io::pipe()?;
                command.stdin(reader);
                Ok(Some(writer))
            }
        }
    }
}

#[cfg(unix)]
mod session;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{
    Child, current_uid, empty_accounting, exit_signal, link_count, open_private_lock_in_dir,
    open_readonly_regular_in_dir, same_open_file, spawn,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    Child, empty_accounting, exit_signal, link_count, open_private_lock_in_dir,
    open_readonly_regular_in_dir, same_open_file, spawn,
};
