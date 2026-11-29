use litellm_core::{ChatRequest, LiteLLMError, Result};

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
    use litellm_core::Message;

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
        r.messages.push(litellm_core::Message { role: litellm_core::Role::Assistant, content: None, name: None, tool_calls: None, tool_call_id: None });
        assert!(check_banned_words(&r, &["x".to_string()]).is_ok());
    }
}
