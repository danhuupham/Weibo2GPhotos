use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Instant;

use w2g_core::constants::DESKTOP_USER_AGENT;
use w2g_core::pacing::{RETRY_LIVE_CLIP_PACED, RETRY_MEDIA, RetryPolicy};
use w2g_core::sina_cdn::{SINA_REFERER, extract_sina_shard};

use super::fetch::{
    ImageFetchRequest, fetch_live_video_inner, fetch_preview_bytes_checked_inner,
    fetch_sina_image_bytes_with_selector, read_capped, run_media_retry,
};
use crate::shard_selector::{ShardFailureKind, SinaShardSelector};

pub(super) struct MockResponse {
    pub(super) status: u16,
    pub(super) content_length: Option<u64>,
    pub(super) retry_after: Option<String>,
    pub(super) content_type: Option<String>,
    pub(super) location: Option<String>,
    pub(super) chunks: VecDeque<Vec<u8>>,
}

impl MockResponse {
    pub(super) fn ok(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            status: 200,
            content_length: None,
            retry_after: None,
            content_type: None,
            location: None,
            chunks: chunks.into(),
        }
    }

    pub(super) fn status(status: u16) -> Self {
        Self {
            status,
            content_length: None,
            retry_after: None,
            content_type: None,
            location: None,
            chunks: VecDeque::new(),
        }
    }
}

impl HttpResponseStream for MockResponse {
    fn status_code(&self) -> u16 {
        self.status
    }

    fn content_length(&self) -> Option<u64> {
        self.content_length
    }

    fn retry_after(&self) -> Option<&str> {
        self.retry_after.as_deref()
    }

    fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    fn location(&self) -> Option<&str> {
        self.location.as_deref()
    }

    fn read_chunk(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(front) = self.chunks.front_mut() {
            if front.is_empty() {
                self.chunks.pop_front();
                continue;
            }
            let n = buf.len().min(front.len());
            buf[..n].copy_from_slice(&front[..n]);
            front.drain(..n);
            return Ok(n);
        }
        Ok(0)
    }
}

pub(super) struct MockTransport {
    pub(super) responses: RefCell<VecDeque<Result<MockResponse, MediaFetchError>>>,
    pub(super) calls: RefCell<Vec<(String, String, String)>>,
}

impl MockTransport {
    pub(super) fn new(items: Vec<Result<MockResponse, MediaFetchError>>) -> Self {
        Self {
            responses: RefCell::new(items.into()),
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl MediaTransport for MockTransport {
    type Response = MockResponse;

    fn get_stream(
        &self,
        url: &str,
        referer: &str,
        user_agent: &str,
        _timeout: Duration,
    ) -> Result<Self::Response, MediaFetchError> {
        self.calls
            .borrow_mut()
            .push((url.to_owned(), referer.to_owned(), user_agent.to_owned()));
        self.responses.borrow_mut().pop_front().unwrap_or_else(|| {
            Err(MediaFetchError::Network {
                message: "no mock response".to_owned(),
                status_code: None,
                retry_after_secs: None,
                source: None,
            })
        })
    }
}

mod fetch;
mod live_video;
mod routing;
