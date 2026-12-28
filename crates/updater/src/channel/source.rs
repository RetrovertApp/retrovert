//! Reading a channel over HTTP: one base URL, one flat namespace.

use std::sync::Arc;

use retrovert_tuf::{cache_key, channel_base_url, flat_name};
use sigstore_tuf::Error as TufError;
use sigstore_tuf::transport::{FetchFuture, Repository};

use crate::transport::{Error as TransportError, Transport};

/// A channel served over HTTPS from one flat namespace.
///
/// Release assets have no directories, so a channel's metadata and its target
/// sit side by side under a single base URL — which is exactly the shape TUF's
/// consistent-snapshot naming already guarantees is collision-free.
pub struct HttpSource {
    transport: Arc<Transport>,
    base: String,
}

impl HttpSource {
    /// Read the channel published at `base_url`.
    #[must_use]
    pub fn new(transport: Arc<Transport>, base_url: &str) -> Self {
        Self {
            transport,
            base: channel_base_url(base_url),
        }
    }

    fn fetch(&self, name: &str, max_length: u64) -> sigstore_tuf::Result<Option<Vec<u8>>> {
        let name = flat_name(name).map_err(|e| TufError::Transport(e.to_string()))?;
        let url = format!("{}{name}{}", self.base, cache_key(name));
        let limit = usize::try_from(max_length).unwrap_or(usize::MAX);

        match self.transport.get_bounded(&url, limit) {
            Ok(response) => Ok(Some(response.body)),
            // The root chain walk reads a 404 as "no such rotation", which is
            // how it learns it has reached the newest root.
            Err(TransportError::Status { status: 404, .. }) => Ok(None),
            Err(e) => Err(TufError::Transport(e.to_string())),
        }
    }
}

impl Repository for HttpSource {
    fn fetch_metadata<'a>(&'a self, name: &'a str, max_length: u64) -> FetchFuture<'a> {
        let result = self.fetch(name, max_length);
        Box::pin(async move { result })
    }

    fn fetch_target<'a>(&'a self, path: &'a str, max_length: u64) -> FetchFuture<'a> {
        let result = self.fetch(path, max_length);
        Box::pin(async move { result })
    }
}
