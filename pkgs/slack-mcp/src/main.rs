//! Slack over MCP, as the person whose token it is given.

mod docs;
mod schema;
mod slack;
#[cfg(test)]
mod tests;
mod tools;
mod view;

use anyhow::{Context, Result};
use rmcp::ServiceExt;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let variable = |name: &str| std::env::var(name).with_context(|| format!("{name} is not set"));
    let slack = slack::Slack::new(
        "https://slack.com/api",
        "https://files.slack.com",
        variable("SLACK_TOKEN")?,
    )?;
    let server = tools::Server::new(
        slack,
        docs::Docs::new("https://docs.slack.dev/reference/methods"),
        variable("SLACK_MCP_UPLOAD_DIR")?.into(),
        variable("SLACK_MCP_DOWNLOAD_DIR")?.into(),
    );
    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
