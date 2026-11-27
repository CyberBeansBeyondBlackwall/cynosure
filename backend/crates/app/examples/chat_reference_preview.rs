//! Serve or verify the private archive-backed morning preview.
#[tokio::main]
async fn main() -> cynosure_app::Result<()> {
    cynosure_app::reference_preview::run().await
}
