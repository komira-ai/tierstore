//! Bytes as the fake service keeps them: a run of zeros is counted, not stored.

use bytes::Bytes;
use md5::{Digest, Md5};
use tokio::io::{AsyncWrite, AsyncWriteExt};

use super::RUN;

static ZEROS: [u8; RUN] = [0; RUN];

/// Bytes kept compactly.
#[derive(Clone, Debug, Default)]
pub(super) struct Kept {
    /// Runs in order: `Err(n)` is `n` zero bytes.
    pub(super) runs: Vec<Result<Bytes, u64>>,
    pub(super) len: u64,
}

impl Kept {
    pub(super) fn of(bytes: &[u8]) -> Self {
        let mut kept = Self::default();
        for run in bytes.chunks(RUN) {
            if run == &ZEROS[..run.len()] {
                kept.push(Err(run.len() as u64));
            } else {
                kept.push(Ok(Bytes::copy_from_slice(run)));
            }
        }
        kept
    }

    pub(super) fn push(&mut self, run: Result<Bytes, u64>) {
        let n = match &run {
            Ok(b) => b.len() as u64,
            Err(n) => *n,
        };
        self.len += n;
        match (self.runs.last_mut(), run) {
            (Some(Err(zeros)), Err(more)) => *zeros += more,
            (_, run) => self.runs.push(run),
        }
    }

    pub(super) fn extend(&mut self, other: &Self) {
        for run in &other.runs {
            self.push(run.clone());
        }
    }

    /// Bytes `[from, to)`.
    pub(super) fn read(&self, from: u64, to: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(usize::try_from(to - from).unwrap_or(0));
        let mut at = 0u64;
        for run in &self.runs {
            let n = match run {
                Ok(b) => b.len() as u64,
                Err(n) => *n,
            };
            let (start, end) = (from.max(at), to.min(at + n));
            if start < end {
                let (a, b) = ((start - at) as usize, (end - at) as usize);
                match run {
                    Ok(bytes) => out.extend_from_slice(&bytes[a..b]),
                    Err(_) => out.resize(out.len() + (b - a), 0),
                }
            }
            at += n;
            if at >= to {
                break;
            }
        }
        out
    }

    /// The MD5 of the bytes, worked out run by run: nothing is copied, and a run of zeros is hashed
    /// from a block of zeros.
    pub(super) fn md5(&self) -> [u8; 16] {
        let mut hasher = Md5::new();
        for run in &self.runs {
            match run {
                Ok(bytes) => hasher.update(bytes),
                Err(zeros) => each_zero_block(*zeros, |block| hasher.update(block)),
            }
        }
        hasher.finalize().into()
    }

    /// Writes bytes `[from, to)` to `out` run by run, copying none of them.
    pub(super) async fn write_to<W: AsyncWrite + Unpin>(
        &self,
        out: &mut W,
        from: u64,
        to: u64,
    ) -> std::io::Result<()> {
        let mut at = 0u64;
        for run in &self.runs {
            let n = match run {
                Ok(b) => b.len() as u64,
                Err(n) => *n,
            };
            let (start, end) = (from.max(at), to.min(at + n));
            if start < end {
                let (a, b) = ((start - at) as usize, (end - at) as usize);
                match run {
                    Ok(bytes) => out.write_all(&bytes[a..b]).await?,
                    Err(_) => {
                        let mut left = b - a;
                        while left > 0 {
                            let block = left.min(RUN);
                            out.write_all(&ZEROS[..block]).await?;
                            left -= block;
                        }
                    }
                }
            }
            at += n;
            if at >= to {
                break;
            }
        }
        Ok(())
    }
}

/// Calls `each` with blocks of zeros that add up to `zeros` bytes.
fn each_zero_block(zeros: u64, mut each: impl FnMut(&[u8])) {
    let mut left = zeros;
    while left > 0 {
        let block = usize::try_from(left).map_or(RUN, |left| left.min(RUN));
        each(&ZEROS[..block]);
        left -= block as u64;
    }
}
