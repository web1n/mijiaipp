use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::sync::mpsc as std_mpsc;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot};

use super::Command;

pub(super) struct MacOsSppStream {
    pub(super) handle: u64,
    pub(super) cmd_tx: std_mpsc::Sender<Command>,
    pub(super) rx: mpsc::UnboundedReceiver<Vec<u8>>,
    pub(super) read_buf: VecDeque<u8>,
    pub(super) pending_write: Option<(usize, oneshot::Receiver<io::Result<()>>)>,
    pub(super) closed: bool,
}

impl Drop for MacOsSppStream {
    fn drop(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = self.cmd_tx.send(Command::Close {
                handle: self.handle,
            });
        }
    }
}

impl AsyncRead for MacOsSppStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.read_buf.is_empty() {
            match self.rx.poll_recv(cx) {
                Poll::Ready(Some(chunk)) => {
                    self.read_buf.extend(chunk);
                }
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }
        let max_copy = buf.remaining().min(self.read_buf.len());
        let mut temp = vec![0u8; max_copy];
        for slot in &mut temp {
            *slot = self.read_buf.pop_front().unwrap();
        }
        buf.put_slice(&temp);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for MacOsSppStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.closed {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "RFCOMM channel is closed",
            )));
        }
        if self.pending_write.is_none() {
            let (reply_tx, reply_rx) = oneshot::channel();
            if self
                .cmd_tx
                .send(Command::Write {
                    handle: self.handle,
                    data: buf.to_vec(),
                    reply: reply_tx,
                })
                .is_err()
            {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "IOBluetooth worker stopped",
                )));
            }
            self.pending_write = Some((buf.len(), reply_rx));
        }
        let (written, rx) = self.pending_write.as_mut().unwrap();
        match Pin::new(rx).poll(cx) {
            Poll::Ready(Ok(Ok(()))) => {
                let len = *written;
                self.pending_write = None;
                Poll::Ready(Ok(len))
            }
            Poll::Ready(Ok(Err(err))) => {
                self.pending_write = None;
                Poll::Ready(Err(err))
            }
            Poll::Ready(Err(_)) => {
                self.pending_write = None;
                Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "IOBluetooth worker dropped write reply",
                )))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.closed {
            self.closed = true;
            let _ = self.cmd_tx.send(Command::Close {
                handle: self.handle,
            });
        }
        Poll::Ready(Ok(()))
    }
}
