use super::*;
use crate::workflow_repo::{CommitId, preferences::Section};

impl ChatStore {
    pub(crate) fn publish_preference(
        &self,
        commit: &CommitId,
        section: Section,
        text: &str,
        at: i64,
        reply: Option<MessageId>,
    ) -> Result<()> {
        self.write(|db| {
            let exists = db
                .query_row(
                    "SELECT 1 FROM chat_profile_notice WHERE revision=?1",
                    [commit.as_str()],
                    |_| Ok(()),
                )
                .optional()?;
            if exists.is_some() {
                return Ok(());
            }
            let message = self.insert(
                db,
                at,
                ChatBody::Service { text: plain(text) },
                reply.map(|message| ChatLink {
                    message,
                    page: None,
                }),
                None,
            )?;
            db.execute(
                "INSERT INTO chat_profile_notice VALUES (?1, ?2, ?3)",
                params![
                    message.id.0.to_string(),
                    commit.as_str(),
                    serde_json::to_string(&section)?
                ],
            )?;
            Ok(())
        })
    }

    pub(crate) fn preference_notice(&self, message: MessageId) -> Result<Option<Section>> {
        let db = self.0.lock().expect("chat database lock");
        let section = db
            .query_row(
                "SELECT section FROM chat_profile_notice WHERE message=?1",
                [message.0.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        section
            .map(|section| serde_json::from_str(&section).map_err(Into::into))
            .transpose()
    }
}
