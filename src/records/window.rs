//! The bytes an interval's scan reads, held from where the interval starts
//! on.

use std::io;

use crate::source::ByteSource;

/// Bytes read from the source, from `start` on.
pub(super) struct Window {
    start: u64,
    bytes: Vec<u8>,
}

impl Window {
    /// Nothing read yet, from `start` on.
    pub(super) fn new(start: u64) -> Window {
        Window {
            start,
            bytes: Vec::new(),
        }
    }

    pub(super) fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }

    /// Reads on up to `to`, or to where the source ends.
    pub(super) fn read_to<S: ByteSource + ?Sized>(
        &mut self,
        s: &S,
        to: u64,
    ) -> io::Result<()> {
        let end = self.end();
        let to = to.min(s.len());
        if to <= end {
            return Ok(());
        }
        let want = usize::try_from(to - end).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "range too large")
        })?;
        let held = self.bytes.len();
        self.bytes.resize(held + want, 0);
        let mut filled = 0;
        while filled < want {
            match s.read_at(
                end + filled as u64,
                &mut self.bytes[held + filled..],
            )? {
                0 => break,
                n => filled += n,
            }
        }
        self.bytes.truncate(held + filled);
        Ok(())
    }

    /// The bytes from `from` to `to` that were read.
    pub(super) fn slice(&self, from: u64, to: u64) -> &[u8] {
        let end = self.end();
        let at =
            |byte: u64| (byte.clamp(self.start, end) - self.start) as usize;
        &self.bytes[at(from)..at(to).max(at(from))]
    }
}
