use super::{
    artifacts, base_url, increment_assertion_count, json, string_arg, with_browser, Environment,
    NativeFunction, Value,
};
use crate::interpreter::value::value_to_json;
use serde_json::Value as Json;

fn response(options: &Json) -> Result<Json, String> {
    if !options.is_object() {
        return Err("mock_response expects an options hash".into());
    }
    let status = options
        .get("status")
        .unwrap_or(&json!(200))
        .as_u64()
        .filter(|n| (200..=599).contains(n))
        .ok_or("mock status must be an integer from 200 to 599")?;
    let (body, kind) = match (options.get("json"), options.get("body")) {
        (Some(_), Some(_)) => return Err("choose json or body".into()),
        (Some(data), None) => (data.to_string(), "application/json"),
        (None, Some(Json::String(text))) => (text.clone(), "text/plain"),
        (None, None) => (String::new(), "text/plain"),
        _ => return Err("mock body must be a string".into()),
    };
    let kind = options
        .get("content_type")
        .map_or(Some(kind), Json::as_str)
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or("invalid mock content_type")?;
    Ok(json!({"status":status,"contentType":kind,"body":body}))
}

pub(super) fn register(env: &mut Environment) {
    env.define(
        "by_role".to_owned(),
        Value::NativeFunction(NativeFunction::new("by_role", None, |args| {
            let role = string_arg(args, 0, "by_role")?;
            let name = if args.len() == 2 {
                Some(string_arg(args, 1, "by_role")?)
            } else if args.len() == 1 {
                None
            } else {
                return Err("by_role expects role and optional name".into());
            };
            Ok(Value::String(
                format!("soli-role:{}", json!([role, name])).into(),
            ))
        })),
    );
    env.define(
        "mock_response".to_owned(),
        Value::NativeFunction(NativeFunction::new("mock_response", Some(2), |args| {
            let path = string_arg(args, 0, "mock_response")?;
            let mut url = url::Url::parse(&base_url()?)
                .and_then(|u| u.join(&path))
                .map_err(|e| e.to_string())?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err("expected an HTTP URL".into());
            }
            url.set_fragment(None);
            let reply = response(&value_to_json(&args[1])?)?;
            with_browser(|b| {
                b.mock_response(url.into(), reply)?;
                Ok(Value::Null)
            })
        })),
    );
    env.define(
        "assert_screenshot".to_owned(),
        Value::NativeFunction(NativeFunction::new("assert_screenshot", Some(1), |args| {
            let name = string_arg(args, 0, "assert_screenshot")?;
            with_browser(|b| {
                artifacts::compare(b, &name)?;
                increment_assertion_count();
                Ok(Value::Int(1))
            })
        })),
    );
    env.define(
        "tab_count".to_owned(),
        Value::NativeFunction(NativeFunction::new("tab_count", Some(0), |_| {
            with_browser(|b| Ok(Value::Int(b.tab_count()? as i64)))
        })),
    );
    env.define(
        "new_tab".to_owned(),
        Value::NativeFunction(NativeFunction::new("new_tab", Some(0), |_| {
            with_browser(|b| {
                b.tab(None)?;
                Ok(Value::Null)
            })
        })),
    );
    env.define(
        "switch_tab".to_owned(),
        Value::NativeFunction(NativeFunction::new("switch_tab", Some(1), |args| {
            let Value::Int(i) = args[0] else {
                return Err("switch_tab expects an index".into());
            };
            let index = usize::try_from(i).map_err(|_| "negative tab index")?;
            with_browser(|b| {
                b.tab(Some(index))?;
                Ok(Value::Null)
            })
        })),
    );
    env.define(
        "switch_frame".to_owned(),
        Value::NativeFunction(NativeFunction::new("switch_frame", Some(1), |args| {
            let selector = string_arg(args, 0, "switch_frame")?;
            with_browser(|b| {
                b.frame(Some(&selector))?;
                Ok(Value::Null)
            })
        })),
    );
    env.define(
        "main_frame".to_owned(),
        Value::NativeFunction(NativeFunction::new("main_frame", Some(0), |_| {
            with_browser(|b| {
                b.frame(None)?;
                Ok(Value::Null)
            })
        })),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replies_validate_status_and_preserve_json() {
        assert_eq!(response(&json!({"json":null})).unwrap()["body"], "null");
        assert!(response(&json!({"status":-1})).is_err());
        assert!(response(&json!({"json":[],"body":"x"})).is_err());
        assert!(response(&json!({"content_type":"text/plain\r\nX: 1"})).is_err());
    }
}
