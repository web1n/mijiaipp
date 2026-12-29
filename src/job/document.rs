use std::io;
use std::path::Path;
use std::sync::Arc;

use async_compression::tokio::bufread::{DeflateDecoder, GzipDecoder};
use tokio::fs::File;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

pub const TEXT: &str = "text/plain";
const MAX_DOCUMENT: u64 = 16 * 1024 * 1024;
const MAX_COMPRESSED_DOCUMENT: u64 = MAX_DOCUMENT + 64 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum Compression {
    None,
    Gzip,
    Deflate,
}

impl Compression {
    pub(crate) const SUPPORTED: [(&str, Self); 3] = [
        ("none", Self::None),
        ("gzip", Self::Gzip),
        ("deflate", Self::Deflate),
    ];

    fn read_error(self, error: io::Error) -> UploadError {
        match self {
            Self::None => UploadError::Io(error),
            _ => UploadError::Compression,
        }
    }
}

#[derive(Debug)]
pub(crate) enum UploadError {
    Io(io::Error),
    Busy,
    TooLarge,
    Canceled,
    UnknownFormat,
    Compression,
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
    compression: Compression,
) -> Result<Option<Document>, UploadError> {
    if matches!(compression, Compression::None) {
        return spool_decoded(directory, slots, reader, format, cancellation, compression).await;
    }

    let mut limited = reader.take(MAX_COMPRESSED_DOCUMENT + 1);
    let mut input = BufReader::new(&mut limited);
    let result = match compression {
        Compression::Gzip => {
            let mut decoder = GzipDecoder::new(&mut input);
            decoder.multiple_members(true);
            spool_decoded(
                directory,
                slots,
                &mut decoder,
                format,
                cancellation,
                compression,
            )
            .await
        }
        Compression::Deflate => {
            let mut decoder = DeflateDecoder::new(&mut input);
            spool_decoded(
                directory,
                slots,
                &mut decoder,
                format,
                cancellation,
                compression,
            )
            .await
        }
        Compression::None => unreachable!(),
    };
    let trailing_data = if result.is_ok() {
        tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(UploadError::Canceled),
            result = input.fill_buf() => !result.map_err(UploadError::Io)?.is_empty(),
        }
    } else {
        false
    };
    if limited.limit() == 0 {
        return Err(UploadError::TooLarge);
    }
    if result.is_ok() && (trailing_data || limited.limit() == MAX_COMPRESSED_DOCUMENT + 1) {
        return Err(UploadError::Compression);
    }
    result
}

async fn spool_decoded(
    directory: &Path,
    slots: Arc<Semaphore>,
    reader: &mut (impl AsyncRead + Unpin),
    format: String,
    cancellation: &CancellationToken,
    compression: Compression,
) -> Result<Option<Document>, UploadError> {
    let mut first = [0; 8192];
    let mut count = read_chunk(reader, &mut first, cancellation, compression).await?;
    if count == 0 {
        return Ok(None);
    }
    let permit = slots.try_acquire_owned().map_err(|_| UploadError::Busy)?;
    let mut file = File::from_std(tempfile::tempfile_in(directory).map_err(UploadError::Io)?);
    let mut bytes = 0;
    while count != 0 {
        bytes += count as u64;
        if bytes > MAX_DOCUMENT {
            return Err(UploadError::TooLarge);
        }
        file.write_all(&first[..count])
            .await
            .map_err(UploadError::Io)?;
        count = read_chunk(reader, &mut first, cancellation, compression).await?;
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

async fn read_chunk(
    reader: &mut (impl AsyncRead + Unpin),
    buffer: &mut [u8],
    cancellation: &CancellationToken,
    compression: Compression,
) -> Result<usize, UploadError> {
    tokio::select! {
        biased;
        () = cancellation.cancelled() => Err(UploadError::Canceled),
        result = reader.read(buffer) => result.map_err(|error| compression.read_error(error)),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use async_compression::tokio::write::GzipEncoder;

    #[tokio::test]
    async fn limits_decoded_document_size() {
        let path = tempfile::tempdir().unwrap();
        let mut encoder = GzipEncoder::new(Vec::new());
        let block = [b'x'; 8192];
        for _ in 0..=MAX_DOCUMENT / block.len() as u64 {
            encoder.write_all(&block).await.unwrap();
        }
        encoder.shutdown().await.unwrap();
        let encoded = encoder.into_inner();
        let slots = Arc::new(Semaphore::new(1));
        let result = spool(
            path.path(),
            slots.clone(),
            &mut encoded.as_slice(),
            TEXT.into(),
            &CancellationToken::new(),
            Compression::Gzip,
        )
        .await;
        assert!(matches!(result, Err(UploadError::TooLarge)));
        assert_eq!(slots.available_permits(), 1);
    }
}
