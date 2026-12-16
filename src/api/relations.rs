//! Task relation helpers.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateRelationRequest {
    pub other_task_id: i64,
    pub relation_kind: String,
}

pub fn relation_request(parent_task_id: i64, child_task_id: i64) -> (String, CreateRelationRequest) {
    (
        format!("/tasks/{parent_task_id}/relations"),
        CreateRelationRequest {
            other_task_id: child_task_id,
            relation_kind: "subtask".to_string(),
        },
    )
}

fn value_to_id(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64(),
        Value::Object(map) => map.get("id").and_then(|v| v.as_i64()),
        _ => None,
    }
}

/// Check whether a relation list returned for `parent_task_id` contains a
/// `subtask` relation to `child_task_id`. The parser is tolerant because
/// Vikunja may serialize the two ends as `task_id`/`other_task_id` in either
/// direction, or nest task objects.
pub fn relation_has_child(relations: &[Value], parent_task_id: i64, child_task_id: i64) -> bool {
    for relation in relations {
        let Some(obj) = relation.as_object() else {
            continue;
        };
        let kind = obj
            .get("relation_kind")
            .or_else(|| obj.get("relation"))
            .and_then(|v| v.as_str());
        if let Some(kind) = kind {
            if !kind.eq_ignore_ascii_case("subtask") {
                continue;
            }
        }
        let other = obj
            .get("other_task_id")
            .or_else(|| obj.get("other_task"))
            .or_else(|| obj.get("related_task_id"))
            .or_else(|| obj.get("related_task"))
            .and_then(value_to_id);
        let task = obj
            .get("task_id")
            .or_else(|| obj.get("task"))
            .and_then(value_to_id);
        if let Some(other) = other {
            if other == child_task_id {
                return true;
            }
            if other == parent_task_id && task == Some(child_task_id) {
                return true;
            }
        } else if task == Some(child_task_id) && obj.get("other_task_id").is_none() {
            // A one-sided representation listing related tasks directly.
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_various_relation_shapes() {
        let direct = vec![json!({"task_id": 1001, "other_task_id": 1056, "relation_kind": "subtask"})];
        assert!(relation_has_child(&direct, 1001, 1056));
        assert!(!relation_has_child(&direct, 1001, 1057));
        let nested = vec![json!({"task": {"id": 1001}, "other_task": {"id": 1056}, "relation_kind": "subtask"})];
        assert!(relation_has_child(&nested, 1001, 1056));
        let flipped = vec![json!({"task_id": 1056, "other_task_id": 1001, "relation_kind": "subtask"})];
        assert!(relation_has_child(&flipped, 1001, 1056));
        let other_kind = vec![json!({"task_id": 1001, "other_task_id": 1056, "relation_kind": "parenttask"})];
        assert!(!relation_has_child(&other_kind, 1001, 1056));
    }
}
