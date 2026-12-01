//! Request bodies may outlive the last message referencing them. Index only the
//! header references stored in `deepseek_code_message_trajectory_requests`,
//! using a connection-local temp table so neither the transcript nor the set of
//! distinct hashes lives in RAM.
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};

pub(super) fn index(db: &Connection, check: &dyn Fn() -> Result<()>) -> Result<()> {
    check()?;
    db.execute_batch(
        "CREATE TEMP TABLE export_refs(hash TEXT PRIMARY KEY) WITHOUT ROWID;
         INSERT OR IGNORE INTO temp.export_refs(hash)
         SELECT system_prompt_ref FROM deepseek_code_message_trajectory_requests WHERE system_prompt_ref IS NOT NULL
         UNION
         SELECT tools_ref FROM deepseek_code_message_trajectory_requests WHERE tools_ref IS NOT NULL
         UNION
         SELECT system_messages_ref FROM deepseek_code_message_trajectory_requests WHERE system_messages_ref IS NOT NULL;",
    )?;
    check()?;
    let missing: Option<String> = db
        .query_row(
            "SELECT hash FROM temp.export_refs r WHERE NOT EXISTS (SELECT 1 FROM deepseek_code_request_blobs b WHERE b.hash=r.hash) LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(hash) = missing {
        anyhow::bail!("Missing request blob {hash}");
    }
    Ok(())
}
