//! Signals that the main loop handles, instead of being interrupted by them.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};

use nix::sys::signal::{SigSet, Signal};
use nix::sys::signalfd::{SfdFlags, SignalFd};

/// The error of something that didn't finish because the user or the system asked btdu to stop.
pub fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "interrupted")
}

/// Keeps some signals from this process, and from those that it starts, until this is dropped.
pub struct Signals {
    incoming: SignalFd,
    /// Which signals were blocked before.
    before: SigSet,
}

impl Signals {
    /// Starts to catch SIGINT and SIGTERM, which ask btdu to stop, and SIGWINCH, which says that
    /// the size of the terminal has changed. Call this before starting threads.
    pub fn catch() -> io::Result<Signals> {
        let signals = SigSet::from_iter([Signal::SIGINT, Signal::SIGTERM, Signal::SIGWINCH]);
        let incoming = SignalFd::with_flags(&signals, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC)?;
        let before = signals.thread_swap_mask(nix::sys::signal::SigmaskHow::SIG_BLOCK)?;
        Ok(Signals { incoming, before })
    }

    /// Becomes readable when a signal arrives.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.incoming.as_fd()
    }

    /// Takes a signal that has arrived, or returns None if there isn't any.
    pub fn next(&self) -> io::Result<Option<Signal>> {
        let signal = self.incoming.read_signal()?;
        Ok(signal.map(|signal| Signal::try_from(signal.ssi_signo as i32).expect("it is one of those above")))
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        self.before.thread_set_mask().expect("this mask was already valid before");
    }
}

#[cfg(test)]
mod tests {
    use nix::sys::signal::raise;

    use super::*;

    #[test]
    fn signals_wait_until_they_are_taken() {
        let signals = Signals::catch().unwrap();
        assert_eq!(signals.next().unwrap(), None);
        // This sends them to this thread only
        raise(Signal::SIGTERM).unwrap();
        raise(Signal::SIGWINCH).unwrap();
        let mut taken = [signals.next().unwrap(), signals.next().unwrap()];
        taken.sort();
        assert_eq!(taken, [Some(Signal::SIGTERM), Some(Signal::SIGWINCH)]);
        assert_eq!(signals.next().unwrap(), None);
        drop(signals);
        assert!(!SigSet::thread_get_mask().unwrap().contains(Signal::SIGTERM));
    }
}
