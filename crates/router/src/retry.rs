//! Retrying transient failures.
//!
//! A model server that is waking up, a network that is not up yet after a
//! restart, a DNS hiccup or a provider's 429/5xx are transient: the same
//! request works a little later. A job budget, a cancellation, a refusal or
//! a bad request are not, and are never retried.
//!
//! Two levels use this:
//! * one model call ([`call_with_retry`]): a few quick retries with capped
//!   exponential backoff (2 s, 4 s, 8 s, ... at most 60 s);
//! * a whole job whose planning or research failed transiently
//!   ([`requeue_or_fail`]): back to `queued` with a not-before time
//!   (`retry_base_s` doubling up to `retry_max_s`), at most `job_retries`
//!   times; the job's log says which attempt it is.

use crate::core::Core;
use crate::jobs::JobState;
use throng_swarmnet::now_s;

/// Text markers of failures that go away by themselves.
const TRANSIENT: &[&str] = &[
    "network unreachable",
    "network is unreachable",
    "connection refused",
    "actively refused",
    "os error 10061",
    "os error 10051",
    "os error 10060",
    "os error 10065",
    "no such host is known",
    "connection reset",
    "connection aborted",
    "broken pipe",
    "no route to host",
    "host is unreachable",
    "timed out",
    "timeout",
    "temporary failure in name resolution",
    "failed to lookup address",
    "name or service not known",
    "resolve ",
    "dns",
    "unexpected eof",
    "bad status line",
    "connection closed",
    "empty reply",
    "incomplete message",
    "loading model",
    "model is loading",
    "server is busy",
    "overloaded",
    "service unavailable",
    "bad gateway",
    "gateway timeout",
];

/// Markers that make a failure permanent even when a transient marker is
/// also present (a budget, a cancellation, a refusal).
const PERMANENT: &[&str] = &["budget", "cancelled", "declined", "no such job", "no ", "api key", "not allowed", "permission", "invalid_request", "401", "403"];

/// Is this error worth retrying?
pub fn transient(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    if let Some(code) = model_status(&e) {
        return code == 408 || code == 409 || code == 425 || code == 429 || code == 529 || (500..600).contains(&code);
    }
    let perm = PERMANENT.iter().any(|p| match *p {
        // "no " alone is too broad; only "no <x> api key" style messages
        "no " => e.contains("no ") && e.contains("key on the coordinator"),
        p => e.contains(p),
    });
    !perm && TRANSIENT.iter().any(|t| e.contains(t))
}

/// The HTTP status of a "model API <code>: ..." error.
fn model_status(e: &str) -> Option<u16> {
    let i = e.find("model api ")?;
    e[i + 10..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()
}

/// Is this HTTP status transient (worth a retry of the same request)?
pub fn transient_status(code: u16) -> bool {
    matches!(code, 408 | 425 | 429 | 500 | 502 | 503 | 504 | 529)
}

/// Seconds to wait before attempt `n` (1-based) of something that failed:
/// `base * 2^(n-1)`, at most `max`.
pub fn backoff(n: u32, base: u64, max: u64) -> u64 {
    base.saturating_mul(1u64 << (n.saturating_sub(1)).min(20)).min(max).max(1)
}

/// A model call, retried on transient network errors and statuses
/// (429, 5xx, the model server waking up): at most `tries` attempts with
/// capped exponential backoff. `note` is told about each retry.
pub fn call_with_retry<F, N>(tries: u32, mut call: F, mut note: N) -> Result<throng_swarmnet::minihttp::Response, String>
where
    F: FnMut() -> Result<throng_swarmnet::minihttp::Response, String>,
    N: FnMut(String),
{
    let tries = tries.max(1);
    let mut n = 1;
    loop {
        let r = call();
        let retry = match &r {
            Ok(resp) => transient_status(resp.status),
            Err(e) => transient(e),
        };
        if !retry || n >= tries {
            return r;
        }
        let wait = match &r {
            Ok(resp) => resp.header("retry-after").and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0).max(backoff(n, 2, 60)).min(90),
            Err(_) => backoff(n, 2, 60),
        };
        note(format!("model call failed transiently ({}); retry {n}/{} in {wait}s", what(&r), tries - 1));
        std::thread::sleep(std::time::Duration::from_secs(wait));
        n += 1;
    }
}

fn what(r: &Result<throng_swarmnet::minihttp::Response, String>) -> String {
    match r {
        Ok(resp) => format!("HTTP {}", resp.status),
        Err(e) => e.chars().take(160).collect(),
    }
}

/// A job's planning or research failed with `err`. A transient failure puts
/// it back in the queue with a not-before time (at most `job_retries`
/// times); anything else, or the last attempt, fails the job. Returns true
/// when it was requeued.
pub fn requeue_or_fail(core: &Core, job: &mut crate::jobs::Job, err: &str) -> bool {
    if transient(err) && job.retries < core.cfg.job_retries {
        job.retries += 1;
        let wait = backoff(job.retries, core.cfg.retry_base_s, core.cfg.retry_max_s);
        job.retry_at = now_s() + wait;
        job.state = JobState::Queued;
        job.error = Some(format!("transient: {err}"));
        job.say(format!("transient failure: {err}; retry {}/{} in {wait}s", job.retries, core.cfg.job_retries));
        true
    } else {
        job.state = JobState::Failed;
        job.error = Some(err.to_string());
        if job.retries > 0 {
            job.say(format!("failed after {} retries: {err}", job.retries));
        } else {
            job.say(format!("failed: {err}"));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        for e in [
            "planning: connect 10.0.2.2: Network unreachable (os error 101)",
            "connect 127.0.0.1:1234: Connection refused (os error 111)",
            "resolve api.anthropic.com: failed to lookup address information: Temporary failure in name resolution",
            "model API 503: {\"error\":{\"message\":\"Loading model\"}}",
            "model API 429: rate limited",
            "model API 502: bad gateway",
            "read: Resource temporarily unavailable: timed out",
            "connect 127.0.0.1: No connection could be made because the target machine actively refused it. (os error 10061)",
        ] {
            assert!(transient(e), "{e}");
        }
        for e in [
            "job budget $1.00 spent",
            "cancelled",
            "the model declined",
            "model API 400: bad request",
            "model API 401: invalid x-api-key",
            "model API 404: no such model",
            "no anthropic API key on the coordinator",
            "coordinator daily budget spent",
            "empty reply (finish \"SAFETY\")",
        ] {
            assert!(!transient(e), "{e}");
        }
    }

    #[test]
    fn backoff_is_capped_and_exponential() {
        assert_eq!(backoff(1, 30, 900), 30);
        assert_eq!(backoff(2, 30, 900), 60);
        assert_eq!(backoff(3, 30, 900), 120);
        assert_eq!(backoff(10, 30, 900), 900);
        assert_eq!(backoff(64, 30, 900), 900);
    }

    #[test]
    fn calls_retry_only_transient_failures() {
        let mut n = 0;
        let mut notes = vec![];
        let r = call_with_retry(
            3,
            || {
                n += 1;
                if n < 2 {
                    Err("connect: Network unreachable (os error 101)".into())
                } else {
                    Ok(throng_swarmnet::minihttp::Response { status: 200, headers: vec![], body: b"ok".to_vec() })
                }
            },
            |s| notes.push(s),
        );
        assert_eq!(r.unwrap().status, 200);
        assert_eq!(n, 2);
        assert_eq!(notes.len(), 1);
        let mut n = 0;
        let r = call_with_retry(
            3,
            || {
                n += 1;
                Ok(throng_swarmnet::minihttp::Response { status: 400, headers: vec![], body: vec![] })
            },
            |_| {},
        );
        assert_eq!(r.unwrap().status, 400);
        assert_eq!(n, 1, "a 400 is never retried");
    }
}
