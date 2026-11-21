//! Bounded, byte-preserving streams shared with the controlled LSP launcher.
use async_trait::async_trait;
use flint_symbols::{SymbolError, SymbolErrorCode, SymbolProcessControl};
use std::{io::{self, Read}, pin::Pin, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    task::{Context, Poll}, time::Duration};
use tokio::{io::{AsyncRead, ReadBuf}, sync::{mpsc, watch}};
pub(super) const CHUNK: usize = 16 * 1024;
pub(super) const QUEUE: usize = 64;
pub(super) fn failure(message: impl Into<String>) -> SymbolError {
    SymbolError::new(SymbolErrorCode::ServerStartFailed, message)
}

pub(super) struct InputReader { pub(super) receiver: mpsc::Receiver<Vec<u8>>, pub(super) current: io::Cursor<Vec<u8>> }
impl Read for InputReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() { return Ok(0); }
        loop {
            let count = Read::read(&mut self.current, output)?;
            if count > 0 { return Ok(count); }
            match self.receiver.blocking_recv() {
                Some(bytes) => self.current = io::Cursor::new(bytes),
                None => return Ok(0),
            }
        }
    }
}
pub(super) struct OutputReader {
    pub(super) receiver: mpsc::Receiver<Vec<u8>>, pub(super) current: io::Cursor<Vec<u8>>,
    pub(super) fault: Arc<Mutex<Option<String>>>,
}
impl AsyncRead for OutputReader {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if out.remaining() == 0 { return Poll::Ready(Ok(())); }
        loop {
            let offset = self.current.position() as usize;
            let available = self.current.get_ref().len().saturating_sub(offset);
            if available > 0 {
                let count = available.min(out.remaining());
                out.put_slice(&self.current.get_ref()[offset..offset + count]);
                self.current.set_position((offset + count) as u64);
                return Poll::Ready(Ok(()));
            }
            match self.receiver.poll_recv(cx) {
                Poll::Ready(Some(bytes)) => self.current = io::Cursor::new(bytes),
                Poll::Ready(None) => {
                    let fault = self.fault.lock().map_err(|_| io::Error::other("LSP output state poisoned"))?;
                    return Poll::Ready(match fault.as_ref() {
                        Some(message) => Err(io::Error::other(message.clone())), None => Ok(()),
                    });
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}
/// Never block the lane's advisory drain callback. Queue exhaustion cancels the
/// process and is surfaced as an error, not silent protocol truncation.
pub(super) fn deliver(sender: &mpsc::Sender<Vec<u8>>, bytes: &[u8], cancel: &AtomicBool, fault: &Mutex<Option<String>>) {
    for chunk in bytes.chunks(CHUNK) {
        if sender.try_send(chunk.to_vec()).is_err() {
            if let Ok(mut state) = fault.lock() { *state = Some("LSP output consumer closed or exceeded its bounded queue".into()); }
            cancel.store(true, Ordering::Release);
            break;
        }
    }
}
pub(super) type Completion = Option<Result<i32, SymbolError>>;
pub(super) struct ProcessControl {
    pub(super) cancel: Arc<AtomicBool>, pub(super) input_task: tokio::task::AbortHandle,
    pub(super) completion: watch::Receiver<Completion>,
}
impl Drop for ProcessControl {
    fn drop(&mut self) { self.cancel.store(true, Ordering::Release); self.input_task.abort(); }
}
#[async_trait]
impl SymbolProcessControl for ProcessControl {
    async fn wait(&self) -> Result<i32, SymbolError> {
        let mut receiver = self.completion.clone();
        loop {
            if let Some(result) = receiver.borrow().clone() { return result; }
            receiver.changed().await.map_err(|_| failure("LSP completion channel closed"))?;
        }
    }
    async fn terminate(&self) -> Result<(), SymbolError> {
        self.cancel.store(true, Ordering::Release);
        self.input_task.abort();
        tokio::time::timeout(Duration::from_secs(10), self.wait()).await
            .map_err(|_| SymbolError::new(SymbolErrorCode::RequestTimedOut, "controlled LSP termination deadline exceeded"))?.map(|_| ())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    #[tokio::test]
    async fn output_preserves_fragmented_binary_protocol_bytes() {
        let (send, receive) = mpsc::channel(4);
        let cancel = AtomicBool::new(false);
        let fault = Arc::new(Mutex::new(None));
        deliver(&send, b"Content-Length: 4\r\n\r", &cancel, &fault);
        deliver(&send, b"\n\x00\xff\xc3\xa9", &cancel, &fault);
        drop(send);
        let mut reader = OutputReader { receiver: receive, current: io::Cursor::new(Vec::new()), fault };
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"Content-Length: 4\r\n\r\n\x00\xff\xc3\xa9");
        assert!(!cancel.load(Ordering::Acquire));
    }
    #[test]
    fn empty_input_read_never_blocks() {
        let (_send, receive) = mpsc::channel(1);
        let mut reader = InputReader { receiver: receive, current: io::Cursor::new(Vec::new()) };
        assert_eq!(reader.read(&mut []).unwrap(), 0);
    }
    #[test]
    fn input_delivers_before_producer_eof() {
        let (send, receive) = mpsc::channel(2);
        send.try_send(b"first".to_vec()).unwrap();
        let mut reader = InputReader { receiver: receive, current: io::Cursor::new(Vec::new()) };
        let mut buffer = [0; 16];
        assert_eq!(reader.read(&mut buffer).unwrap(), 5);
        assert_eq!(&buffer[..5], b"first");
        send.try_send(b"next".to_vec()).unwrap();
        assert_eq!(reader.read(&mut buffer).unwrap(), 4);
        assert_eq!(&buffer[..4], b"next");
        drop(send);
        assert_eq!(reader.read(&mut buffer).unwrap(), 0);
    }
    #[tokio::test]
    async fn termination_signals_lane_and_aborts_input() {
        let task = tokio::spawn(std::future::pending::<()>());
        let (_finished, completion) = watch::channel(Some(Ok(137)));
        let cancel = Arc::new(AtomicBool::new(false));
        let control = ProcessControl { cancel: cancel.clone(), input_task: task.abort_handle(), completion };
        control.terminate().await.unwrap();
        assert!(cancel.load(Ordering::Acquire));
        assert!(task.await.unwrap_err().is_cancelled());
    }
    #[tokio::test]
    async fn completion_preserves_host_refusal() {
        let task = tokio::spawn(std::future::pending::<()>());
        let denial = failure("existing host denied launch");
        let (_finished, completion) = watch::channel(Some(Err(denial.clone())));
        let control = ProcessControl { cancel: Arc::new(AtomicBool::new(false)), input_task: task.abort_handle(), completion };
        assert_eq!(control.wait().await.unwrap_err(), denial);
        drop(control);
        assert!(task.await.unwrap_err().is_cancelled());
    }
    #[tokio::test]
    async fn output_overflow_cancels_and_reports_error() {
        let (send, receive) = mpsc::channel(1);
        let cancel = AtomicBool::new(false);
        let fault = Arc::new(Mutex::new(None));
        deliver(&send, b"first", &cancel, &fault);
        deliver(&send, b"overflow", &cancel, &fault);
        drop(send);
        assert!(cancel.load(Ordering::Acquire));
        let mut reader = OutputReader { receiver: receive, current: io::Cursor::new(Vec::new()), fault };
        let mut bytes = Vec::new();
        assert!(reader.read_to_end(&mut bytes).await.is_err());
        assert_eq!(bytes, b"first");
    }
}
