use async_trait::async_trait;
use biome_core::BiomeResult;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use tokio::sync::RwLock;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PubSubReceivedMessage {
    pub ack_id: String,
    pub message_id: String,
    pub data: Vec<u8>,
    pub attributes: HashMap<String, String>,
}

#[async_trait]
pub trait PubSubStream: Send + Sync {
    async fn publish(&self, topic: &str, data: &[u8], attributes: HashMap<String, String>) -> BiomeResult<String>;
    async fn pull(&self, subscription: &str, max_messages: usize) -> BiomeResult<Vec<PubSubReceivedMessage>>;
    async fn ack(&self, subscription: &str, ack_ids: &[String]) -> BiomeResult<()>;
}

#[derive(Default)]
pub struct InMemoryPubSub {
    state: RwLock<InMemoryPubSubState>,
}

const MAX_QUEUE_LEN: usize = 10_000;
const MAX_IN_FLIGHT_LEN: usize = 4_096;
const MAX_TRACKED_TOPICS: usize = 1_024;
const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SUBSCRIPTION_BYTES: usize = 64 * 1024 * 1024;
const MAX_ATTRIBUTES: usize = 32;
const MAX_ATTRIBUTES_BYTES: usize = 16 * 1024;
const IN_FLIGHT_ACK_DEADLINE_SECS: u64 = 120;

fn msg_byte_size(data_len: usize, attrs: &HashMap<String, String>) -> usize {
    let attr_bytes: usize = attrs.iter().map(|(k, v)| k.len().saturating_add(v.len())).sum();
    data_len.saturating_add(attr_bytes)
}

#[derive(Default)]
struct InMemoryPubSubState {
    topic_subs: HashMap<String, Vec<String>>,
    queues: HashMap<String, VecDeque<PubSubReceivedMessage>>,
    queue_bytes: HashMap<String, usize>,
    in_flight: HashMap<String, HashMap<String, (PubSubReceivedMessage, std::time::Instant)>>,
    in_flight_bytes: HashMap<String, usize>,
    published_counts: HashMap<String, usize>,
}

impl InMemoryPubSub {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn ensure_subscription(&self, topic: &str, subscription: &str) {
        let mut st = self.state.write().await;
        let subs = st.topic_subs.entry(topic.to_string()).or_default();
        if !subs.iter().any(|s| s == subscription) {
            subs.push(subscription.to_string());
        }
        st.queues.entry(subscription.to_string()).or_default();
        st.in_flight.entry(subscription.to_string()).or_default();
    }

    pub async fn published_count_for_topic(&self, topic: &str) -> usize {
        self.state.read().await.published_counts.get(topic).copied().unwrap_or(0)
    }
}

#[async_trait]
impl PubSubStream for InMemoryPubSub {
    async fn publish(
        &self,
        topic: &str,
        data: &[u8],
        attributes: HashMap<String, String>,
    ) -> BiomeResult<String> {
        if data.len() > MAX_MESSAGE_BYTES {
            return Err(biome_core::BiomeError::BadRequest(format!(
                "pubsub message exceeds {} byte limit",
                MAX_MESSAGE_BYTES
            )));
        }
        let attr_bytes: usize = attributes.iter().map(|(k, v)| k.len().saturating_add(v.len())).sum();
        if attributes.len() > MAX_ATTRIBUTES || attr_bytes > MAX_ATTRIBUTES_BYTES {
            return Err(biome_core::BiomeError::BadRequest("pubsub message attributes exceed limit".into()));
        }
        let msg_size = data.len().saturating_add(attr_bytes);
        let msg_id = Uuid::new_v4().to_string();
        let mut st = self.state.write().await;
        if st.published_counts.contains_key(topic) || st.published_counts.len() < MAX_TRACKED_TOPICS {
            let entry = st.published_counts.entry(topic.to_string()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        let subs = st.topic_subs.get(topic).cloned().unwrap_or_default();
        for sub in subs {
            let inflight_b = st.in_flight_bytes.get(&sub).copied().unwrap_or(0);
            let mut qb = st.queue_bytes.get(&sub).copied().unwrap_or(0);
            let q = st.queues.entry(sub.clone()).or_default();
            while q.len() >= MAX_QUEUE_LEN || qb.saturating_add(inflight_b).saturating_add(msg_size) > MAX_SUBSCRIPTION_BYTES {
                let Some(evicted) = q.pop_front() else { break };
                qb = qb.saturating_sub(msg_byte_size(evicted.data.len(), &evicted.attributes));
            }
            if qb.saturating_add(inflight_b).saturating_add(msg_size) <= MAX_SUBSCRIPTION_BYTES {
                q.push_back(PubSubReceivedMessage {
                    ack_id: Uuid::new_v4().to_string(),
                    message_id: msg_id.clone(),
                    data: data.to_vec(),
                    attributes: attributes.clone(),
                });
                qb = qb.saturating_add(msg_size);
            }
            st.queue_bytes.insert(sub, qb);
        }
        Ok(msg_id)
    }

    async fn pull(
        &self,
        subscription: &str,
        max_messages: usize,
    ) -> BiomeResult<Vec<PubSubReceivedMessage>> {
        let mut st = self.state.write().await;
        let now = std::time::Instant::now();
        let deadline = std::time::Duration::from_secs(IN_FLIGHT_ACK_DEADLINE_SECS);
        let mut expired = Vec::new();
        let mut expired_bytes = 0usize;
        if let Some(inflight) = st.in_flight.get_mut(subscription) {
            inflight.retain(|_, (msg, ts)| {
                if now.duration_since(*ts) >= deadline {
                    expired_bytes = expired_bytes.saturating_add(msg_byte_size(msg.data.len(), &msg.attributes));
                    expired.push(msg.clone());
                    false
                } else {
                    true
                }
            });
        }
        if expired_bytes > 0 {
            let entry = st.in_flight_bytes.entry(subscription.to_string()).or_insert(0);
            *entry = entry.saturating_sub(expired_bytes);
        }
        if !expired.is_empty() {
            let inflight_b = st.in_flight_bytes.get(subscription).copied().unwrap_or(0);
            let mut qb = st.queue_bytes.get(subscription).copied().unwrap_or(0);
            let q = st.queues.entry(subscription.to_string()).or_default();
            for mut msg in expired {
                let sz = msg_byte_size(msg.data.len(), &msg.attributes);
                msg.ack_id = Uuid::new_v4().to_string();
                while q.len() >= MAX_QUEUE_LEN || qb.saturating_add(inflight_b).saturating_add(sz) > MAX_SUBSCRIPTION_BYTES {
                    let Some(evicted) = q.pop_front() else { break };
                    qb = qb.saturating_sub(msg_byte_size(evicted.data.len(), &evicted.attributes));
                }
                q.push_back(msg);
                qb = qb.saturating_add(sz);
            }
            st.queue_bytes.insert(subscription.to_string(), qb);
        }
        let current_inflight = st.in_flight.get(subscription).map(|m| m.len()).unwrap_or(0);
        let allowed = MAX_IN_FLIGHT_LEN.saturating_sub(current_inflight).min(max_messages);
        let mut pulled = Vec::new();
        let mut pulled_bytes = 0usize;
        if let Some(q) = st.queues.get_mut(subscription) {
            for _ in 0..allowed {
                match q.pop_front() {
                    Some(msg) => {
                        pulled_bytes = pulled_bytes.saturating_add(msg_byte_size(msg.data.len(), &msg.attributes));
                        pulled.push(msg);
                    }
                    None => break,
                }
            }
        }
        if pulled_bytes > 0 {
            let qb = st.queue_bytes.entry(subscription.to_string()).or_insert(0);
            *qb = qb.saturating_sub(pulled_bytes);
            let ib = st.in_flight_bytes.entry(subscription.to_string()).or_insert(0);
            *ib = ib.saturating_add(pulled_bytes);
        }
        if !pulled.is_empty() {
            let inflight = st.in_flight.entry(subscription.to_string()).or_default();
            for msg in &pulled {
                inflight.insert(msg.ack_id.clone(), (msg.clone(), now));
            }
        }
        Ok(pulled)
    }

    async fn ack(&self, subscription: &str, ack_ids: &[String]) -> BiomeResult<()> {
        let mut st = self.state.write().await;
        let mut acked_bytes = 0usize;
        if let Some(inflight) = st.in_flight.get_mut(subscription) {
            for id in ack_ids {
                if let Some((msg, _)) = inflight.remove(id) {
                    acked_bytes = acked_bytes.saturating_add(msg_byte_size(msg.data.len(), &msg.attributes));
                }
            }
        }
        if acked_bytes > 0 {
            let ib = st.in_flight_bytes.entry(subscription.to_string()).or_insert(0);
            *ib = ib.saturating_sub(acked_bytes);
        }
        Ok(())
    }
}
