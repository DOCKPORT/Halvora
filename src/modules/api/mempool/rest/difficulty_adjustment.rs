//! Fetch the difficulty-epoch values from the mempool.space API.
//!
//! The endpoint reports the state of the current difficulty epoch. The UI
//! shows two values: the adjusted average block time (`adjustedTimeAvg`, in
//! milliseconds) and the expected change at the next retarget
//! (`difficultyChange`, in percent). Both are stored in the mempool blocks
//! database so the startup thread and the UI thread share one source.

use crate::modules::app_data_dir::MEMPOOL;
use rusqlite::Connection;
use serde::Deserialize;
use std::path::PathBuf;
use std::time::Duration;

/// The difficulty-adjustment endpoint.
const URL: &str = "https://mempool.space/api/v1/difficulty-adjustment";

/// How long a fetch may run before it fails. Without a timeout a dead or slow
/// server can hang the startup thread or the UI thread forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Minimum seconds between API fetches, matching the halving sync so both
/// stay in step with the 10-minute UI tick.
const FETCH_COOLDOWN_SECS: u64 = 600;

// ── JSON response shape ─────────────────────────────────────────────────

/// The two fields read from the difficulty-adjustment response. Unknown
/// fields are ignored by serde. Each field is optional so a missing value
/// stays distinct from a real zero.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DifficultyAdjustment {
    /// Expected difficulty change at the next retarget, in percent.
    #[serde(default)]
    difficulty_change: Option<f64>,
    /// Adjusted average block time for the current epoch, in milliseconds.
    #[serde(default)]
    adjusted_time_avg: Option<f64>,
}

// ── Public entry point ──────────────────────────────────────────────────

/// Fetch the difficulty adjustment and store it in the mempool blocks DB.
///
/// Call this at startup and on the periodic UI tick. A cooldown keeps the
/// request rate near one per epoch block. This uses the blocking HTTP client,
/// so it must run on an OS thread and never inside iced's runtime.
pub fn fetch_and_store() {
    let db_path = db_path();
    let now = unix_now();

    // Skip the network request while the stored row is still fresh.
    if let Ok(conn) = Connection::open(&db_path) {
        let stored: Option<i64> = conn
            .query_row(
                "SELECT updated_at FROM difficulty_adjustment WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .ok();
        if let Some(ts) = stored {
            let elapsed = now.saturating_sub(ts as u64);
            if elapsed < FETCH_COOLDOWN_SECS {
                return;
            }
        }
    }

    let Some(adjustment) = fetch() else {
        eprintln!("[mempool] could not fetch difficulty adjustment – skipping sync");
        return;
    };
    // A response that omits a field must not overwrite good data with zero.
    let (Some(adjusted_time_avg), Some(difficulty_change)) =
        (adjustment.adjusted_time_avg, adjustment.difficulty_change)
    else {
        eprintln!(
            "[mempool] difficulty adjustment response missing fields – keeping stored values"
        );
        return;
    };

    let Ok(conn) = Connection::open(&db_path) else {
        eprintln!("[mempool] failed to open database {db_path:?}");
        return;
    };
    if let Err(e) = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS difficulty_adjustment (
            id                INTEGER PRIMARY KEY CHECK (id = 1),
            adjusted_time_avg REAL NOT NULL,
            difficulty_change REAL NOT NULL,
            updated_at        INTEGER NOT NULL
        );",
    ) {
        eprintln!("[mempool] failed to create difficulty_adjustment table: {e}");
        return;
    }
    if let Err(e) = conn.execute(
        "INSERT INTO difficulty_adjustment (id, adjusted_time_avg, difficulty_change, updated_at)
         VALUES (1, ?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET
            adjusted_time_avg = excluded.adjusted_time_avg,
            difficulty_change = excluded.difficulty_change,
            updated_at = excluded.updated_at",
        rusqlite::params![adjusted_time_avg, difficulty_change, now as i64],
    ) {
        eprintln!("[mempool] failed to store difficulty adjustment: {e}");
    }
}

// ── Internal helpers ────────────────────────────────────────────────────

/// Return the path to the mempool blocks database.
fn db_path() -> PathBuf {
    let base = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("Halvora").join(MEMPOOL).join("blocks.db")
}

/// Current UNIX time in seconds.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Fetch the difficulty adjustment from the API. Returns `None` on any
/// network or parse error.
fn fetch() -> Option<DifficultyAdjustment> {
    let client = reqwest::blocking::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .ok()?;
    let text = client.get(URL).send().ok()?.text().ok()?;
    serde_json::from_str(&text).ok()
}
