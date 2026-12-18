use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

struct Bucket {
    tokens: f64,
    last: Instant,
    initialized: bool,
}

/// Shared token bucket. A task can hold a per-task limiter and a process/app
/// limiter at the same time; both must grant before bytes are written. Rate 0
/// means unlimited and can also be changed while downloads are running.
pub struct RateLimiter {
    rate: AtomicU64,
    bucket: Mutex<Bucket>,
}

impl RateLimiter {
    pub fn new(bytes_per_second: u64) -> Self {
        Self {
            rate: AtomicU64::new(bytes_per_second),
            bucket: Mutex::new(Bucket {
                tokens: 0.0,
                last: Instant::now(),
                initialized: false,
            }),
        }
    }

    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    pub fn set_rate(&self, bytes_per_second: u64) {
        self.rate.store(bytes_per_second, Ordering::Relaxed);
    }

    fn capacity(rate: u64) -> u64 {
        rate.clamp(1, 1024 * 1024)
    }

    /// Wait until `bytes` may be sent. Returns false if cancelled while waiting.
    /// Large reads are split into at most one second's worth of tokens so a low
    /// limit never waits for an unreachable token balance.
    pub async fn acquire(self: &Arc<Self>, bytes: u64, cancel: &CancellationToken) -> bool {
        let mut remaining = bytes;
        while remaining > 0 {
            let rate = self.rate();
            if rate == 0 {
                return true;
            }
            let take = remaining.min(Self::capacity(rate)).max(1);
            loop {
                if cancel.is_cancelled() {
                    return false;
                }
                let rate = self.rate();
                if rate == 0 {
                    return true;
                }
                let capacity = Self::capacity(rate) as f64;
                let wait = {
                    let mut bucket = self.bucket.lock().await;
                    let now = Instant::now();
                    if !bucket.initialized {
                        bucket.tokens = capacity;
                        bucket.last = now;
                        bucket.initialized = true;
                    }
                    let elapsed = now.saturating_duration_since(bucket.last).as_secs_f64();
                    bucket.tokens = (bucket.tokens + elapsed * rate as f64).min(capacity);
                    bucket.last = now;
                    if bucket.tokens >= take as f64 {
                        bucket.tokens -= take as f64;
                        None
                    } else {
                        Some(Duration::from_secs_f64(
                            ((take as f64 - bucket.tokens) / rate as f64).max(0.001),
                        ))
                    }
                };
                match wait {
                    None => break,
                    Some(delay) => {
                        tokio::select! {
                            _ = tokio::time::sleep(delay) => continue,
                            _ = cancel.cancelled() => return false,
                        }
                    }
                }
            }
            remaining -= take;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn unlimited_returns_immediately() {
        let limiter = Arc::new(RateLimiter::new(0));
        let cancel = CancellationToken::new();
        assert!(limiter.acquire(10_000_000, &cancel).await);
    }

    #[tokio::test]
    async fn throttles_and_can_be_cancelled() {
        let limiter = Arc::new(RateLimiter::new(1000));
        let cancel = CancellationToken::new();
        let started = Instant::now();
        assert!(limiter.acquire(2500, &cancel).await);
        // Initial burst is 1000, the remaining 1500 need about 1.5s at 1KB/s.
        assert!(started.elapsed() >= Duration::from_millis(1200));
        let cancel2 = cancel.clone();
        cancel2.cancel();
        assert!(!limiter.acquire(1000, &cancel).await);
    }
}
