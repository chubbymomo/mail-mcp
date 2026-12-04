//! MCP Apps UI for `compose_message` (extension `io.modelcontextprotocol/ui`,
//! spec 2026-01-26).
//!
//! `compose_message` validates a draft and returns it as `structuredContent`;
//! its `_meta.ui.resourceUri` points hosts that support MCP Apps at the card
//! served here. The card shows From/To/Cc/Bcc/Subject/body with Edit and Send,
//! and only sends when the user presses Send, by asking the host to call the
//! account's existing send tool. Hosts without MCP Apps ignore the `_meta` and
//! get the same result as ordinary text.

use rmcp::model::{MetaObject, ReadResourceResult, Resource, ResourceContents};
use serde_json::json;

use super::{
    MailImapServer, validate_account_id, validate_email_no_wrapper_leak, validate_email_recipients,
};
use crate::errors::{AppError, AppResult};
use crate::models::ComposeMessageInput;

/// The card's resource URI.
pub(super) const URI: &str = "ui://mail-mcp/compose.html";
/// MIME type the spec requires for MCP App HTML.
const MIME_TYPE: &str = "text/html;profile=mcp-app";
/// Self-contained HTML (inline script and style, no network access).
const HTML: &str = include_str!("compose_ui.html");

fn ui_meta(value: serde_json::Value) -> MetaObject {
    let mut meta = MetaObject::new();
    meta.insert("ui".to_owned(), value);
    meta
}

/// Tool `_meta` linking `compose_message` to the card.
pub(super) fn tool_meta() -> MetaObject {
    ui_meta(json!({ "resourceUri": URI }))
}

/// Resource `_meta`: no `csp`, so the host grants no external origins.
fn resource_meta() -> MetaObject {
    ui_meta(json!({ "prefersBorder": true }))
}

/// The card as listed by `resources/list`.
pub(super) fn resource() -> Resource {
    let mut resource = Resource::new(URI, "compose_message")
        .with_title("Email draft")
        .with_description("Interactive draft card with Edit and Send for compose_message")
        .with_mime_type(MIME_TYPE);
    resource.meta = Some(resource_meta());
    resource
}

/// `resources/read` for the card; `None` for any other URI.
pub(super) fn read(uri: &str) -> Option<ReadResourceResult> {
    (uri == URI).then(|| {
        ReadResourceResult::new(vec![
            ResourceContents::text(HTML, URI)
                .with_mime_type(MIME_TYPE)
                .with_meta(resource_meta()),
        ])
    })
}

/// The existing tool that sends for an account: SMTP when the account has it,
/// otherwise Microsoft Graph (personal Outlook/Hotmail, where SMTP is blocked).
fn send_tool_for(has_smtp: bool, has_graph: bool) -> Option<&'static str> {
    if has_smtp {
        Some("smtp_send_message")
    } else if has_graph {
        Some("graph_send_message")
    } else {
        None
    }
}

impl MailImapServer {
    /// Validate a draft the same way the send tools do and describe it for the
    /// card. Sends nothing.
    pub(super) fn compose_message_impl(
        &self,
        input: ComposeMessageInput,
    ) -> AppResult<(String, serde_json::Value)> {
        validate_account_id(&input.account_id)?;
        validate_email_recipients(&input.to, "to")?;
        if !input.cc.is_empty() {
            validate_email_recipients(&input.cc, "cc")?;
        }
        if !input.bcc.is_empty() {
            validate_email_recipients(&input.bcc, "bcc")?;
        }
        if input.subject.is_empty() || input.subject.len() > 998 {
            return Err(AppError::invalid("subject must be 1..998 characters"));
        }
        if input.body_text.is_none() && input.body_html.is_none() {
            return Err(AppError::invalid(
                "at least one of body_text or body_html is required",
            ));
        }
        if let Some(text) = input.body_text.as_deref() {
            validate_email_no_wrapper_leak("body_text", text)?;
        }
        if let Some(html) = input.body_html.as_deref() {
            validate_email_no_wrapper_leak("body_html", html)?;
        }

        let id = &input.account_id;
        let smtp = self.config.smtp_accounts.get(id);
        let has_graph = self.config.graph_oauth2_accounts.contains_key(id);
        let send_tool = send_tool_for(smtp.is_some(), has_graph).ok_or_else(|| {
            AppError::invalid(format!(
                "account '{id}' has no SMTP or Graph configuration to send with"
            ))
        })?;
        let from = smtp
            .map(|s| s.effective_from().to_owned())
            .or_else(|| self.config.accounts.get(id).map(|a| a.user.clone()))
            .unwrap_or_default();

        let summary = format!(
            "Draft to {} prepared; NOT sent. Hosts with MCP Apps show it as a card \
             and the user sends it with its Send button, so do not call {send_tool} \
             for it yourself. Without the card, show the usual preview and call \
             {send_tool} only after the user confirms.",
            input.to.join(", ")
        );
        let data = json!({
            "account_id": input.account_id,
            "from": from,
            "to": input.to,
            "cc": input.cc,
            "bcc": input.bcc,
            "subject": input.subject,
            "body_text": input.body_text,
            "body_html": input.body_html,
            "send_tool": send_tool,
            "send_enabled": self.config.smtp_write_enabled,
        });
        Ok((summary, data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_meta_links_the_card() {
        let meta = serde_json::to_value(tool_meta()).unwrap();
        assert_eq!(meta, json!({ "ui": { "resourceUri": URI } }));
    }

    #[test]
    fn card_is_listed_and_readable_as_an_mcp_app() {
        let listed = serde_json::to_value(resource()).unwrap();
        assert_eq!(listed["uri"], URI);
        assert_eq!(listed["mimeType"], MIME_TYPE);

        let read = serde_json::to_value(read(URI).expect("card")).unwrap();
        let contents = &read["contents"][0];
        assert_eq!(contents["uri"], URI);
        assert_eq!(contents["mimeType"], "text/html;profile=mcp-app");
        assert_eq!(contents["_meta"]["ui"]["prefersBorder"], true);
        assert!(contents["_meta"]["ui"].get("csp").is_none());
        let html = contents["text"].as_str().unwrap();
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("ui/initialize"));
        assert!(html.contains("tools/call"));
    }

    #[test]
    fn other_uris_are_not_served() {
        assert!(read("ui://mail-mcp/other.html").is_none());
        assert!(read("file:///etc/passwd").is_none());
    }

    #[test]
    fn send_tool_prefers_smtp_then_graph() {
        assert_eq!(send_tool_for(true, true), Some("smtp_send_message"));
        assert_eq!(send_tool_for(true, false), Some("smtp_send_message"));
        assert_eq!(send_tool_for(false, true), Some("graph_send_message"));
        assert_eq!(send_tool_for(false, false), None);
    }
}
