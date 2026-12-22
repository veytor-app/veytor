//! Commit start to SSE delivery on the same host. The live phase
//! precedes the mixed workload, so its single writer orders the commit samples.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ats_core::auth::sessions::SessionToken;
use reqwest::{Client, Response};
use sqlx::PgConnection;
use uuid::Uuid;

use super::pipeline_board::Dataset;
use crate::api::RequestLine;
use crate::report::Tally;

const SUBSCRIBERS: usize = 4;
const MOVES: usize = 100;

struct Subscriber {
    response: Response,
    pending: Vec<u8>,
}

impl Subscriber {
    async fn next(&mut self, application: Uuid) -> Result<u64, String> {
        loop {
            if let Some(end) = self.pending.windows(2).position(|pair| pair == b"\n\n") {
                let bytes: Vec<_> = self.pending.drain(..end + 2).collect();
                let frame = std::str::from_utf8(&bytes).map_err(|_| "invalid event text")?;
                let Some(kind) = frame.lines().find_map(|line| line.strip_prefix("event:")) else {
                    continue;
                };
                match kind.trim() {
                    "resync" | "live" | "delayed" => continue,
                    "applications_moved" => {}
                    _ => return Err("unexpected event in the live phase".into()),
                }
                let data = frame
                    .lines()
                    .find_map(|line| line.strip_prefix("data:"))
                    .ok_or("missing move data")?;
                let data: serde_json::Value =
                    serde_json::from_str(data).map_err(|_| "invalid move data")?;
                if data["application_ids"] != serde_json::json!([application]) {
                    return Err("lost or out-of-order move".into());
                }
                return Ok(SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| "invalid clock")?
                    .as_micros() as u64);
            }
            let chunk = self
                .response
                .chunk()
                .await
                .map_err(|_| "subscriber read failed")?
                .ok_or("subscriber disconnected")?;
            self.pending.extend_from_slice(&chunk);
            if self.pending.len() > 256 * 1024 {
                return Err("oversized frame".into());
            }
        }
    }
}

pub async fn drive(
    connection: &mut PgConnection,
    dataset: &Dataset,
    origin: &str,
    key: &str,
) -> Result<Vec<Vec<u64>>, String> {
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "live client failed")?;
    let base = format!("{origin}/v1/business-units/{}", dataset.unit);
    let mut subscribers = Vec::new();
    for _ in 0..SUBSCRIBERS {
        let token = SessionToken::generate();
        sqlx::query("INSERT INTO sessions (id, organization_id, user_id, token_hash, created_at, last_seen_at, idle_expires_at, absolute_expires_at)
        VALUES ($1, $2, md5('ats-load:user')::uuid, $3, now(), now(), now()+interval '1 hour', now()+interval '2 hours')")
            .bind(Uuid::new_v4()).bind(dataset.organization).bind(token.hash().to_vec())
            .execute(&mut *connection).await.map_err(|error| error.to_string())?;
        let response = client
            .get(format!("{base}/jobs/{}/pipeline/events", dataset.large.id))
            .header(
                "cookie",
                format!("__Host-talvoro_session={}", token.cookie_value()),
            )
            .send()
            .await
            .and_then(Response::error_for_status)
            .map_err(|_| "cannot subscribe to the large job")?;
        subscribers.push(Subscriber {
            response,
            pending: Vec::new(),
        });
    }
    let mut samples = Vec::new();
    for (application, from) in dataset.owned_by(0).into_iter().take(MOVES) {
        let stages = dataset.large.stages;
        let body =
            serde_json::json!({"from_stage_id": stages[from], "to_stage_id": stages[(from+1)%4]});
        let send = client
            .post(format!("{base}/applications/{application}/move-stage"))
            .bearer_auth(key)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send();
        let receive = async {
            let mut readers = tokio::task::JoinSet::new();
            for mut subscriber in subscribers.drain(..) {
                readers.spawn(async move {
                    let at = subscriber.next(application).await?;
                    Ok::<_, String>((subscriber, at))
                });
            }
            let mut times = Vec::new();
            while let Some(result) = readers.join_next().await {
                let (subscriber, at) = result.map_err(|_| "subscriber task failed")??;
                subscribers.push(subscriber);
                times.push(at);
            }
            Ok::<_, String>(times)
        };
        let (response, times) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(send, receive)
        })
        .await
        .map_err(|_| "a live move or subscriber timed out")?;
        response
            .and_then(Response::error_for_status)
            .map_err(|_| "live move failed")?;
        samples.push(times?);
    }
    Ok(samples)
}

pub fn record(
    samples: &[Vec<u64>],
    commits: &[u64],
    requests: &mut Vec<RequestLine>,
    tally: &mut Tally,
) -> Result<(), String> {
    if samples.len() != MOVES
        || commits.len() != MOVES
        || samples.iter().any(|row| row.len() != SUBSCRIBERS)
    {
        return Err("incomplete live delivery measurements".into());
    }
    for (times, commit) in samples.iter().zip(commits) {
        for time in times {
            let latency_us = time
                .checked_sub(*commit)
                .ok_or("frame preceded commit timestamp")?;
            requests.push(RequestLine {
                method: "SSE".into(),
                route: "applications_moved".into(),
                status: 200,
                latency_us,
            });
        }
    }
    tally
        .requests
        .insert("live_delivery", (MOVES * SUBSCRIBERS) as u64);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_move_needs_every_subscriber_and_a_commit() {
        let mut rows = vec![vec![125; SUBSCRIBERS]; MOVES];
        let mut requests = Vec::new();
        let mut tally = Tally::default();
        let commits = vec![100; MOVES];
        assert!(record(&rows, &[], &mut requests, &mut tally).is_err());
        record(&rows, &commits, &mut requests, &mut tally).unwrap();
        assert!(!tally.requests.contains_key("single_move"));
        assert_eq!(requests.len(), MOVES * SUBSCRIBERS);
        assert!(record(&rows, &vec![100; MOVES + 1], &mut requests, &mut tally).is_err());
        assert!(requests.iter().all(|r| r.latency_us == 25));
        rows[0].pop();
        assert!(record(&rows, &commits, &mut requests, &mut tally).is_err());
    }
}
