//! Collect and project bounded per-turn tool activity for the Workspace UI.
use super::valid_transcript_char;
use serde::Serialize;
use serde_json::{Value, json};

const MAX_TOOL_OUTPUT: usize = 8 * 1024;

#[derive(Clone, Serialize)]
struct ToolOutput {
    id: String,
    title: String,
    text: String,
    truncated: bool,
}

#[derive(Clone, Default)]
pub(super) struct ActivityLog {
    notices: Vec<(String, Value)>,
    output: Vec<ToolOutput>,
    incomplete: bool,
    teams: Vec<Value>,
}

impl ActivityLog {
    pub(super) fn record(&mut self, event: &Value) -> bool {
        if event["type"] == "team_activity_limit" {
            self.mark_incomplete();
            return true;
        }
        if event["type"] == "team_activity" {
            let Some(slot) = event["slot"]
                .as_u64()
                .and_then(|slot| usize::try_from(slot).ok())
            else {
                return false;
            };
            let mut row = json!({"status":event["status"],"roles":event["roles"]});
            if let Some(status) = event.get("toolStatus") {
                row["toolStatus"] = status.clone();
            }
            if let Some(previous) = self.teams.get_mut(slot) {
                *previous = row;
            } else if slot == self.teams.len()
                && self.teams.len() + self.notices.len() < crate::tools::WORKSPACE_TOOL_LIMIT
            {
                self.teams.push(row);
            } else {
                self.mark_incomplete();
            }
            return true;
        }
        let Some(id) = event["activityId"].as_str() else {
            return false;
        };
        let limit = crate::tools::WORKSPACE_TOOL_LIMIT;
        match event["type"].as_str() {
            Some("activity") => {
                let p = &event["toolPresentation"];
                if !matches!(p["kind"].as_str(), Some("tool_call" | "tool_page")) {
                    return false;
                }
                if let Some((_, row)) = self.notices.iter_mut().find(|(key, _)| key == id) {
                    row.clone_from(p);
                } else if self.notices.len() + self.teams.len() < limit {
                    self.notices.push((id.into(), p.clone()));
                }
            }
            Some(kind @ ("tool_output" | "tool_result")) => {
                let Some(text) = event["text"].as_str() else {
                    return false;
                };
                let row = match self.output.iter().position(|row| row.id == id) {
                    Some(i) => &mut self.output[i],
                    None if self.output.len() < limit => {
                        self.output.push(ToolOutput {
                            id: id.into(),
                            title: event["tool"].as_str().unwrap_or("Tool").into(),
                            text: String::new(),
                            truncated: false,
                        });
                        self.output.last_mut().unwrap()
                    }
                    None => return false,
                };
                if kind == "tool_result" {
                    row.text.clear();
                    row.truncated = false;
                }
                if !row.truncated {
                    row.truncated = append_limited(&mut row.text, text, MAX_TOOL_OUTPUT);
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn has_details(&self) -> bool {
        !self.notices.is_empty()
            || !self.output.is_empty()
            || !self.teams.is_empty()
            || self.incomplete
    }

    pub(super) fn mark_incomplete(&mut self) {
        self.incomplete = true;
    }

    pub(super) fn view(&self) -> Value {
        let mut rows = Vec::new();
        let mut completed = None;
        let mut push = |p: &Value| {
            let mut row = json!({"id":p["id"], "title":p["tool"], "kind":p["operation"],
                "status":p["status"], "arguments":p["arguments"], "command":p["command"], "skill":p["skill"],
                "icon":p["icon"], "label":p["label"]});
            if let Some(reason) = p.get("commandPreview") {
                row["commandPreview"] = reason.clone();
            }
            if let Some(display) = p.get("commandDisplay") {
                row["commandDisplay"] = display.clone();
            }
            rows.push(row);
        };
        for (_, p) in &self.notices {
            match p["kind"].as_str() {
                Some("tool_call") => push(p),
                Some("tool_page") if p["mode"] == "status" => {
                    completed = p["completed"].as_u64();
                    if !p["active"].is_null() {
                        push(&p["active"]);
                    }
                }
                Some("tool_page") => {
                    for row in p["entries"].as_array().into_iter().flatten() {
                        push(row);
                    }
                }
                _ => {}
            }
        }
        let mut view = json!({"activity":rows,"toolOutput":self.output,"completedTools":completed,"activityIncomplete":self.incomplete});
        if !self.teams.is_empty() {
            view["teams"] = json!(self.teams);
        }
        view
    }
}

pub(super) fn append_limited(output: &mut String, text: &str, maximum: usize) -> bool {
    for c in text.chars().filter(|c| valid_transcript_char(*c)) {
        if output.len() + c.len_utf8() > maximum {
            return true;
        }
        output.push(c);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_the_same_notice_without_altering_its_position() {
        let mut log = ActivityLog::default();
        assert!(!log.has_details());
        for (id, status) in [("one", "running"), ("two", "running"), ("one", "completed")] {
            assert!(log.record(&json!({
                "type":"activity",
                "activityId":id,
                "toolPresentation":{"kind":"tool_call","id":id,"tool":"Read","status":status}
            })));
        }
        let view = log.view();
        let rows = view["activity"].as_array().unwrap();
        assert!(log.has_details());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"], "one");
        assert_eq!(rows[0]["status"], "completed");
        assert_eq!(rows[1]["id"], "two");
        assert_eq!(rows[1]["status"], "running");
        assert_eq!(view["activityIncomplete"], false);
        log.mark_incomplete();
        assert_eq!(log.view()["activityIncomplete"], true);
    }

    #[test]
    fn bounds_tool_output_on_utf8_boundaries_and_replaces_it_with_the_result() {
        let mut log = ActivityLog::default();
        let prefix = "x".repeat(MAX_TOOL_OUTPUT - 1);
        assert!(log.record(&json!({
            "type":"tool_output","activityId":"read","text":format!("{prefix}é")
        })));
        let view = log.view();
        assert_eq!(view["toolOutput"][0]["text"], prefix);
        assert_eq!(view["toolOutput"][0]["truncated"], true);
        assert!(log.record(&json!({
            "type":"tool_result","activityId":"read","text":"ok\u{0000}\n"
        })));
        let view = log.view();
        assert_eq!(view["toolOutput"][0]["text"], "ok\n");
        assert_eq!(view["toolOutput"][0]["truncated"], false);
    }
}
