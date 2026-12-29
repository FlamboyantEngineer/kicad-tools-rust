//! Files and pictures inside items, such as the 3D model that a footprint embeds. As text they can
//! be many megabytes, which no caller reads: a tool answers with their size, and an edit that gives
//! that answer back keeps them.

use serde_json::{Value as Json, json};

use super::super::document::same_id;
use super::super::proto::Message;
use super::super::{ApiError, Document, item_id};
use super::invalid;

/// The members that hold them, with what an answer says in their place.
const HELD: [(&str, &str); 2] = [("data", "dataLeftOut"), ("imageData", "imageDataLeftOut")];

/// The most characters of base64 that an answer shows.
const SHOWN: usize = 1_000;

/// `item` with the number of bytes in place of long data.
pub(super) fn left_out(mut item: Json) -> Json {
    replace(&mut item);
    item
}

fn replace(json: &mut Json) {
    match json {
        Json::Object(members) => {
            for (name, instead) in HELD {
                let long = |data: &&str| data.len() > SHOWN;
                if let Some(data) = members.get(name).and_then(Json::as_str).filter(long) {
                    let bytes = data.trim_end_matches('=').len() * 3 / 4;
                    members.remove(name);
                    members.insert(instead.to_owned(), json!(bytes));
                }
            }
            members.values_mut().for_each(replace);
        }
        Json::Array(items) => items.iter_mut().for_each(replace),
        Json::Null | Json::Bool(_) | Json::Number(_) | Json::String(_) => {}
    }
}

/// Whether data is left out anywhere in `json`.
fn lacks(json: &Json) -> bool {
    match json {
        Json::Object(members) => {
            HELD.iter()
                .any(|(_, instead)| members.contains_key(*instead))
                || members.values().any(lacks)
        }
        Json::Array(items) => items.iter().any(lacks),
        Json::Null | Json::Bool(_) | Json::Number(_) | Json::String(_) => false,
    }
}

/// A new item cannot say that its data is left out.
pub(super) fn complete(item: &Json) -> Result<(), ApiError> {
    if lacks(item) {
        return Err(invalid(
            "a new item has data left out: duplicate the item, or place it from its library",
        ));
    }
    Ok(())
}

/// Puts the data of the items in `document` back into updates that repeat them without it.
pub(super) fn restore(document: &Document, update: &mut [(&str, Json)]) -> Result<(), ApiError> {
    let ids: Vec<&str> = update
        .iter()
        .filter(|(_, json)| lacks(json))
        .map(|(id, _)| *id)
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let items = document.items_by_id(&ids)?;
    for (id, json) in update.iter_mut().filter(|(_, json)| lacks(json)) {
        let item = items
            .iter()
            .find(|item| same_id(item_id(item)) == same_id(id));
        fill(json, &item.map_or(Json::Null, Message::to_json));
        if lacks(json) {
            return Err(invalid(format!(
                "{id} has no such data to keep: leave the member out, or give its data"
            )));
        }
    }
    Ok(())
}

/// Takes left out data from the same place in `old`. Files are found by their name.
fn fill(new: &mut Json, old: &Json) {
    match new {
        Json::Object(members) => {
            for (name, instead) in HELD {
                if members.contains_key(instead)
                    && let Some(data) = old.get(name)
                {
                    members.remove(instead);
                    members.insert(name.to_owned(), data.clone());
                }
            }
            for (name, member) in members {
                fill(member, &old[name.as_str()]);
            }
        }
        Json::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                let same = match item.get("name") {
                    Some(name) => old
                        .as_array()
                        .and_then(|old| old.iter().find(|old| old.get("name") == Some(name))),
                    None => old.get(index),
                };
                fill(item, same.unwrap_or(&Json::Null));
            }
        }
        Json::Null | Json::Bool(_) | Json::Number(_) | Json::String(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn footprint() -> Json {
        json!({"id": {"value": "a"}, "definition": {"embeddedFiles": {"files": [
            {"name": "small.txt", "data": "YQ=="},
            {"name": "body.step", "data": "QUJD".repeat(5_000), "dataHash": "h"}]}}})
    }

    /// KT-TOOLS-1.13
    #[test]
    fn a_long_file_is_answered_by_its_size_and_kept_by_an_edit() {
        let whole = footprint();
        let short = left_out(whole.clone());
        let files = &short["definition"]["embeddedFiles"]["files"];
        assert_eq!(files[0]["data"], "YQ==");
        assert_eq!(
            files[1],
            json!({"name": "body.step", "dataLeftOut": 15_000, "dataHash": "h"})
        );
        assert!(complete(&short).is_err());
        assert!(complete(&whole).is_ok());

        let mut back = short.clone();
        fill(&mut back, &whole);
        assert_eq!(back, whole);
        // A file is found by its name, also when another one is taken out before it.
        let mut fewer = json!({"definition": {"embeddedFiles": {"files": [files[1]]}}});
        fill(&mut fewer, &whole);
        assert_eq!(
            fewer["definition"]["embeddedFiles"]["files"][0],
            whole["definition"]["embeddedFiles"]["files"][1]
        );
        // One that the item does not hold stays without its data.
        let mut other = json!({"definition": {"embeddedFiles": {"files": [
            {"name": "other.step", "dataLeftOut": 9}]}}});
        fill(&mut other, &whole);
        assert!(lacks(&other));
    }
}
