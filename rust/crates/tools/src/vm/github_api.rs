//! Allow only the requests needed for one local panel action. Repository and
//! destination are pinned by the caller independently of the guest request.
use super::git_action::Action;
use serde_json::{json, Value};

pub(super) fn authorize(action: &Action, method: &str, path: &str, body: &[u8]) -> bool {
    let Action::Advanced { op, args, .. } = action else {
        return false;
    };
    let read = method == "GET" && body.is_empty();
    let write = |mut expected: Value| {
        expected.sort_all_objects();
        // Exact canonical JSON also rejects duplicate keys and extra fields.
        serde_json::to_vec(&expected).is_ok_and(|encoded| encoded == body)
    };
    let text = |key: &str| args[key].as_str().unwrap_or("").trim();
    if op == "github_list" {
        let page = args.get("page").map_or(Some(1), Value::as_u64);
        return read
            && page.is_some_and(|p| {
                (1..=10000).contains(&p)
                    && path == format!("/pulls?state=open&per_page=20&page={p}")
            });
    }
    let confirmed = args["confirm"] == true && valid_sha(text("sha"));
    if op == "github_create" {
        let branch = text("branch");
        let base = text("base");
        if !confirmed
            || !valid_branch(branch)
            || !valid_branch(base)
            || branch == base
            || text("title").is_empty()
            || text("title").chars().count() > 256
            || text("body").chars().count() > 12000
            || !args["draft"].is_boolean()
        {
            return false;
        }
        if read {
            return path == format!("/git/ref/heads/{}", quote_branch(branch));
        }
        return method == "POST"
            && path == "/pulls"
            && write(json!({
                "base": base, "body": text("body"), "draft": args["draft"],
                "head": branch, "title": text("title")
            }));
    }
    let Some(number) = args["number"].as_u64().filter(|n| *n > 0) else {
        return false;
    };
    let pull = format!("/pulls/{number}");
    if op == "github_detail" {
        return read && path == pull;
    }
    if !confirmed || !valid_sha(text("baseSha")) || !valid_branch(text("base")) {
        return false;
    }
    match op.as_str() {
        "github_review" => {
            let event = text("event");
            matches!(event, "APPROVE" | "REQUEST_CHANGES" | "COMMENT")
                && text("body").chars().count() <= 12000
                && (event == "APPROVE" || !text("body").is_empty())
                && ((read && path == pull)
                    || (method == "POST"
                        && path == format!("{pull}/reviews")
                        && write(
                            json!({"body":text("body"), "commit_id":text("sha"), "event":event}),
                        )))
        }
        "github_merge" => {
            matches!(text("method"), "merge" | "rebase" | "squash")
                && ((read && path == pull)
                    || (method == "PUT"
                        && path == format!("{pull}/merge")
                        && write(json!({"merge_method":text("method"), "sha":text("sha")}))))
        }
        _ => false,
    }
}

pub(super) fn valid_branch(value: &str) -> bool {
    value.len() <= 255
        && !value.contains("..")
        && !value.contains("@{")
        && !value
            .chars()
            .any(|c| c.is_control() || " ~^:?*[\\".contains(c))
        && value
            .split('/')
            .all(|p| !p.is_empty() && !p.starts_with('.') && !p.ends_with(".lock"))
}

fn valid_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

// Match urllib.parse.quote with '/' safe, including UTF-8 branch names.
fn quote_branch(branch: &str) -> String {
    use std::fmt::Write;
    let mut encoded = String::new();
    for b in branch.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            encoded.push(char::from(b));
        } else {
            write!(encoded, "%{b:02X}").unwrap();
        }
    }
    encoded
}

/// Only a successful response to an authorized GET can unlock the write.
pub(super) fn preflight_matches(action: &Action, response: &[u8]) -> bool {
    let Action::Advanced { op, args, .. } = action else {
        return false;
    };
    if args["confirm"] != true || !args["sha"].as_str().is_some_and(valid_sha) {
        return false;
    }
    let Ok(info) = serde_json::from_slice::<Value>(response) else {
        return false;
    };
    match op.as_str() {
        "github_create" => info["object"]["sha"] == args["sha"],
        "github_merge" | "github_review" => {
            args["baseSha"].as_str().is_some_and(valid_sha)
                && info["state"] == "open"
                && info["number"] == args["number"]
                && info["head"]["sha"] == args["sha"]
                && info["base"]["sha"] == args["baseSha"]
                && info["base"]["ref"] == args["base"]
                && (op != "github_merge" || info["draft"] == false)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(op: &str, args: Value) -> Action {
        Action::Advanced {
            version: "v".into(),
            op: op.into(),
            args,
        }
    }

    #[test]
    fn reads_are_scoped_to_one_page_or_pull() {
        let list = action("github_list", json!({}));
        let path = "/pulls?state=open&per_page=20&page=1";
        assert!(authorize(&list, "GET", path, b""));
        assert!(!authorize(&list, "GET", &format!("{path}0"), b""));
        assert!(!authorize(&list, "GET", path, b"{}"));
        let detail = action("github_detail", json!({"number":5}));
        assert!(authorize(&detail, "GET", "/pulls/5", b""));
        assert!(!authorize(&detail, "GET", "/pulls/6", b""));
        assert!(!authorize(&detail, "POST", "/pulls/5/reviews", b"{}"));
    }

    #[test]
    fn create_pins_source_branch_and_panel_payload() {
        let sha = "1".repeat(40);
        let mut args = json!({"branch":"fix/测","sha":sha,"base":"main","title":" PR ","body":"文本","draft":true,"confirm":true});
        let create = action("github_create", args.clone());
        let body =
            r#"{"base":"main","body":"文本","draft":true,"head":"fix/测","title":"PR"}"#.as_bytes();
        assert!(authorize(&create, "POST", "/pulls", body));
        assert!(authorize(
            &create,
            "GET",
            "/git/ref/heads/fix/%E6%B5%8B",
            b""
        ));
        assert!(!authorize(&create, "GET", "/git/ref/heads/other", b""));
        assert!(preflight_matches(
            &create,
            json!({"object":{"sha":sha}}).to_string().as_bytes()
        ));
        args["confirm"] = json!(false);
        assert!(!authorize(
            &action("github_create", args),
            "POST",
            "/pulls",
            body
        ));
    }

    #[test]
    fn merge_and_review_are_distinct_and_bound_to_the_selected_commit() {
        let sha = "a".repeat(40);
        let base = "b".repeat(40);
        let args = json!({"number":9,"sha":sha,"baseSha":base,"base":"main","method":"merge","event":"COMMENT","body":"ok","confirm":true});
        let merge = action("github_merge", args.clone());
        let review = action("github_review", args);
        let request = json!({"body":"ok","commit_id":sha,"event":"COMMENT"}).to_string();
        assert!(authorize(
            &review,
            "POST",
            "/pulls/9/reviews",
            request.as_bytes()
        ));
        assert!(!authorize(
            &merge,
            "POST",
            "/pulls/9/reviews",
            request.as_bytes()
        ));
        assert!(!authorize(
            &review,
            "POST",
            "/pulls/9/reviews",
            request.replace("ok", "other").as_bytes()
        ));
        let data = json!({"merge_method":"merge","sha":sha}).to_string();
        assert!(authorize(&merge, "PUT", "/pulls/9/merge", data.as_bytes()));
        assert!(!authorize(
            &merge,
            "PUT",
            "/pulls/9/merge",
            data.replace("merge\",", "squash\",").as_bytes()
        ));
        let mut pr = json!({"number":9,"state":"open","draft":false,"head":{"sha":sha},"base":{"sha":base,"ref":"main"}});
        assert!(preflight_matches(&merge, pr.to_string().as_bytes()));
        pr["base"]["ref"] = json!("other");
        assert!(!preflight_matches(&merge, pr.to_string().as_bytes()));
    }
}
