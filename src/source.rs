//! Where the bytes of a table come from: anything that reads at an offset.

use std::io;
use std::rc::Rc;
use std::sync::Arc;
#[cfg(any(unix, windows))]
use std::{fs::File, path::Path};

/// Bytes read at an offset: a file ([`FileSource`]), bytes in memory (`[u8]`,
/// `Vec<u8>`), or a source of your own, such as a file read through a cache
/// or a pipe kept as it arrives. Records are read through it a piece at a
/// time, so a source of any size is never read whole.
///
/// It is implemented for references, [`Box`], [`Arc`] and [`Rc`] of a source,
/// so a walker can share a source with the rest of a program: across threads
/// through an `Arc`, on one thread through an `Rc`. A walker is [`Send`] and
/// [`Sync`] when its source is.
///
/// ```
/// use std::io;
///
/// use csvwalker::ByteSource;
///
/// /// The same row over and over, as long as asked: a source of any size,
/// /// in no memory.
/// struct Repeated {
///     row: &'static [u8],
///     len: u64,
/// }
///
/// impl ByteSource for Repeated {
///     fn len(&self) -> u64 {
///         self.len
///     }
///
///     fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
///         let left = self.len.saturating_sub(offset);
///         let n =
///             buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
///         for (i, byte) in buf[..n].iter_mut().enumerate() {
///             *byte = self.row
///                 [((offset + i as u64) % self.row.len() as u64) as usize];
///         }
///         Ok(n)
///     }
/// }
///
/// let source = Repeated {
///     row: b"sensor-7,21.5\n",
///     len: 10 << 30,
/// };
/// let walker =
///     csvwalker::CsvWalker::new(source, csvwalker::Separator::COMMA);
/// // The record halfway through 10 GiB, found reading about 64 KiB of it.
/// let middle = walker.start_at_fraction(0.5)?.unwrap();
/// assert_eq!(middle % 14, 0);
/// # Ok::<(), io::Error>(())
/// ```
///
/// Bytes in memory shared on one thread, the walker reading them through an
/// `Rc`:
///
/// ```
/// use std::rc::Rc;
///
/// use csvwalker::{CsvWalker, Separator};
///
/// let bytes: Rc<[u8]> = Rc::from(&b"id,name\n1,lamp\n2,kettle\n"[..]);
/// let walker = CsvWalker::new(Rc::clone(&bytes), Separator::COMMA);
/// assert_eq!(walker.last()?, Some(15));
/// assert_eq!(bytes.len(), 24);
/// # Ok::<(), std::io::Error>(())
/// ```
pub trait ByteSource {
    /// The length in bytes, as of now. A source may grow, and say so here;
    /// when one shrinks or is written anew,
    /// [`reset`](crate::CsvWalker::reset) the walkers reading it.
    fn len(&self) -> u64;

    /// Whether the source holds no bytes, as of now.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads up to `buf.len()` bytes at `offset` into `buf`, and gives how
    /// many it read: 0 is the end of the bytes, while a read of fewer is read
    /// on from where it stopped. It is called from any thread a walker is
    /// used on, several at once, so it reads at the offset given without
    /// moving a shared position.
    ///
    /// # Errors
    ///
    /// When the bytes can't be read: the walker's call that read them fails
    /// with the error.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// Reads as [`read_at`](Self::read_at) does, for
    /// [`walk`](crate::CsvWalker::walk), a megabyte at a time from the start
    /// to the end: a source that keeps the bytes read lately in a cache reads
    /// around it here, so the walk doesn't push out the records being looked
    /// at. Unless implemented, it is `read_at`.
    ///
    /// # Errors
    ///
    /// When the bytes can't be read: the walk fails with the error.
    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.read_at(offset, buf)
    }

    /// Whether every byte the source will ever hold is there: false while a
    /// pipe is still arriving or a file is still being written, for
    /// [`read_head`](crate::read_head) to tell whether the first rows reach
    /// the end for good. Unless implemented, true.
    fn is_complete(&self) -> bool {
        true
    }
}

/// A source behind a reference or a pointer reads as the source itself.
macro_rules! through_pointers {
    ($($pointer:ty),*) => {$(
        impl<T: ByteSource + ?Sized> ByteSource for $pointer {
            fn len(&self) -> u64 {
                (**self).len()
            }

            fn is_empty(&self) -> bool {
                (**self).is_empty()
            }

            fn read_at(
                &self,
                offset: u64,
                buf: &mut [u8],
            ) -> io::Result<usize> {
                (**self).read_at(offset, buf)
            }

            fn read_bulk(
                &self,
                offset: u64,
                buf: &mut [u8],
            ) -> io::Result<usize> {
                (**self).read_bulk(offset, buf)
            }

            fn is_complete(&self) -> bool {
                (**self).is_complete()
            }
        }
    )*};
}

through_pointers!(&T, Arc<T>, Box<T>, Rc<T>);

/// Bytes in memory read as they are.
impl ByteSource for [u8] {
    fn len(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let at = usize::try_from(offset)
            .map_or(self.len(), |at| at.min(self.len()));
        let n = buf.len().min(self.len() - at);
        buf[..n].copy_from_slice(&self[at..at + n]);
        Ok(n)
    }
}

/// Bytes in memory read as they are.
impl ByteSource for Vec<u8> {
    fn len(&self) -> u64 {
        self.as_slice().len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.as_slice().read_at(offset, buf)
    }
}

/// A file read at an offset, each read on its own: nothing is read ahead or
/// kept, and reads from several threads at once don't get in each other's
/// way. On Unix and Windows.
///
/// Its length is taken when it is opened, as asking the system for it at
/// every step would cost a call each: bytes written to the file after that
/// are not read, and a file cut short meanwhile ends early, which a walk or a
/// record read through it says ([`io::ErrorKind::UnexpectedEof`]). A file
/// that grows while it is read needs a source that says so, its length taken
/// anew as the caller sees fit. A pipe or a device, whose length the system
/// doesn't tell, reads as empty.
#[cfg(any(unix, windows))]
#[derive(Debug)]
pub struct FileSource {
    file: File,
    len: u64,
}

#[cfg(any(unix, windows))]
impl FileSource {
    /// Opens the file at `path` for reading.
    ///
    /// # Errors
    ///
    /// When the file can't be opened, or its length can't be read.
    pub fn open(path: impl AsRef<Path>) -> io::Result<FileSource> {
        FileSource::new(File::open(path)?)
    }

    /// `file` as a source, from its first byte to its length as of now.
    ///
    /// # Errors
    ///
    /// When the file's length can't be read.
    pub fn new(file: File) -> io::Result<FileSource> {
        let len = file.metadata()?.len();
        Ok(FileSource { file, len })
    }

    /// The file read.
    #[must_use]
    pub fn file(&self) -> &File {
        &self.file
    }

    /// Gives back the file read. Its own position is where it was: reads go
    /// at offsets and never move it.
    #[must_use]
    pub fn into_file(self) -> File {
        self.file
    }
}

#[cfg(any(unix, windows))]
impl ByteSource for FileSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.len.saturating_sub(offset);
        let want = usize::try_from(left)
            .map_or(buf.len(), |left| left.min(buf.len()));
        let buf = &mut buf[..want];
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            #[cfg(unix)]
            let read =
                std::os::unix::fs::FileExt::read_at(&self.file, buf, offset);
            #[cfg(windows)]
            let read = std::os::windows::fs::FileExt::seek_read(
                &self.file, buf, offset,
            );
            match read {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                read => return read,
            }
        }
    }
}

/// Fills `buf` from `offset` of `s`, until it is full or the source ends; the
/// bytes read.
pub(crate) fn read_full<S: ByteSource + ?Sized>(
    s: &S,
    offset: u64,
    buf: &mut [u8],
) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match s.read_at(offset + filled as u64, &mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}
