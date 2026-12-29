use std::io;
use std::path::Path;
use std::sync::Arc;

use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

pub const TEXT: &str = "text/plain";
const MAX_DOCUMENT: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
pub(crate) enum UploadError {
    Io(io::Error),
    Busy,
    TooLarge,
    Canceled,
    UnknownFormat,
}

pub struct Document {
    pub format: String,
    pub(crate) supplied_format: String,
    pub bytes: u64,
    pub(crate) file: File,
    _permit: OwnedSemaphorePermit,
}

pub(crate) async fn spool(
    directory: &Path,
    slots: Arc<Semaphore>,
    reader: &mut (impl AsyncRead + Unpin),
    format: String,
    cancellation: &CancellationToken,
) -> Result<Option<Document>, UploadError> {
    let mut first = [0; 8192];
    let count = tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(UploadError::Canceled),
        result = reader.read(&mut first) => result.map_err(UploadError::Io)?,
    };
    if count == 0 {
        return Ok(None);
    }
    let permit = slots.try_acquire_owned().map_err(|_| UploadError::Busy)?;
    let mut file = File::from_std(tempfile::tempfile_in(directory).map_err(UploadError::Io)?);
    file.write_all(&first[..count])
        .await
        .map_err(UploadError::Io)?;
    let mut limited = reader.take(MAX_DOCUMENT + 1 - count as u64);
    let remaining = tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(UploadError::Canceled),
        result = tokio::io::copy(&mut limited, &mut file) => result.map_err(UploadError::Io)?,
    };
    let bytes = remaining + count as u64;
    if bytes > MAX_DOCUMENT {
        return Err(UploadError::TooLarge);
    }
    file.flush().await.map_err(UploadError::Io)?;
    file.rewind().await.map_err(UploadError::Io)?;
    let detected = if format == crate::document::AUTO {
        let length = (bytes as usize).min(1024);
        file.read_exact(&mut first[..length])
            .await
            .map_err(UploadError::Io)?;
        file.rewind().await.map_err(UploadError::Io)?;
        crate::document::detect_format(&first[..length])
            .ok_or(UploadError::UnknownFormat)?
            .to_owned()
    } else {
        format.clone()
    };
    Ok(Some(Document {
        format: detected,
        supplied_format: format,
        bytes,
        file,
        _permit: permit,
    }))
}

pub(crate) async fn text_pages(file: &mut File) -> io::Result<u32> {
    let mut buffer = [0; 8196];
    let mut tail = 0;
    let mut pages: u32 = 0;
    let mut has_body = false;
    loop {
        let read = file.read(&mut buffer[tail..]).await?;
        if read == 0 {
            return if tail == 0 {
                Ok((pages + u32::from(has_body)).max(1))
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Incomplete UTF-8 document",
                ))
            };
        }
        let length = tail + read;
        let valid = match std::str::from_utf8(&buffer[..length]) {
            Ok(_) => length,
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
        };
        for &byte in &buffer[..valid] {
            if byte == b'\x0c' {
                pages += 1;
                has_body = false;
            } else {
                has_body = true;
            }
        }
        buffer.copy_within(valid..length, 0);
        tail = length - valid;
    }
}
