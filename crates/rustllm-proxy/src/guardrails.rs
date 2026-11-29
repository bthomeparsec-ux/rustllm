use rustllm_core::{ChatRequest, LiteLLMError, Result};

/// Request-level content guardrail: rejects requests whose message text
/// contains any banned substring (case-insensitive). Cheap and offline;
/// the litellm proxy equivalent is a pre-call hook.
pub fn check_banned_words(req: &ChatRequest, banned: &[String]) -> Result<()> {
    for m in &req.messages {
        let text = m.content.as_ref().map(|c| c.text()).unwrap_or_default();
        let lower = text.to_lowercase();
        for word in banned {
            let w = word.to_lowercase();
            if !w.is_empty() && lower.contains(&w) {
                return Err(LiteLLMError::BadRequest(format!(
                    "guardrail: request contains banned word `{word}`"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustllm_core::Message;

    fn req(texts: &[&str]) -> ChatRequest {
        ChatRequest::new(
            "m",
            texts.iter().map(|t| Message::user(*t)).collect(),
        )
    }

    #[test]
    fn blocks_banned_word_case_insensitive() {
        let banned = vec!["SECRET".to_string()];
        assert!(check_banned_words(&req(&["hello world"]), &banned).is_ok());
        let err = check_banned_words(&req(&["the secret is out"]), &banned).unwrap_err();
        assert!(err.to_string().contains("SECRET"), "err: {err}");
        assert!(check_banned_words(&req(&["MY SECRET"]), &banned).is_err());
    }

    #[test]
    fn scans_all_messages() {
        let banned = vec!["alpha".to_string()];
        let mut r = req(&["clean one", "clean two"]);
        r.messages.push(Message::system("contains ALPHA here"));
        assert!(check_banned_words(&r, &banned).is_err());
    }

    #[test]
    fn empty_list_and_empty_words_pass() {
        assert!(check_banned_words(&req(&["anything"]), &[]).is_ok());
        assert!(check_banned_words(&req(&["anything"]), &["".to_string()]).is_ok());
    }

    #[test]
    fn no_content_is_fine() {
        let mut r = req(&[]);
        r.messages.push(rustllm_core::Message { role: rustllm_core::Role::Assistant, content: None, name: None, tool_calls: None, tool_call_id: None });
        assert!(check_banned_words(&r, &["x".to_string()]).is_ok());
    }
}

#[cfg(test)]
mod edge_case_tests {
    use super::*;
    use rustllm_core::Message;

    fn req(texts: &[&str]) -> ChatRequest {
        ChatRequest::new(
            "m",
            texts.iter().map(|t| Message::user(*t)).collect(),
        )
    }

    #[test]
    fn unicode_case_folding() {
        // Note: Rust to_lowercase does not fold ß -> ss (that is an
        // uppercase-folding rule); use diacritics that do fold.
        let banned = vec!["ÄÖÜ".to_string()];
        assert!(check_banned_words(&req(&["die äöü"]), &banned).is_err(), "diacritics fold");
        let banned = vec!["cafÉ".to_string()];
        assert!(check_banned_words(&req(&["un café"]), &banned).is_err());
    }

    #[test]
    fn substring_matches_inside_larger_words() {
        let banned = vec!["sword".to_string()];
        assert!(check_banned_words(&req(&["passwords are here"]), &banned).is_err());
    }

    #[test]
    fn multiline_and_special_chars() {
        let banned = vec!["do not".to_string()];
        assert!(check_banned_words(&req(&["line1\nDO NOT\nline3"]), &banned).is_err());
        assert!(check_banned_words(&req(&["a\tdo not"]), &banned).is_err());
    }

    #[test]
    fn error_names_the_banned_word() {
        let banned = vec!["bomb".to_string()];
        let err = check_banned_words(&req(&["the BOMB"]), &banned).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("bomb"), "message should quote the original word: {msg}");
    }
}
