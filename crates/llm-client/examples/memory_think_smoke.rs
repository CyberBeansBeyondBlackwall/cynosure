mod support;

use std::{error::Error, sync::Arc};

use cynosure_contract::{think::Think, types::Value};
use cynosure_llm_client::{ConfiguredThink, MemoryThink};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    if std::env::args().skip(1).ne(["--live".to_owned()]) {
        return Err("pass --live to send the built-in synthetic email and memory to the configured endpoint".into());
    }
    let (_temp, path, store, ivan, _platform) = support::fixture(true);
    let tag = support::reserve(&store, "tag-backend");
    let proposals = store.proposal_writer()?;
    proposals.propose_tag("roster", &tag, "Backend")?;
    proposals.associate("roster", &ivan, &tag)?;
    let pending = support::reserve(&store, "tag-platform");
    proposals.propose_tag("roster", &pending, "Platform")?;
    store.put_source("user-decision", "Synthetic user approved the Backend tag.")?;
    store
        .curator()?
        .decide("user-decision", &support::approve_choice(&store, &tag))?;
    let model = Arc::new(ConfiguredThink::from_env()?);
    let think = MemoryThink::open(model, store.reader(), 6)?;
    let mut request = support::request();
    request
        .spec
        .task
        .push_str(" First use list_slot_names for Contact and list_tags to discover the approved Backend tag ID. In find_entities, also filter by that approved tag.");
    let Value::Record(answer) = think.think(request).await? else {
        return Err("unexpected response shape".into());
    };
    let calls: u32 = rusqlite::Connection::open(&path)?.query_row(
        "SELECT count(DISTINCT tool) FROM llm_tool_audit WHERE outcome = 'ok' AND tool IN ('find_entities', 'read_entity', 'list_slot_names', 'list_tags')", [], |row| row.get(0),
    )?;
    if calls != 4
        || answer["status"] != support::text("match")
        || answer["entity"] != Value::Optional(Some(Box::new(support::text(&ivan.0))))
        || !matches!(&answer["reasons"], Value::List(reasons) if !reasons.is_empty())
    {
        return Err(
            "model did not use all four expected tools and match the synthetic sender with reasons"
                .into(),
        );
    }
    println!("Memory Think matched the synthetic sender with reasons after discovery and lookup.");
    Ok(())
}
