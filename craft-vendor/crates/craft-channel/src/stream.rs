//! Blocking I/O over a byte stream: a child's stdout for the host, stdin for the add-in.

use std::io::{self, Read, Write};

use thiserror::Error;

use crate::frame::{Decoder, Event, FrameError, Limits};
use crate::outbox::Outbox;

#[derive(Debug, Error)]
pub enum ReadError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Frame(#[from] FrameError),
}

pub struct FrameReader<R> {
    inner: R,
    decoder: Decoder,
    scratch: Vec<u8>,
}

impl<R: Read> FrameReader<R> {
    pub fn new(inner: R, limits: Limits) -> Self {
        Self { inner, decoder: Decoder::new(limits), scratch: vec![0; 64 << 10] }
    }

    pub fn set_limits(&mut self, limits: Limits) {
        self.decoder.set_limits(limits);
    }

    /// After a framing error: the first bytes of the frame that failed.
    pub fn failed_at(&self) -> &[u8] {
        self.decoder.failed_at()
    }

    /// The next event; `None` when the stream ended cleanly between frames.
    pub fn next_event(&mut self) -> Result<Option<Event>, ReadError> {
        loop {
            if let Some(e) = self.decoder.next_event()? {
                return Ok(Some(e));
            }
            let n = match self.inner.read(&mut self.scratch) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            if n == 0 {
                self.decoder.finish()?;
                return Ok(None);
            }
            self.decoder.push(self.scratch.get(..n).unwrap_or_default());
        }
    }
}

/// Writes one frame from the outbox; false when it was empty.
pub fn write_next(outbox: &mut Outbox, out: &mut impl Write) -> io::Result<bool> {
    let Some(frame) = outbox.next_frame() else { return Ok(false) };
    out.write_all(&frame)?;
    out.flush()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbox::Priority;

    #[test]
    fn writes_then_reads_back() {
        let mut o = Outbox::new(Limits::default());
        o.send_message(b"{}", Priority::Normal).unwrap();
        let id = o.send_buffer(vec![5; 3 << 20]).unwrap();
        let mut wire = Vec::new();
        while write_next(&mut o, &mut wire).unwrap() {}
        let mut r = FrameReader::new(wire.as_slice(), Limits::default());
        assert_eq!(r.next_event().unwrap(), Some(Event::Message(b"{}".to_vec())));
        assert_eq!(r.next_event().unwrap(), Some(Event::Buffer { id, data: vec![5; 3 << 20] }));
        assert_eq!(r.next_event().unwrap(), None);
    }

    #[test]
    fn eof_inside_a_frame_is_an_error() {
        let mut r = FrameReader::new(&[1u8, 10, 0, 0, 0, b'{'][..], Limits::default());
        assert!(matches!(r.next_event(), Err(ReadError::Frame(FrameError::Truncated { pending: 6 }))));
    }

    #[test]
    fn io_errors_pass_through() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "gone"))
            }
        }
        let mut r = FrameReader::new(Broken, Limits::default());
        assert!(matches!(r.next_event(), Err(ReadError::Io(e)) if e.kind() == io::ErrorKind::BrokenPipe));
    }
}
