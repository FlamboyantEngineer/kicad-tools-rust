//! The project's settings: net classes and text variables.

use std::path::MAIN_SEPARATOR;

use super::proto::Message;
use super::{ApiError, Client};

/// The settings of an open document's project.
#[derive(Debug, Clone)]
pub struct Project {
    client: Client,
    document: Message,
}

/// How a list given to KiCad joins the one it has.
fn merge_mode(replace: bool) -> &'static str {
    if replace { "MMM_REPLACE" } else { "MMM_MERGE" }
}

impl Project {
    pub(super) fn new(client: Client, mut document: Message) -> Self {
        // KiCad compares the path with its own, which ends with a separator.
        let path = document.text("project.path");
        if !path.is_empty() && !path.ends_with(['/', '\\']) {
            let path = format!("{path}{MAIN_SEPARATOR}");
            document.set("project.path", path);
        }
        Self { client, document }
    }

    fn command(&self, name: &str) -> Message {
        let command = Message::new(&format!("common.commands.{name}"));
        if command.has_field("project") {
            let project = self.document.message("project").cloned();
            match project {
                Some(project) => command.with("project", project),
                None => command,
            }
        } else {
            command.with("document", self.document.clone())
        }
    }

    /// The net classes, each a `common.project.NetClass`.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn net_classes(&self) -> Result<Vec<Message>, ApiError> {
        let command = self.command("GetNetClasses");
        let reply = self.client.call_for(&command, &["net_classes"])?;
        Ok(reply.messages("net_classes").cloned().collect())
    }

    /// Changes net classes: those given beside the others, or instead of them.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn set_net_classes(&self, classes: &[Message], replace: bool) -> Result<(), ApiError> {
        let command = self
            .command("SetNetClasses")
            .with("merge_mode", merge_mode(replace))
            .try_with_all("net_classes", classes.to_vec())?;
        self.client.call(&command).map(drop)
    }

    /// Which nets are in which classes: a `common.commands.NetClassAssignmentsResponse`.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn class_assignments(&self) -> Result<Message, ApiError> {
        let command = self.command("GetNetClassAssignments");
        self.client.call_for(&command, &["assignments"])
    }

    /// Puts nets, and patterns of net names, in classes: beside what is assigned, or instead of it.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn assign_classes(
        &self,
        nets: &[(&str, Vec<&str>)],
        patterns: &[(&str, &str)],
        replace: bool,
    ) -> Result<(), ApiError> {
        let command = self
            .command("SetNetClassAssignments")
            .with("merge_mode", merge_mode(replace))
            .with_all(
                "assignments",
                nets.iter().map(|(net, classes)| {
                    Message::new("common.project.NetClassAssignment")
                        .with("net", *net)
                        .with_all("netclasses", classes.clone())
                }),
            )
            .with_all(
                "pattern_assignments",
                patterns.iter().map(|(pattern, class)| {
                    Message::new("common.project.NetClassPatternAssignment")
                        .with("pattern", *pattern)
                        .with("netclass", *class)
                }),
            );
        self.client.call(&command).map(drop)
    }

    /// The text variables with their values.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn text_variables(&self) -> Result<Vec<(String, String)>, ApiError> {
        let command = self.command("GetTextVariables");
        let fields = ["variables.key", "variables.value"];
        let reply = self.client.call_for(&command, &fields)?;
        Ok(reply
            .messages("variables")
            .map(|v| (v.text("key").to_owned(), v.text("value").to_owned()))
            .collect())
    }

    /// Changes text variables: those given beside the others, or instead of them.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn set_text_variables(
        &self,
        variables: &[(&str, &str)],
        replace: bool,
    ) -> Result<(), ApiError> {
        let map: serde_json::Map<_, _> = variables
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).into()))
            .collect();
        let map = serde_json::json!({ "variables": map });
        let map = Message::from_json("common.project.TextVariables", &map)
            .map_err(|e| ApiError::Invalid(e.to_string()))?;
        let command = self
            .command("SetTextVariables")
            .with("merge_mode", merge_mode(replace))
            .with("variables", map);
        self.client.call(&command).map(drop)
    }
}
