/*
 *  Copyright 2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! The S3 storage of the catalog: iceberg's public `Storage` traits over
//! the AWS SDK's S3 client (COLLIERY-I-0697, note n-6).
//!
//! The client is made as `cloacina-provider-s3` makes it: region, endpoint
//! and credentials from the SDK's default chain, path style with an
//! endpoint. So TLS trusts what the SDK trusts (`SSL_CERT_FILE` included),
//! and credentials refresh as in the other AWS providers. The `iceberg`
//! crate's own S3 storage (OpenDAL) is not used: on macOS its HTTP client
//! does not read `SSL_CERT_FILE` (CLOACINA-T-1342, note n-1).
//!
//! Reads ask S3 for byte ranges. A write keeps the whole file in memory and
//! puts it at `close`: the members only read; writes are the metadata files
//! of the `fixture` feature and of a commit.

use std::ops::Range;
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_s3::Client;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{Delete, ObjectIdentifier};
use aws_smithy_types::error::display::DisplayErrorContext;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use iceberg::io::{
    FileMetadata, FileRead, FileWrite, InputFile, OutputFile, Storage, StorageConfig,
    StorageFactory,
};
use iceberg::{Error, ErrorKind, Result};
use serde::{Deserialize, Serialize};

/// Splits `s3://bucket/key` (also `s3a://`, `s3n://`) into bucket and key.
pub fn split_path(path: &str) -> Result<(&str, &str)> {
    let rest = ["s3://", "s3a://", "s3n://"]
        .iter()
        .find_map(|p| path.strip_prefix(p))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::FeatureUnsupported,
                format!("`{path}` is not an s3:// path; this provider reads S3 only"),
            )
        })?;
    match rest.split_once('/') {
        Some((bucket, key)) if !bucket.is_empty() => Ok((bucket, key)),
        _ => Err(Error::new(
            ErrorKind::DataInvalid,
            format!("`{path}` has no bucket and key"),
        )),
    }
}

fn s3_error(what: &str, path: &str, e: impl std::error::Error) -> Error {
    Error::new(
        ErrorKind::Unexpected,
        format!("s3 {what} {path}: {}", DisplayErrorContext(e)),
    )
}

/// Makes [`SdkS3Storage`] with one client for every file of the catalog.
/// The client is not serialized: a factory read back from text has none
/// and each call fails with a message that says so.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SdkS3StorageFactory {
    #[serde(skip)]
    client: Option<Client>,
}

impl SdkS3StorageFactory {
    pub fn new(client: Client) -> Self {
        Self {
            client: Some(client),
        }
    }
}

#[typetag::serde(name = "cloacina_sdk_s3")]
impl StorageFactory for SdkS3StorageFactory {
    fn build(&self, _config: &StorageConfig) -> Result<Arc<dyn Storage>> {
        Ok(Arc::new(SdkS3Storage {
            client: self.client.clone(),
        }))
    }
}

/// iceberg file IO on S3 through the AWS SDK.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SdkS3Storage {
    #[serde(skip)]
    client: Option<Client>,
}

impl SdkS3Storage {
    fn client(&self) -> Result<&Client> {
        self.client.as_ref().ok_or_else(|| {
            Error::new(
                ErrorKind::Unexpected,
                "the S3 storage has no client (it was read back from text)",
            )
        })
    }

    async fn size(&self, path: &str) -> Result<Option<u64>> {
        let (bucket, key) = split_path(path)?;
        match self
            .client()?
            .head_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await
        {
            Ok(h) => Ok(Some(h.content_length().unwrap_or_default().max(0) as u64)),
            Err(e) if e.as_service_error().is_some_and(|s| s.is_not_found()) => Ok(None),
            Err(e) => Err(s3_error("head", path, e)),
        }
    }

    async fn get(&self, path: &str, range: Option<Range<u64>>) -> Result<Bytes> {
        let (bucket, key) = split_path(path)?;
        let mut req = self.client()?.get_object().bucket(bucket).key(key);
        if let Some(r) = range {
            if r.start >= r.end {
                return Ok(Bytes::new());
            }
            req = req.range(format!("bytes={}-{}", r.start, r.end - 1));
        }
        let out = req.send().await.map_err(|e| s3_error("get", path, e))?;
        let data = out
            .body
            .collect()
            .await
            .map_err(|e| s3_error("read body of", path, e))?;
        Ok(data.into_bytes())
    }

    async fn put(&self, path: &str, bs: Bytes) -> Result<()> {
        let (bucket, key) = split_path(path)?;
        self.client()?
            .put_object()
            .bucket(bucket)
            .key(key)
            .body(ByteStream::from(bs))
            .send()
            .await
            .map_err(|e| s3_error("put", path, e))?;
        Ok(())
    }
}

#[async_trait]
#[typetag::serde(name = "cloacina_sdk_s3_storage")]
impl Storage for SdkS3Storage {
    async fn exists(&self, path: &str) -> Result<bool> {
        Ok(self.size(path).await?.is_some())
    }

    async fn metadata(&self, path: &str) -> Result<FileMetadata> {
        match self.size(path).await? {
            Some(size) => Ok(FileMetadata { size }),
            None => Err(Error::new(
                ErrorKind::DataInvalid,
                format!("file not found: {path}"),
            )),
        }
    }

    async fn read(&self, path: &str) -> Result<Bytes> {
        self.get(path, None).await
    }

    async fn reader(&self, path: &str) -> Result<Box<dyn FileRead>> {
        Ok(Box::new(SdkS3Read {
            storage: self.clone(),
            path: path.to_string(),
        }))
    }

    async fn write(&self, path: &str, bs: Bytes) -> Result<()> {
        self.put(path, bs).await
    }

    async fn writer(&self, path: &str) -> Result<Box<dyn FileWrite>> {
        split_path(path)?;
        Ok(Box::new(SdkS3Write {
            storage: self.clone(),
            path: path.to_string(),
            buffer: Vec::new(),
            closed: false,
        }))
    }

    async fn delete(&self, path: &str) -> Result<()> {
        let (bucket, key) = split_path(path)?;
        self.client()?
            .delete_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await
            .map_err(|e| s3_error("delete", path, e))?;
        Ok(())
    }

    async fn delete_prefix(&self, path: &str) -> Result<()> {
        let (bucket, key) = split_path(path)?;
        let prefix = if key.is_empty() || key.ends_with('/') {
            key.to_string()
        } else {
            format!("{key}/")
        };
        let client = self.client()?;
        let mut pages = client
            .list_objects_v2()
            .bucket(bucket)
            .prefix(&prefix)
            .into_paginator()
            .send();
        while let Some(page) = pages.next().await {
            let page = page.map_err(|e| s3_error("list", path, e))?;
            let ids: Vec<ObjectIdentifier> = page
                .contents()
                .iter()
                .filter_map(|o| o.key())
                .filter_map(|k| ObjectIdentifier::builder().key(k).build().ok())
                .collect();
            if ids.is_empty() {
                continue;
            }
            let delete = Delete::builder()
                .set_objects(Some(ids))
                .build()
                .map_err(|e| s3_error("delete under", path, e))?;
            client
                .delete_objects()
                .bucket(bucket)
                .delete(delete)
                .send()
                .await
                .map_err(|e| s3_error("delete under", path, e))?;
        }
        Ok(())
    }

    async fn delete_stream(&self, mut paths: BoxStream<'static, String>) -> Result<()> {
        while let Some(p) = paths.next().await {
            self.delete(&p).await?;
        }
        Ok(())
    }

    fn new_input(&self, path: &str) -> Result<InputFile> {
        Ok(InputFile::new(Arc::new(self.clone()), path.to_string()))
    }

    fn new_output(&self, path: &str) -> Result<OutputFile> {
        Ok(OutputFile::new(Arc::new(self.clone()), path.to_string()))
    }
}

/// Reads byte ranges of one object.
#[derive(Debug)]
struct SdkS3Read {
    storage: SdkS3Storage,
    path: String,
}

#[async_trait]
impl FileRead for SdkS3Read {
    async fn read(&self, range: Range<u64>) -> Result<Bytes> {
        self.storage.get(&self.path, Some(range)).await
    }
}

/// Keeps the file in memory and puts it at `close`.
#[derive(Debug)]
struct SdkS3Write {
    storage: SdkS3Storage,
    path: String,
    buffer: Vec<u8>,
    closed: bool,
}

#[async_trait]
impl FileWrite for SdkS3Write {
    async fn write(&mut self, bs: Bytes) -> Result<()> {
        if self.closed {
            return Err(Error::new(
                ErrorKind::DataInvalid,
                format!("write to {} after close", self.path),
            ));
        }
        self.buffer.extend_from_slice(&bs);
        Ok(())
    }

    async fn close(&mut self) -> Result<FileMetadata> {
        if self.closed {
            return Err(Error::new(
                ErrorKind::DataInvalid,
                format!("{} is closed already", self.path),
            ));
        }
        let data = Bytes::from(std::mem::take(&mut self.buffer));
        let size = data.len() as u64;
        self.storage.put(&self.path, data).await?;
        self.closed = true;
        Ok(FileMetadata { size })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s3_paths_split_into_bucket_and_key() {
        assert_eq!(
            split_path("s3://lake/wh/t/metadata/v1.json").unwrap(),
            ("lake", "wh/t/metadata/v1.json")
        );
        assert_eq!(split_path("s3a://lake/k").unwrap(), ("lake", "k"));
        let e = split_path("gs://lake/k").unwrap_err().to_string();
        assert!(e.contains("not an s3:// path"), "{e}");
        assert!(split_path("s3:///k").is_err());
        assert!(split_path("s3://lake").is_err());
    }

    #[tokio::test]
    async fn a_storage_with_no_client_says_so() {
        let s = SdkS3Storage::default();
        let e = s.read("s3://lake/k").await.unwrap_err().to_string();
        assert!(e.contains("has no client"), "{e}");
    }
}
