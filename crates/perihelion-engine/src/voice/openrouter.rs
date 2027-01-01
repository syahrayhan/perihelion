//! OpenRouter's sign-in and its list of speech-to-text models, as in T3 Code.
//! The sign-in is OAuth with PKCE and no registered client: OpenRouter shows a
//! code to paste, and trades it for an API key of the user's own.

use serde_json::{Value, json};

use super::read::Sender;
use super::{CloudKind, SpeechReply, SpeechRequest, base64_encode};
use crate::{Engine, sha256};

const AUTHORIZE_URL: &str = "https://openrouter.ai/auth";
const EXCHANGE_URL: &str = "https://openrouter.ai/api/v1/auth/keys";
/// Zero data retention only, as dictation requests it.
const MODELS_URL: &str =
    "https://openrouter.ai/api/v1/models?output_modalities=transcription&zdr=true";
const UNREACHABLE: &str = "Couldn't reach OpenRouter. Try again.";
const REJECTED: &str = "OpenRouter didn't accept this sign-in. Sign in again.";

/// A sign-in under way: the page to open, and what proves the code is ours.
/// It has no `Debug`, so the verifier is never logged.
pub struct OpenRouterSignIn {
    pub url: String,
    verifier: String,
}

/// Starts a sign-in. Nothing is sent until the page is opened.
#[must_use]
pub fn openrouter_sign_in() -> OpenRouterSignIn {
    // 64 characters of random, within PKCE's 43 to 128.
    let verifier = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let challenge: String = base64_encode(&sha256::digest(verifier.as_bytes()))
        .chars()
        .filter_map(|c| match c {
            '+' => Some('-'),
            '/' => Some('_'),
            '=' => None,
            c => Some(c),
        })
        .collect();
    OpenRouterSignIn {
        url: format!(
            "{AUTHORIZE_URL}?code_challenge={challenge}&code_challenge_method=S256&\
             key_label=Perihelion"
        ),
        verifier,
    }
}

fn json_of(reply: &SpeechReply) -> Option<Value> {
    serde_json::from_slice(&reply.body).ok()
}

impl Engine {
    /// Trades the pasted `code` for a key and keeps it for OpenRouter. Blocks.
    ///
    /// # Errors
    /// Why there is no key, in words that quote nothing OpenRouter said.
    pub fn finish_openrouter_sign_in(
        &self,
        sign_in: &OpenRouterSignIn,
        code: &str,
        send: &Sender,
    ) -> Result<(), String> {
        let body = json!({
            "code": code.trim(),
            "code_verifier": sign_in.verifier,
            "code_challenge_method": "S256",
        });
        let kind = CloudKind::OpenRouter;
        let request = SpeechRequest::new(kind, EXCHANGE_URL.to_owned(), String::new(), Some(body));
        let reply = send(&request).map_err(|_| UNREACHABLE.to_owned())?;
        match reply.status {
            200..300 => {}
            400 | 403 => return Err(REJECTED.to_owned()),
            _ => return Err(UNREACHABLE.to_owned()),
        }
        let key = json_of(&reply)
            .and_then(|reply| reply["key"].as_str().map(str::to_owned))
            .ok_or_else(|| UNREACHABLE.to_owned())?;
        let model = self
            .settings()
            .ok()
            .and_then(|s| s.voice.service(kind).map(|s| s.model.clone()))
            .unwrap_or_default();
        self.set_speech_service(kind, "", &model, &key)
            .map_err(|error| error.to_string())
    }

    /// The models dictation can use on OpenRouter, as `(id, name)`. Its list is
    /// public, so no key goes with it. Blocks.
    ///
    /// # Errors
    /// The list could not be read.
    pub fn openrouter_transcription_models(
        &self,
        send: &Sender,
    ) -> Result<Vec<(String, String)>, String> {
        let kind = CloudKind::OpenRouter;
        let request = SpeechRequest::new(kind, MODELS_URL.to_owned(), String::new(), None);
        let reply = send(&request).map_err(|_| UNREACHABLE.to_owned())?;
        let text = |value: &Value| {
            value
                .as_str()
                .map(str::trim)
                .filter(|text| {
                    !text.is_empty() && text.len() <= 200 && !text.chars().any(char::is_control)
                })
                .map(str::to_owned)
        };
        let models: Vec<(String, String)> = Some(&reply)
            .filter(|reply| (200..300).contains(&reply.status))
            .and_then(json_of)
            .and_then(|reply| reply["data"].as_array().cloned())
            .ok_or_else(|| UNREACHABLE.to_owned())?
            .iter()
            .filter_map(|model| {
                let id = text(&model["id"])?;
                Some((id.clone(), text(&model["name"]).unwrap_or(id)))
            })
            .collect();
        Ok(models)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, body: &str) -> Result<SpeechReply, String> {
        Ok(SpeechReply {
            status,
            content_type: "application/json".to_owned(),
            body: body.as_bytes().to_vec(),
        })
    }

    #[test]
    fn a_pasted_code_is_traded_for_a_key_that_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let sign_in = openrouter_sign_in();
        assert!(sign_in.url.starts_with(AUTHORIZE_URL));
        assert!(!sign_in.url.contains(&sign_in.verifier));
        assert_eq!(sign_in.verifier.len(), 64);

        let refused = engine.finish_openrouter_sign_in(&sign_in, "c", &|_| reply(403, "secret"));
        assert_eq!(refused, Err(REJECTED.to_owned()));
        assert!(
            engine
                .settings()
                .unwrap()
                .voice
                .service(CloudKind::OpenRouter)
                .is_none()
        );

        engine
            .finish_openrouter_sign_in(&sign_in, " c0de ", &|request| {
                assert_eq!(request.url, EXCHANGE_URL);
                let body: Value = serde_json::from_str(request.body.as_deref().unwrap()).unwrap();
                assert_eq!(body["code"], "c0de");
                assert_eq!(body["code_verifier"], sign_in.verifier.as_str());
                reply(200, r#"{"key":"sk-or-test"}"#)
            })
            .unwrap();
        let settings = engine.settings().unwrap();
        let service = settings.voice.service(CloudKind::OpenRouter).unwrap();
        assert_eq!(service.model, CloudKind::OpenRouter.default_model());
        assert!(!format!("{settings:?}").contains("sk-or-test"));
    }

    #[test]
    fn the_model_list_is_read_and_a_failure_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let listed = engine.openrouter_transcription_models(&|request| {
            assert!(request.url.contains("zdr=true"));
            reply(
                200,
                r#"{"data":[{"id":"a/b","name":"B"},{"id":"c/d"},{"name":"x"}]}"#,
            )
        });
        assert_eq!(
            listed.unwrap(),
            [("a/b".into(), "B".into()), ("c/d".into(), "c/d".into())]
        );
        let failed = engine.openrouter_transcription_models(&|_| reply(500, ""));
        assert_eq!(failed, Err(UNREACHABLE.to_owned()));
    }
}
