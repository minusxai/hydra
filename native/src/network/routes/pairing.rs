// Pairing is an operator-supplied command. Its arguments and output are
// private. Only the separately configured display fields reach the dashboard.
use super::super::{denied, error, reply, Reply};
use crate::proc::read_stdout;
use anyhow::Result;
use serde::Deserialize;
use serde_json::{json, Value};
use std::num::NonZeroU16;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Display<'a> {
    /// Short public service name, independent of the executable or container.
    name: &'a str,
    /// Optional port served on the dashboard host or its private alias.
    port: Option<NonZeroU16>,
    /// Hostname for a direct hub connection. Never a URL or a command.
    alias_host: Option<&'a str>,
}

fn command(cfg: &Value) -> Option<Vec<&str>> {
    let args = Vec::<&str>::deserialize(cfg.get("pair")?).ok()?;
    (!args.is_empty() && args.iter().all(|arg| !arg.is_empty())).then_some(args)
}

fn valid_host(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn extract_token(output: &str) -> Option<&str> {
    let token = output.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case("Token").then(|| value.trim())
    })?;
    (!token.is_empty()
        && token.len() <= 4096
        && !token.chars().any(|c| c.is_whitespace() || c.is_control()))
    .then_some(token)
}

pub(super) fn enabled(cfg: &Value) -> bool {
    command(cfg).is_some()
}

pub(super) fn action(cfg: &Value) -> Option<Value> {
    command(cfg)?;
    let display = Display::deserialize(&cfg["pairDisplay"]).ok().filter(|d| {
        !d.name.trim().is_empty() && d.name.len() <= 64 && !d.name.chars().any(char::is_control)
    });
    let name = display.as_ref().map_or("service", |d| d.name.trim());
    let mut action = json!({"label":format!("Pair {name}"),"title":format!("Pair with {name}")});
    if let Some(d) = display.filter(|d| d.alias_host.is_none_or(valid_host)) {
        if let Some(port) = d.port {
            action["open"] =
                json!({"port":port, "label":format!("Open {name} ↗"), "aliasHost":d.alias_host});
        }
    }
    Some(action)
}

pub(super) fn handle(cfg: &Value) -> Result<Reply> {
    let Some(args) = command(cfg) else {
        return Ok(denied());
    };
    if let Ok(out) = read_stdout(args[0], &args[1..], 15) {
        if let Some(token) = extract_token(&out) {
            return Ok(reply(200, json!({"code": token})));
        }
    }
    Ok(error(503, "Pairing is unavailable. Check the service."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn body_json(reply: Reply) -> Value {
        use http_body_util::BodyExt;
        let bytes = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(reply.into_body().collect())
            .expect("collect body")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("json body")
    }

    #[test]
    fn disabled_and_malformed_configs_are_rejected() {
        for cfg in [
            json!({}),
            json!({"pair": null}),
            json!({"pair": false}),
            json!({"pair": []}),
            json!({"pair": [""]}),
            json!({"pair": ["docker", 123]}),
            json!({"pair": "t3 pair"}),
        ] {
            assert!(!enabled(&cfg), "{cfg}");
            assert!(action(&cfg).is_none(), "{cfg}");
            let reply = handle(&cfg).expect("reply");
            assert_eq!(reply.status(), 403, "{cfg}");
        }
    }

    #[test]
    fn display_is_explicit_and_independent_of_private_arguments() {
        let mut cfg = json!({"pair": ["tool", "t3", "private-argument"]});
        let generic = action(&cfg).unwrap();
        assert_eq!(generic["label"], "Pair service");
        assert!(generic.get("open").is_none());
        cfg["pairDisplay"] = json!({"name":"Editor","port":5050,"aliasHost":"edit.example"});
        let meta = action(&cfg).unwrap();
        assert_eq!(meta["label"], "Pair Editor");
        assert_eq!(meta["open"]["port"], 5050);
        assert_eq!(meta["open"]["aliasHost"], "edit.example");
        assert!(!meta.to_string().contains("private-argument"));
        cfg["pair"] = json!(["wsl.exe", "--", "tool"]);
        assert_eq!(action(&cfg).unwrap(), meta);
        cfg["pair"] = Value::Null;
        assert!(action(&cfg).is_none());
    }

    #[test]
    fn display_does_not_forward_unknown_fields_or_invalid_links() {
        for display in [
            json!({"name":"App","port":0}),
            json!({"name":"App","port":3030,"aliasHost":"broken..host"}),
            json!({"name":"App","port":65536}),
            json!({"name":"App","port":80,"aliasHost":"https://other.example/"}),
            json!({"name":"App","port":80,"command":"private-argument"}),
            json!({"name":"App"}),
        ] {
            let meta = action(&json!({"pair":["tool"],"pairDisplay":display})).unwrap();
            assert!(meta.get("open").is_none());
            assert!(!meta.to_string().contains("private-argument"));
        }
    }

    #[test]
    fn token_extraction_handles_valid_and_invalid_output() {
        assert_eq!(
            extract_token("info\nToken: abc-123_XYZ\nextra"),
            Some("abc-123_XYZ")
        );
        assert_eq!(extract_token("token:\t9999\r\n"), Some("9999"));
        assert_eq!(extract_token("no token here"), None);
        assert_eq!(extract_token("Token:  \nExpires: tomorrow"), None);
        assert_eq!(extract_token("Token: first second"), None);
        assert_eq!(extract_token("Token:   \n"), None);
        assert_eq!(extract_token(&format!("Token: {}", "a".repeat(4097))), None);
    }

    #[cfg(unix)]
    #[test]
    fn handle_returns_only_the_token_or_a_generic_error() {
        let ok_cfg =
            json!({"pair": ["/bin/sh", "-c", "printf 'Header\\nToken: one-time-secret\\n'"]});
        let reply = handle(&ok_cfg).expect("ok reply");
        assert_eq!(reply.status(), 200);
        assert_eq!(body_json(reply), json!({"code": "one-time-secret"}));

        let generic_fail = json!({"pair": ["/bin/sh", "-c", "printf 'no token\\n'"]});
        let reply = handle(&generic_fail).expect("generic fail");
        assert_eq!(reply.status(), 503);
        let body = body_json(reply);
        assert_eq!(body["error"], "Pairing is unavailable. Check the service.");
    }
}
