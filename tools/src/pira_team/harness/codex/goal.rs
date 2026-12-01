//! Goal mutations are native metadata, not model messages or Team tasks.
use crate::lifecycle::goal::Action;
use serde_json::{Value, json};

pub(crate) fn snapshot(result: &Value, thread: &str) -> Result<Value, String> {
    let goal = result
        .get("goal")
        .ok_or("missing required native Goal snapshot.goal field")?;
    if !goal.is_null()
        && (goal["threadId"] != thread
            || !goal["objective"].is_string()
            || ![
                "active",
                "complete",
                "paused",
                "blocked",
                "usageLimited",
                "budgetLimited",
            ]
            .contains(&goal["status"].as_str().unwrap_or("")))
    {
        return Err("unsupported native Goal snapshot identity/status/objective".into());
    }
    Ok(goal.clone())
}

pub(crate) fn request(
    action: &Action,
    before: &Value,
    thread: &str,
) -> Result<(&'static str, Value), String> {
    // PIRA: these are read-time preconditions, not CAS; independent native
    // mutations can race live set/edit. Team ownership is not user provenance.
    let mut params = json!({"threadId":thread, "origin":"automatic"});
    match action {
        Action::Set(objective) => {
            if !before.is_null() {
                return Err(
                    "native goal already exists; use edit, resume or clear explicitly".into(),
                );
            }
            params["objective"] = json!(objective);
            params["status"] = json!("active");
        }
        Action::Edit(objective) => {
            if before.is_null() {
                return Err("no native goal exists; use set OBJECTIVE".into());
            }
            // Omit status/budget: objective changes follow Codex accounting semantics.
            params["objective"] = json!(objective);
        }
        Action::Pause | Action::Resume => {
            if before.is_null() {
                return Err("no native goal exists; use set OBJECTIVE".into());
            }
            params["status"] = json!(if matches!(action, Action::Pause) {
                "paused"
            } else {
                "active"
            });
        }
        Action::Clear => return Ok(("thread/goal/clear", params)),
    }
    Ok(("thread/goal/set", params))
}

pub(crate) fn live_request(
    action: &Action,
    before: &Value,
    thread: &str,
) -> Result<(&'static str, Value), String> {
    match action {
        Action::Set(objective) | Action::Edit(objective) => Ok((
            "thread/goal/set",
            json!({"threadId":thread,"objective":objective,"origin":"automatic"}),
        )),
        _ => request(action, before, thread),
    }
}

pub(crate) fn live_acknowledgement(
    action: &Action,
    result: Value,
    thread: &str,
) -> Result<Value, String> {
    // Both live spellings are the native objective upsert; status remains native.
    let effective = match action {
        Action::Set(s) => Action::Edit(s.clone()),
        _ => action.clone(),
    };
    let mut receipt = acknowledgement(&effective, result, thread)?;
    receipt["action"] = json!(action.name());
    Ok(receipt)
}

pub(crate) fn acknowledgement(
    action: &Action,
    result: Value,
    thread: &str,
) -> Result<Value, String> {
    let goal = if matches!(action, Action::Clear) {
        if !result["cleared"].is_boolean() {
            return Err("missing native goal clear acknowledgement.cleared".into());
        }
        Value::Null
    } else {
        let goal = snapshot(&result, thread)?;
        if goal.is_null() {
            return Err("native goal mutation acknowledged with null goal".into());
        }
        goal
    };
    let applied = match action {
        Action::Set(s) => goal["objective"] == s.trim() && goal["status"] == "active",
        Action::Edit(s) => goal["objective"] == s.trim(),
        Action::Pause => goal["status"] == "paused",
        Action::Resume => goal["status"] == "active",
        Action::Clear => true,
    };
    let mut outcome = json!({"status":if applied {"accepted"} else {"rejected"},
        "operation":"goal", "action":action.name(), "goal":goal, "native":result});
    if !applied {
        outcome["error"] = json!(format!(
            "Codex acknowledged goal {} but did not apply the requested objective/status; inspect native outcome (effective status {}); no accounting repair or retry attempted",
            action.name(),
            goal["status"]
        ));
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_requests_preserve_accounting_and_explicit_provenance() {
        let before =
            json!({"objective":"proof", "status":"paused", "tokensUsed":72, "tokenBudget":100});
        for action in [
            Action::Pause,
            Action::Resume,
            Action::Edit("changed".into()),
            Action::Clear,
        ] {
            let (_, params) = request(&action, &before, "thread").unwrap();
            assert_eq!(params["origin"], "automatic");
            for key in ["tokenBudget", "tokensUsed", "timeUsedSeconds", "createdAt"] {
                assert!(params.get(key).is_none());
            }
            if !matches!(action, Action::Edit(_)) {
                assert!(params.get("objective").is_none());
            }
        }
        assert!(request(&Action::Set("x".into()), &before, "thread").is_err());
        assert!(request(&Action::Edit("x".into()), &Value::Null, "thread").is_err());
        let outcome = acknowledgement(&Action::Pause, json!({"goal":{"threadId":"thread", "objective":"proof", "status":"budgetLimited", "tokensUsed":72}}), "thread").unwrap();
        assert_eq!(outcome["status"], "rejected");
        assert_eq!(outcome["goal"]["tokensUsed"], 72);
        assert_eq!(outcome["goal"]["status"], "budgetLimited");
    }
}
