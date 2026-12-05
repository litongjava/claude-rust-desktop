//! Lark `pbbp2.Frame` (same field numbers and proto2 presence as the Node SDK).
use anyhow::{ensure, Context, Result};
use prost::Message;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq, Message)]
pub(super) struct Header {
    #[prost(string, required, tag = "1")]
    pub key: String,
    #[prost(string, required, tag = "2")]
    pub value: String,
}

impl Header {
    pub fn new(key: &str, value: impl ToString) -> Self {
        Self {
            key: key.into(),
            value: value.to_string(),
        }
    }
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Frame {
    #[prost(uint64, required, tag = "1")]
    pub seq_id: u64,
    #[prost(uint64, required, tag = "2")]
    pub log_id: u64,
    #[prost(int32, required, tag = "3")]
    pub service: i32,
    #[prost(int32, required, tag = "4")]
    pub method: i32,
    #[prost(message, repeated, tag = "5")]
    pub headers: Vec<Header>,
    #[prost(string, optional, tag = "6")]
    pub payload_encoding: Option<String>,
    #[prost(string, optional, tag = "7")]
    pub payload_type: Option<String>,
    #[prost(bytes = "vec", optional, tag = "8")]
    pub payload: Option<Vec<u8>>,
    #[prost(string, optional, tag = "9")]
    pub log_id_new: Option<String>,
}

impl Frame {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key == name)
            .map(|h| h.value.as_str())
    }
}

struct Partial {
    created: Instant,
    parts: Vec<Option<Vec<u8>>>,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct Fragments(HashMap<String, Partial>);

impl Fragments {
    pub fn assemble(&mut self, frame: &mut Frame) -> Result<Option<Vec<u8>>> {
        let sum: usize = frame.header("sum").unwrap_or("1").parse()?;
        let seq: usize = frame.header("seq").unwrap_or("0").parse()?;
        ensure!(
            (1..=256).contains(&sum) && seq < sum,
            "invalid event fragment"
        );
        let data = frame.payload.take().context("missing event payload")?;
        const MAX_BYTES: usize = 1024 * 1024;
        ensure!(data.len() <= MAX_BYTES, "event payload too large");
        if sum == 1 {
            return Ok(Some(data));
        }
        let id = frame.header("message_id").context("missing fragment id")?;
        self.0
            .retain(|_, partial| partial.created.elapsed() < Duration::from_secs(60));
        ensure!(
            self.0.contains_key(id) || self.0.len() < 32,
            "too many fragmented events"
        );
        let partial = self.0.entry(id.to_owned()).or_insert_with(|| Partial {
            created: Instant::now(),
            parts: vec![None; sum],
            bytes: 0,
        });
        ensure!(partial.parts.len() == sum, "fragment count changed");
        if partial.parts[seq].is_none() {
            partial.bytes += data.len();
            ensure!(partial.bytes <= MAX_BYTES, "fragmented event too large");
            partial.parts[seq] = Some(data);
        }
        if partial.parts.iter().any(Option::is_none) {
            return Ok(None);
        }
        Ok(Some(
            self.0
                .remove(id)
                .unwrap()
                .parts
                .into_iter()
                .flatten()
                .flatten()
                .collect(),
        ))
    }
}
