//! Background work, kept in the database so a crash or restart does not lose it.

use anyhow::Result;
use sqlx::SqlitePool;

const MAX_ATTEMPTS: i64 = 4;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Job {
    pub id: i64,
    pub campaign_id: String,
    pub kind: String,
    pub ref_id: String,
    pub attempts: i64,
}

/// Adds a job. Does nothing if the same one is already there.
pub async fn enqueue(pool: &SqlitePool, campaign_id: &str, kind: &str, ref_id: &str) -> Result<()> {
    sqlx::query("INSERT OR IGNORE INTO jobs (campaign_id, kind, ref_id) VALUES (?, ?, ?)")
        .bind(campaign_id).bind(kind).bind(ref_id)
        .execute(pool).await?;
    Ok(())
}

/// Puts jobs that were cut off by a restart back in the queue.
pub async fn requeue_interrupted(pool: &SqlitePool) -> Result<()> {
    sqlx::query("UPDATE jobs SET status = 'queued' WHERE status = 'running'").execute(pool).await?;
    Ok(())
}

pub async fn next(pool: &SqlitePool) -> Result<Option<Job>> {
    Ok(sqlx::query_as::<_, Job>(
        "UPDATE jobs SET status = 'running', attempts = attempts + 1, updated_at = datetime('now')
         WHERE id = (SELECT id FROM jobs WHERE status = 'queued' AND run_after <= datetime('now')
                     ORDER BY id LIMIT 1)
         RETURNING id, campaign_id, kind, ref_id, attempts"
    )
    .fetch_optional(pool).await?)
}

pub async fn finish(pool: &SqlitePool, id: i64, detail: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE jobs SET status = 'done', detail = ?, updated_at = datetime('now') WHERE id = ?")
        .bind(detail).bind(id).execute(pool).await?;
    Ok(())
}

/// Schedules another try, or gives up. Returns true once it has given up.
pub async fn fail(pool: &SqlitePool, job: &Job, error: &str) -> Result<bool> {
    let give_up = job.attempts >= MAX_ATTEMPTS;
    let wait = format!("+{} seconds", 15 * job.attempts * job.attempts);
    sqlx::query(
        "UPDATE jobs SET status = ?, detail = ?, run_after = datetime('now', ?), updated_at = datetime('now')
         WHERE id = ?"
    )
    .bind(if give_up { "failed" } else { "queued" }).bind(error).bind(wait).bind(job.id)
    .execute(pool).await?;
    Ok(give_up)
}
