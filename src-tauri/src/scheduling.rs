use crate::models::{Queue, TaskError, TaskStatus};

/// True when `queue` may start new work at the given local weekday/time.
/// Windows that cross midnight belong to the weekday on which they started.
pub fn schedule_allows_at(queue: &Queue, weekday: u8, minute: u16) -> bool {
    if !queue.schedule_enabled {
        return true;
    }
    if !(1..=7).contains(&weekday) || minute >= 1440 {
        return false;
    }
    let start = queue.schedule_start_minute;
    let end = queue.schedule_end_minute;
    if start < end {
        return queue.schedule_days.contains(&weekday) && minute >= start && minute < end;
    }
    // Cross-midnight: the part before `end` still belongs to the previous day.
    if minute >= start {
        return queue.schedule_days.contains(&weekday);
    }
    if minute < end {
        let yesterday = if weekday == 1 { 7 } else { weekday - 1 };
        return queue.schedule_days.contains(&yesterday);
    }
    false
}

/// Delay before retry number `attempt_number` (1-based), capped at one hour.
pub fn retry_delay_seconds(base: u32, attempt_number: u32) -> u64 {
    let exponent = attempt_number.saturating_sub(1).min(8);
    (u64::from(base) * (1u64 << exponent)).min(3600)
}

/// Only failures that can reasonably disappear on their own are retried.
/// Authentication, validation, local I/O and integrity failures need the user
/// or a local fix, not another request with the same inputs.
pub fn is_retryable(error: &TaskError) -> bool {
    if matches!(error.code.as_str(), "network_error" | "timeout") {
        return true;
    }
    if error.code == "http_error" {
        // Core transport errors consistently start with the status, e.g.
        // "HTTP 503 Service Unavailable (server: ...)". Do not auto-retry
        // permanent 4xx responses (404/410, auth failures, malformed requests).
        let status = error
            .message
            .strip_prefix("HTTP ")
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u16>().ok());
        return matches!(status, Some(408 | 425 | 429 | 500 | 502 | 503 | 504));
    }
    false
}

/// The queue-level completion action belongs to the transition where the last
/// task in the queue reaches `Completed`. A failed or paused sibling means the
/// queue is not finished yet.
pub fn queue_all_completed(statuses: &[TaskStatus]) -> bool {
    !statuses.is_empty() && statuses.iter().all(|status| *status == TaskStatus::Completed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(start: u16, end: u16, days: &[u8]) -> Queue {
        Queue {
            schedule_enabled: true,
            schedule_start_minute: start,
            schedule_end_minute: end,
            schedule_days: days.to_vec(),
            ..Queue::default()
        }
    }

    #[test]
    fn daytime_window_uses_inclusive_start_and_exclusive_end() {
        let q = queue(9 * 60, 18 * 60, &[1, 2, 3, 4, 5]);
        assert!(!schedule_allows_at(&q, 1, 8 * 60 + 59));
        assert!(schedule_allows_at(&q, 1, 9 * 60));
        assert!(schedule_allows_at(&q, 5, 18 * 60 - 1));
        assert!(!schedule_allows_at(&q, 5, 18 * 60));
        assert!(!schedule_allows_at(&q, 6, 10 * 60));
    }

    #[test]
    fn overnight_window_keeps_the_starting_weekday() {
        let q = queue(22 * 60, 6 * 60, &[1]);
        assert!(schedule_allows_at(&q, 1, 22 * 60));
        assert!(schedule_allows_at(&q, 1, 23 * 60 + 59));
        // Tuesday 02:00 is still Monday night's window.
        assert!(schedule_allows_at(&q, 2, 2 * 60));
        assert!(schedule_allows_at(&q, 2, 5 * 60 + 59));
        assert!(!schedule_allows_at(&q, 2, 6 * 60));
        assert!(!schedule_allows_at(&q, 1, 2 * 60));
        // Sunday night's window continues into Monday.
        let sunday = queue(22 * 60, 6 * 60, &[7]);
        assert!(schedule_allows_at(&sunday, 1, 3 * 60));
    }

    #[test]
    fn disabled_schedule_never_blocks_and_full_day_is_open() {
        assert!(schedule_allows_at(&Queue::default(), 3, 0));
        let q = queue(0, 1440, &[1, 2, 3, 4, 5, 6, 7]);
        assert!(schedule_allows_at(&q, 7, 1439));
    }

    #[test]
    fn retry_delay_backs_off_and_is_capped() {
        assert_eq!(retry_delay_seconds(5, 1), 5);
        assert_eq!(retry_delay_seconds(5, 2), 10);
        assert_eq!(retry_delay_seconds(5, 4), 40);
        assert_eq!(retry_delay_seconds(300, 9), 3600);
    }

    #[test]
    fn auth_and_integrity_errors_are_not_auto_retried() {
        assert!(!is_retryable(&TaskError::new("credential_missing", "x")));
        assert!(!is_retryable(&TaskError::new("checksum_mismatch", "x")));
        assert!(is_retryable(&TaskError::new("timeout", "x")));
        assert!(is_retryable(&TaskError::new("http_error", "HTTP 503 Service Unavailable")));
        assert!(is_retryable(&TaskError::new("http_error", "HTTP 429 Too Many Requests")));
        assert!(!is_retryable(&TaskError::new("http_error", "HTTP 404 Not Found")));
        assert!(!is_retryable(&TaskError::new("http_error", "HTTP 403 Forbidden")));
        assert!(!is_retryable(&TaskError::new("io_error", "disk full")));
        assert!(!is_retryable(&TaskError::new("verification_failed", "checksum mismatch")));
    }

    #[test]
    fn queue_completion_action_requires_every_task_to_succeed() {
        assert!(!queue_all_completed(&[]));
        assert!(queue_all_completed(&[TaskStatus::Completed, TaskStatus::Completed]));
        assert!(!queue_all_completed(&[TaskStatus::Completed, TaskStatus::Failed]));
        assert!(!queue_all_completed(&[TaskStatus::Completed, TaskStatus::Paused]));
        assert!(!queue_all_completed(&[TaskStatus::Completed, TaskStatus::Queued]));
    }
}
