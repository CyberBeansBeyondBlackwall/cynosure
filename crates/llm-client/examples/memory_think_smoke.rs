mod support;

use std::{error::Error, sync::Arc};

use cynosure_contract::{think::Think, types::Value};
use cynosure_llm_client::{ConfiguredThink, MemoryThink};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    if std::env::args().skip(1).ne(["--live".to_owned()]) {
        return Err("pass --live to send the built-in synthetic email and memory to the configured endpoint".into());
    }
    let (_temp, path, store) = support::fixture(true);
    let tag = support::id("tag-backend");
    let proposals = store.proposal_writer()?;
    proposals.propose_tag("roster", &tag, "Backend")?;
    proposals.associate("roster", &support::id("ivan"), &tag)?;
    store.put_source("user-decision", "Synthetic user approved the Backend tag.")?;
    store
        .curator()?
        .decide("user-decision", &support::approve_choice(&store, &tag))?;
    let model = Arc::new(ConfiguredThink::from_env()?);
    let think = MemoryThink::open(model, store.reader(), 5)?;
    let mut request = support::request();
    request
        .spec
        .task
        .push_str(" In find_entities, also filter by the approved tag ID tag-backend.");
    let Value::Record(answer) = think.think(request).await? else {
        return Err("unexpected response shape".into());
    };
    let calls: u32 = rusqlite::Connection::open(&path)?.query_row(
        "SELECT count(DISTINCT tool) FROM llm_tool_audit WHERE outcome = 'ok' AND tool IN ('find_entities', 'read_entity')", [], |row| row.get(0),
    )?;
    if calls != 2
        || answer["status"] != support::text("match")
        || answer["entity"] != Value::Optional(Some(Box::new(support::text("ivan"))))
        || !matches!(&answer["reasons"], Value::List(reasons) if !reasons.is_empty())
    {
        return Err(
            "model did not use both lookup tools and match the synthetic sender with reasons"
                .into(),
        );
    }
    println!("Memory Think matched the synthetic sender with reasons after both lookups.");
    Ok(())
}
