//! Private Workspace's bounded projection of one prompt's native delegation events.
use serde_json::{Value, json};

const MAX_ATTEMPTS: usize = 4;
const ROLES: [&str; 3] = ["worker_1", "worker_2", "reviewer"];

#[derive(Default)]
pub(super) struct WorkspaceTeams {
    attempts: Vec<(String, Attempt)>,
    capped: bool,
}

#[derive(Default)]
struct Attempt {
    group: Option<String>,
    phase: Phase,
    children: [Option<Child>; 3],
    lifecycle: Lifecycle,
    incomplete: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Lifecycle {
    #[default]
    Pending,
    Running,
    Completed,
    Failed,
    Unfinished,
}

impl Lifecycle {
    fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Unfinished)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Unfinished => "unfinished",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Waiting,
    Reserved,
    Reviewed,
    Partial,
    Uncertain,
}

#[derive(PartialEq, Eq)]
struct Child {
    task: String,
    session: String,
    status: &'static str,
}

fn token(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_:".contains(&byte))
    })
}

impl WorkspaceTeams {
    /// A returned vector replaces generic presentation for this delegation
    /// envelope, including explicit output and argument excerpts.
    pub(super) fn update(&mut self, update: &Value, show_calls: bool) -> Option<Vec<Value>> {
        let metadata = &update["_meta"]["soulsteads"];
        let raw = &update["rawOutput"];
        let announced =
            update["sessionUpdate"] == "tool_call" && update["name"] == "delegate_group";
        let group_frame = raw["joined_result_pending"] == true && !raw["group_id"].is_null();
        let slot = token(&update["toolCallId"])
            .and_then(|id| self.attempts.iter().position(|(known, _)| known == id));
        if slot.is_none() && !announced && metadata["tool"] != "delegate_group" && !group_frame {
            return None;
        }
        if !show_calls {
            return Some(vec![]);
        }
        let Some(slot) = slot else {
            let Some(id) = token(&update["toolCallId"]).filter(|_| announced) else {
                return Some(vec![]);
            };
            if self.attempts.len() >= MAX_ATTEMPTS {
                return Some(if std::mem::replace(&mut self.capped, true) {
                    vec![]
                } else {
                    vec![json!({"type":"team_activity_limit"})]
                });
            }
            let slot = self.attempts.len();
            let mut attempt = Attempt::default();
            attempt.update_lifecycle(update);
            if attempt.lifecycle.terminal() {
                attempt.incomplete = true;
            }
            let event = attempt.event(slot);
            self.attempts.push((id.to_owned(), attempt));
            return Some(vec![event]);
        };
        // The first validated reservation owns the group for this prompt,
        // even after that attempt has ended.
        let group_claimed = group_frame
            && self
                .attempts
                .iter()
                .enumerate()
                .any(|(index, (_, attempt))| {
                    index != slot
                        && attempt
                            .group
                            .as_deref()
                            .is_some_and(|id| raw["group_id"] == id)
                });
        let (id, attempt) = &mut self.attempts[slot];
        if attempt.lifecycle.terminal() || update["sessionUpdate"] != "tool_call_update" {
            return Some(vec![]);
        }
        let before = attempt.event(slot);
        attempt.update_lifecycle(update);
        if attempt.lifecycle.terminal() {
            attempt.settle(id, update, metadata);
        } else if raw["joined_result_pending"] == true {
            attempt.incomplete |=
                group_claimed || update["status"] != "in_progress" || !attempt.progress(raw);
        }
        let after = attempt.event(slot);
        Some(if before == after { vec![] } else { vec![after] })
    }

    pub(super) fn finish(&mut self) -> Vec<Value> {
        self.attempts
            .iter_mut()
            .enumerate()
            .filter_map(|(slot, (_, attempt))| {
                if attempt.lifecycle.terminal() {
                    return None;
                }
                let before = attempt.event(slot);
                attempt.lifecycle = Lifecycle::Unfinished;
                attempt.incomplete = true;
                let after = attempt.event(slot);
                (before != after).then_some(after)
            })
            .collect()
    }
}

impl Attempt {
    fn update_lifecycle(&mut self, update: &Value) {
        self.lifecycle = match update["status"].as_str() {
            Some("in_progress" | "running") => Lifecycle::Running,
            Some("completed") => Lifecycle::Completed,
            Some("failed") => Lifecycle::Failed,
            _ => self.lifecycle,
        };
    }

    fn event(&self, slot: usize) -> Value {
        let status = if self.incomplete {
            "incomplete"
        } else {
            match (self.phase, self.lifecycle.terminal()) {
                (Phase::Waiting, _) => "pending",
                (Phase::Reserved, _) => "reserved",
                (_, false) => "joining",
                (Phase::Reviewed, true) => "reviewed",
                (Phase::Partial, true) => "partial",
                (Phase::Uncertain, true) => "uncertain",
            }
        };
        let roles = self.children.each_ref().map(|child| {
            child
                .as_ref()
                .map(|child| child.status)
                .unwrap_or("unreported")
        });
        if self.children.iter().all(Option::is_none)
            && matches!(status, "pending" | "reserved" | "incomplete")
        {
            return json!({"type":"team_activity","slot":slot,"status":"unreported","roles":roles,
                "toolStatus":self.lifecycle.label()});
        }
        json!({"type":"team_activity","slot":slot,"status":status,"roles":roles})
    }

    fn progress(&mut self, raw: &Value) -> bool {
        let Some(group) = token(&raw["group_id"]) else {
            return false;
        };
        match (self.group.as_deref(), raw["group_status"].as_str()) {
            (None, Some("reserved")) if raw["role"].is_null() && raw["child_status"].is_null() => {
                self.group = Some(group.to_owned());
                self.phase = Phase::Reserved;
                return true;
            }
            (Some(known), _) if known == group => {}
            _ => return false,
        }
        if let Some(status) = raw.get("group_status") {
            if !raw["role"].is_null() || !raw["child_status"].is_null() {
                return false;
            }
            let phase = match status.as_str() {
                Some("reserved") => return true,
                Some("reviewed")
                    if self.children.iter().all(|child| {
                        child
                            .as_ref()
                            .is_some_and(|child| child.status == "completed")
                    }) =>
                {
                    Phase::Reviewed
                }
                Some("partial") => Phase::Partial,
                Some("uncertain") => Phase::Uncertain,
                _ => return false,
            };
            if self.phase == Phase::Reserved {
                self.phase = phase;
            }
            return self.phase == phase;
        }
        let Some(role) = ROLES.iter().position(|role| raw["role"] == *role) else {
            return false;
        };
        if role == 2
            && !self.children[..2].iter().all(|child| {
                child
                    .as_ref()
                    .is_some_and(|child| child.status == "completed")
            })
        {
            return false;
        }
        let (Some(task), Some(session)) = (token(&raw["task_id"]), token(&raw["child_session"]))
        else {
            return false;
        };
        let status = match raw["child_status"].as_str() {
            Some(status) => [
                "reserved",
                "completed",
                "failed",
                "cancelled",
                "timed_out",
                "limit_exceeded",
                "uncertain",
                "blocked",
            ]
            .into_iter()
            .find(|value| *value == status),
            None => None,
        };
        let Some(status) = status else {
            return false;
        };
        if self.children.iter().enumerate().any(|(index, child)| {
            index != role
                && child
                    .as_ref()
                    .is_some_and(|child| child.task == task || child.session == session)
        }) {
            return false;
        }
        match &mut self.children[role] {
            Some(child) if child.task == task && child.session == session => {
                if status == "reserved" || child.status == status {
                    return true;
                }
                if self.phase != Phase::Reserved || child.status != "reserved" {
                    return false;
                }
                child.status = status;
            }
            None if self.phase == Phase::Reserved && status == "reserved" => {
                self.children[role] = Some(Child {
                    task: task.into(),
                    session: session.into(),
                    status,
                });
            }
            _ => return false,
        }
        true
    }

    fn settle(&mut self, id: &str, update: &Value, metadata: &Value) {
        let outcome = match self.phase {
            Phase::Reviewed | Phase::Partial => {
                update["status"] == "completed" && metadata["status"] == "ok"
            }
            Phase::Uncertain => update["status"] == "failed" && metadata["status"] == "uncertain",
            Phase::Waiting | Phase::Reserved => false,
        };
        self.incomplete |= !outcome
            || metadata["tool"] != "delegate_group"
            || metadata["attempt_id"] != id
            || metadata["truncated"] != false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_lifecycle_survives_without_reported_roles() {
        let mut teams = WorkspaceTeams::default();
        for id in ["native", "generic", "failed", "missing"] {
            let update = json!({"sessionUpdate":"tool_call","name":"delegate_group",
                "toolCallId":id,"status":"pending","rawInput":{"tasks":["private"]}});
            let event = teams.update(&update, true).unwrap().pop().unwrap();
            assert_eq!(event["toolStatus"], "pending");
        }
        for (id, lifecycle) in [
            ("native", "completed"),
            ("generic", "completed"),
            ("failed", "failed"),
        ] {
            let mut update = json!({"sessionUpdate":"tool_call_update","toolCallId":id,
                "status":lifecycle,"rawOutput":{"output":"private result"}});
            if id == "native" {
                update["_meta"] = json!({"soulsteads":{"tool":"delegate_group","attempt_id":id,
                    "call_id":"private call","status":"ok","truncated":false}});
            }
            let event = teams.update(&update, true).unwrap().pop().unwrap();
            assert_eq!(event["status"], "unreported");
            assert_eq!(event["toolStatus"], lifecycle);
            assert_eq!(
                event["roles"],
                json!(["unreported", "unreported", "unreported"])
            );
            assert!(!event.to_string().contains("private"));
            assert!(teams.update(&update, true).unwrap().is_empty());
        }
        let unfinished = teams.finish();
        assert_eq!(unfinished.len(), 1);
        assert_eq!(unfinished[0]["status"], "unreported");
        assert_eq!(unfinished[0]["toolStatus"], "unfinished");
        assert!(teams.finish().is_empty());
    }
}
