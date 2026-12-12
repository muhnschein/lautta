// SPDX-License-Identifier: LGPL-2.1-or-later

use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use std::io::{self, BufRead, BufReader, Read};

struct Source<R> {
    inner: BufReader<R>,
    failed: Option<io::Error>,
}

impl<R: Read> Read for Source<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf).map_err(|err| {
            let kind = err.kind();
            if kind != io::ErrorKind::Interrupted {
                self.failed = Some(err);
            }
            kind.into()
        })
    }
}

pub struct ZstdReader<R> {
    source: Source<R>,
    frame: FrameDecoder,
    in_frame: bool,
}

impl<R: Read> ZstdReader<R> {
    pub fn new(input: R) -> ZstdReader<R> {
        ZstdReader {
            source: Source {
                inner: BufReader::new(input),
                failed: None,
            },
            frame: FrameDecoder::new(),
            in_frame: false,
        }
    }

    fn failure(&mut self, err: FrameDecoderError) -> io::Error {
        match self.source.failed.take() {
            Some(read_error) => read_error,
            None if matches!(err, FrameDecoderError::WindowSizeTooBig { .. }) => {
                io::Error::new(io::ErrorKind::OutOfMemory, err)
            }
            None => io::Error::new(io::ErrorKind::InvalidData, err),
        }
    }

    fn skip(&mut self, length: u32) -> io::Result<()> {
        let length = u64::from(length);
        let skipped = io::copy(&mut (&mut self.source.inner).take(length), &mut io::sink())?;
        if skipped < length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zstd skippable frame is cut short",
            ));
        }
        Ok(())
    }

    fn next_frame(&mut self) -> io::Result<bool> {
        loop {
            if self.source.inner.fill_buf()?.is_empty() {
                return Ok(false);
            }
            match self.frame.init(&mut self.source) {
                Ok(()) => return Ok(true),
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    length,
                    ..
                })) => self.skip(length)?,
                Err(err) => return Err(self.failure(err)),
            }
        }
    }

    fn checksum_matches(&self) -> bool {
        match (
            self.frame.get_checksum_from_data(),
            self.frame.get_calculated_checksum(),
        ) {
            (Some(stored), Some(seen)) => stored == seen,
            _ => true,
        }
    }
}

impl<R: Read> Read for ZstdReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if !self.in_frame {
                if !self.next_frame()? {
                    return Ok(0);
                }
                self.in_frame = true;
            }
            while self.frame.can_collect() == 0 && !self.frame.is_finished() {
                if let Err(err) = self
                    .frame
                    .decode_blocks(&mut self.source, BlockDecodingStrategy::UptoBlocks(1))
                {
                    return Err(self.failure(err));
                }
            }
            let n = self.frame.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            if !self.checksum_matches() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "zstd checksum does not match",
                ));
            }
            self.in_frame = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ZstdReader;
    use crate::error::{Error, ErrorKind};
    use crate::provider::archive::blocks::from_io;
    use ruzstd::encoding::{compress_to_vec, CompressionLevel};
    use std::io::{self, Read};

    const TWO_FRAMES_WITH_CHECKSUMS: &[u8] = include_bytes!("../../../tests/fixtures/hello.tar.zst");

    fn frame(data: &[u8]) -> Vec<u8> {
        compress_to_vec(data, CompressionLevel::Fastest)
    }

    fn skippable(payload: &[u8]) -> Vec<u8> {
        let mut out = 0x184d_2a50_u32.to_le_bytes().to_vec();
        out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn unpack(packed: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        ZstdReader::new(packed).read_to_end(&mut out)?;
        Ok(out)
    }

    fn kind_of(packed: &[u8]) -> Option<io::ErrorKind> {
        unpack(packed).err().map(|e| e.kind())
    }

    #[test]
    fn frames_in_a_row_unpack_as_one_stream_and_skippable_frames_add_nothing() {
        let first = vec![7u8; 300_000];
        let mut packed = skippable(b"note");
        packed.extend(frame(&first));
        packed.extend(skippable(b""));
        packed.extend(frame(b"second"));
        packed.extend(skippable(b"end"));
        let mut want = first;
        want.extend_from_slice(b"second");
        assert_eq!(unpack(&packed).unwrap(), want);
    }

    #[test]
    fn empty_input_unpacks_to_nothing() {
        assert_eq!(unpack(b"").unwrap(), b"");
    }

    #[test]
    fn a_frame_cut_short_is_invalid_data() {
        let packed = frame(&vec![7u8; 300_000]);
        assert_eq!(
            kind_of(&packed[..packed.len() - 3]),
            Some(io::ErrorKind::InvalidData)
        );
    }

    #[test]
    fn a_skippable_frame_cut_short_is_invalid_data() {
        let mut packed = frame(b"data");
        packed.extend(skippable(b"four"));
        assert_eq!(
            kind_of(&packed[..packed.len() - 1]),
            Some(io::ErrorKind::InvalidData)
        );
    }

    #[test]
    fn bytes_that_are_no_frame_are_invalid_data() {
        assert_eq!(kind_of(b"plain text"), Some(io::ErrorKind::InvalidData));
    }

    #[test]
    fn a_wrong_checksum_is_invalid_data() {
        assert_eq!(unpack(TWO_FRAMES_WITH_CHECKSUMS).unwrap().len(), 10_240);
        let mut packed = TWO_FRAMES_WITH_CHECKSUMS.to_vec();
        let last = packed.len() - 1;
        packed[last] ^= 1;
        assert_eq!(kind_of(&packed), Some(io::ErrorKind::InvalidData));
    }

    #[test]
    fn a_window_over_the_limit_is_out_of_memory() {
        let two_gib_window = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0xa8, 0x01, 0x00, 0x00];
        assert_eq!(kind_of(&two_gib_window), Some(io::ErrorKind::OutOfMemory));
    }

    struct InterruptedAt<R> {
        inner: R,
        reads_left: usize,
    }

    impl<R: Read> Read for InterruptedAt<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads_left = self.reads_left.wrapping_sub(1);
            if self.reads_left == 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.inner.read(buf)
        }
    }

    fn noise(len: usize) -> Vec<u8> {
        let mut x = 0x9e37_79b9_u32;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x.to_le_bytes()[0]
            })
            .collect()
    }

    fn first_error<R: Read>(mut reader: ZstdReader<R>) -> Option<io::ErrorKind> {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(err) => return Some(err.kind()),
            }
        }
    }

    #[test]
    fn an_interrupted_read_inside_a_frame_is_tried_again_and_forgotten() {
        let data = noise(100_000);
        let packed = frame(&data);
        assert!(packed.len() > 50_000, "frame spans many reads: {}", packed.len());
        let source = |bytes| InterruptedAt {
            inner: bytes,
            reads_left: 2,
        };
        let mut out = Vec::new();
        ZstdReader::new(source(&packed[..]))
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, data);
        let cut = ZstdReader::new(source(&packed[..packed.len() - 3]));
        assert_eq!(first_error(cut), Some(io::ErrorKind::InvalidData));
    }

    struct Fails;

    impl Read for Fails {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other(Error::kind(ErrorKind::Canceled)))
        }
    }

    #[test]
    fn an_error_of_the_source_comes_out_as_it_went_in() {
        let packed = frame(&vec![7u8; 300_000]);
        for cut in [0, 2, packed.len() / 2] {
            let mut out = Vec::new();
            let err = ZstdReader::new(packed[..cut].chain(Fails))
                .read_to_end(&mut out)
                .unwrap_err();
            assert_eq!(from_io(err).kind, ErrorKind::Canceled, "cut at {cut}");
        }
    }
}
