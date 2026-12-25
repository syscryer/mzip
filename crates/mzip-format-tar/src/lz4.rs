//! LZ4 帧串联与截断检测。

use lz4_flex::frame::FrameDecoder;
use std::io::{self, BufRead, Read};

// lz4_flex 将读取块长时的 UnexpectedEof 视作流结束。标准帧必须有
// EndMark，所以只在解码器读完帧后，由外层检查是否到达文件末尾。
struct FrameInput<R>(R);

impl<R: Read> Read for FrameInput<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        if n == 0 && !buf.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "LZ4 帧不完整"));
        }
        Ok(n)
    }
}

pub(crate) struct Decoder<R: BufRead> {
    frame: FrameDecoder<FrameInput<R>>,
    finished: bool,
}

impl<R: BufRead> Decoder<R> {
    pub(crate) fn new(input: R) -> Self {
        Self {
            frame: FrameDecoder::new(FrameInput(input)),
            finished: false,
        }
    }
}

impl<R: BufRead> Read for Decoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() {
            return Ok(0);
        }
        loop {
            let n = self.frame.read(buf)?;
            if n != 0 {
                return Ok(n);
            }
            if self.frame.get_mut().0.fill_buf()?.is_empty() {
                self.finished = true;
                return Ok(0);
            }
        }
    }
}
